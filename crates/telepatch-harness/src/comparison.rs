//! A comparison: Ansible on one machine, the site on the next, and
//! `tp match`'s answer on their captures.
//!
//! [`Comparison::run`] brings up a machine, runs the Ansible playbook on it
//! twice, captures it as the Ansible side and takes it down. Only then does it
//! bring up a second machine, run the site twice and capture it as the
//! telepatch side, and take that one down too: two machines are never up at
//! once. Then it asks whether the two captures in the case's directory match.
//! The capture is `tp::capture::capture` and the answer is
//! `tp::matching::answer`, the function behind `tp match`. Every run must
//! exit 0, and the case fails unless the answer is `same` or
//! `same_except_declared`. An answer that does not pass fails the case with
//! its text face, the one `tp match` prints. The second run's changed count
//! of each side is printed; it does not decide the case.
//!
//! A comparison can be given a pre-seed ([`Comparison::run_with_pre_seed`]):
//! a script of the case's that leaves on a fresh machine what the roles
//! expect to find there. It runs as root on each machine, through
//! [`Machine::run_script`], after the machine is up and before that side's
//! first run. What it printed on each is kept in the case's directory as
//! `<side>.pre-seed.log`, and one that exits non-zero fails the case.
//!
//! The Ansible side can be a commit of a checkout ([`Ansible::at_commit`]).
//! Its export into the case's directory is made once, by
//! [`Ansible::prepare`], when every other input was found to be there and
//! before any machine is brought up. So a commit the checkout does not have
//! fails the case with no machine up, and both Ansible runs start in that one
//! export.

use std::path::{Path, PathBuf};

use tp::capture::{CaptureRequest, Side, capture};
use tp::matching::{MatchReport, MatchRequest, answer};

use crate::ansible::Ansible;
use crate::provider::Machine;
use crate::runner::{CaseError, Context};
use crate::site::{Site, SiteRun};

/// What a comparison runs, on what, and how it compares.
#[derive(Debug, Clone)]
pub struct Comparison {
    /// The Ansible side: its directory, or its checkout and commit, with its
    /// playbook and extra vars.
    pub ansible: Ansible,
    /// The site binary of the telepatch side.
    pub site: Site,
    /// The playbook the site binary's `run` is given.
    pub site_playbook: String,
    /// What the site's `run` is given after `--log` (a `--vars` file, say).
    pub site_args: Vec<String>,
    /// Each machine's memory, in GiB.
    pub memory_gib: u32,
    /// Each machine's disk, in GiB; the provider's choice when none.
    pub disk_gib: Option<u32>,
    /// The users whose account sections the state capture adds.
    pub users: Vec<String>,
    /// The written-down differences, a JSON file.
    pub differences: Option<PathBuf>,
    /// The distro id of the machines, for differences scoped to distros.
    pub distro: Option<String>,
}

/// A comparison that passed.
#[derive(Debug, Clone)]
pub struct Compared {
    /// `tp match`'s answer on the two captures; its verdict is `same` or
    /// `same_except_declared`.
    pub report: MatchReport,
    /// The `changed=` of the second Ansible run's recap.
    pub ansible_changed: usize,
    /// The changed count of the second site run's closing object.
    pub site_changed: usize,
}

impl Comparison {
    /// Runs the comparison in a case, with no pre-seed. The Ansible directory,
    /// the site binary and the differences file must be there before any
    /// machine is brought up. A failure at any point fails the case, and the
    /// case's context takes down what is up.
    pub fn run(&self, cx: &mut Context<'_>) -> Result<Compared, CaseError> {
        self.run_with_pre_seed(cx, None)
    }

    /// Runs the comparison in a case as [`Comparison::run`] does, with the
    /// script at `pre_seed`, when there is one, run first on each machine: as
    /// root, through [`Machine::run_script`] with no argument, after the
    /// machine is up and before that side's first run. With none, the calls
    /// are those of [`Comparison::run`].
    ///
    /// The script is read once, before any machine is brought up, so both
    /// machines get the same bytes, and a path with no file is refused then.
    /// What the script printed on a machine, its stdout and then its stderr,
    /// is kept as `<side>.pre-seed.log` in the case's directory, whether it
    /// passed or not. A script that exits non-zero fails the case with an
    /// error that names the script, the side and that file; nothing more is
    /// run on the machine, and the case's context takes it down.
    pub fn run_with_pre_seed(
        &self,
        cx: &mut Context<'_>,
        pre_seed: Option<&Path>,
    ) -> Result<Compared, CaseError> {
        self.preflight()?;
        let pre_seed = pre_seed.map(PreSeed::read).transpose()?;
        // An Ansible side from a commit is exported now: every other input is
        // there, and no machine is up yet.
        self.ansible.prepare(cx.dir())?;

        let m = cx.machine(self.memory_gib, self.disk_gib)?;
        if let Some(p) = &pre_seed {
            p.run(cx, &m, Side::Ansible)?;
        }
        self.ansible.run(cx, &m)?;
        let ansible_changed = self.ansible.run(cx, &m)?.changed();
        cx.say(&format!("the second Ansible run changed {ansible_changed}"));
        self.capture(cx, &m, Side::Ansible)?;
        cx.release(m)?;

        let m = cx.machine(self.memory_gib, self.disk_gib)?;
        if let Some(p) = &pre_seed {
            p.run(cx, &m, Side::Telepatch)?;
        }
        self.site_run(cx, &m)?;
        let site_changed = self.site_run(cx, &m)?.changed();
        cx.say(&format!("the second site run changed {site_changed}"));
        self.capture(cx, &m, Side::Telepatch)?;
        cx.release(m)?;

        let dir = cx.dir().to_path_buf();
        let report = answer(&MatchRequest {
            dir: dir.clone(),
            differences: self.differences.clone(),
            distro: self.distro.clone(),
        })
        .map_err(|e| {
            format!(
                "cannot compare the captures in {}:\n{}",
                dir.display(),
                indent(&e.to_string())
            )
        })?;
        // The line above the answer says only that it does not pass: the
        // answer's own first sentence says whether the machines differ or a
        // written-down difference did not happen.
        if report.exit_code() != 0 {
            return Err(format!(
                "the comparison of the captures in {} does not pass:\n{}",
                dir.display(),
                indent(&report.to_text())
            )
            .into());
        }
        Ok(Compared {
            report,
            ansible_changed,
            site_changed,
        })
    }

