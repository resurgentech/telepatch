//! Prepare: what is checked, in one batch of round trips, before a window
//! is applied. A failure blocks the host with nothing applied.
//!
//! The root shell opening is the permission check (`sudo -n` refusal is
//! [`crate::transport::Limit::SudoRefused`], handled when the host opens).
//! Per window this module checks that every user the window's ops address
//! exists (`getent passwd`), opens each such user's shell (on SSH, `sudo -n
//! -iu u bash`: the per-user permission check), and gathers package state:
//! one query per manager over every name in the window's pkg ops, and one
//! probe per non-distro op (script, cargo: installed version, and latest
//! when wanted), sent in that op's `RunAs` on its principal's shell. A
//! `binary_release` op's probe also resolves its version and checksum and
//! fetches it when a change is wanted; unlike the others it can block
//! (`pkg[binary_release] go: 1.27.2 installed, 1.27.3 wanted; fetched,
//! sha256 ok` is its prepare line).
//!
//! A download (a fetch, a binary release) that finds neither `curl` nor
//! `wget` is the one asserted block an earlier op of the window can lift:
//! [`Refused::no_downloader`] names the ops it held up, and the executor
//! then declines the window for its head when they all come after the
//! window's [`crate::engine::Split`] (the op that installs one).
//!
//! Gathering versus asserting: package state is *gathered* and reported
//! ("will install: ..."); it is never asserted. The pkg templates already
//! skip what is installed, and an earlier op in the same window may install
//! the tool a later probe needs, so a probe that fails or finds a name
//! missing cannot block. The `exists` / `bin_*` facts the playbook asked
//! are the engine's reads, already batched into one round trip each.

use std::collections::BTreeSet;

use crate::engine::Window;
use crate::facts::os::Os;
use crate::ops::file::FileSpec;
use crate::ops::pkg::{Manager, PkgMode, PkgSpec, Source, Wanted};
use crate::pool::{Shell, ShellError};
use crate::report::{FetchLine, FetchState, WillChange, WillCreate, WillInstall, WillRemove};
use crate::sh::quote;
use crate::trace::{NodeId, OpNode, OpSpec, Principal, RunAs};
use crate::trailer::{OpKind, wrap};

/// Non-root users the window's ops address (`as_user(u)`).
pub fn users_in(window: &Window) -> BTreeSet<String> {
    window
        .ops
        .iter()
        .filter_map(|o| match &o.node.run_as.principal {
            Principal::User(u) => Some(u.clone()),
            Principal::Root => None,
        })
        .collect()
}

/// Every login shell the window's ops address: one per [`RunAs`] with
/// `login` set, `as_user("root")` included.
pub fn logins_in(window: &Window) -> BTreeSet<RunAs> {
    window
        .ops
        .iter()
        .filter(|o| o.node.run_as.login)
        .map(|o| o.node.run_as.clone())
        .collect()
}

/// A script printing `ok <u>` or `missing <u>` per user.
pub fn users_script<'a>(users: impl IntoIterator<Item = &'a String>) -> String {
    let mut s = String::new();
    for u in users {
        let q = quote(u);
        s.push_str(&format!(
            "if command -v getent >/dev/null 2>&1; then getent passwd {q} >/dev/null 2>&1; else grep -q \"^\"{q}\":\" /etc/passwd; fi && echo \"ok \"{q} || echo \"missing \"{q}\n"
        ));
    }
    s
}

/// The users `users_script`'s output says are missing.
pub fn missing_users(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|l| l.strip_prefix("missing "))
        .map(str::to_string)
        .collect()
}

/// Package names per manager that the window asks to install, in
/// first-seen order. `build-dep` ops are skipped: what they would install
/// is not known up front. `@group` names are skipped too.
pub fn pkg_names(window: &Window) -> Vec<(Source, Vec<String>)> {
    let mut out: Vec<(Source, Vec<String>)> = Vec::new();
    for op in &window.ops {
        let OpSpec::Pkg(p) = &op.node.spec else {
            continue;
        };
        if p.mode == PkgMode::BuildDep || p.wanted == Wanted::Absent {
            continue;
        }
        // Only distro and pip names go through `pkg_probe`; the other
        // sources have their own probe ([`source_probe`]).
        if !matches!(p.source, Source::Distro(_) | Source::Pip) {
            continue;
        }
        let i = match out.iter().position(|(s, _)| *s == p.source) {
            Some(i) => i,
            None => {
                out.push((p.source.clone(), Vec::new()));
                out.len() - 1
            }
        };
        for n in &p.names {
            if !n.starts_with('@') && !out[i].1.contains(n) {
                out[i].1.push(n.clone());
            }
        }
    }
    out.retain(|(_, v)| !v.is_empty());
    out
}

/// Package names an absent op asks to remove, per manager, in first-seen
/// order. Install names stay in [`pkg_names`].
pub fn pkg_absent(window: &Window) -> Vec<(Source, Vec<String>)> {
    let mut out: Vec<(Source, Vec<String>)> = Vec::new();
    for op in &window.ops {
        let OpSpec::Pkg(p) = &op.node.spec else {
            continue;
        };
        if p.wanted != Wanted::Absent {
            continue;
        }
        if !matches!(p.source, Source::Distro(_) | Source::Pip) {
            continue;
        }
        let i = match out.iter().position(|(s, _)| *s == p.source) {
            Some(i) => i,
            None => {
                out.push((p.source.clone(), Vec::new()));
                out.len() - 1
            }
        };
        for n in &p.names {
            if !n.starts_with('@') && !out[i].1.contains(n) {
                out[i].1.push(n.clone());
            }
        }
    }
    out.retain(|(_, v)| !v.is_empty());
    out
}

/// Names of `names` that `pkg_probe` printed as `removable`: the ones the
/// absent script would remove (not merely provided by another package).
pub fn present_names(names: &[String], output: &str) -> Vec<String> {
    let present: BTreeSet<&str> = output
        .lines()
        .filter_map(|l| l.strip_prefix("removable "))
        .collect();
    names
        .iter()
        .filter(|n| present.contains(n.as_str()))
        .cloned()
        .collect()
}

fn union_pkg_names(
    installs: &[(Source, Vec<String>)],
    absents: &[(Source, Vec<String>)],
) -> Vec<(Source, Vec<String>)> {
    let mut out = installs.to_vec();
    for (src, names) in absents {
        let i = match out.iter().position(|(s, _)| s == src) {
            Some(i) => i,
            None => {
                out.push((src.clone(), Vec::new()));
                out.len() - 1
            }
        };
        for n in names {
            if !out[i].1.contains(n) {
                out[i].1.push(n.clone());
            }
        }
    }
    out.retain(|(_, v)| !v.is_empty());
    out
}

/// A script printing two kinds of line per name. `present <name>` is the
/// install script's own test passing (the name would be skipped);
/// `removable <name>` is the absent script's own test passing (the name
/// would be removed). The tests are the text `ops::pkg` renders into those
/// scripts, so prepare announces only what the scripts will do.
pub fn pkg_probe(source: &Source, names: &[String]) -> String {
    use crate::ops::pkg::{
        APT_INSTALLED_TEST, PACMAN_ABSENT_TEST, PACMAN_PRESENT_TEST, RPM_ABSENT_TEST,
        RPM_PRESENT_TEST, apt_present_fn,
    };
    let mut s = String::new();
    if *source == Source::Pip {
        s.push_str(
            "tp_l=$( (python3 -m pip list --format=freeze 2>/dev/null || pip3 list --format=freeze 2>/dev/null) | cut -d= -f1 | tr 'A-Z_' 'a-z-')\n",
        );
    }
    if *source == Source::Distro(Manager::Apt) {
        s.push_str(apt_present_fn());
    }
    let pip =
        "printf '%s\\n' \"$tp_l\" | grep -qx -- \"$(printf %s \"$tp_n\" | tr 'A-Z_' 'a-z-')\"";
    let (install, absent): (&str, &str) = match source {
        Source::Distro(Manager::Apt) => ("tp_apt_present \"$tp_n\"", APT_INSTALLED_TEST),
        Source::Distro(Manager::Dnf | Manager::Yum) => (RPM_PRESENT_TEST, RPM_ABSENT_TEST),
        Source::Distro(Manager::Pacman) => (PACMAN_PRESENT_TEST, PACMAN_ABSENT_TEST),
        Source::Pip => (pip, pip),
        // Not probed here (see `pkg_names`): report nothing as present.
        Source::Cargo { .. }
        | Source::Mise
        | Source::Rustup(_)
        | Source::Script(_)
        | Source::BinaryRelease(_) => ("false", "false"),
    };
    for n in names {
        let q = quote(n);
        s.push_str(&format!(
            "tp_n={q}\nif {install}; then echo \"present $tp_n\"; fi\nif {absent}; then echo \"removable $tp_n\"; fi\n"
        ));
    }
    s
}

