//! The machine cases, `machine_<name>`: what the engine does on a whole
//! machine with a running systemd, over ssh. Each case asks the machine
//! provider for one Ubuntu 24.04 machine with [`MEMORY_GIB`] of memory and
//! the provider's own disk, runs playbooks of the fixture site
//! (`telepatch_live::site`) against it with the built site binary, and
//! reads each run back through the engine's event type. There is one file
//! for each case. What they share is here:
//!
//! - [`case`] names a case, finds the site binary and brings the machine up
//!   before the body starts. A body returns a `CaseResult`.
//! - [`ops`], [`op_of`], [`outcome_of`] and [`changed_ops`] read the ops of a
//!   run from its `op_start` and `op_result` events.
//! - [`check_changed`], [`check_unchanged`], [`check_changed_ops`] and
//!   [`check_outcome`] are the checks more than one case makes of a run.
//! - [`sh`] runs a command on the machine and gives its stdout, and
//!   [`expect`] holds that stdout to a value.
//! - [`run_shell`] starts a run with `--shell`, for a case that reads what
//!   the run printed: the site then prints the engine's stream, a header
//!   and a result line for each op, and not one line per op.
//! - [`out_text`] is what a run printed, for what no event carries, and
//!   [`files`] names a run's two files in an error.
//! - [`Checks`] prints each check of a stage as it passes or fails, and
//!   fails the case after the last of them.
//! - `fake` builds a run from events, for the gate tests of the checks.
//!
//! A check is a function that returns [`Checked`]: the sentence that says
//! what held, or the sentence that says what was wanted, what was found and
//! which files hold the run. No gate test starts a machine: a check gets a
//! run built from events, and [`sh`] is tested through the function it
//! hands ssh's result to.

mod local_user;
mod reboot;
mod services;
mod undo_fs;

use std::fmt;
use std::path::PathBuf;
use std::process::{ExitStatus, Output};
use std::time::Duration;

use telepatch::event::{Event, HostState};
use telepatch::report::Outcome;
use telepatch_harness::{
    Case, CaseResult, Context, Machine, MachineError, Site, SiteError, SiteRun,
};

/// The memory of every machine case's machine, in GiB. A case that cannot
/// run in it is a finding: the number is not raised.
pub const MEMORY_GIB: u32 = 1;

/// How many times [`sh`] starts ssh for one command when ssh cannot
/// connect.
const SSH_TRIES: u32 = 20;
/// The wait of [`sh`] between two of those tries.
const SSH_PAUSE: Duration = Duration::from_secs(3);
/// ssh's own exit code: it could not connect, or the connection was cut.
const SSH_FAILED: i32 = 255;
/// How many lines of a failed command's stderr a [`ShError`] carries.
const TAIL_LINES: usize = 10;

/// What a check returns: the sentence that says what held, or the sentence
/// that says what was wanted and what was found.
pub type Checked = Result<String, String>;

