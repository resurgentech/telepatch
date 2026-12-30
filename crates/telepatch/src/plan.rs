//! Plan rendering: the readable form of a trace, used by snapshot tests and
//! later by `tp plan`.
//!
//! A plan has two texts. [`render_windows`] is the working view: the
//! windows, each op with its id, its keys and its script. [`sentences`] is
//! the plan's sentences: one line for each op after the merges, with its
//! role, its subject and a verb ([`words`]), and nothing a reader has to
//! know the engine to read.

use std::collections::HashMap;
use std::fmt::Write;

use crate::engine::{Member, Split, Window, WindowKind, WindowOp};
use crate::event::Event;
use crate::facts::os::Os;
use crate::key::Key;
use crate::trace::{Node, NodeId, OpNode, OpSpec, Principal, Site, Trace, sh_sites};

fn keys(set: &std::collections::BTreeSet<Key>) -> String {
    let v: Vec<String> = set.iter().map(|k| k.to_string()).collect();
    format!("[{}]", v.join(", "))
}

/// The names of the reboot-marked members of a merged op, when only some
/// of its members are marked (`None` for an unmerged op, or one whose
/// members are all marked or none: the plain `needs_reboot` text).
fn marked_members(members: &[Member]) -> Option<Vec<String>> {
    let marked = members.iter().filter(|m| m.needs_reboot).count();
    if marked == 0 || marked == members.len() {
        return None;
    }
    let names: Vec<String> = members
        .iter()
        .filter(|m| m.needs_reboot)
        .flat_map(|m| m.pkg_names.iter().cloned())
        .collect();
    (!names.is_empty()).then_some(names)
}

fn op_line(out: &mut String, id: usize, op: &OpNode, members: &[Member], os: &Os) {
    let _ = write!(
        out,
        "  #{id} {} as {} reads {} writes {}",
        op.spec.kind(),
        op.run_as,
        keys(&op.reads),
        keys(&op.writes)
    );
    if let Some(g) = &op.guard {
        let _ = write!(out, " when {g}");
    }
    if op.at_end {
        out.push_str(" at_end");
    }
    if op.allow_fail {
        out.push_str(" allow_fail");
    }
    if op.needs_reboot {
        out.push_str(" needs_reboot");
        // A merged op ORs its members' marks, but only the marked members
        // that changed mark the host: name them when not all are.
        if let Some(names) = marked_members(members) {
            let _ = write!(out, " [{}]", names.join(", "));
        }
    }
    if op.retry > 0 {
        let _ = write!(out, " retry {}", op.retry);
    }
    if let Some(d) = op.timeout {
        let _ = write!(out, " timeout {}", crate::trace::fmt_duration(d));
    }
    if !op.post.is_empty() {
        let p: Vec<String> = op.post.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let _ = write!(out, " post [{}]", p.join(", "));
    }
    out.push('\n');
    for a in &op.allowed {
        let _ = writeln!(out, "      {a}");
    }
    // `script` is the redacted form: a secret is `<secret>`, not its value.
    for line in op.spec.script(os).lines() {
        let _ = writeln!(out, "      | {line}");
    }
}

/// The header line that names the shell helpers' version once, for a
/// plan with a capturing op (one whose script starts with the guard line);
/// nothing otherwise. The helper text itself is not in a plan.
fn helpers_line<'a>(out: &mut String, ops: impl IntoIterator<Item = &'a OpNode>, os: &Os) {
    let guard = crate::ops::undo::guard_line();
    if ops
        .into_iter()
        .any(|o| o.spec.script(os).starts_with(&guard))
    {
        let h = crate::ops::undo::helpers_hash();
        let _ = writeln!(out, "shell helpers: undo {}", &h[..8]);
    }
}

/// The warning line for one `sh!` site.
pub fn sh_warning(site: &Site) -> String {
    format!("warning: sh! in a role body at {site}")
}

/// The plan's closing block: a blank line, then one warning per `sh!` site.
/// Empty when there is none.
fn sh_warnings(out: &mut String, sites: &[Site]) {
    if sites.is_empty() {
        return;
    }
    out.push('\n');
    for s in sites {
        let _ = writeln!(out, "{}", sh_warning(s));
    }
}

/// The host's OS as the plan's header names it: `Debian/Ubuntu 24.04`.
fn os_label(os: &Os) -> String {
    format!("{:?}/{:?} {}", os.family, os.distro, os.version)
}

/// Render one host's trace: header, then per role each node in order.
pub fn render_host(name: &str, os: &Os, trace: &Trace) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "host {name} (os: {})", os_label(os));
    let _ = writeln!(out, "blocking reads: {}", trace.blocking_reads());
    helpers_line(
        &mut out,
        trace.nodes.iter().filter_map(|n| match n {
            Node::Op(op) => Some(op),
            _ => None,
        }),
        os,
    );
    let mut stack: Vec<&str> = Vec::new();
    let mut headed = false;
    for (i, node) in trace.nodes.iter().enumerate() {
        if let Node::RoleBegin(n) = node {
            stack.push(n);
            let _ = writeln!(out, "\nrole {}", stack.join(" > "));
            headed = true;
            continue;
        }
        if let Node::RoleEnd(_) = node {
            stack.pop();
            headed = !stack.is_empty();
            continue;
        }
        if !headed {
            out.push_str("\nrole (none)\n");
            headed = true;
        }
        match node {
            Node::Op(op) => op_line(&mut out, i, op, &[], os),
            Node::FactRead { key, value, source } => {
                let _ = writeln!(out, "  #{i} fact {key} = {value} ({source:?})");
            }
            Node::Barrier => {
                let _ = writeln!(out, "  #{i} barrier");
            }
            Node::Reboot { .. } => {
                let _ = writeln!(out, "  #{i} reboot if pending");
            }
            Node::RoleBegin(_) | Node::RoleEnd(_) => unreachable!(),
        }
    }
    sh_warnings(&mut out, &trace.sh_sites());
    out
}