pub fn manager_name(s: &Source) -> &'static str {
    match s {
        Source::Distro(Manager::Apt) => "apt",
        Source::Distro(Manager::Dnf) => "dnf",
        Source::Distro(Manager::Yum) => "yum",
        Source::Distro(Manager::Pacman) => "pacman",
        Source::Pip => "pip",
        Source::Cargo { .. } => "cargo",
        Source::Mise => "mise",
        Source::Rustup(_) => "rustup",
        Source::Script(_) => "script",
        Source::BinaryRelease(_) => "binary_release",
    }
}

/// Names `pkg_probe`'s output does not list as present.
pub fn missing_names(names: &[String], output: &str) -> Vec<String> {
    let present: BTreeSet<&str> = output
        .lines()
        .filter_map(|l| l.strip_prefix("present "))
        .collect();
    names
        .iter()
        .filter(|n| !present.contains(n.as_str()))
        .cloned()
        .collect()
}

/// The probe script of a non-distro, non-pip pkg op, or `None` when its
/// source has no such probe (distro and pip go through [`pkg_probe`]).
pub fn source_probe(p: &PkgSpec) -> Option<String> {
    match &p.source {
        Source::Script(s) => Some(s.probe(&p.wanted)),
        Source::BinaryRelease(b) => {
            let name = p.names.first().map(String::as_str).unwrap_or("");
            Some(b.prepare(name, &p.wanted))
        }
        Source::Cargo { .. } => Some(crate::ops::pkg::cargo_probe(&p.names, &p.wanted)),
        Source::Mise => Some(crate::ops::pkg::mise_probe(&p.names, &p.wanted)),
        Source::Rustup(r) => {
            let tc = p.names.first().map(String::as_str).unwrap_or("");
            Some(crate::ops::pkg::rustup_probe(tc, &p.wanted, r))
        }
        // A pacman pin is checked against the repo here; other distro
        // wants are not probed (pkg_probe covers presence).
        Source::Distro(Manager::Pacman) => match (&p.wanted, p.names.first()) {
            (Wanted::Pinned(_), Some(n)) => {
                let q = quote(n);
                Some(format!(
                    "tp_i=$(pacman -Q {q} 2>/dev/null | cut -d' ' -f2)\ntp_r=$(pacman -Si {q} 2>/dev/null | sed -n 's/^Version *: //p' | head -n1)\necho \"installed ${{tp_i:--}}\"\necho \"repo ${{tp_r:--}}\"\n"
                ))
            }
            _ => None,
        },
        Source::Distro(_) | Source::Pip => None,
    }
}

/// The reason a pkg op blocks its host, from its [`source_probe`] output.
/// A pacman pin that is neither the repo's version nor the installed one
/// cannot be met (Arch repos hold one version). A failed probe, or a repo
/// that does not list the package, is unknown, never blocked.
pub fn source_blocker(window: usize, p: &PkgSpec, out: Option<&str>) -> Option<String> {
    let (Source::Distro(Manager::Pacman), Wanted::Pinned(pin), Some(out), Some(name)) =
        (&p.source, &p.wanted, out, p.names.first())
    else {
        return None;
    };
    let field = |k: &str| {
        out.lines()
            .find_map(|l| l.strip_prefix(k))
            .map(str::trim)
            .filter(|v| !v.is_empty() && *v != "-")
    };
    let repo = field("repo ")?;
    if repo == pin || field("installed ") == Some(pin.as_str()) {
        return None;
    }
    Some(format!(
        "pacman: cannot pin {name} to {pin} (window {window}): the repo has {repo}, and Arch repos hold one version per package"
    ))
}

/// Parse a [`source_probe`]'s output (`None` when the probe failed) into
/// what will change. A failed probe means "unknown", never blocked.
pub fn source_changes(window: usize, p: &PkgSpec, out: Option<&str>) -> Vec<WillChange> {
    match &p.source {
        Source::Script(_) => {
            let (have, latest) = match out {
                Some(o) => crate::ops::pkg::parse_probe(o),
                None => (crate::ops::pkg::Probed::Unknown, None),
            };
            let name = p.names.first().cloned().unwrap_or_default();
            crate::ops::pkg::will_change(&have, latest.as_deref(), &p.wanted)
                .map(|(installed, wanted)| WillChange {
                    window,
                    source: manager_name(&p.source).to_string(),
                    user: p.user.clone(),
                    name,
                    installed,
                    wanted,
                })
                .into_iter()
                .collect()
        }
        Source::Cargo { .. } => {
            let probed = out
                .map(crate::ops::pkg::parse_cargo_probe)
                .unwrap_or_default();
            crate::ops::pkg::cargo_will_changes(&p.names, &probed, &p.wanted)
                .into_iter()
                .map(|(name, installed, wanted)| WillChange {
                    window,
                    source: manager_name(&p.source).to_string(),
                    user: p.user.clone(),
                    name,
                    installed,
                    wanted,
                })
                .collect()
        }
        Source::Mise => {
            let probed = out
                .map(crate::ops::pkg::parse_mise_probe)
                .unwrap_or_default();
            crate::ops::pkg::mise_will_changes(&p.names, &probed, &p.wanted)
                .into_iter()
                .map(|(name, installed, wanted)| WillChange {
                    window,
                    source: manager_name(&p.source).to_string(),
                    user: p.user.clone(),
                    name,
                    installed,
                    wanted,
                })
                .collect()
        }
        Source::Rustup(r) => {
            // An empty output is a failed probe (a working one prints
            // "rustup ok" or "rustup absent" at least).
            let probed = out
                .map(crate::ops::pkg::parse_rustup_probe)
                .unwrap_or_default();
            let name = p.names.first().cloned().unwrap_or_default();
            crate::ops::pkg::rustup_will_change(r, &probed, &p.wanted)
                .map(|(installed, wanted)| WillChange {
                    window,
                    source: manager_name(&p.source).to_string(),
                    user: p.user.clone(),
                    name,
                    installed,
                    wanted,
                })
                .into_iter()
                .collect()
        }
        // Its prepare line is a `WillCreate` ([`prepare_window`]).
        Source::Distro(_) | Source::Pip | Source::BinaryRelease(_) => Vec::new(),
    }
}

/// What prepare found a window will do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prepared {
    pub will_install: Vec<WillInstall>,
    pub will_remove: Vec<WillRemove>,
    pub will_change: Vec<WillChange>,
    pub will_create: Vec<WillCreate>,
    pub fetches: Vec<FetchLine>,
    /// Controller copies, with `same` set from the host checksum probe.
    pub copies: Vec<crate::local::CopyItem>,
    /// Prepare lines for copies whose sha256 differs.
    pub local_notes: Vec<String>,
    /// Prepare lines for git checkouts that will clone, check out or update.
    pub git_notes: Vec<String>,
    /// Prepare lines for resources that will change (`kind name: will verb`).
    pub resource_notes: Vec<String>,
    /// Resource ops whose plan is no change. The executor sends `:` for them.
    pub resource_skip: Vec<NodeId>,
}

/// Why prepare blocks a host. `why` is the reason the run prints.
/// `no_downloader` lists the window's ops (by id) whose download found
/// neither `curl` nor `wget` on the host, when that is the only reason
/// found; it is empty otherwise. An op earlier in the window that installs
/// one can lift it ([`crate::engine::Split`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub why: String,
    pub no_downloader: Vec<NodeId>,
}

impl From<String> for Refused {
    fn from(why: String) -> Refused {
        Refused {
            why,
            no_downloader: Vec::new(),
        }
    }
}

/// The first missing-downloader block of a window, while prepare goes on.
#[derive(Default)]
struct NoDownloader {
    why: Option<String>,
    ops: Vec<NodeId>,
}