/// Every machine case, in the order `--list` prints them and a whole run
/// runs them.
pub fn cases() -> Vec<Case> {
    [
        services::cases(),
        reboot::cases(),
        undo_fs::cases(),
        local_user::cases(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The case `machine_<name>`. Before `body` starts it finds the fixture
/// site's binary, then asks the machine provider for a machine with
/// [`MEMORY_GIB`] of memory and the provider's own disk. With no site binary
/// the case fails with the one line that names the path, and no machine is
/// asked for; with no machine provider it fails with the harness's one line,
/// `no machine provider at <path>`. The runner takes the machine down when
/// the case ends.
pub fn case(
    name: &str,
    body: impl Fn(&mut Context<'_>, &Machine, &Site) -> CaseResult + 'static,
) -> Case {
    case_with(name, telepatch_live::site::binary, body)
}

/// [`case`] with the site binary's path from `site`.
fn case_with(
    name: &str,
    site: impl Fn() -> Result<PathBuf, String> + 'static,
    body: impl Fn(&mut Context<'_>, &Machine, &Site) -> CaseResult + 'static,
) -> Case {
    Case::new(format!("machine_{name}"), move |cx| {
        let site = Site::new(site()?);
        let machine = cx.machine(MEMORY_GIB, None)?;
        body(cx, &machine, &site)
    })
}

/// One op of a run, from its `op_start` and its `op_result`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    /// The id its two events and its header in the stream carry.
    pub id: usize,
    /// The sentence of its header, `svc tp-probe.service restart`.
    pub desc: String,
    /// How it ended; none when the log has no `op_result` for it.
    pub outcome: Option<Outcome>,
    /// Whether it changed something: its result says `changed`, or its
    /// outcome is [`Outcome::Changed`].
    pub changed: bool,
}

/// The ops of `run`, in the order they started. A result belongs to the
/// last op of its host that started with its id.
pub fn ops(run: &SiteRun) -> Vec<Op> {
    let mut ops: Vec<(&str, Op)> = Vec::new();
    for e in run.events() {
        match e {
            Event::OpStart { host, id, desc, .. } => ops.push((
                host.as_str(),
                Op {
                    id: *id,
                    desc: desc.clone(),
                    outcome: None,
                    changed: false,
                },
            )),
            Event::OpResult {
                host,
                id,
                changed,
                outcome,
                ..
            } => {
                let started = ops
                    .iter_mut()
                    .rev()
                    .find(|(h, op)| *h == host.as_str() && op.id == *id);
                if let Some((_, op)) = started {
                    op.outcome = Some(*outcome);
                    op.changed = *changed || *outcome == Outcome::Changed;
                }
            }
            _ => {}
        }
    }
    ops.into_iter().map(|(_, op)| op).collect()
}

/// The first op of `run` whose description is `desc`, whole.
pub fn op_of(run: &SiteRun, desc: &str) -> Option<Op> {
    ops(run).into_iter().find(|op| op.desc == desc)
}

/// How the first op of `run` with the description `desc` ended; none when
/// the run has no such op, or the op has no result.
pub fn outcome_of(run: &SiteRun, desc: &str) -> Option<Outcome> {
    op_of(run, desc).and_then(|op| op.outcome)
}

/// The description of every op of `run` that changed something, in the
/// order they started.
pub fn changed_ops(run: &SiteRun) -> Vec<String> {
    ops(run)
        .into_iter()
        .filter(|op| op.changed)
        .map(|op| op.desc)
        .collect()
}

/// The two files of `run`, for the end of an error: its log and what it
/// printed.
pub fn files(run: &SiteRun) -> String {
    format!(
        "log {}, output {}",
        run.log().display(),
        run.out().display()
    )
}

/// The arguments of a run after its `--log`, for a case that reads what the
/// run printed: the case's own `extra`, then `--shell`.
fn shell_args<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = extra.to_vec();
    args.push("--shell");
    args
}

/// Runs `playbook` on `machine` as `Site::run` does, with `--shell` after
/// `extra`. Without the flag a site prints one line per op in the plan's
/// words; with it the site prints the engine's stream, where each op has a
/// header with its id and a `-> ..` result line. A case whose check reads
/// `run<N>.out` ([`out_text`]) starts its runs with this.
pub fn run_shell(
    cx: &Context<'_>,
    site: &Site,
    playbook: &str,
    machine: &Machine,
    extra: &[&str],
) -> Result<SiteRun, SiteError> {
    site.run(cx, playbook, machine, &shell_args(extra))
}

/// What `run` printed, `run<N>.out`. A check reads it only for what no
/// event carries, and from a run that [`run_shell`] started.
pub fn out_text(run: &SiteRun) -> Result<String, String> {
    let bytes = std::fs::read(run.out())
        .map_err(|e| format!("cannot read {}: {e}", run.out().display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// How a host ended, as a word; a host the closing object does not have
/// says so.
fn status_word(status: Option<HostState>) -> &'static str {
    status.map_or("not in the closing object", HostState::label)
}

/// The run exited 0 and the host `host` ended `changed`.
pub fn check_changed(run: &SiteRun, host: &str) -> Checked {
    let status = run.host_status(host);
    if run.exit() == 0 && status == Some(HostState::Changed) {
        return Ok("exit 0, the host ended changed".to_string());
    }
    Err(format!(
        "wanted exit 0 and the host {host} changed; found exit {}, the host {}; {}",
        run.exit(),
        status_word(status),
        files(run)
    ))
}

/// The run exited 0, the host `host` ended `ok`, the closing object
/// counts no changed op, and no op's own result says it changed.
pub fn check_unchanged(run: &SiteRun, host: &str) -> Checked {
    let status = run.host_status(host);
    let changed = changed_ops(run);
    if run.exit() == 0 && status == Some(HostState::Ok) && run.changed() == 0 && changed.is_empty()
    {
        return Ok("exit 0, the host ended ok, nothing changed".to_string());
    }
    Err(format!(
        "wanted exit 0, the host {host} ok, 0 changed and no op that changed; found exit {}, the host {}, {} changed, the ops that changed {changed:?}; {}",
        run.exit(),
        status_word(status),
        run.changed(),
        files(run)
    ))
}

/// The ops of `run` that changed are the ops `want` describes and no other,
/// each as many times as `want` holds it, in any order.
pub fn check_changed_ops(run: &SiteRun, want: &[&str]) -> Checked {
    let mut found = changed_ops(run);
    found.sort_unstable();
    let mut want = want.to_vec();
    want.sort_unstable();
    if found == want {
        return Ok(format!("the ops that changed are {want:?} and no other"));
    }
    Err(format!(
        "wanted the ops that changed to be {want:?} and no other; found {found:?}; {}",
        files(run)
    ))
}

/// The first op of `run` with the description `desc` ended `want`.
pub fn check_outcome(run: &SiteRun, desc: &str, want: Outcome) -> Checked {
    let found = match outcome_of(run, desc) {
        Some(o) if o == want => return Ok(format!("the op {desc:?} ended {want:?}")),
        Some(o) => format!("{o:?}"),
        None => "no result of an op of that description".to_string(),
    };
    Err(format!(
        "wanted the op {desc:?} to end {want:?}; found {found}; {}",
        files(run)
    ))
}

/// Why [`sh`] has no stdout to give.
#[derive(Debug)]
pub enum ShError {
    /// ssh could not be started.
    Ssh { cmd: String, error: MachineError },
    /// The command, or ssh itself, ended with a status that is not success.
    /// `tail` is the end of its stderr, and `tries` how many times it was
    /// started: more than one only for an ssh that could not connect.
    Failed {
        dest: String,
        cmd: String,
        status: ExitStatus,
        tail: String,
        tries: u32,
    },
}

impl fmt::Display for ShError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShError::Ssh { cmd, error } => write!(f, "`{cmd}`: {error}"),
            ShError::Failed {
                dest,
                cmd,
                status,
                tail,
                tries,
            } => {
                write!(f, "`{cmd}` on {dest} failed ({status})")?;
                if *tries > 1 {
                    write!(f, " at each of {tries} tries")?;
                }
                if tail.is_empty() {
                    return write!(f, "; it wrote nothing to stderr");
                }
                write!(f, "; the end of its stderr:")?;
                for l in tail.lines() {
                    write!(f, "\n  {l}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ShError {}

/// Runs `cmd` on the machine through [`Machine::run`] and gives its stdout,
/// trimmed. A status that is not success is an error that carries the
/// command, the status and the end of stderr.
///
/// When ssh itself fails (exit 255: it could not connect, as on a machine
/// that has just rebooted, or the connection was cut) the command is started
/// again after 3 seconds, 20 times at most. So `cmd` is one that can run
/// twice: a read, or a change that is the same the second time.
pub fn sh(machine: &Machine, cmd: &str) -> Result<String, ShError> {
    sh_with(
        machine.dest(),
        cmd,
        |c| machine.run(c),
        || std::thread::sleep(SSH_PAUSE),
    )
}

/// [`sh`] for a machine reached by `run`, which gets the command, with
/// `pause` between two tries.
fn sh_with(
    dest: &str,
    cmd: &str,
    mut run: impl FnMut(&str) -> Result<Output, MachineError>,
    mut pause: impl FnMut(),
) -> Result<String, ShError> {
    let mut tries = 0;
    loop {
        tries += 1;
        let out = run(cmd).map_err(|error| ShError::Ssh {
            cmd: cmd.to_string(),
            error,
        })?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
        }
        if out.status.code() == Some(SSH_FAILED) && tries < SSH_TRIES {
            pause();
            continue;
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        return Err(ShError::Failed {
            dest: dest.to_string(),
            cmd: cmd.to_string(),
            status: out.status,
            tail: lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n"),
            tries,
        });
    }
}

/// The stdout of `cmd` on the machine ([`sh`]) is `want`. `label` says
/// what is read, and starts both sentences.
pub fn expect(machine: &Machine, label: &str, want: &str, cmd: &str) -> Checked {
    expect_of(label, want, sh(machine, cmd))
}

/// [`expect`] for what [`sh`] gave.
fn expect_of(label: &str, want: &str, got: Result<String, ShError>) -> Checked {
    match got {
        Ok(got) if got == want => Ok(format!("{label}: {got}")),
        Ok(got) => Err(format!("{label}: wanted {want:?}, found {got:?}")),
        Err(e) => Err(format!("{label}: wanted {want:?}; {e}")),
    }
}

/// The checks of one stage of a case, `run 3`. Each is printed as it is
/// added, `ok   <stage>: <what held>` or `not ok <stage>: <why>`, so a
/// stage shows every check that failed and not only the first; [`Checks::end`]
/// fails the case when any did.
pub struct Checks {
    stage: String,
    passed: usize,
    failed: Vec<String>,
}

impl Checks {
    pub fn new(stage: &str) -> Checks {
        Checks {
            stage: stage.to_string(),
            passed: 0,
            failed: Vec::new(),
        }
    }

    /// Prints the check's line among the case's own, and keeps a failure.
    pub fn add(&mut self, cx: &mut Context<'_>, check: Checked) {
        match check {
            Ok(held) => {
                cx.say(&format!("ok   {}: {held}", self.stage));
                self.passed += 1;
            }
            Err(why) => {
                cx.say(&format!("not ok {}: {why}", self.stage));
                self.failed.push(why);
            }
        }
    }

    /// Passes when every check added did. Otherwise the error counts the
    /// failures and holds each one's sentence.
    pub fn end(self) -> CaseResult {
        if self.failed.is_empty() {
            return Ok(());
        }
        Err(format!(
            "{} of the {} checks of {} failed:\n  {}",
            self.failed.len(),
            self.passed + self.failed.len(),
            self.stage,
            self.failed.join("\n  ")
        )
        .into())
    }
}

/// Runs built from events, for the gate tests of the checks: the events are
/// written as the lines of a log in a temporary directory and read back
/// with `SiteRun::read`, as a real run's are.
#[cfg(test)]
pub mod fake {
    use std::ops::Deref;

    use telepatch::event::{Event, HostState, RunHost};
    use telepatch::report::Outcome;
    use telepatch_harness::SiteRun;

    /// The host of every fake run: what `--host` was given.
    pub const HOST: &str = "bot@192.0.2.10";

    /// A run that is being built: its events so far, and what it printed.
    pub struct Fake {
        events: Vec<Event>,
        out: String,
    }

    /// A run of [`HOST`] that has opened the host and done nothing yet.
    pub fn run() -> Fake {
        Fake {
            events: vec![Event::HostOpen { host: HOST.into() }],
            out: String::new(),
        }
    }

    impl Fake {
        /// An op that started and ended `outcome`: its `op_start` and its
        /// `op_result`, whose `changed` is true for [`Outcome::Changed`]
        /// only.
        pub fn op(mut self, id: usize, desc: &str, outcome: Outcome) -> Fake {
            self.events.push(Event::OpStart {
                host: HOST.into(),
                id,
                role: "(no role)".into(),
                desc: desc.into(),
            });
            self.events.push(Event::OpResult {
                host: HOST.into(),
                id,
                rc: i32::from(matches!(outcome, Outcome::Failed | Outcome::AllowedFail)),
                changed: outcome == Outcome::Changed,
                outcome,
            });
            self
        }

        /// Any other event, after the ones so far.
        pub fn event(mut self, event: Event) -> Fake {
            self.events.push(event);
            self
        }

        /// What the run printed, the text of its `run1.out`.
        pub fn out(mut self, text: &str) -> Fake {
            self.out = text.to_string();
            self
        }

        /// Ends the run: the process exited `exit` and the host ended
        /// `status`, with the counts its ops give.
        pub fn end(self, exit: i32, status: HostState) -> Run {
            let count = |want: &[Outcome]| {
                self.events
                    .iter()
                    .filter(
                        |e| matches!(e, Event::OpResult { outcome, .. } if want.contains(outcome)),
                    )
                    .count()
            };
            let host = RunHost {
                name: HOST.into(),
                status,
                ok: count(&[Outcome::Unchanged, Outcome::Skipped, Outcome::AllowedFail]),
                changed: count(&[Outcome::Changed]),
                failed: count(&[Outcome::Failed]),
                not_run: count(&[Outcome::NotRun]),
                detail: String::new(),
            };
            self.end_as(exit, host)
        }

        /// Ends the run with a closing object that says `host`, whatever
        /// the ops were.
        pub fn end_as(mut self, exit: i32, host: RunHost) -> Run {
            self.events.push(Event::HostStatus {
                host: host.name.clone(),
                status: host.status,
                detail: host.detail.clone(),
            });
            self.events.push(Event::Run {
                exit,
                hosts: vec![host],
            });
            let dir = tempfile::tempdir().unwrap();
            let (log, out) = (dir.path().join("run1.jsonl"), dir.path().join("run1.out"));
            let lines: String = self.events.iter().map(|e| e.line() + "\n").collect();
            std::fs::write(&log, lines).unwrap();
            std::fs::write(&out, &self.out).unwrap();
            let run = SiteRun::read(log, out, exit).unwrap();
            Run { _dir: dir, run }
        }
    }

    /// A built run and the directory that holds its two files. It is a
    /// `SiteRun` wherever one is read.
    pub struct Run {
        _dir: tempfile::TempDir,
        run: SiteRun,
    }

    impl Deref for Run {
        type Target = SiteRun;

        fn deref(&self) -> &SiteRun {
            &self.run
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;

    use telepatch::event::RunHost;
    use telepatch_harness::{Providers, run_with};

    use super::fake::HOST;
    use super::*;

    /// A run's label.
    const LABEL: &str = "20261223t150946z";
    /// The machine the stub provider answers `up` with.
    const MACHINE: &str = r#"{"dest": "bot@192.0.2.10", "ssh_options": ["IdentitiesOnly=yes"]}"#;

    /// A temporary start directory, and its path as the runner sees it.
    fn start() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().canonicalize().unwrap();
        (d, p)
    }

    /// A stub machine provider at `<start>/tests/machine-provider`, the
    /// default path. It logs each call's arguments, in brackets, as one line
    /// of the file this returns, and answers `up` with [`MACHINE`].
    fn provider(start: &Path) -> PathBuf {
        let calls = start.join("provider.calls");
        std::fs::create_dir_all(start.join("tests")).unwrap();
        let text = format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]' \"$a\"; done >> '{c}'\nprintf '\\n' >> '{c}'\ncase \"$1\" in\nup) printf '%s' '{MACHINE}' ;;\nesac\n",
            c = calls.display()
        );
        telepatch::testing::write_exe(&start.join("tests/machine-provider"), &text);
        calls
    }

    /// Runs `case` by its name with the harness's runner, started in `start`:
    /// the exit code and the lines it printed after the first.
    fn ran(case: Case, start: &Path) -> (u8, Vec<String>) {
        let providers = Providers::resolve(start, None, None);
        let args = ["live".to_string(), case.name().to_string()];
        let mut out = Vec::new();
        let code = run_with(&[case], &args, start, &providers, LABEL, &mut out);
        let out = String::from_utf8(out).unwrap();
        (code, out.lines().skip(1).map(str::to_string).collect())
    }

    /// A site binary's path that names no file: no case here starts it.
    fn a_site() -> Result<PathBuf, String> {
        Ok(PathBuf::from("/nowhere/live-site"))
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn every_machine_case_is_named_machine_and_its_name() {
        let named = case("a_body", |_, _, _| Ok(()));
        assert_eq!(named.name(), "machine_a_body");
        let all = cases();
        assert!(!all.is_empty());
        for c in &all {
            assert!(c.name().starts_with("machine_"), "{}", c.name());
        }
    }

    #[test]
    fn a_body_gets_the_site_and_a_machine_with_one_gib_and_the_providers_disk() {
        let (_d, p) = start();
        let calls = provider(&p);
        let case = case_with("a_body", a_site, |cx, machine, site| {
            cx.say(&format!(
                "the body has {} and {}",
                machine.dest(),
                site.binary().display()
            ));
            Ok(())
        });
        let (code, out) = ran(case, &p);
        assert_eq!(
            out,
            [
                "start machine_a_body",
                "the body has bot@192.0.2.10 and /nowhere/live-site",
                "PASS machine_a_body",
                "1 passed, 0 failed",
            ]
        );
        assert_eq!(code, 0);
        let name = format!("machine-a-body-{LABEL}");
        let dir = p.join("target/harness").join(LABEL).join("machine_a_body");
        assert_eq!(MEMORY_GIB, 1);
        assert_eq!(
            lines(&std::fs::read_to_string(calls).unwrap()),
            [
                "[check]".to_string(),
                format!(
                    "[up][--name][{name}][--memory-gib][1][--out][{}]",
                    dir.display()
                ),
                format!("[down][--name][{name}]"),
            ]
        );
    }

    #[test]
    fn with_no_site_binary_the_case_fails_with_that_line_and_no_machine_is_asked_for() {
        let (_d, p) = start();
        let calls = provider(&p);
        let no_site = || Err("no site binary at /nowhere/live-site: build it".to_string());
        let case = case_with("a_body", no_site, |cx, _, _| {
            cx.say("the body ran");
            Ok(())
        });
        let (code, out) = ran(case, &p);
        assert_eq!(
            out,
            [
                "start machine_a_body",
                "FAIL machine_a_body: no site binary at /nowhere/live-site: build it",
                "0 passed, 1 failed",
            ]
        );
        assert_eq!(code, 1);
        assert!(!calls.exists(), "the provider was called");
    }

    #[test]
    fn with_no_machine_provider_the_case_fails_naming_the_path_and_the_body_does_not_run() {
        let (_d, p) = start();
        let case = case_with("a_body", a_site, |cx, _, _| {
            cx.say("the body ran");
            Ok(())
        });
        let (code, out) = ran(case, &p);
        assert_eq!(
            out,
            [
                "start machine_a_body".to_string(),
                format!(
                    "FAIL machine_a_body: no machine provider at {}",
                    p.join("tests/machine-provider").display()
                ),
                "0 passed, 1 failed".to_string(),
            ]
        );
        assert_eq!(code, 1);
    }

    /// A stand-in for the site binary, at `<start>/live-site`. It logs its
    /// arguments, in brackets, as one line of the second file this returns,
    /// writes at the path after `--log` the log of a run that opened the
    /// host and did nothing, and prints one line.
    fn site_stub(start: &Path) -> (PathBuf, PathBuf) {
        let (site, calls) = (start.join("live-site"), start.join("site.calls"));
        let log: String = [
            Event::HostOpen { host: HOST.into() },
            Event::Run {
                exit: 0,
                hosts: Vec::new(),
            },
        ]
        .iter()
        .map(|e| format!("printf '%s\\n' '{}' >> \"$log\"\n", e.line()))
        .collect();
        let text = format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]' \"$a\"; done >> '{c}'\nprintf '\\n' >> '{c}'\nlog=\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = --log ]; then log=$2; fi\n  shift\ndone\n{log}echo '== what the site printed =='\n",
            c = calls.display()
        );
        telepatch::testing::write_exe(&site, &text);
        (site, calls)
    }

    #[test]
    fn run_shell_starts_the_site_with_the_cases_own_arguments_and_then_shell() {
        assert_eq!(shell_args(&[]), ["--shell"]);
        assert_eq!(
            shell_args(&["--vars", "vars-run3.toml"]),
            ["--vars", "vars-run3.toml", "--shell"]
        );
        let (_d, p) = start();
        provider(&p);
        let (site, calls) = site_stub(&p);
        let case = case_with(
            "a_body",
            move || Ok(site.clone()),
            |cx, machine, site| {
                let vars = ["--vars", "vars-run3.toml"];
                let run = run_shell(cx, site, "services", machine, &vars)?;
                let printed = out_text(&run)?;
                cx.say(&format!("exit {}, printed {printed:?}", run.exit()));
                run_shell(cx, site, "services", machine, &[])?;
                Ok(())
            },
        );
        let (code, out) = ran(case, &p);
        assert_eq!(
            out,
            [
                "start machine_a_body",
                "exit 0, printed \"== what the site printed ==\\n\"",
                "PASS machine_a_body",
                "1 passed, 0 failed",
            ]
        );
        assert_eq!(code, 0);
        // the whole command line of each run, after the binary's path
        let dir = p.join("target/harness").join(LABEL).join("machine_a_body");
        let to_the_log =
            "[run][services][--host][bot@192.0.2.10][--ssh-option][IdentitiesOnly=yes][--log]";
        assert_eq!(
            lines(&std::fs::read_to_string(calls).unwrap()),
            [
                format!(
                    "{to_the_log}[{}/run1.jsonl][--vars][vars-run3.toml][--shell]",
                    dir.display()
                ),
                format!("{to_the_log}[{}/run2.jsonl][--shell]", dir.display()),
            ]
        );
    }

    /// A run of three ops: one that changed nothing, one that changed and one
    /// whose guard was false.
    fn three_ops() -> fake::Run {
        fake::run()
            .op(0, "file /etc/a content", Outcome::Unchanged)
            .op(1, "unit a.service content", Outcome::Changed)
            .op(2, "svc a.service restart", Outcome::Skipped)
            .end(0, HostState::Changed)
    }

    /// A run in which no op changed.
    fn nothing_changed() -> fake::Run {
        fake::run()
            .op(0, "file /etc/a content", Outcome::Unchanged)
            .op(1, "svc a.service restart", Outcome::Skipped)
            .end(0, HostState::Ok)
    }

    /// The closing object's host: `status` with `changed` changed ops.
    fn says(status: HostState, changed: usize) -> RunHost {
        RunHost {
            name: HOST.into(),
            status,
            ok: 2,
            changed,
            failed: 0,
            not_run: 0,
            detail: String::new(),
        }
    }

    #[test]
    fn a_fake_run_is_read_back_from_its_events_with_its_counts_and_what_it_printed() {
        let run = fake::run()
            .op(0, "file /etc/a content", Outcome::Changed)
            .op(1, "file /etc/b content", Outcome::Failed)
            .op(2, "file /etc/c content", Outcome::NotRun)
            .event(Event::DaemonReload {
                host: HOST.into(),
                window: 1,
                rc: 0,
                reason: "unit a.service".into(),
                op: None,
            })
            .out("== a header ==\n")
            .end(1, HostState::Failed);
        assert_eq!(run.exit(), 1);
        assert_eq!(
            run.events().first(),
            Some(&Event::HostOpen { host: HOST.into() })
        );
        assert_eq!(run.host_status(HOST), Some(HostState::Failed));
        assert_eq!(run.changed(), 1);
        assert_eq!(run.daemon_reloads(), 1);
        assert_eq!(
            run.closing(),
            &telepatch_harness::Closing::Run {
                hosts: vec![RunHost {
                    name: HOST.into(),
                    status: HostState::Failed,
                    ok: 0,
                    changed: 1,
                    failed: 1,
                    not_run: 1,
                    detail: String::new(),
                }]
            }
        );
        assert_eq!(run.log().file_name().unwrap(), "run1.jsonl");
        assert_eq!(out_text(&run).unwrap(), "== a header ==\n");
        // the closing object can say what the ops do not
        let run = fake::run().end_as(0, says(HostState::Changed, 4));
        assert_eq!(run.changed(), 4);
        assert!(ops(&run).is_empty());
    }

    #[test]
    fn the_ops_of_a_run_are_its_starts_each_with_its_result() {
        let run = three_ops();
        let op = |id, desc: &str, outcome, changed| Op {
            id,
            desc: desc.to_string(),
            outcome: Some(outcome),
            changed,
        };
        assert_eq!(
            ops(&run),
            [
                op(0, "file /etc/a content", Outcome::Unchanged, false),
                op(1, "unit a.service content", Outcome::Changed, true),
                op(2, "svc a.service restart", Outcome::Skipped, false),
            ]
        );
        assert_eq!(changed_ops(&run), ["unit a.service content"]);
        assert_eq!(op_of(&run, "svc a.service restart").unwrap().id, 2);
        assert_eq!(
            outcome_of(&run, "svc a.service restart"),
            Some(Outcome::Skipped)
        );
        // the description is matched whole
        assert_eq!(op_of(&run, "svc a.service"), None);
        assert_eq!(outcome_of(&run, "svc a.service"), None);
    }

    #[test]
    fn an_op_with_no_result_has_no_outcome_and_a_result_that_says_changed_counts() {
        let start = |id, desc: &str| Event::OpStart {
            host: HOST.into(),
            id,
            role: "(no role)".into(),
            desc: desc.into(),
        };
        let run = fake::run()
            .event(start(0, "sh one"))
            .event(Event::OpResult {
                host: HOST.into(),
                id: 0,
                rc: 1,
                changed: true,
                outcome: Outcome::AllowedFail,
            })
            // the result of another host's op 1 is not this host's
            .event(start(1, "sh two"))
            .event(Event::OpResult {
                host: "bot@192.0.2.11".into(),
                id: 1,
                rc: 0,
                changed: true,
                outcome: Outcome::Changed,
            })
            .end(1, HostState::Failed);
        let got = ops(&run);
        assert_eq!(got[0].outcome, Some(Outcome::AllowedFail));
        assert!(got[0].changed);
        assert_eq!(got[1].outcome, None);
        assert!(!got[1].changed);
        assert_eq!(outcome_of(&run, "sh two"), None);
        assert_eq!(changed_ops(&run), ["sh one"]);
    }

    #[test]
    fn check_changed_passes_exit_0_with_the_host_changed_and_refuses_any_other_end() {
        let good = three_ops();
        assert_eq!(
            check_changed(&good, HOST).unwrap(),
            "exit 0, the host ended changed"
        );
        let unchanged = nothing_changed();
        assert_eq!(
            check_changed(&unchanged, HOST).unwrap_err(),
            format!(
                "wanted exit 0 and the host {HOST} changed; found exit 0, the host ok; log {}, output {}",
                unchanged.log().display(),
                unchanged.out().display()
            )
        );
        let failed = fake::run()
            .op(0, "file /etc/a content", Outcome::Changed)
            .op(1, "sh false", Outcome::Failed)
            .end(1, HostState::Failed);
        let e = check_changed(&failed, HOST).unwrap_err();
        assert!(e.contains("found exit 1, the host failed; log "), "{e}");
        // a run of another host is not this host's
        let e = check_changed(&good, "bot@192.0.2.11").unwrap_err();
        assert!(e.contains("the host not in the closing object"), "{e}");
    }

    #[test]
    fn check_unchanged_passes_a_run_that_changed_nothing_and_refuses_a_changed_op() {
        let good = nothing_changed();
        assert_eq!(
            check_unchanged(&good, HOST).unwrap(),
            "exit 0, the host ended ok, nothing changed"
        );
        // the fault it guards: an op changed in a run that must change nothing
        let bad = three_ops();
        assert_eq!(
            check_unchanged(&bad, HOST).unwrap_err(),
            format!(
                "wanted exit 0, the host {HOST} ok, 0 changed and no op that changed; found exit 0, the host changed, 1 changed, the ops that changed [\"unit a.service content\"]; log {}, output {}",
                bad.log().display(),
                bad.out().display()
            )
        );
        // an op that changed is found from its own result, whatever the
        // closing object says
        let quiet = fake::run()
            .op(0, "file /etc/a content", Outcome::Changed)
            .end_as(0, says(HostState::Ok, 0));
        let e = check_unchanged(&quiet, HOST).unwrap_err();
        assert!(
            e.contains("the host ok, 0 changed, the ops that changed [\"file /etc/a content\"]"),
            "{e}"
        );
        // and the closing object's count is held too
        let counted = fake::run()
            .op(0, "file /etc/a content", Outcome::Unchanged)
            .end_as(0, says(HostState::Ok, 1));
        let e = check_unchanged(&counted, HOST).unwrap_err();
        assert!(
            e.contains("the host ok, 1 changed, the ops that changed []"),
            "{e}"
        );
        let failed = fake::run()
            .op(0, "sh false", Outcome::Failed)
            .end(1, HostState::Failed);
        let e = check_unchanged(&failed, HOST).unwrap_err();
        assert!(
            e.contains("found exit 1, the host failed, 0 changed"),
            "{e}"
        );
    }

    #[test]
    fn check_changed_ops_passes_the_named_ops_in_any_order_and_refuses_one_more_or_one_less() {
        let run = fake::run()
            .op(0, "unit a.service content", Outcome::Changed)
            .op(1, "file /etc/a content", Outcome::Unchanged)
            .op(2, "svc a.service restart", Outcome::Changed)
            .end(0, HostState::Changed);
        let both = ["svc a.service restart", "unit a.service content"];
        assert_eq!(
            check_changed_ops(&run, &both).unwrap(),
            "the ops that changed are [\"svc a.service restart\", \"unit a.service content\"] and no other"
        );
        assert!(
            check_changed_ops(&run, &["unit a.service content", "svc a.service restart"]).is_ok()
        );
        let e = check_changed_ops(&run, &["unit a.service content"]).unwrap_err();
        assert_eq!(
            e,
            format!(
                "wanted the ops that changed to be [\"unit a.service content\"] and no other; found [\"svc a.service restart\", \"unit a.service content\"]; log {}, output {}",
                run.log().display(),
                run.out().display()
            )
        );
        let more = [
            "file /etc/a content",
            "svc a.service restart",
            "unit a.service content",
        ];
        assert!(check_changed_ops(&run, &more).is_err());
        // an op that changed twice is not one that changed once
        let twice = fake::run()
            .op(0, "svc a.service restart", Outcome::Changed)
            .op(1, "svc a.service restart", Outcome::Changed)
            .end(0, HostState::Changed);
        assert!(check_changed_ops(&twice, &["svc a.service restart"]).is_err());
        assert!(check_changed_ops(&nothing_changed(), &[]).is_ok());
    }

    #[test]
    fn check_outcome_passes_the_wanted_end_and_refuses_another_end_or_no_such_op() {
        let run = three_ops();
        assert_eq!(
            check_outcome(&run, "svc a.service restart", Outcome::Skipped).unwrap(),
            "the op \"svc a.service restart\" ended Skipped"
        );
        assert_eq!(
            check_outcome(&run, "unit a.service content", Outcome::Skipped).unwrap_err(),
            format!(
                "wanted the op \"unit a.service content\" to end Skipped; found Changed; log {}, output {}",
                run.log().display(),
                run.out().display()
            )
        );
        let e = check_outcome(&run, "svc b.service restart", Outcome::Skipped).unwrap_err();
        assert!(
            e.contains("found no result of an op of that description; log "),
            "{e}"
        );
    }

    #[test]
    fn out_text_is_what_the_run_printed_and_a_missing_file_is_an_error_that_names_it() {
        let run = fake::run().out("-> ok\n").end(0, HostState::Ok);
        assert_eq!(out_text(&run).unwrap(), "-> ok\n");
        std::fs::remove_file(run.out()).unwrap();
        let e = out_text(&run).unwrap_err();
        assert!(
            e.starts_with(&format!("cannot read {}: ", run.out().display())),
            "{e}"
        );
    }

    /// What ssh gave: an exit code and its two streams.
    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn sh_gives_the_trimmed_stdout_of_the_command_it_was_given() {
        let asked = Cell::new(String::new());
        let pauses = Cell::new(0);
        let got = sh_with(
            HOST,
            "systemctl is-active a.service",
            |cmd| {
                asked.set(cmd.to_string());
                Ok(output(0, "  active\n\n", "a warning\n"))
            },
            || pauses.set(pauses.get() + 1),
        );
        assert_eq!(got.unwrap(), "active");
        assert_eq!(asked.take(), "systemctl is-active a.service");
        assert_eq!(pauses.get(), 0);
    }

    #[test]
    fn a_command_that_fails_is_an_error_with_the_command_the_status_and_the_end_of_stderr() {
        let tries = Cell::new(0);
        let stderr: String = (1..=12).map(|n| format!("line {n}\n")).collect();
        let e = sh_with(
            HOST,
            "cat /etc/none",
            |_| {
                tries.set(tries.get() + 1);
                Ok(output(3, "half an answer\n", &stderr))
            },
            || panic!("a command that ran and failed is not tried again"),
        )
        .unwrap_err();
        assert_eq!(tries.get(), 1);
        let tail: String = (3..=12).map(|n| format!("\n  line {n}")).collect();
        assert_eq!(
            e.to_string(),
            format!(
                "`cat /etc/none` on {HOST} failed (exit status: 3); the end of its stderr:{tail}"
            )
        );
        match e {
            ShError::Failed {
                dest,
                cmd,
                status,
                tries,
                ..
            } => {
                assert_eq!((dest.as_str(), cmd.as_str()), (HOST, "cat /etc/none"));
                assert_eq!((status.code(), tries), (Some(3), 1));
            }
            other => panic!("{other:?}"),
        }
        let quiet = sh_with(HOST, "false", |_| Ok(output(1, "", "")), || ()).unwrap_err();
        assert_eq!(
            quiet.to_string(),
            format!("`false` on {HOST} failed (exit status: 1); it wrote nothing to stderr")
        );
    }

    #[test]
    fn an_ssh_that_cannot_connect_is_tried_again_after_a_pause_until_it_answers() {
        let tries = Cell::new(0);
        let pauses = Cell::new(0);
        let got = sh_with(
            HOST,
            "cat /proc/sys/kernel/random/boot_id",
            |_| {
                tries.set(tries.get() + 1);
                Ok(if tries.get() < 3 {
                    output(
                        255,
                        "",
                        "ssh: connect to host 192.0.2.10 port 22: Connection refused\n",
                    )
                } else {
                    output(0, "0f1e2d3c\n", "")
                })
            },
            || pauses.set(pauses.get() + 1),
        );
        assert_eq!(got.unwrap(), "0f1e2d3c");
        assert_eq!((tries.get(), pauses.get()), (3, 2));
    }

    #[test]
    fn an_ssh_that_never_connects_is_given_up_after_twenty_tries_and_the_error_counts_them() {
        let tries = Cell::new(0);
        let pauses = Cell::new(0);
        let e = sh_with(
            HOST,
            "true",
            |_| {
                tries.set(tries.get() + 1);
                Ok(output(
                    255,
                    "",
                    "ssh: connect to host 192.0.2.10 port 22: Connection refused\n",
                ))
            },
            || pauses.set(pauses.get() + 1),
        )
        .unwrap_err();
        assert_eq!((SSH_TRIES, SSH_PAUSE), (20, Duration::from_secs(3)));
        assert_eq!((tries.get(), pauses.get()), (20, 19));
        assert_eq!(
            e.to_string(),
            format!(
                "`true` on {HOST} failed (exit status: 255) at each of 20 tries; the end of its stderr:\n  ssh: connect to host 192.0.2.10 port 22: Connection refused"
            )
        );
    }

    #[test]
    fn an_ssh_that_cannot_be_started_is_an_error_at_once() {
        let tries = Cell::new(0);
        let e = sh_with(
            HOST,
            "true",
            |_| {
                tries.set(tries.get() + 1);
                Err(MachineError::Start {
                    dest: HOST.to_string(),
                    error: io::Error::new(io::ErrorKind::NotFound, "no ssh"),
                })
            },
            || panic!("an ssh that cannot be started is not tried again"),
        )
        .unwrap_err();
        assert_eq!(tries.get(), 1);
        assert_eq!(
            e.to_string(),
            format!("`true`: cannot start ssh (from PATH) to reach {HOST}: no ssh")
        );
    }

    #[test]
    fn expect_passes_the_wanted_stdout_and_refuses_another_or_a_failed_command() {
        let label = "a.service is-enabled";
        assert_eq!(
            expect_of(label, "enabled", Ok("enabled".to_string())).unwrap(),
            "a.service is-enabled: enabled"
        );
        assert_eq!(
            expect_of(label, "enabled", Ok("disabled".to_string())).unwrap_err(),
            "a.service is-enabled: wanted \"enabled\", found \"disabled\""
        );
        let failed = sh_with(
            HOST,
            "systemctl is-enabled a.service",
            |_| Ok(output(4, "", "no such unit\n")),
            || (),
        );
        assert_eq!(
            expect_of(label, "enabled", failed).unwrap_err(),
            format!(
                "a.service is-enabled: wanted \"enabled\"; `systemctl is-enabled a.service` on {HOST} failed (exit status: 4); the end of its stderr:\n  no such unit"
            )
        );
    }

    #[test]
    fn checks_print_each_check_of_a_stage_and_fail_the_case_after_the_last() {
        let (_d, p) = start();
        provider(&p);
        let case = case_with("a_body", a_site, |cx, _, _| {
            let mut first = Checks::new("run 1");
            first.add(cx, Ok("exit 0, the host ended changed".to_string()));
            first.end()?;
            cx.say("run 1 is over");
            let mut second = Checks::new("run 2");
            second.add(cx, Err("wanted 0 changed; found 1".to_string()));
            second.add(cx, Ok("the op \"a\" ended Skipped".to_string()));
            second.add(cx, Err("wanted \"active\", found \"failed\"".to_string()));
            second.end()?;
            cx.say("run 2 is over");
            Ok(())
        });
        let (code, out) = ran(case, &p);
        assert_eq!(
            out,
            [
                "start machine_a_body",
                "ok   run 1: exit 0, the host ended changed",
                "run 1 is over",
                "not ok run 2: wanted 0 changed; found 1",
                "ok   run 2: the op \"a\" ended Skipped",
                "not ok run 2: wanted \"active\", found \"failed\"",
                "FAIL machine_a_body: 2 of the 3 checks of run 2 failed:",
                "  wanted 0 changed; found 1",
                "  wanted \"active\", found \"failed\"",
                "0 passed, 1 failed",
            ]
        );
        assert_eq!(code, 1);
    }
}