/// The role path (nested names joined with ` > `) each node was traced in;
/// empty for nodes outside any role. Indexed by node.
pub fn node_roles(trace: &Trace) -> Vec<String> {
    let mut stack: Vec<&str> = Vec::new();
    trace
        .nodes
        .iter()
        .map(|n| match n {
            Node::RoleBegin(name) => {
                stack.push(name);
                stack.join(" > ")
            }
            Node::RoleEnd(_) => {
                let r = stack.join(" > ");
                stack.pop();
                r
            }
            _ => stack.join(" > "),
        })
        .collect()
}

fn role_name(r: &str) -> &str {
    if r.is_empty() { "(none)" } else { r }
}

fn window_kind(k: WindowKind) -> &'static str {
    match k {
        WindowKind::NonMutating => "non-mutating",
        WindowKind::ImplicitBarrier => "implicit barrier",
        WindowKind::Final => "final",
        WindowKind::AtEnd => "at end",
    }
}

/// The plan's line for a window's split candidate, printed after the
/// installing op: `  -- split after #3 (pkg curl) when the host has neither
/// curl nor wget: #5 needs a download --`.
fn split_line(s: &Split) -> String {
    format!(
        "  -- split after {} (pkg {}) when the host has neither curl nor wget: {} needs a download --",
        s.installer, s.tool, s.consumer
    )
}

/// Render the windows an executor received for one host: per window, its
/// ops in order under role headings; a merged op lists the member ops and
/// the roles they came from; a split candidate is a line after the op that
/// installs the downloader.
pub fn render_windows(name: &str, os: &Os, blocking_reads: usize, windows: &[Window]) -> String {
    render_windows_with(name, os, blocking_reads, windows, &[])
}

/// [`render_windows`] with the reboot barriers the engine crossed: each is
/// the number of the last window before it (0: before the first), and
/// prints `-- reboot if pending --` after that window.
pub fn render_windows_with(
    name: &str,
    os: &Os,
    blocking_reads: usize,
    windows: &[Window],
    reboots: &[usize],
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "host {name} (os: {})", os_label(os));
    let _ = writeln!(out, "blocking reads: {blocking_reads}");
    helpers_line(
        &mut out,
        windows.iter().flat_map(|w| w.ops.iter().map(|o| &o.node)),
        os,
    );
    let barrier = |out: &mut String, after: usize| {
        for _ in reboots.iter().filter(|n| **n == after) {
            let _ = writeln!(out, "\n-- reboot if pending --");
        }
    };
    barrier(&mut out, 0);
    for w in windows {
        let _ = writeln!(out, "\nwindow {} ({})", w.number, window_kind(w.kind));
        let mut role: Option<&str> = None;
        for (i, op) in w.ops.iter().enumerate() {
            // The role of the member whose position the op takes.
            let r = op
                .members
                .iter()
                .find(|m| m.id == op.id)
                .unwrap_or(&op.members[0])
                .role
                .as_str();
            if role != Some(r) {
                let _ = writeln!(out, "role {}", role_name(r));
                role = Some(r);
            }
            op_line(&mut out, op.id.0, &op.node, &op.members, os);
            if op.members.len() > 1 {
                let from: Vec<String> = op
                    .members
                    .iter()
                    .map(|m| format!("{} {}", role_name(&m.role), m.id))
                    .collect();
                let _ = writeln!(out, "      merged from {}", from.join(", "));
            }
            if let Some(s) = w.split.as_ref().filter(|s| s.at == i) {
                let _ = writeln!(out, "{}", split_line(s));
            }
        }
        barrier(&mut out, w.number);
    }
    sh_warnings(
        &mut out,
        &sh_sites(windows.iter().flat_map(|w| w.ops.iter().map(|o| &o.node))),
    );
    out
}

/// The plan's sentences ([`sentences`]) as events, for `plan --json`: the
/// same lines as objects, so the text can be made again from them. One
/// [`Event::PlanOp`] per op in the order the windows send them: the
/// line's role, its subject (`op`) and its verb as the text prints them,
/// with the window, the id and the `desc` that join the line to a run's
/// `window`, `op_start` and `op_result`. One [`Event::PlanReboot`] per
/// barrier of `reboots` (each the number of the last window before it), in
/// its place. Then one [`Event::Plan`]: the system line's words, the
/// blocking reads, the count line's terms and the warnings, `local` false.
/// No script is in them, and a secret is `<secret>` or `(secret)` as in
/// the text. A split candidate and a merge's members have no object.
pub fn plan_events(
    name: &str,
    os: &Os,
    blocking_reads: usize,
    windows: &[Window],
    reboots: &[usize],
) -> Vec<Event> {
    let said = sentences(os, windows, reboots);
    // `sentences` gives one `Line::Op` per op, in this order.
    let mut ops = windows.iter().flat_map(|w| w.ops.iter());
    let mut evs: Vec<Event> = said
        .lines
        .iter()
        .map(|line| match line {
            Line::Op {
                window,
                id,
                role,
                subject,
                verb,
                ..
            } => {
                let op = ops.next().expect("a line for each op, and no more");
                debug_assert_eq!(op.id.0, *id);
                Event::PlanOp {
                    host: name.to_string(),
                    window: *window,
                    id: *id,
                    role: role.clone(),
                    desc: crate::executor::describe(&op.node),
                    op: subject.clone(),
                    verb: verb.clone(),
                }
            }
            Line::Reboot { window } => Event::PlanReboot {
                host: name.to_string(),
                window: *window,
            },
        })
        .collect();
    evs.push(Event::Plan {
        exit: 0,
        host: name.to_string(),
        os: said.system.clone(),
        blocking_reads,
        local: false,
        counts: said.counts(),
        warnings: said.warnings,
    });
    evs
}