impl NoDownloader {
    fn note(&mut self, why: String, ops: impl IntoIterator<Item = NodeId>) {
        self.why.get_or_insert(why);
        self.ops.extend(ops);
    }

    /// A block for another reason, `why`: the first block found speaks
    /// (as it did before a missing downloader could split a window), and
    /// it no longer splits.
    fn other(&self, why: String) -> Refused {
        Refused::from(self.why.clone().unwrap_or(why))
    }

    /// `Err` once a missing downloader was noted.
    fn refused(&mut self) -> Result<(), Refused> {
        match self.why.take() {
            Some(why) => Err(Refused {
                why,
                no_downloader: std::mem::take(&mut self.ops),
            }),
            None => Ok(()),
        }
    }
}

/// Names of the groups the window's `group` ops ensure, first-seen order,
/// without duplicates.
pub fn group_names(window: &Window) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for op in &window.ops {
        if let OpSpec::Group(g) = &op.node.spec
            && !out.contains(&g.name)
        {
            out.push(g.name.clone());
        }
    }
    out
}

/// What the window's `svc` ops want, merged per unit key.
pub fn svc_wants(window: &Window) -> Vec<crate::ops::svc::Want> {
    crate::ops::svc::wants(window.ops.iter().filter_map(|op| match &op.node.spec {
        OpSpec::Svc(s) => Some(s),
        _ => None,
    }))
}

/// True when an op that can install software (a package of any source, a
/// `sh`, a file) comes before the window's first `svc` op: the svc probe
/// runs before it, so what it finds missing may exist by run time.
pub fn svc_after_installers(window: &Window) -> bool {
    for op in &window.ops {
        match &op.node.spec {
            // A restart or reload is not probed (not a want).
            OpSpec::Svc(s) if s.action().is_some() => {}
            OpSpec::Svc(_) => return false,
            // A unit op writes the unit a later svc op names.
            OpSpec::Pkg(_)
            | OpSpec::Shell(_)
            | OpSpec::Raw { .. }
            | OpSpec::File(_)
            | OpSpec::Unit(_)
            | OpSpec::Resource(_) => {
                return true;
            }
            OpSpec::Group(_)
            | OpSpec::User(_)
            | OpSpec::Repo(_)
            | OpSpec::DistroRepos(_)
            | OpSpec::Timezone(_)
            | OpSpec::KernelArgs(_)
            | OpSpec::Git(_)
            | OpSpec::Wait(_)
            | OpSpec::Relogin(_) => {}
        }
    }
    false
}

/// The window's `unit` ops, in window order.
pub fn unit_specs(window: &Window) -> Vec<&crate::ops::unit::UnitSpec> {
    window
        .ops
        .iter()
        .filter_map(|op| match &op.node.spec {
            OpSpec::Unit(u) => Some(u),
            _ => None,
        })
        .collect()
}

