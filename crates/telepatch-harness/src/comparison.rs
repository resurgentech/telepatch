//! A comparison: Ansible on one machine, the site on the next, and their
//! captures compared.
//!
//! [`Comparison::run`] brings up a machine, runs the Ansible playbook on it
//! twice, captures it as the Ansible side and takes it down. Only then does it
//! bring up a second machine, run the site twice and capture it as the
//! telepatch side, and take that one down too: two machines are never up at
//! once. Then it compares the two captures in the case's directory. Capture and
//! compare are `tp::capture::capture` and `tp::compare::compare`. Every run
//! must exit 0, and the case fails unless the verdict is `same` or
//! `same_except_declared`. The second run's changed count of each side is
//! printed; it does not decide the case.

use std::path::PathBuf;

use tp::capture::{CaptureRequest, Side, capture};
use tp::compare::{CompareReport, CompareRequest, Verdict, compare};

use crate::ansible::Ansible;
use crate::provider::Machine;
use crate::runner::{CaseError, Context};
use crate::site::{Site, SiteRun};

/// What a comparison runs, on what, and how it compares.
#[derive(Debug, Clone)]
pub struct Comparison {
    /// The Ansible side: its directory, playbook and extra vars.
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
    /// The comparison's report; its verdict is `same` or `same_except_declared`.
    pub report: CompareReport,
    /// The `changed=` of the second Ansible run's recap.
    pub ansible_changed: usize,
    /// The changed count of the second site run's closing object.
    pub site_changed: usize,
}

impl Comparison {
    /// Runs the comparison in a case. The Ansible directory, the site binary and
    /// the differences file must be there before any machine is brought up. A
    /// failure at any point fails the case, and the case's context takes down
    /// what is up.
    pub fn run(&self, cx: &mut Context<'_>) -> Result<Compared, CaseError> {
        self.preflight()?;

        let m = cx.machine(self.memory_gib, self.disk_gib)?;
        self.ansible.run(cx, &m)?;
        let ansible_changed = self.ansible.run(cx, &m)?.changed();
        cx.say(&format!("the second Ansible run changed {ansible_changed}"));
        self.capture(cx, &m, Side::Ansible)?;
        cx.release(m)?;

        let m = cx.machine(self.memory_gib, self.disk_gib)?;
        self.site_run(cx, &m)?;
        let site_changed = self.site_run(cx, &m)?.changed();
        cx.say(&format!("the second site run changed {site_changed}"));
        self.capture(cx, &m, Side::Telepatch)?;
        cx.release(m)?;

        let dir = cx.dir().to_path_buf();
        let report = compare(&CompareRequest {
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
        match report.verdict {
            Verdict::Same | Verdict::SameExceptDeclared => Ok(Compared {
                report,
                ansible_changed,
                site_changed,
            }),
            Verdict::NotSame | Verdict::DifferencesDoNotFit => Err(format!(
                "the captures in {} are not the same:\n{}",
                dir.display(),
                indent(&report.to_text())
            )
            .into()),
        }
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

/// Each line of `text` but the empty ones indented by two spaces, so the
/// runner's result lines stay the only ones at the start of a line.
fn indent(text: &str) -> String {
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