/// The widest role the plan's sentences pad the role column to. A longer
/// role does not widen the column: it is followed by the gap and the
/// subject.
pub const ROLE_CAP: usize = 24;
/// The widest subject the plan's sentences pad the subject column to.
pub const SUBJECT_CAP: usize = 48;
/// What stands between two columns of a sentence. The lines of a check
/// and of a run have the same gap ([`crate::report::op_line`]).
pub(crate) const GAP: &str = "   ";
/// What a line of the plan's sentences starts with.
const INDENT: &str = "  ";

/// What a plan says of one op after the merges ([`words`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Words {
    /// The roles of the op's members, joined with `, `; `(no role)` for a
    /// member outside any; a nested role as `a > b`. The one `op_start`
    /// carries.
    pub role: String,
    /// The op's kind and what it names, names joined with `, `: `pkg tmux,
    /// tmuxp`, `file /etc/motd`, `svc docker.service`. An op for a user
    /// other than root ends with ` as <user>`. A secret is `(secret)` or
    /// `<secret>`, never its value.
    pub subject: String,
    /// What the op does to its subject: `install`, `write`, `enable,
    /// start`, `pin 1.40.0`.
    pub verb: String,
    /// What the op is counted as in the plan's last line: `package
    /// install`, `file`, `service`.
    pub noun: &'static str,
}

/// The words of `op`, from the op alone: no host is asked and no script is
/// rendered. Every kind of op has its words; the design note's table
/// ("The plan's sentences") lists them. A guard and a reboot mark are said
/// after the verb by [`sentences`], which knows the other ops a guard names.
pub fn words(op: &WindowOp) -> Words {
    let (verb, noun) = verb_and_noun(&op.node.spec);
    Words {
        role: crate::executor::role_label(op),
        subject: subject_of(op, None),
        verb,
        noun,
    }
}

/// The subject of `op`, or of its member `m` when a guard names that one
/// member: a merged `pkg` op's member is named by its own packages. A run
/// names the ops of a guard the same way in its lines.
pub(crate) fn subject_of(op: &WindowOp, m: Option<&Member>) -> String {
    use crate::executor::{named, subject_names};
    let node = &op.node;
    let what = match &node.spec {
        OpSpec::Pkg(p) => {
            let names = m.map_or(p.names.as_slice(), |m| subject_names(p, m));
            format!("{} {}", p.kind(), names.join(", "))
        }
        // The subject is the user, so no user follows it.
        OpSpec::Relogin(user) => return format!("login {user}"),
        // The words the run has for them: a guard's phrase names a file, a
        // service and a unit file so, and an op's stream header the others.
        OpSpec::File(_)
        | OpSpec::Svc(_)
        | OpSpec::Unit(_)
        | OpSpec::Raw { .. }
        | OpSpec::Shell(_)
        | OpSpec::Group(_)
        | OpSpec::User(_)
        | OpSpec::Repo(_)
        | OpSpec::DistroRepos(_)
        | OpSpec::Timezone(_)
        | OpSpec::KernelArgs(_)
        | OpSpec::Git(_)
        | OpSpec::Resource(_)
        | OpSpec::Wait(_) => named(node),
    };
    match &node.run_as.principal {
        Principal::Root => what,
        Principal::User(user) => format!("{what} as {user}"),
    }
}

/// The verb and the count noun of an op of this spec.
fn verb_and_noun(spec: &OpSpec) -> (String, &'static str) {
    use crate::ops::pkg::{PkgMode, Source, Wanted};
    let (verb, noun) = match spec {
        OpSpec::Raw { .. } | OpSpec::Shell(_) => ("run", "command"),
        OpSpec::Pkg(p) => {
            // A source other than the distro's manager and pip installs one
            // version of a name, and its pin says which.
            let own_version = matches!(
                p.source,
                Source::Script(_)
                    | Source::BinaryRelease(_)
                    | Source::Cargo { .. }
                    | Source::Mise
                    | Source::Rustup(_)
            );
            return match (p.mode, &p.wanted) {
                (PkgMode::BuildDep, _) => ("build-dep".to_string(), "package install"),
                (_, Wanted::Present) => ("install".to_string(), "package install"),
                (_, Wanted::Latest) => ("upgrade".to_string(), "package upgrade"),
                (_, Wanted::Pinned(v)) if own_version => (format!("pin {v}"), "package pin"),
                (_, Wanted::Pinned(_)) => ("pin".to_string(), "package pin"),
                (_, Wanted::Absent) if p.purge => ("purge".to_string(), "package removal"),
                (_, Wanted::Absent) => ("remove".to_string(), "package removal"),
            };
        }
        OpSpec::File(f) => (file_verb(f), "file"),
        OpSpec::Unit(u) if u.absent => ("remove", "unit file"),
        OpSpec::Unit(u) if u.drop_in.is_some() => ("write drop-in", "unit file"),
        OpSpec::Unit(_) => ("write", "unit file"),
        OpSpec::Svc(s) => return (svc_verb(s), "service"),
        OpSpec::Group(_) => ("create", "group"),
        OpSpec::User(_) => ("create", "user"),
        OpSpec::Repo(_) => ("add", "package source"),
        OpSpec::DistroRepos(_) => ("enable", "package source"),
        OpSpec::Timezone(_) | OpSpec::KernelArgs(_) => ("set", "setting"),
        OpSpec::Git(_) => ("checkout", "checkout"),
        OpSpec::Resource(_) => ("ensure", "resource"),
        OpSpec::Wait(_) => ("wait", "wait"),
        OpSpec::Relogin(_) => ("reopen", "login"),
    };
    (verb.to_string(), noun)
}