/// True when an op that can install software comes before the window's
/// first `unit` op: a missing `systemd-analyze` may exist by run time.
pub fn unit_after_installers(window: &Window) -> bool {
    for op in &window.ops {
        match &op.node.spec {
            OpSpec::Unit(_) => return false,
            OpSpec::Pkg(_)
            | OpSpec::Shell(_)
            | OpSpec::Raw { .. }
            | OpSpec::File(_)
            | OpSpec::Resource(_) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Run `script` in `shell` as a plain op with id `id`; its rc and output.
pub async fn probe(shell: &mut Shell, id: usize, script: &str) -> Result<(i32, String), String> {
    let wrapped = wrap(
        OpKind::Sh,
        &crate::ops::shell::raw_body(script),
        id,
        shell.nonce(),
    );
    shell.send(id, &wrapped).await.map_err(|e| e.to_string())?;
    collect(shell, id).await
}

/// Wait for the op `id` already sent.
pub async fn collect(shell: &mut Shell, id: usize) -> Result<(i32, String), String> {
    let out = shell.wait(id).await.map_err(|e| e.to_string())?;
    let rc = out
        .trailer
        .typed::<crate::trailer::ShellResult>()
        .map_err(|e| e.to_string())?
        .rc;
    Ok((rc, String::from_utf8_lossy(&out.output).into_owned()))
}

/// A host's shells as prepare sees them: the root shell, the login shells
/// opened so far (one per user, root's included), and a way to open one
/// more.
#[allow(async_fn_in_trait)]
pub trait ShellSet {
    /// The shell ops of `who` run in: the plain root shell for a root op,
    /// else the login shell of `who`'s user once [`ShellSet::open_login`]
    /// has opened it.
    fn shell(&mut self, who: &RunAs) -> Option<&mut Shell>;
    /// Open `who`'s login shell unless it is open (a no-op for a plain root
    /// op). `Err` is the reason the host is blocked.
    async fn open_login(&mut self, who: &RunAs) -> Result<(), String>;
    /// `who`'s shell with the second shell that stops a probe on expiry
    /// ([`crate::executor::probe_bounded`]); `None` when the set has none,
    /// and the probe then runs unbounded.
    fn watched_shell(
        &mut self,
        _who: &RunAs,
    ) -> Option<(&mut Shell, &mut crate::executor::Killer)> {
        None
    }
    /// Prepare's fetch output: the cache directories it found items in or put
    /// them into (`fuse` lines), for the end-of-run cache probe (T135).
    fn note_cache_uses(&mut self, _out: &str) {}
    /// The sums the window's fetch ops name: part of the whole trace's set F
    /// for cache ownership (T122), whether or not a cache served them.
    fn note_fetch_sums(&mut self, _sums: Vec<String>) {}
}

fn shell_of<'a, S: ShellSet>(shells: &'a mut S, who: &RunAs) -> Result<&'a mut Shell, String> {
    shells
        .shell(who)
        .ok_or_else(|| match (&who.principal, who.login) {
            (Principal::Root, false) => "no root shell".to_string(),
            (Principal::Root, true) => "no login shell open for root".to_string(),
            (Principal::User(u), _) => format!("no shell open for user {u}"),
        })
}

/// Check `window` on the host. Users already verified are in `users_ok`.
/// `Err` is the reason the host is blocked ([`Refused`]: a download that
/// found no downloader names its ops there). On success, the packages the
/// window's pkg ops will install or change. `seq` hands out probe ids.
///
/// Order: the `getent` check for users not yet verified (root shell, one
/// round trip); then the shell of every user the window addresses that is
/// not open yet ([`ShellSet::open_user`]); then the package probes, sent
/// all at once and collected (distro and pip on the root shell, each
/// non-distro probe on its op's principal's shell).
/// Resolve secret references in `window` before any probe. A miss is the
/// error string (`secret <var>: ... (role <role>)`) and nothing is sent.
pub fn resolve_secrets(window: &mut Window) -> Result<(), String> {
    crate::secret::resolve_ops(&mut window.ops)
}

/// Read controller files and commands named by `window`. A miss is the
/// error string. Nothing is sent to the host.
pub fn fill_local(window: &mut Window) -> Result<(), String> {
    for op in &mut window.ops {
        if let OpSpec::File(f) = &mut op.node.spec {
            crate::ops::file::fill_local(f)?;
        }
    }
    Ok(())
}

fn controller_copies(window: &Window) -> Vec<crate::local::CopyItem> {
    let mut out = Vec::new();
    for op in &window.ops {
        let OpSpec::File(f) = &op.node.spec else {
            continue;
        };
        let Some(place) = &f.local else {
            continue;
        };
        if !place.prepared {
            continue;
        }
        out.push(crate::local::CopyItem {
            who: op.node.run_as.clone(),
            dest_word: f.path_word(),
            display: f.path.clone(),
            written: place.written.clone(),
            is_dir: place.is_dir(),
            files: place
                .files
                .iter()
                .map(|s| crate::local::CopyFile {
                    rel: s.rel.clone(),
                    abs: s.abs.clone(),
                    sha256: s.sha256.clone(),
                    len: s.len,
                    is_dir: s.is_dir,
                    same: false,
                })
                .collect(),
        });
    }
    out
}

pub async fn prepare_window<S: ShellSet>(
    shells: &mut S,
    window: &Window,
    os: &Os,
    users_ok: &mut BTreeSet<String>,
    seq: &mut usize,
    earlier_windows: bool,
) -> Result<Prepared, Refused> {
    if !window.assertions.is_empty() {
        return Err(window.assertions.join("\n").into());
    }
    let users = users_in(window);
    let new_users: Vec<String> = users
        .iter()
        .filter(|u| !users_ok.contains(*u))
        .cloned()
        .collect();
    let installs = pkg_names(window);
    let absents = pkg_absent(window);
    let groups = union_pkg_names(&installs, &absents);

    let mut next = || {
        *seq += 1;
        *seq
    };
    if !new_users.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let (_, out) = probe(root, id, &users_script(&new_users)).await?;
        let missing = missing_users(&out);
        if !missing.is_empty() {
            return Err(format!(
                "user {} does not exist on the host (as_user in window {})",
                missing.join(", "),
                window.number
            )
            .into());
        }
        users_ok.extend(new_users);
    }
    for l in &logins_in(window) {
        shells.open_login(l).await?;
    }

    // Git: a different remote or a dirty tree blocks before this window
    // downloads or changes anything. One probe per principal.
    let git_groups = crate::ops::git::by_run_as(window.ops.iter().filter_map(|op| {
        let OpSpec::Git(g) = &op.node.spec else {
            return None;
        };
        Some((&op.node.run_as, g))
    }));
    let mut git_notes = Vec::new();
    for (who, specs) in &git_groups {
        let id = next();
        let sh = shell_of(shells, who)?;
        let (rc, out) = probe(sh, id, &crate::ops::git::probe_script(specs)).await?;
        if rc != 0 {
            return Err(format!("git probe failed: {out}").into());
        }
        match crate::ops::git::notes(specs, &out) {
            Ok(lines) => git_notes.extend(lines),
            Err(why) => return Err(why.into()),
        }
    }

    // Resources: probe before any download or copy. A failed probe blocks
    // the host with nothing in this window applied. `missing_is_none` is
    // not a failure.
    let mut resource_notes = Vec::new();
    let mut resource_skip = Vec::new();
    for job in crate::resource::jobs(window) {
        let id = next();
        let sh = shell_of(shells, &job.who)?;
        let (rc, out) = probe(sh, id, &job.script).await?;
        if rc != 0 {
            return Err(
                format!("resource {} {}: probe failed (rc {rc})", job.kind, job.name).into(),
            );
        }
        let Some(spec) = window.ops.iter().find_map(|op| match &op.node.spec {
            OpSpec::Resource(r) if op.id == job.id => Some(r),
            _ => None,
        }) else {
            continue;
        };
        match crate::resource::decide(spec, &out)? {
            crate::resource::Decision::Skip => resource_skip.push(job.id),
            crate::resource::Decision::Will(note) => resource_notes.push(note),
        }
    }

    // Controller copies: compare sha256 before any download writes the host.
    let mut copies = controller_copies(window);
    if copies.iter().any(|c| c.files.iter().any(|f| !f.is_dir)) {
        let mut flat: Vec<(usize, usize)> = Vec::new();
        let mut words: Vec<(String, String)> = Vec::new();
        for (ci, c) in copies.iter().enumerate() {
            for (fi, f) in c.files.iter().enumerate() {
                if f.is_dir {
                    continue;
                }
                flat.push((ci, fi));
                words.push((c.dest_word.clone(), f.rel.clone()));
            }
        }
        // One probe per principal keeps `~` expansion in that user's shell.
        // The rows above may mix principals; send them on each file's shell
        // by grouping. A single script per principal, then stitch.
        let mut sums = vec![None; words.len()];
        let mut by_who: Vec<(RunAs, Vec<usize>)> = Vec::new();
        for (i, (ci, _)) in flat.iter().enumerate() {
            let who = copies[*ci].who.clone();
            match by_who.iter_mut().find(|(w, _)| w == &who) {
                Some((_, idxs)) => idxs.push(i),
                None => by_who.push((who, vec![i])),
            }
        }
        for (who, idxs) in &by_who {
            let group: Vec<(String, String)> = idxs.iter().map(|i| words[*i].clone()).collect();
            let id = next();
            let sh = shell_of(shells, who)?;
            let (_, out) = probe(sh, id, &crate::local::sum_script(&group)).await?;
            let parsed = crate::local::parse_sums(group.len(), &out)?;
            for (slot, sum) in idxs.iter().zip(parsed) {
                sums[*slot] = Some(sum);
            }
        }
        for (slot, (ci, fi)) in flat.iter().enumerate() {
            let host = sums[slot].take().unwrap_or(None);
            let file = &mut copies[*ci].files[*fi];
            file.same = host.as_deref() == Some(file.sha256.as_str());
        }
    }
    let local_notes: Vec<String> = copies.iter().filter_map(|c| c.note()).collect();

    // Downloads, one script for the window, on the root shell; before any
    // probe is sent, since a failure here blocks the host.
    let fetch_items = crate::ops::fetch::items(window);
    shells.note_fetch_sums(fetch_items.iter().filter_map(|i| i.sum.clone()).collect());
    let mut fetches = Vec::new();
    // A missing downloader blocks only once prepare has seen every
    // download of the window: the engine may split it instead.
    let mut no_dl = NoDownloader::default();
    if !fetch_items.is_empty() {
        let id = next();
        let script = crate::ops::fetch::prepare_script(&fetch_items);
        // The outer bound of the downloads (the inner one is the
        // downloader's own flag, in the script): the controller's
        // watchdog on the whole probe.
        let limit = crate::ops::fetch::controller_deadline(&fetch_items);
        let out = match shells.watched_shell(&RunAs::root_shell()) {
            Some((sh, killer)) => {
                use crate::executor::{Bounded, KillBounds, probe_bounded};
                match probe_bounded(sh, killer, KillBounds::POLICY, id, &script, limit).await? {
                    Bounded::Done(_, out) => out,
                    Bounded::Stopped(why, out) => {
                        let msg = crate::ops::fetch::stopped(&fetch_items, &out, &why, limit);
                        shells.note_cache_uses(&out);
                        // Every item answered before the stop: read them.
                        if msg.is_empty() {
                            out
                        } else {
                            return Err(no_dl.other(format!("{msg} (window {})", window.number)));
                        }
                    }
                }
            }
            None => {
                let root = shell_of(shells, &RunAs::root_shell())?;
                probe(root, id, &script).await?.1
            }
        };
        shells.note_cache_uses(&out);
        for (it, found) in fetch_items
            .iter()
            .zip(crate::ops::fetch::parse(&fetch_items, &out))
        {
            use crate::ops::fetch::Found;
            let state = match found {
                Found::Cached => FetchState::Cached,
                Found::Fetched => FetchState::Fetched,
                Found::Staged => FetchState::Unverified,
                Found::NoDownloader(why) => {
                    let ops = window
                        .ops
                        .iter()
                        .filter(|o| crate::ops::fetch::uses(&o.node, it))
                        .map(|o| o.id);
                    no_dl.note(format!("{why} (window {})", window.number), ops);
                    continue;
                }
                Found::Blocked(why) => {
                    return Err(no_dl.other(format!("{why} (window {})", window.number)));
                }
            };
            fetches.push(FetchLine {
                window: window.number,
                url: it.url.clone(),
                sha256: it.sum.clone(),
                state,
            });
        }
        // Nothing else is probed: the window does not run as it is.
        no_dl.refused()?;
    }

    // Send every query, then collect: one round trip.
    let mut pkg_ids = Vec::new();
    for (m, names) in &groups {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&pkg_probe(m, names)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        pkg_ids.push(id);
    }
    // Group existence, one probe for the window, on the root shell (a
    // group op is root only).
    let group_list = group_names(window);
    let mut group_id = None;
    if !group_list.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&crate::ops::group::probe(&group_list)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        group_id = Some(id);
    }
    // Accounts, one probe for the window, on the root shell (a user op is
    // root only).
    let mut user_id = None;
    let user_specs: Vec<&crate::ops::user::UserSpec> = window
        .ops
        .iter()
        .filter_map(|op| match &op.node.spec {
            OpSpec::User(u) => Some(u),
            _ => None,
        })
        .collect();
    if !user_specs.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&crate::ops::user::probe(&user_specs)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        user_id = Some(id);
    }
    // Repositories, one probe for the window, on the root shell (a repo op
    // is root only).
    let mut repo_id = None;
    let repo_specs: Vec<&crate::ops::repo::RepoSpec> = window
        .ops
        .iter()
        .filter_map(|op| match &op.node.spec {
            OpSpec::Repo(r) => Some(r),
            _ => None,
        })
        .collect();
    if !repo_specs.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&crate::ops::repo::probe(&repo_specs)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        repo_id = Some(id);
    }
    // The distro's own sources, one probe for the window, on the root shell
    // (a distro_repos op is root only).
    let mut distro_id = None;
    let distro_specs: Vec<&crate::ops::distro_repos::DistroReposSpec> = window
        .ops
        .iter()
        .filter_map(|op| match &op.node.spec {
            OpSpec::DistroRepos(r) => Some(r),
            _ => None,
        })
        .collect();
    if !distro_specs.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&crate::ops::distro_repos::probe(&distro_specs)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        distro_id = Some(id);
    }
    // The time zone, one probe for the window, on the root shell (a
    // timezone op is root only).
    let mut tz_id = None;
    let tz_specs: Vec<&crate::ops::timezone::TimezoneSpec> = window
        .ops
        .iter()
        .filter_map(|op| match &op.node.spec {
            OpSpec::Timezone(t) => Some(t),
            _ => None,
        })
        .collect();
    if !tz_specs.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&crate::ops::timezone::probe(&tz_specs)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        tz_id = Some(id);
    }
    // The kernel command line drop-in, one probe for the window, on the
    // root shell (a kernel_args op is root only).
    let mut ka_id = None;
    let ka_specs: Vec<&crate::ops::kernel_args::KernelArgsSpec> = window
        .ops
        .iter()
        .filter_map(|op| match &op.node.spec {
            OpSpec::KernelArgs(k) => Some(k),
            _ => None,
        })
        .collect();
    if !ka_specs.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&crate::ops::kernel_args::probe(&ka_specs)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        ka_id = Some(id);
    }
    // Units, one probe for the window, on the root shell (a svc op is root
    // only), after the repo probe. Gathered, never asserted: the package
    // may arrive earlier in the same window.
    let mut svc_id = None;
    let svc_list = svc_wants(window);
    if !svc_list.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&crate::ops::svc::probe(&svc_list)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        svc_id = Some(id);
    }
    // Unit files, one probe for the window, on the root shell (a unit op
    // is root only). Gathered, never asserted.
    let mut unit_id = None;
    let unit_list = unit_specs(window);
    if !unit_list.is_empty() {
        let id = next();
        let root = shell_of(shells, &RunAs::root_shell())?;
        let w = wrap(
            OpKind::Sh,
            &crate::ops::shell::raw_body(&crate::ops::unit::probe(&unit_list)),
            id,
            root.nonce(),
        );
        root.send(id, &w).await.map_err(|e| e.to_string())?;
        unit_id = Some(id);
    }
    // Non-distro probes, each in its op's RunAs and principal's shell (as
    // `read_facts` does).
    let mut src_ids: Vec<(NodeId, &PkgSpec, &RunAs, Option<usize>)> = Vec::new();
    for op in &window.ops {
        let OpSpec::Pkg(p) = &op.node.spec else {
            continue;
        };
        let Some(script) = source_probe(p) else {
            continue;
        };
        let id = next();
        let node = OpNode {
            spec: OpSpec::Raw { script },
            run_as: op.node.run_as.clone(),
            reads: Default::default(),
            writes: Default::default(),
            guard: None,
            post: Default::default(),
            allow_fail: false,
            site: None,
            allowed: Vec::new(),
            at_end: false,
            timeout: None,
            retry: 0,
            needs_reboot: false,
        };
        let who = &op.node.run_as;
        let sh = shell_of(shells, who)?;
        match sh.send_op(&node, id, os).await {
            Ok(()) => src_ids.push((op.id, p, who, Some(id))),
            // Not renderable for this shell: unknown, not blocked.
            Err(ShellError::Render(_)) => src_ids.push((op.id, p, who, None)),
            Err(e) => return Err(e.to_string().into()),
        }
    }

    let mut will = Prepared {
        fetches,
        copies,
        local_notes,
        git_notes,
        resource_notes,
        resource_skip,
        ..Prepared::default()
    };
    for ((m, _names), id) in groups.iter().zip(pkg_ids) {
        // Gather only: a failed probe means "unknown", not "blocked".
        let root = shell_of(shells, &RunAs::root_shell())?;
        let probed = match collect(root, id).await {
            Ok((_, out)) => Some(out),
            Err(_) => None,
        };
        let install_names = installs
            .iter()
            .find(|(s, _)| s == m)
            .map(|(_, n)| n.as_slice())
            .unwrap_or(&[]);
        let absent_names = absents
            .iter()
            .find(|(s, _)| s == m)
            .map(|(_, n)| n.as_slice())
            .unwrap_or(&[]);
        let missing = match &probed {
            Some(out) => missing_names(install_names, out),
            None => install_names.to_vec(),
        };
        if !missing.is_empty() {
            will.will_install.push(WillInstall {
                window: window.number,
                manager: manager_name(m).to_string(),
                names: missing,
            });
        }
        if let Some(out) = &probed {
            let removing = present_names(absent_names, out);
            if !removing.is_empty() {
                will.will_remove.push(WillRemove { names: removing });
            }
        }
    }
    for (op_id, p, who, id) in src_ids {
        let out = match id {
            Some(id) => match collect(shell_of(shells, who)?, id).await {
                Ok((0, out)) => Some(out),
                _ => None,
            },
            None => None,
        };
        if matches!(p.source, Source::BinaryRelease(_)) {
            // Resolved, fetched and verified on the host: a failure blocks.
            shells.note_cache_uses(out.as_deref().unwrap_or(""));
            let name = p.names.first().map(String::as_str).unwrap_or("");
            match crate::ops::pkg::binary_release_prepared(window.number, name, out.as_deref()) {
                Ok(Some(w)) => will.will_create.push(w),
                Ok(None) => {}
                Err(b) if b.no_downloader => no_dl.note(b.why, [op_id]),
                Err(b) => return Err(no_dl.other(b.why)),
            }
            continue;
        }
        if let Some(why) = source_blocker(window.number, p, out.as_deref()) {
            return Err(no_dl.other(why));
        }
        will.will_change
            .extend(source_changes(window.number, p, out.as_deref()));
    }
    no_dl.refused()?;
    if let Some(id) = group_id {
        // Gather only: a failed probe reports nothing.
        let root = shell_of(shells, &RunAs::root_shell())?;
        if let Ok((_, out)) = collect(root, id).await {
            for name in crate::ops::group::missing(&out) {
                will.will_create.push(WillCreate {
                    window: window.number,
                    kind: "group".to_string(),
                    name,
                    detail: None,
                });
            }
        }
    }
    if let Some(id) = user_id {
        let root = shell_of(shells, &RunAs::root_shell())?;
        if let Ok((_, out)) = collect(root, id).await {
            for (name, detail) in crate::ops::user::findings(&out) {
                let marked = user_specs
                    .iter()
                    .any(|u| u.name == name && u.shows_secret());
                let name = if marked {
                    format!("{name} <secret>")
                } else {
                    name
                };
                will.will_create.push(WillCreate {
                    window: window.number,
                    kind: "user".to_string(),
                    name,
                    detail,
                });
            }
        }
    }
    if let Some(id) = repo_id {
        // Gather only: a failed probe reports nothing.
        let root = shell_of(shells, &RunAs::root_shell())?;
        if let Ok((_, out)) = collect(root, id).await {
            for name in crate::ops::repo::findings(&out) {
                will.will_create.push(WillCreate {
                    window: window.number,
                    kind: "repo".to_string(),
                    name,
                    detail: Some("will add".to_string()),
                });
            }
        }
    }
    if let Some(id) = distro_id {
        // Gather only: a failed probe reports nothing.
        let root = shell_of(shells, &RunAs::root_shell())?;
        if let Ok((_, out)) = collect(root, id).await {
            for path in crate::ops::distro_repos::findings(&out) {
                will.will_create.push(WillCreate {
                    window: window.number,
                    kind: "distro_repos".to_string(),
                    name: String::new(),
                    detail: Some(format!("will enable source packages in {path}")),
                });
            }
        }
    }
    if let Some(id) = tz_id {
        // Gather only: a failed probe reports nothing.
        let root = shell_of(shells, &RunAs::root_shell())?;
        if let Ok((_, out)) = collect(root, id).await {
            for (tz, was) in crate::ops::timezone::findings(&out) {
                will.will_create.push(WillCreate {
                    window: window.number,
                    kind: "timezone".to_string(),
                    name: String::new(),
                    detail: Some(crate::ops::timezone::will_detail(&tz, &was)),
                });
            }
        }
    }
    if let Some(id) = ka_id {
        // Gather only: a failed probe reports nothing.
        let root = shell_of(shells, &RunAs::root_shell())?;
        if let Ok((_, out)) = collect(root, id).await {
            for tokens in crate::ops::kernel_args::findings(&out) {
                will.will_create.push(WillCreate {
                    window: window.number,
                    kind: "kernel_args".to_string(),
                    name: String::new(),
                    detail: Some(crate::ops::kernel_args::will_detail(&tokens)),
                });
            }
        }
    }
    if let Some(id) = unit_id {
        // Gather only: a failed probe reports nothing.
        let root = shell_of(shells, &RunAs::root_shell())?;
        if let Ok((_, out)) = collect(root, id).await {
            let earlier = earlier_windows || unit_after_installers(window);
            for (name, detail) in crate::ops::unit::findings(&unit_list, &out, earlier) {
                will.will_create.push(WillCreate {
                    window: window.number,
                    kind: "unit".to_string(),
                    name,
                    detail: Some(detail),
                });
            }
        }
    }
    if let Some(id) = svc_id {
        // Gather only: a failed probe reports nothing.
        let root = shell_of(shells, &RunAs::root_shell())?;
        if let Ok((_, out)) = collect(root, id).await {
            let earlier = earlier_windows || svc_after_installers(window);
            for (name, detail) in crate::ops::svc::findings_after(&svc_list, &out, earlier) {
                will.will_create.push(WillCreate {
                    window: window.number,
                    kind: "svc".to_string(),
                    name,
                    detail: Some(detail),
                });
            }
        }
    }
    Ok(will)
}