    /// Refuses a missing input before anything is brought up.
    fn preflight(&self) -> Result<(), CaseError> {
        if !self.ansible.dir().is_dir() {
            return Err(format!("no Ansible directory at {}", self.ansible.dir().display()).into());
        }
        if !self.site.binary().is_file() {
            return Err(format!("no site binary at {}", self.site.binary().display()).into());
        }
        if let Some(d) = &self.differences
            && !d.is_file()
        {
            return Err(format!("no differences file at {}", d.display()).into());
        }
        Ok(())
    }

    /// One run of the site on `m`, which must exit 0.
    fn site_run(&self, cx: &Context<'_>, m: &Machine) -> Result<SiteRun, CaseError> {
        let extra: Vec<&str> = self.site_args.iter().map(String::as_str).collect();
        let r = self.site.run(cx, &self.site_playbook, m, &extra)?;
        if r.exit() != 0 {
            return Err(format!(
                "{} run {} exited {}; what it printed is in {} and its log is {}",
                self.site.binary().display(),
                self.site_playbook,
                r.exit(),
                r.out().display(),
                r.log().display()
            )
            .into());
        }
        Ok(r)
    }

    /// The capture of `m` as `side`, into the case's directory.
    fn capture(&self, cx: &Context<'_>, m: &Machine, side: Side) -> Result<(), CaseError> {
        capture(&CaptureRequest {
            host: m.dest().to_string(),
            ssh_options: m.ssh_options().to_vec(),
            users: self.users.clone(),
            side,
            out: cx.dir().to_path_buf(),
        })
        .map(drop)
        .map_err(|e| {
            format!(
                "the capture of the {side} machine {}:\n{}",
                m.dest(),
                indent(&e.to_string())
            )
            .into()
        })
    }
}

/// A comparison's pre-seed: where the script is, for an error to name, and
/// its bytes as they were before any machine was up.
struct PreSeed<'a> {
    path: &'a Path,
    script: Vec<u8>,
}

impl<'a> PreSeed<'a> {
    /// Reads the script, and refuses a path with no file at it.
    fn read(path: &'a Path) -> Result<Self, CaseError> {
        if !path.is_file() {
            return Err(format!("no pre-seed script at {}", path.display()).into());
        }
        let script = std::fs::read(path)
            .map_err(|e| format!("cannot read the pre-seed script {}: {e}", path.display()))?;
        Ok(PreSeed { path, script })
    }

    /// Runs the script as root on `m`, the machine of `side`, keeps what it
    /// printed in the case's directory, and fails when it exited non-zero.
    fn run(&self, cx: &Context<'_>, m: &Machine, side: Side) -> Result<(), CaseError> {
        let out = m.run_script(&self.script, &[]).map_err(|e| {
            format!(
                "the pre-seed script {} did not run on the {side} machine: {e}",
                self.path.display()
            )
        })?;
        let log = cx.dir().join(format!("{side}.pre-seed.log"));
        let mut printed = out.stdout;
        printed.extend_from_slice(&out.stderr);
        std::fs::write(&log, printed).map_err(|e| {
            format!(
                "cannot keep what the pre-seed script {} printed on the {side} machine in {}: {e}",
                self.path.display(),
                log.display()
            )
        })?;
        if !out.status.success() {
            return Err(format!(
                "the pre-seed script {} failed on the {side} machine {} ({}); what it printed is in {}",
                self.path.display(),
                m.dest(),
                out.status,
                log.display()
            )
            .into());
        }
        Ok(())
    }
}

/// Each line of `text` but the empty ones indented by two spaces, so the
/// lines of an answer a case prints or fails with never start a line as the
/// runner's own do.
pub fn indent(text: &str) -> String {
    text.lines()
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("  {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