/// What a `file` op does, by what it was given. A file placed from the
/// controller is written like one with content; a download through the
/// controller is fetched like any other.
fn file_verb(f: &crate::ops::file::FileSpec) -> &'static str {
    use crate::local::LocalKind;
    use crate::ops::file::FileKind;
    match f.kind {
        FileKind::Dir => "directory",
        FileKind::Absent => "remove",
        FileKind::File => match (&f.src, &f.local) {
            (Some(src), _) if src.unpack.is_some() => "unpack",
            (Some(_), _) => "fetch",
            (None, Some(place)) => match place.kind {
                LocalKind::Fetch { .. } => "fetch",
                LocalKind::File | LocalKind::Dir => "write",
            },
            (None, None) if f.content.is_some() => "write",
            (None, None) if !f.lines.is_empty() => "edit",
            (None, None) => "set mode and owner",
        },
    }
}

/// What a `svc` op does: its action, then the states it wants in the
/// order its script applies them.
fn svc_verb(s: &crate::ops::svc::SvcSpec) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(action) = s.action() {
        parts.push(action.name());
    }
    for (wanted, word) in [
        (s.enabled, "enable"),
        (s.stopped, "stop"),
        (s.disabled, "disable"),
        (s.masked, "mask"),
        (s.started, "start"),
    ] {
        if wanted {
            parts.push(word);
        }
    }
    if parts.is_empty() {
        // A trace error (`svc(..): nothing wanted`), so no plan has it.
        parts.push("nothing");
    }
    parts.join(", ")
}

/// How wide a column of sentences is: the widest of `cells` that is within
/// `cap` characters. A longer cell does not widen its column. The lines of
/// a check and of a run are laid out with it too.
pub(crate) fn column_width<'a>(cells: impl Iterator<Item = &'a str>, cap: usize) -> usize {
    cells
        .map(|s| s.chars().count())
        .filter(|n| *n <= cap)
        .max()
        .unwrap_or(0)
}

/// One line of the plan's sentences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// An op. `role`, `subject` and `noun` are its [`Words`]; `verb` is
    /// its verb with what changes whether and how it happens said after
    /// it: ` if <guard>` for a guarded op, then `, needs reboot` for a
    /// marked one. `window` and `id` are the ones the run gives the op;
    /// the text does not print them.
    Op {
        window: usize,
        id: usize,
        role: String,
        subject: String,
        verb: String,
        noun: String,
    },
    /// A reboot barrier where the run would cross it; `window` is the
    /// number of the last window before it (0: before the first).
    Reboot { window: usize },
}

/// One term of the count line: `n` lines counted as `what`. The closing
/// object of `plan --json` holds the terms as they are here
/// ([`Event::Plan`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Count {
    pub what: String,
    pub n: usize,
}

/// A plan as its sentences: the parts [`Sentences::render`] is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sentences {
    /// The first line: the system the plan is for ([`system_line`]).
    pub system: String,
    /// One line per op in the order the run sends them, the reboot
    /// barriers in their places.
    pub lines: Vec<Line>,
    /// One `warning: sh! ..` line per `sh!` site.
    pub warnings: Vec<String>,
}

/// The system line of a plan for `os`: the distro's name in lower case
/// and its version (`ubuntu 24.04`, `arch rolling`); the name alone when
/// the host reports no version.
pub fn system_line(os: &Os) -> String {
    let name = os.distro.name();
    match os.version.as_str() {
        "" => name.to_string(),
        version => format!("{name} {version}"),
    }
}

/// The last line of the plan's sentences from its terms: each as its
/// number and its noun, with an `s` when the number is not 1, joined with
/// `, `; `Nothing to do` for none. It ends `. No host contacted.`
pub fn count_line(counts: &[Count]) -> String {
    if counts.is_empty() {
        return "Nothing to do. No host contacted.".to_string();
    }
    let terms: Vec<String> = counts
        .iter()
        .map(|c| format!("{} {}{}", c.n, c.what, if c.n == 1 { "" } else { "s" }))
        .collect();
    format!("{}. No host contacted.", terms.join(", "))
}

impl Sentences {
    /// One term for each count noun, in the order the nouns first appear.
    /// It counts lines, not what a line names: one `pkg` line of two
    /// packages is one package install. A reboot barrier is not counted.
    pub fn counts(&self) -> Vec<Count> {
        let mut out: Vec<Count> = Vec::new();
        for line in &self.lines {
            let Line::Op { noun, .. } = line else {
                continue;
            };
            match out.iter_mut().find(|c| c.what == *noun) {
                Some(c) => c.n += 1,
                None => out.push(Count {
                    what: noun.clone(),
                    n: 1,
                }),
            }
        }
        out
    }

    /// [`count_line`] of [`Sentences::counts`].
    pub fn count_line(&self) -> String {
        count_line(&self.counts())
    }