// ---- check: what a dry run says about a file ----

/// A file of this many bytes or more is compared by checksum only: its
/// body is not fetched for a diff.
const DIFF_BODY_CAP: u64 = 256 * 1024;

/// What the host has at a file op's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PathState {
    /// The probe said nothing usable.
    #[default]
    Unknown,
    Missing,
    Dir,
    File,
}

/// What [`file_probe_script`] found, parsed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileProbe {
    pub state: PathState,
    pub mode: Option<u32>,
    /// `[user, group, uid, gid]`.
    pub owner: Option<[String; 4]>,
    pub sha: Option<String>,
    /// The current bytes, when a diff was wanted and the file is small.
    pub body: Option<Vec<u8>>,
    /// The `.telepatch-fetch` marker of an unpacked directory.
    pub marker: Option<String>,
    /// A line-edit op: the exit status of the edit on a copy, and the
    /// copy's checksum and bytes.
    pub new_rc: Option<i32>,
    pub new_sha: Option<String>,
    pub new_body: Option<Vec<u8>>,
}

/// The read-only script that tells what a file op would do. It never
/// touches `f.path`: a line edit is tried on a temp copy.
pub fn file_probe_script(f: &FileSpec, want_body: bool) -> String {
    let mut s = format!("tp_p={}\n", f.path_word());
    s.push_str(
        r#"if [ -e "$tp_p" ]; then
  if [ -d "$tp_p" ]; then echo "state dir"; else echo "state file"; fi
  echo "mode $(stat -L -c %a "$tp_p" 2>/dev/null)"
  echo "owner $(stat -L -c '%U %G %u %g' "$tp_p" 2>/dev/null)"
  if [ -f "$tp_p" ]; then
    echo "sha $(sha256sum < "$tp_p" 2>/dev/null | cut -d' ' -f1)"
"#,
    );
    if want_body {
        s.push_str(&format!(
            "    if [ \"$(stat -L -c %s \"$tp_p\" 2>/dev/null || echo 0)\" -lt {DIFF_BODY_CAP} ]; then echo \"body $(base64 -w0 < \"$tp_p\")\"; fi\n"
        ));
    }
    s.push_str("  fi\nelse\n  echo \"state missing\"\nfi\n");
    if f.src.as_ref().is_some_and(|x| x.unpack.is_some()) {
        s.push_str(
            "if [ -d \"$tp_p\" ]; then echo \"marker $(head -n1 \"$tp_p/.telepatch-fetch\" 2>/dev/null)\"; fi\n",
        );
    }
    if !f.lines.is_empty() {
        s.push_str(
            "tp_c=$(mktemp) || exit 1\nif [ -f \"$tp_p\" ]; then cat \"$tp_p\" > \"$tp_c\"; fi\n( rc=0; changed=0; tp_p=\"$tp_c\"\n",
        );
        f.render_lines(&mut s);
        s.push_str(
            "exit \"$rc\" ) >/dev/null 2>&1\necho \"new-rc $?\"\necho \"new-sha $(sha256sum < \"$tp_c\" | cut -d' ' -f1)\"\n",
        );
        if want_body {
            s.push_str(&format!(
                "if [ \"$(stat -c %s \"$tp_c\")\" -lt {DIFF_BODY_CAP} ]; then echo \"new-body $(base64 -w0 < \"$tp_c\")\"; fi\n"
            ));
        }
        s.push_str("rm -f \"$tp_c\"\n");
    }
    s
}

/// Parse [`file_probe_script`]'s output.
pub fn parse_file_probe(out: &str) -> FileProbe {
    use base64::Engine as _;
    let b64 = |v: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(v.trim())
            .ok()
    };
    let sum = |v: &str| Some(v.trim().to_string()).filter(|s| !s.is_empty());
    let mut p = FileProbe::default();
    for l in out.lines() {
        let Some((k, v)) = l.split_once(' ') else {
            continue;
        };
        match k {
            "state" => {
                p.state = match v.trim() {
                    "missing" => PathState::Missing,
                    "dir" => PathState::Dir,
                    "file" => PathState::File,
                    _ => PathState::Unknown,
                }
            }
            "mode" => p.mode = u32::from_str_radix(v.trim(), 8).ok(),
            "owner" => {
                let f: Vec<String> = v.split_whitespace().map(str::to_string).collect();
                if let Ok(a) = <[String; 4]>::try_from(f) {
                    p.owner = Some(a);
                }
            }
            "sha" => p.sha = sum(v),
            "body" => p.body = b64(v),
            "marker" => p.marker = Some(v.trim().to_string()),
            "new-rc" => p.new_rc = v.trim().parse().ok(),
            "new-sha" => p.new_sha = sum(v),
            "new-body" => p.new_body = b64(v),
            _ => {}
        }
    }
    p
}

/// What a check found for one file op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFinding {
    pub id: NodeId,
    pub path: String,
    /// The body is a secret: never diffed, never shown.
    pub secret: bool,
    /// `will create`, `will change`, `will change (mode 0644 -> 0600)`,
    /// `will remove`; `None` when the file is as wanted.
    pub detail: Option<String>,
    /// A unified diff, when `--diff` asked and the file is not a secret.
    pub diff: Option<String>,
    /// The op would fail on this host: why. Blocks the host.
    pub block: Option<String>,
}

impl FileFinding {
    /// The name the prepare line gives the file (`/etc/x`, or `/etc/x
    /// (secret)`).
    pub fn name(&self) -> String {
        if self.secret {
            format!("{} (secret)", self.path)
        } else {
            self.path.clone()
        }
    }
}