    /// The op and barrier lines as text, in order: two spaces, the role,
    /// the subject and the verb, three spaces between columns. The role
    /// column is as wide as the widest role of at most [`ROLE_CAP`]
    /// characters and the subject column as the widest subject of at most
    /// [`SUBJECT_CAP`]; a longer one is followed by the gap alone. A
    /// barrier is `reboot if pending`.
    pub fn text_lines(&self) -> Vec<String> {
        let roles = column_width(
            self.lines.iter().filter_map(|l| match l {
                Line::Op { role, .. } => Some(role.as_str()),
                Line::Reboot { .. } => None,
            }),
            ROLE_CAP,
        );
        let subjects = column_width(
            self.lines.iter().filter_map(|l| match l {
                Line::Op { subject, .. } => Some(subject.as_str()),
                Line::Reboot { .. } => None,
            }),
            SUBJECT_CAP,
        );
        self.lines
            .iter()
            .map(|l| match l {
                Line::Op {
                    role,
                    subject,
                    verb,
                    ..
                } => format!("{INDENT}{role:<roles$}{GAP}{subject:<subjects$}{GAP}{verb}"),
                Line::Reboot { .. } => format!("{INDENT}reboot if pending"),
            })
            .collect()
    }

    /// The text: the system line, [`Sentences::text_lines`], a blank line,
    /// the warnings and a blank line when there are any, and the count
    /// line. The same input gives the same bytes.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{}", self.system);
        for line in self.text_lines() {
            let _ = writeln!(out, "{line}");
        }
        out.push('\n');
        if !self.warnings.is_empty() {
            for w in &self.warnings {
                let _ = writeln!(out, "{w}");
            }
            out.push('\n');
        }
        let _ = writeln!(out, "{}", self.count_line());
        out
    }
}

/// The plan's sentences for the windows an executor received for one host
/// ([`render_windows_with`] is the working view of the same input):
/// each op's [`Words`] in the order the run sends them, a guard said
/// after the verb in the words of the run (`restart if file
/// /etc/docker/daemon.json changes`, each op the guard names by its
/// subject), then the reboot mark (`, needs reboot`). `reboots` are the
/// barriers the engine crossed, each the number of the last window before
/// it; a barrier is a line before the first later window.
pub fn sentences(os: &Os, windows: &[Window], reboots: &[usize]) -> Sentences {
    let ops = || windows.iter().flat_map(|w| w.ops.iter());
    // What a guard calls each op it names: the member's own subject.
    let mut subjects: HashMap<NodeId, String> = HashMap::new();
    for op in ops() {
        for m in &op.members {
            subjects.insert(m.id, subject_of(op, Some(m)));
        }
    }
    // An op a guard names that no window holds is not called by its id.
    for id in ops()
        .filter_map(|op| op.node.guard.as_ref())
        .flat_map(|g| g.sources())
    {
        subjects
            .entry(id)
            .or_insert_with(|| "an op outside the plan".to_string());
    }
    let mut crossed: Vec<usize> = reboots.to_vec();
    crossed.sort_unstable();
    let mut crossed = crossed.into_iter().peekable();
    let mut lines: Vec<Line> = Vec::new();
    for w in windows {
        while let Some(window) = crossed.next_if(|n| *n < w.number) {
            lines.push(Line::Reboot { window });
        }
        for op in &w.ops {
            let Words {
                role,
                subject,
                mut verb,
                noun,
            } = words(op);
            if let Some(g) = &op.node.guard {
                let _ = write!(verb, " if {}", crate::executor::guard_phrase(g, &subjects));
            }
            if op.node.needs_reboot {
                verb.push_str(", needs reboot");
            }
            lines.push(Line::Op {
                window: w.number,
                id: op.id.0,
                role,
                subject,
                verb,
                noun: noun.to_string(),
            });
        }
    }
    lines.extend(crossed.map(|window| Line::Reboot { window }));
    Sentences {
        system: system_line(os),
        lines,
        warnings: sh_sites(ops().map(|o| &o.node))
            .iter()
            .map(sh_warning)
            .collect(),
    }
}

/// [`sentences`] as text ([`Sentences::render`]): what a person reads to
/// learn what a playbook asks for.
pub fn render_sentences(os: &Os, windows: &[Window], reboots: &[usize]) -> String {
    sentences(os, windows, reboots).render()
}

#[cfg(test)]
mod sentence_tests {
    use std::rc::Rc;

    use super::*;
    use crate::host::Host;
    use crate::ops::pkg::{InstallerScript, Manager, PkgMode, PkgSpec, Source, Wanted};
    use crate::ops::svc::SvcSpec;
    use crate::trace::{Guard, RunAs};

    const SUM: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn os() -> Os {
        Os::fixture("ubuntu2404").unwrap()
    }

    fn node(spec: OpSpec) -> OpNode {
        OpNode {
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
        }
    }

    /// `node` as an unmerged op with trace id `id`, traced in `role`.
    fn op_of(id: usize, role: &str, node: OpNode) -> WindowOp {
        WindowOp {
            id: NodeId(id),
            members: vec![Member::of(NodeId(id), role, &node)],
            node,
        }
    }

    fn op(spec: OpSpec) -> WindowOp {
        op_of(0, "r", node(spec))
    }