fn sha256_hex(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// The unified diff of `old` to `new`, hunks only (`@@ -1,3 +1,3 @@`,
/// three lines of context); a note instead for bytes that are not text.
pub fn unified_diff(old: &[u8], new: &[u8]) -> String {
    let (Ok(a), Ok(b)) = (std::str::from_utf8(old), std::str::from_utf8(new)) else {
        return "(binary content: no diff)\n".to_string();
    };
    similar::TextDiff::from_lines(a, b)
        .unified_diff()
        .context_radius(3)
        .to_string()
}

/// Decide what a file op would do from what the host has. Pure.
pub fn file_finding(id: NodeId, f: &FileSpec, probe: &FileProbe, diff: bool) -> FileFinding {
    use crate::ops::file::FileKind;
    let mut fnd = FileFinding {
        id,
        path: f.path.clone(),
        secret: f.is_secret(),
        detail: None,
        diff: None,
        block: None,
    };
    let unpack = f.src.as_ref().is_some_and(|s| s.unpack.is_some());
    let missing = probe.state == PathState::Missing;
    match (f.kind, probe.state) {
        (_, PathState::Unknown) => return fnd,
        (FileKind::Absent, PathState::Missing) => return fnd,
        (FileKind::Absent, _) => {
            fnd.detail = Some("will remove".to_string());
            return fnd;
        }
        (FileKind::Dir, PathState::File) => {
            fnd.block = Some(format!("{} exists and is not a directory", f.path));
            return fnd;
        }
        (FileKind::File, PathState::File) if unpack => {
            fnd.block = Some(format!("{} exists and is not a directory", f.path));
            return fnd;
        }
        (FileKind::File, PathState::Dir) if !unpack => {
            fnd.block = Some(format!("{} is a directory", f.path));
            return fnd;
        }
        _ => {}
    }
    // Content: does the body differ, and what would it become.
    let mut body_changed = false;
    let mut new_bytes: Option<Vec<u8>> = None;
    if f.kind == FileKind::File {
        if let Some(src) = &f.src {
            match (src.unpack, &src.fetched.sha256) {
                (Some(strip), Some(sum)) => {
                    let want = format!("{sum} strip={strip}");
                    body_changed = probe.state == PathState::Dir
                        && probe.marker.as_deref() != Some(want.as_str());
                }
                (None, Some(sum)) => {
                    body_changed =
                        probe.state == PathState::File && probe.sha.as_deref() != Some(sum);
                }
                _ => {}
            }
        } else if let Some(c) = &f.content {
            if let Some(b) = c.host_bytes() {
                body_changed =
                    probe.state == PathState::File && probe.sha.as_deref() != Some(&sha256_hex(&b));
                new_bytes = Some(b);
            }
        } else if !f.lines.is_empty() {
            match probe.new_rc {
                Some(0) => {
                    body_changed = probe.state == PathState::File
                        && probe.new_sha.is_some()
                        && probe.new_sha != probe.sha;
                    new_bytes = probe.new_body.clone();
                }
                Some(rc) => {
                    fnd.detail = Some(format!("will fail (the line edit exits {rc})"));
                    return fnd;
                }
                None => {}
            }
        }
    }
    // Mode and owner of what exists.
    let mut parts: Vec<String> = Vec::new();
    if body_changed {
        parts.push("content".to_string());
    }
    if !missing {
        if let (Some(m), Some(h)) = (f.mode, probe.mode)
            && m != h
        {
            parts.push(format!("mode {h:04o} -> {m:04o}"));
        }
        if let (Some(ow), Some([u, g, uid, gid])) = (&f.owner, &probe.owner) {
            let (wu, wg) = match ow.split_once(':') {
                Some((a, b)) => (a, Some(b)),
                None => (ow.as_str(), None),
            };
            let user_ok = wu.is_empty() || wu == u || wu == uid;
            let group_ok = wg.is_none_or(|g2| g2.is_empty() || g2 == g || g2 == gid);
            if !user_ok || !group_ok {
                parts.push(format!("owner {u}:{g} -> {ow}"));
            }
        }
    }
    if missing {
        let mut attrs: Vec<String> = Vec::new();
        if let Some(m) = f.mode {
            attrs.push(format!("{m:04o}"));
        }
        if let Some(o) = &f.owner {
            attrs.push(o.clone());
        }
        fnd.detail = Some(if attrs.is_empty() {
            "will create".to_string()
        } else {
            format!("will create ({})", attrs.join(" "))
        });
    } else if parts.is_empty() {
        return fnd;
    } else if parts == ["content"] {
        fnd.detail = Some("will change".to_string());
    } else {
        fnd.detail = Some(format!("will change ({})", parts.join(", ")));
    }
    let content_op = f.src.is_none() && f.kind == FileKind::File;
    if diff && !fnd.secret && content_op && (missing || body_changed) {
        let old = if missing {
            Some(Vec::new())
        } else {
            probe.body.clone()
        };
        fnd.diff = Some(match (old, new_bytes) {
            (Some(o), Some(n)) => unified_diff(&o, &n),
            _ => format!("(too large to diff: {DIFF_BODY_CAP} bytes or more)\n"),
        });
    }
    fnd
}

/// Probe every file op of `window` and decide what it would do. Nothing on
/// the host changes. Controller copies (`.from(local_file(..))`) are
/// compared by [`prepare_window`]; ops with a guard are decided at run
/// time and not probed. `Err` blocks the host.
pub async fn check_files<S: ShellSet>(
    shells: &mut S,
    window: &Window,
    diff: bool,
    seq: &mut usize,
) -> Result<Vec<FileFinding>, String> {
    let mut out = Vec::new();
    for op in &window.ops {
        let OpSpec::File(f) = &op.node.spec else {
            continue;
        };
        if f.local.is_some() || op.node.guard.is_some() {
            continue;
        }
        *seq += 1;
        let id = *seq;
        let sh = shell_of(shells, &op.node.run_as)?;
        let (_, got) = probe(sh, id, &file_probe_script(f, diff && !f.is_secret())).await?;
        let fnd = file_finding(op.id, f, &parse_file_probe(&got), diff);
        if let Some(why) = &fnd.block {
            return Err(format!("file {}: {why} (window {})", f.path, window.number));
        }
        out.push(fnd);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_names_and_users_parse() {
        let names = vec!["a".to_string(), "b".to_string()];
        assert_eq!(missing_names(&names, "present a\n"), vec!["b".to_string()]);
        assert_eq!(missing_users("ok x\nmissing y\n"), vec!["y".to_string()]);
    }

    #[test]
    fn will_remove_names_only_what_the_probe_found_installed() {
        let names = vec!["cmake".to_string(), "nano".to_string()];
        assert_eq!(
            present_names(&names, "present cmake\nremovable cmake\n"),
            vec!["cmake".to_string()]
        );
        let line = crate::report::WillRemove {
            names: present_names(&names, "present cmake\nremovable cmake\n"),
        }
        .line();
        assert_eq!(line, "pkg: will remove cmake");
    }

    /// Run `script` under bash after the stub functions in `stubs`
    /// (functions shadow the manager commands; nothing touches a real
    /// package database and nothing needs root). Returns stdout.
    fn run_stubbed(stubs: &str, script: &str) -> String {
        let full = format!("{stubs}\n{script}\n");
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(&full)
            .output()
            .expect("bash");
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            out.status.success(),
            "{text}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        text
    }

    /// Names the stubbed manager command was handed: the non-flag words
    /// after the verb token on the `CALL` line.
    fn called_with(out: &str, verb: &str) -> Vec<String> {
        let Some(line) = out.lines().find(|l| l.starts_with("CALL ")) else {
            return Vec::new();
        };
        let words: Vec<&str> = line.split_whitespace().collect();
        let at = words.iter().rposition(|w| *w == verb).expect("verb");
        words[at + 1..]
            .iter()
            .filter(|w| !w.starts_with('-'))
            .map(|w| w.to_string())
            .collect()
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    const APT_STUBS: &str = r#"
dpkg-query() {
  local fmt="" name=""
  while [ $# -gt 0 ]; do
    case $1 in -f=*) fmt=${1#-f=} ;; -W) ;; *) name=$1 ;; esac
    shift
  done
  case $fmt in
    *Provides*) printf '%s\n' 'installed libz-dev' 'installed ' 'config-files gone-name' ;;
    *) case $name in zlib1g-dev) printf installed ;; *) printf '' ;; esac ;;
  esac
}
apt-get() {
  local a
  for a in "$@"; do case $a in install|remove|purge) echo "CALL $*"; return 0;; esac; done
  return 0
}
"#;

    const DNF_STUBS: &str = r#"
rpm() {
  if [ "$1" = -q ] && [ "$2" = --whatprovides ]; then
    case $3 in s-nail|mailx) return 0 ;; *) return 1 ;; esac
  fi
  if [ "$1" = -q ]; then
    case $2 in s-nail) return 0 ;; *) return 1 ;; esac
  fi
  return 1
}
dnf() { case $1 in install|remove) echo "CALL $*" ;; esac; return 0; }
"#;

    const PACMAN_STUBS: &str = r#"