    /// Every op `f` traces on an Ubuntu host, each as an unmerged op.
    fn traced(f: impl FnOnce(&Host<()>)) -> Vec<WindowOp> {
        let h = Host::new("h", os(), Rc::new(()));
        f(&h);
        h.snapshot()
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| match n {
                Node::Op(op) => Some(op_of(i, "r", op.clone())),
                _ => None,
            })
            .collect()
    }

    fn say(op: &WindowOp) -> String {
        let w = words(op);
        format!("{} | {} | {}", w.subject, w.verb, w.noun)
    }

    fn said(f: impl FnOnce(&Host<()>)) -> Vec<String> {
        traced(f).iter().map(say).collect()
    }

    fn pkg(source: Source, names: &[&str], edit: impl FnOnce(&mut PkgSpec)) -> WindowOp {
        let mut p = PkgSpec::from_source(source, names.iter().map(|n| n.to_string()).collect());
        edit(&mut p);
        op(OpSpec::Pkg(p))
    }

    fn window(number: usize, ops: Vec<WindowOp>) -> Window {
        Window {
            number,
            kind: WindowKind::Final,
            ops,
            split: None,
            assertions: Vec::new(),
        }
    }

    #[test]
    fn a_package_of_the_distro_has_a_verb_for_each_thing_wanted() {
        let apt = || Source::Distro(Manager::Apt);
        let got = [
            pkg(apt(), &["a", "b"], |_| {}),
            pkg(apt(), &["a", "b"], |p| p.wanted = Wanted::Latest),
            pkg(apt(), &["a"], |p| p.wanted = Wanted::Pinned("1.2-3".into())),
            pkg(apt(), &["a", "b"], |p| p.wanted = Wanted::Absent),
            pkg(apt(), &["a"], |p| {
                p.wanted = Wanted::Absent;
                p.purge = true;
            }),
            pkg(apt(), &["a"], |p| p.mode = PkgMode::BuildDep),
            pkg(Source::Pip, &["requests", "pyyaml"], |_| {}),
            pkg(Source::Pip, &["requests"], |p| {
                p.wanted = Wanted::Pinned("2.32".into())
            }),
        ]
        .iter()
        .map(say)
        .collect::<Vec<_>>();
        assert_eq!(
            got,
            [
                "pkg a, b | install | package install",
                "pkg a, b | upgrade | package upgrade",
                "pkg a | pin | package pin",
                "pkg a, b | remove | package removal",
                "pkg a | purge | package removal",
                "pkg a | build-dep | package install",
                "pkg requests, pyyaml | install | package install",
                "pkg requests | pin | package pin",
            ]
        );
    }

    #[test]
    fn a_package_of_another_source_keeps_its_kind_word_and_pins_a_version() {
        let cargo = || Source::Cargo { locked: false };
        let mut got: Vec<String> = [
            pkg(cargo(), &["cargo-deb", "ripgrep"], |_| {}),
            pkg(Source::Mise, &["just"], |p| {
                p.wanted = Wanted::Pinned("1.40.0".into())
            }),
            pkg(cargo(), &["bat"], |p| p.wanted = Wanted::Latest),
            pkg(cargo(), &["bat"], |p| p.wanted = Wanted::Absent),
        ]
        .iter()
        .map(say)
        .collect();
        got.extend(said(|h| {
            h.pkg(["stable"])
                .rustup()
                .targets(["wasm32-unknown-unknown"]);
            h.pkg(["uv"]).installer_script(
                InstallerScript::new()
                    .bin("/usr/local/bin/uv")
                    .version("uv self version --short")
                    .install("true")
                    .update("true"),
            );
        }));
        assert_eq!(
            got,
            [
                "pkg[cargo] cargo-deb, ripgrep | install | package install",
                "pkg[mise] just | pin 1.40.0 | package pin",
                "pkg[cargo] bat | upgrade | package upgrade",
                "pkg[cargo] bat | remove | package removal",
                "pkg[rustup] stable | install | package install",
                "pkg[script] uv | install | package install",
            ]
        );
    }

    #[test]
    fn a_file_has_a_verb_for_each_thing_it_can_be() {
        let got = said(|h| {
            h.file("/etc/a").content("x\n");
            h.file("/etc/b").line("x");
            h.file("/etc/c").mode(0o600);
            h.file("/etc/d").dir();
            h.file("/etc/e").absent();
            h.file("/opt/f")
                .from(h.fetch("https://example.com/f").sha256(SUM));
            h.file("/opt/g")
                .unpack(h.fetch("https://example.com/g.tar.gz").sha256(SUM));
            h.file("/etc/i").from(crate::local_file("files/i"));
        });
        assert_eq!(
            got,
            [
                "file /etc/a | write | file",
                "file /etc/b | edit | file",
                "file /etc/c | set mode and owner | file",
                "file /etc/d | directory | file",
                "file /etc/e | remove | file",
                "file /opt/f | fetch | file",
                "file /opt/g | unpack | file",
                "file /etc/i | write | file",
            ]
        );
    }

    #[test]
    fn a_service_says_its_states_in_the_order_the_script_applies_them() {
        let svc = |edit: fn(&mut SvcSpec)| {
            let mut s = SvcSpec::new("docker");
            edit(&mut s);
            say(&op(OpSpec::Svc(s)))
        };
        assert_eq!(
            svc(|s| {
                s.started = true;
                s.enabled = true;
            }),
            "svc docker.service | enable, start | service"
        );
        assert_eq!(
            svc(|s| {
                s.started = true;
                s.masked = true;
                s.disabled = true;
                s.stopped = true;
                s.enabled = true;
            }),
            "svc docker.service | enable, stop, disable, mask, start | service"
        );
        assert_eq!(
            svc(|s| s.restart = true),
            "svc docker.service | restart | service"
        );
        assert_eq!(
            svc(|s| s.reload = true),
            "svc docker.service | reload | service"
        );
    }

    #[test]
    fn a_unit_file_is_written_dropped_in_or_removed() {
        let got = said(|h| {
            h.unit("minikube.service").content("[Service]\n");
            h.unit("docker").drop_in("override.conf", "[Service]\n");
            h.unit("old").absent();
        });
        assert_eq!(
            got,
            [
                "unit minikube.service | write | unit file",
                "unit docker.service.d/override.conf | write drop-in | unit file",
                "unit old.service | remove | unit file",
            ]
        );
    }

    #[test]
    fn every_other_kind_of_op_has_its_words() {
        let mut got = said(|h| {
            h.group("ops");
            h.user("alice");
            h.user("carol")
                .password_hash(&crate::Secret::literal("not-in-any-text"));
            h.repo("docker");
            h.distro_repos().source_packages();
            h.timezone("Etc/UTC");
            h.kernel_args().set("mitigations", "off").flag("quiet");
            h.git("https://example.com/a.git");
            h.git("https://example.com/b.git").into("/srv/b");
            h.resource(crate::Terminfo {
                name: "xterm-ghostty".into(),
                source: "x".into(),
            });
            h.wait_for(crate::Port::tcp(5432));
            h.as_user("alice").relogin();
            h.raw("make -C /srv/build\nmake install");
        });
        got.push(say(&op(OpSpec::Shell(crate::sh::ShellSpec {
            cmd: "nginx -t".into(),
            ..Default::default()
        }))));
        assert_eq!(
            got,
            [
                "group ops | create | group",
                "user alice | create | user",
                "user carol <secret> | create | user",
                "repo docker | add | package source",
                "distro_repos source_packages | enable | package source",
                "timezone Etc/UTC | set | setting",
                "kernel_args mitigations=off quiet | set | setting",
                "git https://example.com/a.git | checkout | checkout",
                "git /srv/b | checkout | checkout",
                "terminfo xterm-ghostty | ensure | resource",
                "wait_for port tcp/5432 | wait | wait",
                "login alice | reopen | login",
                "sh make -C /srv/build | run | command",
                "sh nginx -t | run | command",
            ]
        );
    }

    #[test]
    fn an_op_for_a_user_other_than_root_ends_its_subject_with_the_user() {
        let got = said(|h| {
            h.as_user("bot").pkg(["cargo-deb"]).cargo();
            h.as_user("bot").raw("id -un");
            h.as_user("root").raw("id -un");
            h.raw("id -un");
        });
        assert_eq!(
            got,
            [
                "pkg[cargo] cargo-deb as bot | install | package install",
                "sh id -un as bot | run | command",
                "sh id -un | run | command",
                "sh id -un | run | command",
            ]
        );
    }

    #[test]
    fn the_role_of_a_merged_op_is_every_role_of_its_members_each_once() {
        let mut o = pkg(Source::Distro(Manager::Apt), &["a", "b", "c"], |_| {});
        let m = |id: usize, role: &str, names: &[&str]| Member {
            id: NodeId(id),
            role: role.to_string(),
            pkg_names: names.iter().map(|n| n.to_string()).collect(),
            needs_reboot: false,
        };
        o.members = vec![
            m(0, "base", &["a"]),
            m(4, "web > tls", &["b"]),
            m(7, "base", &["c"]),
            m(9, "", &["a"]),
        ];
        let w = words(&o);
        assert_eq!(w.role, "base, web > tls, (no role)");
        assert_eq!(w.subject, "pkg a, b, c");
    }

    /// A plan of a file, a merged package op and two ops guarded on them.
    fn guarded() -> Vec<Window> {
        let file = traced(|h| {
            h.file("/etc/docker/daemon.json").content("{}\n");
        })
        .remove(0);
        let file = op_of(3, "docker", file.node);
        let mut merged = pkg(Source::Distro(Manager::Apt), &["a", "b", "c"], |_| {});
        merged.id = NodeId(1);
        merged.members = vec![
            Member {
                id: NodeId(1),
                role: "base".into(),
                pkg_names: vec!["a".into()],
                needs_reboot: false,
            },
            Member {
                id: NodeId(4),
                role: "gpu".into(),
                pkg_names: vec!["b".into(), "c".into()],
                needs_reboot: false,
            },
        ];
        let restart = |id: usize, guard: Guard, mark: bool| {
            let mut s = SvcSpec::new("docker");
            s.restart = true;
            let mut n = node(OpSpec::Svc(s));
            n.guard = Some(guard);
            n.needs_reboot = mark;
            op_of(id, "docker", n)
        };
        vec![
            window(1, vec![merged, file]),
            window(
                2,
                vec![
                    restart(5, Guard::Changed(NodeId(3)), false),
                    restart(
                        6,
                        Guard::Changed(NodeId(3)) | Guard::Changed(NodeId(4)),
                        true,
                    ),
                ],
            ),
        ]
    }

    #[test]
    fn a_guard_and_a_reboot_mark_are_said_after_the_verb() {
        let s = sentences(&os(), &guarded(), &[]);
        let verbs: Vec<&str> = s
            .lines
            .iter()
            .map(|l| match l {
                Line::Op { verb, .. } => verb.as_str(),
                Line::Reboot { .. } => "reboot",
            })
            .collect();
        assert_eq!(
            verbs,
            [
                "install",
                "write",
                "restart if file /etc/docker/daemon.json changes",
                // A guard on one member of a merged op names that member's packages.
                "restart if file /etc/docker/daemon.json changes or pkg b, c changes, needs reboot",
            ]
        );
    }

    #[test]
    fn a_guard_on_an_op_no_window_holds_does_not_print_its_id() {
        let mut s = SvcSpec::new("docker");
        s.restart = true;
        let mut n = node(OpSpec::Svc(s));
        n.guard = Some(Guard::Changed(NodeId(99)));
        let got = sentences(&os(), &[window(1, vec![op_of(2, "r", n)])], &[]);
        let Line::Op { verb, .. } = &got.lines[0] else {
            panic!("{:?}", got.lines);
        };
        assert_eq!(verb, "restart if an op outside the plan changes");
        assert!(!got.render().contains('#'), "{}", got.render());
    }

    #[test]
    fn a_line_carries_the_window_and_the_id_that_join_it_to_a_run() {
        let s = sentences(&os(), &guarded(), &[]);
        let keys: Vec<(usize, usize)> = s
            .lines
            .iter()
            .filter_map(|l| match l {
                Line::Op { window, id, .. } => Some((*window, *id)),
                Line::Reboot { .. } => None,
            })
            .collect();
        assert_eq!(keys, [(1, 1), (1, 3), (2, 5), (2, 6)]);
        // and neither is in the text
        let text = s.render();
        assert!(!text.contains('#') && !text.contains("window"), "{text}");
    }

    #[test]
    fn a_barrier_stands_where_the_run_would_cross_it() {
        let place = |reboots: &[usize]| -> Vec<String> {
            sentences(&os(), &guarded(), reboots)
                .lines
                .iter()
                .map(|l| match l {
                    Line::Op { window, .. } => format!("op of window {window}"),
                    Line::Reboot { window } => format!("reboot after window {window}"),
                })
                .collect()
        };
        assert_eq!(
            place(&[1]),
            [
                "op of window 1",
                "op of window 1",
                "reboot after window 1",
                "op of window 2",
                "op of window 2",
            ]
        );
        assert_eq!(place(&[0])[0], "reboot after window 0");
        assert_eq!(place(&[2]).last().unwrap(), "reboot after window 2");
        // Two barriers in one place are two lines.
        assert_eq!(
            place(&[1, 1])
                .iter()
                .filter(|l| l.starts_with("reboot"))
                .count(),
            2
        );
        let text = render_sentences(&os(), &guarded(), &[1]);
        assert!(text.contains("\n  reboot if pending\n"), "{text}");
        assert!(
            text.ends_with("\n\n1 package install, 1 file, 2 services. No host contacted.\n"),
            "{text}"
        );
    }

    #[test]
    fn the_count_line_has_a_term_for_each_noun_in_the_order_they_first_appear() {
        let ops = traced(|h| {
            h.raw("true");
            h.file("/etc/a").content("x\n");
            h.raw("false");
            h.group("ops");
            h.file("/etc/b").dir();
            h.raw("id");
        });
        let s = sentences(&os(), &[window(1, ops)], &[]);
        let counts = s.counts();
        let counts: Vec<(&str, usize)> = counts.iter().map(|c| (c.what.as_str(), c.n)).collect();
        assert_eq!(counts, [("command", 3), ("file", 2), ("group", 1)]);
        assert_eq!(
            s.count_line(),
            "3 commands, 2 files, 1 group. No host contacted."
        );
        let none = sentences(&os(), &[], &[]);
        assert!(none.counts().is_empty());
        assert_eq!(none.count_line(), "Nothing to do. No host contacted.");
        assert_eq!(
            none.render(),
            "ubuntu 24.04\n\nNothing to do. No host contacted.\n"
        );
    }

    #[test]
    fn the_columns_are_padded_to_the_widest_role_and_subject_within_their_caps() {
        let line = |role: &str, subject: &str, verb: &str| Line::Op {
            window: 1,
            id: 0,
            role: role.to_string(),
            subject: subject.to_string(),
            verb: verb.to_string(),
            noun: "file".to_string(),
        };
        let wide_role = "r".repeat(ROLE_CAP + 1);
        let wide_subject = format!("file /{}", "s".repeat(SUBJECT_CAP));
        let at_cap_role = "c".repeat(ROLE_CAP);
        let s = Sentences {
            system: "debian 13".into(),
            lines: vec![
                line("a", "file /x", "write"),
                line(&wide_role, "file /yy", "edit"),
                line("bbb", &wide_subject, "remove"),
                line(&at_cap_role, "file /z", "write"),
            ],
            warnings: vec!["warning: sh! in a role body at src/roles/a.rs:3".into()],
        };
        let pad = " ".repeat(ROLE_CAP - 1);
        assert_eq!(
            s.render(),
            format!(
                "debian 13\n  a{pad}   file /x    write\n  {wide_role}   file /yy   edit\n  bbb{}   {wide_subject}   remove\n  {at_cap_role}   file /z    write\n\nwarning: sh! in a role body at src/roles/a.rs:3\n\n4 files. No host contacted.\n",
                " ".repeat(ROLE_CAP - 3)
            )
        );
    }

    #[test]
    fn the_system_line_is_the_distro_in_lower_case_and_its_version() {
        for (fixture, line) in [
            ("ubuntu2404", "ubuntu 24.04"),
            ("debian13", "debian 13"),
            ("rockylinux9", "rocky 9.9"),
            ("almalinux10", "alma 10.3"),
            ("amazonlinux2023", "amazon 2023"),
            ("arch", "arch rolling"),
            ("pop-os", "pop-os 24.04"),
            ("fedora44", "fedora 44"),
        ] {
            assert_eq!(system_line(&Os::fixture(fixture).unwrap()), line);
        }
        // No version in the os-release file: the name alone.
        assert_eq!(system_line(&Os::parse("ID=nixos\n").unwrap()), "nixos");
    }

    #[test]
    fn two_renders_of_one_input_are_the_same_bytes() {
        let a = render_sentences(&os(), &guarded(), &[1]);
        assert_eq!(a, render_sentences(&os(), &guarded(), &[1]));
    }
}