pacman() {
  case $1 in
    -T) case $2 in bash|sh) ;; *) printf '%s\n' "$2" ;; esac ;;
    -Qqg) case $2 in gnome) printf '%s\n' gdm nautilus ;; esac ;;
    -Q) case $2 in bash) return 0 ;; *) return 1 ;; esac ;;
    -S|-R) echo "CALL $*" ;;
  esac
  return 0
}
"#;

    #[test]
    fn apt_probe_does_not_announce_a_provided_name() {
        let src = Source::Distro(Manager::Apt);
        let names = strings(&["zlib1g-dev", "libz-dev", "missing-name"]);
        let out = run_stubbed(APT_STUBS, &pkg_probe(&src, &names));
        assert_eq!(
            missing_names(&names, &out),
            strings(&["missing-name"]),
            "{out}"
        );
    }

    #[test]
    fn pacman_probe_counts_an_installed_group() {
        let src = Source::Distro(Manager::Pacman);
        let names = strings(&["gnome", "nothing"]);
        let out = run_stubbed(PACMAN_STUBS, &pkg_probe(&src, &names));
        assert_eq!(missing_names(&names, &out), strings(&["nothing"]), "{out}");
    }

    /// The names the install script hands the manager are the probe's
    /// missing names; the names the absent script hands the remover are
    /// the probe's removable names. Each stub holds an installed package,
    /// a provided-only name and an absent name.
    #[test]
    fn probe_agrees_with_the_install_and_absent_scripts() {
        use crate::ops::pkg::{PkgSpec, Wanted};
        type Case = (
            Manager,
            &'static str,
            &'static [&'static str],
            &'static str,
            &'static str,
            &'static [&'static str],
            &'static [&'static str],
        );
        let cases: [Case; 3] = [
            (
                Manager::Apt,
                APT_STUBS,
                &["zlib1g-dev", "libz-dev", "missing-name"],
                "install",
                "remove",
                &["missing-name"],
                &["zlib1g-dev"],
            ),
            (
                Manager::Dnf,
                DNF_STUBS,
                &["s-nail", "mailx", "nothing"],
                "install",
                "remove",
                &["nothing"],
                &["s-nail"],
            ),
            (
                Manager::Pacman,
                PACMAN_STUBS,
                &["bash", "sh", "gnome", "nothing"],
                "-S",
                "-R",
                &["nothing"],
                &["bash"],
            ),
        ];
        for (m, stubs, names, iverb, rverb, want_missing, want_removed) in cases {
            let names = strings(names);
            let src = Source::Distro(m);
            let probe = run_stubbed(stubs, &pkg_probe(&src, &names));

            let mut install = PkgSpec::new(m, names.clone());
            install.wanted = Wanted::Present;
            let ran = run_stubbed(stubs, &install.render());
            let handed = called_with(&ran, iverb);
            assert_eq!(
                handed,
                strings(want_missing),
                "{m:?} install script:\n{ran}"
            );
            assert_eq!(
                handed,
                missing_names(&names, &probe),
                "{m:?} probe:\n{probe}"
            );

            let mut absent = PkgSpec::new(m, names.clone());
            absent.wanted = Wanted::Absent;
            let ran = run_stubbed(stubs, &absent.render());
            let removed = called_with(&ran, rverb);
            assert_eq!(
                removed,
                strings(want_removed),
                "{m:?} absent script:\n{ran}"
            );
            assert_eq!(
                removed,
                present_names(&names, &probe),
                "{m:?} probe:\n{probe}"
            );
        }
    }

    /// A provided-only name is not announced as removed; an installed
    /// package is.
    #[test]
    fn will_remove_skips_a_provided_only_name() {
        let apt = strings(&["libz-dev", "zlib1g-dev"]);
        let out = run_stubbed(APT_STUBS, &pkg_probe(&Source::Distro(Manager::Apt), &apt));
        assert_eq!(present_names(&apt, &out), strings(&["zlib1g-dev"]), "{out}");
        let dnf = strings(&["mailx", "s-nail"]);
        let out = run_stubbed(DNF_STUBS, &pkg_probe(&Source::Distro(Manager::Dnf), &dnf));
        assert_eq!(present_names(&dnf, &out), strings(&["s-nail"]), "{out}");
        let pac = strings(&["sh", "bash"]);
        let out = run_stubbed(
            PACMAN_STUBS,
            &pkg_probe(&Source::Distro(Manager::Pacman), &pac),
        );
        assert_eq!(present_names(&pac, &out), strings(&["bash"]), "{out}");
    }

    #[test]
    fn probes_quote_names() {
        let s = pkg_probe(&Source::Distro(Manager::Apt), &["it's".to_string()]);
        assert!(s.contains(r"'it'\''s'"), "{s}");
    }

    #[test]
    fn a_restart_before_the_installers_is_not_the_first_svc_want() {
        use crate::engine::{Member, WindowKind, WindowOp};
        use crate::ops::svc::SvcSpec;
        use crate::trace::{NodeId, RunAs};
        let op = |id: usize, spec: OpSpec| WindowOp {
            id: NodeId(id),
            members: vec![Member {
                id: NodeId(id),
                role: String::new(),
                pkg_names: Vec::new(),
                needs_reboot: false,
            }],
            node: OpNode {
                writes: spec.default_writes(),
                post: spec.default_post(),
                spec,
                run_as: RunAs::root_shell(),
                reads: Default::default(),
                guard: None,
                allow_fail: false,
                site: None,
                allowed: Vec::new(),
                at_end: false,
                timeout: None,
                retry: 0,
                needs_reboot: false,
            },
        };
        let restart = SvcSpec {
            restart: true,
            ..SvcSpec::new("cron")
        };
        let started = SvcSpec {
            started: true,
            ..SvcSpec::new("docker")
        };
        let w = Window {
            number: 1,
            kind: WindowKind::Final,
            ops: vec![
                op(0, OpSpec::Svc(restart)),
                op(
                    1,
                    OpSpec::Pkg(PkgSpec::new(Manager::Apt, vec!["docker".into()])),
                ),
                op(2, OpSpec::Svc(started)),
            ],
            split: None,
            assertions: Vec::new(),
        };
        assert!(svc_after_installers(&w));
        assert_eq!(svc_wants(&w).len(), 1, "a restart is not probed");
    }

    fn pacman_pin(name: &str, v: &str) -> PkgSpec {
        let mut p = PkgSpec::new(Manager::Pacman, vec![name.into()]);
        p.wanted = Wanted::Pinned(v.into());
        p
    }

    #[test]
    fn only_a_pacman_pin_has_a_distro_probe() {
        let probe = source_probe(&pacman_pin("jq", "1.7-1")).unwrap();
        assert!(probe.contains("pacman -Si 'jq'"), "{probe}");
        assert!(probe.contains("pacman -Q 'jq'"), "{probe}");
        let mut p = PkgSpec::new(Manager::Pacman, vec!["jq".into()]);
        assert!(source_probe(&p).is_none());
        p.wanted = Wanted::Latest;
        assert!(source_probe(&p).is_none());
        let mut a = pacman_pin("jq", "1");
        a.source = Source::Distro(Manager::Apt);
        assert!(source_probe(&a).is_none());
    }

    #[test]
    fn a_pacman_pin_not_the_repo_version_blocks() {
        let p = pacman_pin("jq", "1.6-1");
        let msg = source_blocker(2, &p, Some("installed -\nrepo 1.7.1-3\n")).unwrap();
        assert!(
            msg.contains("jq") && msg.contains("1.6-1") && msg.contains("1.7.1-3"),
            "{msg}"
        );
        assert!(msg.contains("window 2"), "{msg}");
        // The repo's version, or what is installed already, is fine.
        assert!(
            source_blocker(
                2,
                &pacman_pin("jq", "1.7.1-3"),
                Some("installed -\nrepo 1.7.1-3\n")
            )
            .is_none()
        );
        assert!(source_blocker(2, &p, Some("installed 1.6-1\nrepo 1.7.1-3\n")).is_none());
        // Unknown is never blocked: failed probe, or no repo version.
        assert!(source_blocker(2, &p, None).is_none());
        assert!(source_blocker(2, &p, Some("installed -\nrepo -\n")).is_none());
    }
}
