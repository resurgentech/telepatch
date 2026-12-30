//! A site binary, started as a process the way a person starts it, and its
//! run read back through the engine's event type.
//!
//! [`Site::run`] starts `<binary> run <playbook> --host <dest> [--ssh-option <o>]..
//! --log <case dir>/run<N>.jsonl <extra>..`, with stdin from `/dev/null`, both
//! provider variables set, and stdout and stderr together in
//! `<case dir>/run<N>.out`. `N` is the first number from 1 for which neither
//! file is in the case's directory yet, so every run of a case, from any
//! [`Site`] value, gets files of its own. The log is read with
//! [`telepatch::event::read_log`]; its last line is the closing `run` or
//! `check` object, whose `exit` must be the process's exit code. A non-zero
//! exit is a value of [`SiteRun`], not an error.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use telepatch::event::{CheckHost, Event, HostState, LogError, RunHost, read_log};

use crate::provider::{Machine, Providers};
use crate::runner::Context;

/// A site binary on this machine.
#[derive(Debug, Clone)]
pub struct Site {
    binary: PathBuf,
}

impl Site {
    pub fn new(binary: impl Into<PathBuf>) -> Site {
        Site {
            binary: binary.into(),
        }
    }

    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Runs `playbook` on `machine` from a case: [`Site::run_in`] with the
    /// case's directory and providers.
    pub fn run(
        &self,
        cx: &Context<'_>,
        playbook: &str,
        machine: &Machine,
        extra: &[&str],
    ) -> Result<SiteRun, SiteError> {
        self.run_in(cx.dir(), cx.providers(), playbook, machine, extra)
    }

    /// Runs `playbook` on `machine`, its files in `dir`, with `extra` after
    /// `--log` (a `--vars` file, `--check`, any other flag of `run`).
    pub fn run_in(
        &self,
        dir: &Path,
        providers: &Providers,
        playbook: &str,
        machine: &Machine,
        extra: &[&str],
    ) -> Result<SiteRun, SiteError> {
        let (log, out, file) = claim(dir)?;
        let err = file.try_clone().map_err(|error| SiteError::Out {
            path: out.clone(),
            error,
        })?;
        let mut cmd = Command::new(&self.binary);
        cmd.arg("run")
            .arg(playbook)
            .args(machine.site_args())
            .arg("--log")
            .arg(&log)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(file)
            .stderr(err);
        providers.set_env(&mut cmd);
        let mut child = cmd.spawn().map_err(|error| SiteError::Start {
            binary: self.binary.clone(),
            error,
        })?;
        // the parent's copies of the output file close here
        drop(cmd);
        let status = child.wait().map_err(|error| SiteError::Wait {
            binary: self.binary.clone(),
            error,
        })?;
        let Some(exit) = status.code() else {
            return Err(SiteError::Signal {
                binary: self.binary.clone(),
                signal: status.signal().unwrap_or(0),
                out,
            });
        };
        match std::fs::metadata(&log) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(SiteError::NoLog {
                    binary: self.binary.clone(),
                    exit,
                    first_line: first_line(&out),
                    log,
                    out,
                });
            }
            _ => {}
        }
        SiteRun::read(log, out, exit)
    }
}

/// The first `run<N>.jsonl` and `run<N>.out` of `dir` that are both free, the
/// `.out` file made new.
fn claim(dir: &Path) -> Result<(PathBuf, PathBuf, File), SiteError> {
    for n in 1.. {
        let log = dir.join(format!("run{n}.jsonl"));
        let out = dir.join(format!("run{n}.out"));
        if log.exists() {
            continue;
        }
        match OpenOptions::new().write(true).create_new(true).open(&out) {
            Ok(f) => return Ok((log, out, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(SiteError::Out { path: out, error }),
        }
    }
    unreachable!("a run number is always free")
}

/// The first line of `out` that is not blank, cut to 200 characters; empty
/// when there is none.
fn first_line(out: &Path) -> String {
    let text = std::fs::read(out).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty());
    line.unwrap_or_default().chars().take(200).collect()
}

/// The events of the log at `log` before its closing object, and that object,
/// whose `exit` must be `exit`.
fn read_run(log: &Path, exit: i32) -> Result<(Vec<Event>, Closing), SiteError> {
    let mut events = read_log(log).map_err(SiteError::Log)?;
    let no_closing = |last: Option<&'static str>| SiteError::NoClosing {
        log: log.to_path_buf(),
        last,
    };
    let (said, closing) = match events.pop() {
        Some(Event::Run { exit, hosts }) => (exit, Closing::Run { hosts }),
        Some(Event::Check {
            exit,
            will_change,
            ok,
            blocked,
            not_checked,
            hosts,
        }) => (
            exit,
            Closing::Check {
                will_change,
                ok,
                blocked,
                not_checked,
                hosts,
            },
        ),
        Some(other) => return Err(no_closing(Some(other.name()))),
        None => return Err(no_closing(None)),
    };
    if said != exit {
        return Err(SiteError::Exit {
            log: log.to_path_buf(),
            closing: said,
            process: exit,
        });
    }
    Ok((events, closing))
}

/// The last line of a run's log, without its `exit` (that is [`SiteRun::exit`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closing {
    /// An apply: each host's result.
    Run { hosts: Vec<RunHost> },
    /// A check: the numbers of the hosts' count lines summed, and each host's
    /// own. They count the lines of the check: the ops that will change, the
    /// ops that are as wanted, the hosts that did not succeed and the ops
    /// that were not checked.
    Check {
        will_change: usize,
        ok: usize,
        blocked: usize,
        not_checked: usize,
        hosts: Vec<CheckHost>,
    },
}

/// One run of a site binary.
#[derive(Debug, Clone)]
pub struct SiteRun {
    exit: i32,
    events: Vec<Event>,
    closing: Closing,
    log: PathBuf,
    out: PathBuf,
}

impl SiteRun {
    /// Reads the run log at `log`, written by a process that exited `exit`
    /// and printed what is in `out`, as [`Site::run`] reads a site binary's.
    /// For a process a case starts itself, such as one that applies a
    /// playbook through the engine's Docker transport.
    pub fn read(
        log: impl Into<PathBuf>,
        out: impl Into<PathBuf>,
        exit: i32,
    ) -> Result<SiteRun, SiteError> {
        let (log, out) = (log.into(), out.into());
        let (events, closing) = read_run(&log, exit)?;
        Ok(SiteRun {
            exit,
            events,
            closing,
            log,
            out,
        })
    }

    /// The process's exit code, which the closing object also gives.
    pub fn exit(&self) -> i32 {
        self.exit
    }

    /// Every line of the log before the closing object, in order.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub fn closing(&self) -> &Closing {
        &self.closing
    }

    /// `run<N>.jsonl`.
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// `run<N>.out`: what the process printed on stdout and stderr.
    pub fn out(&self) -> &Path {
        &self.out
    }

    /// The hosts' reboots at a barrier: the `reboot` events.
    pub fn reboots(&self) -> usize {
        self.count(|e| matches!(e, Event::Reboot { .. }))
    }

    /// The systemd daemon-reloads that ran, whatever their exit code: the
    /// `daemon_reload` events.
    pub fn daemon_reloads(&self) -> usize {
        self.count(|e| matches!(e, Event::DaemonReload { .. }))
    }

    /// For an apply, the ops that changed something, summed over the hosts;
    /// for a check, the ops it will change (its `will_change`, one for each
    /// `will_change` event). Both from the closing object.
    pub fn changed(&self) -> usize {
        match &self.closing {
            Closing::Run { hosts } => hosts.iter().map(|h| h.changed).sum(),
            Closing::Check { will_change, .. } => *will_change,
        }
    }

    /// How the host named `host` ended, from the closing object (a host whose
    /// task panicked has no `host_status` line but is there); none for a host the
    /// run did not have.
    pub fn host_status(&self, host: &str) -> Option<HostState> {
        match &self.closing {
            Closing::Run { hosts } => hosts.iter().find(|h| h.name == host).map(|h| h.status),
            Closing::Check { hosts, .. } => hosts.iter().find(|h| h.name == host).map(|h| h.status),
        }
    }

    fn count(&self, f: impl Fn(&Event) -> bool) -> usize {
        self.events.iter().filter(|e| f(e)).count()
    }
}

/// Why a run of a site binary could not be read.
#[derive(Debug)]
pub enum SiteError {
    /// The `.out` file could not be made.
    Out { path: PathBuf, error: io::Error },
    /// The binary could not be started.
    Start { binary: PathBuf, error: io::Error },
    /// Waiting for the process failed.
    Wait { binary: PathBuf, error: io::Error },
    /// The process was ended by a signal.
    Signal {
        binary: PathBuf,
        signal: i32,
        out: PathBuf,
    },
    /// The process exited without writing its log.
    NoLog {
        binary: PathBuf,
        exit: i32,
        log: PathBuf,
        out: PathBuf,
        first_line: String,
    },
    /// The log could not be read, or a line is not an event.
    Log(LogError),
    /// The log's last line is not a closing `run` or `check` object: the name of
    /// the event it is, none when the log is empty.
    NoClosing {
        log: PathBuf,
        last: Option<&'static str>,
    },
    /// The closing object's `exit` is not the process's exit code.
    Exit {
        log: PathBuf,
        closing: i32,
        process: i32,
    },
}

impl std::fmt::Display for SiteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SiteError::Out { path, error } => {
                write!(f, "cannot create {}: {error}", path.display())
            }
            SiteError::Start { binary, error } => write!(
                f,
                "cannot start the site binary {}: {error}",
                binary.display()
            ),
            SiteError::Wait { binary, error } => write!(
                f,
                "waiting for the site binary {}: {error}",
                binary.display()
            ),
            SiteError::Signal {
                binary,
                signal,
                out,
            } => write!(
                f,
                "{} was ended by signal {signal}; what it printed is in {}",
                binary.display(),
                out.display()
            ),
            SiteError::NoLog {
                binary,
                exit,
                log,
                out,
                first_line,
            } => {
                write!(
                    f,
                    "{} exited {exit} and never wrote its log {}",
                    binary.display(),
                    log.display()
                )?;
                if *exit == 2 {
                    f.write_str(" (exit 2 is a usage error, found before the log is opened)")?;
                }
                if first_line.is_empty() {
                    f.write_str(": it printed nothing")?;
                } else {
                    write!(f, ": it printed {first_line:?}")?;
                }
                write!(f, "; all of it is in {}", out.display())
            }
            SiteError::Log(e) => write!(f, "{e}"),
            SiteError::NoClosing { log, last: None } => write!(
                f,
                "{} is empty: there is no closing run or check object",
                log.display()
            ),
            SiteError::NoClosing {
                log,
                last: Some(ev),
            } => write!(
                f,
                "{}: the last line is a {ev:?} event, not the closing run or check object",
                log.display()
            ),
            SiteError::Exit {
                log,
                closing,
                process,
            } => write!(
                f,
                "{}: the closing object says exit {closing}, but the process exited {process}",
                log.display()
            ),
        }
    }
}

impl std::error::Error for SiteError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../telepatch/tests/fixtures/run-log")
            .join(name)
    }

    fn open(host: &str) -> String {
        Event::HostOpen { host: host.into() }.line()
    }

    fn closing_run(exit: i32) -> String {
        Event::Run {
            exit,
            hosts: Vec::new(),
        }
        .line()
    }

    /// The error of reading `lines` as a log that a process exiting `exit` wrote,
    /// and the log's path.
    fn bad(lines: &[String], exit: i32) -> (String, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("run1.jsonl");
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&log, text).unwrap();
        let e = read_run(&log, exit).unwrap_err().to_string();
        assert!(!e.contains('\n'), "one line: {e}");
        (e, log)
    }

    #[test]
    fn a_good_log_reads_into_its_events_and_closing_object() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("run1.jsonl");
        std::fs::write(&log, format!("{}\n{}\n", open("a"), closing_run(1))).unwrap();
        let (events, closing) = read_run(&log, 1).unwrap();
        assert_eq!(events, vec![Event::HostOpen { host: "a".into() }]);
        assert_eq!(closing, Closing::Run { hosts: Vec::new() });
    }

    #[test]
    fn an_unknown_event_is_an_error_naming_the_file_and_line() {
        let lines = [
            open("a"),
            r#"{"ev":"no_such_event","host":"a"}"#.to_string(),
            closing_run(0),
        ];
        let (e, log) = bad(&lines, 0);
        assert!(e.starts_with(&format!("{}:2: ", log.display())), "{e}");
        assert!(e.contains("no_such_event"), "{e}");
    }

    #[test]
    fn an_event_under_an_old_name_in_a_frozen_log_is_an_error_naming_its_line() {
        let log = fixture("check-diff.jsonl");
        let e = read_run(&log, 0).unwrap_err().to_string();
        assert!(e.starts_with(&format!("{}:7: ", log.display())), "{e}");
    }

    #[test]
    fn a_line_that_is_not_json_is_an_error_naming_the_file_and_line() {
        let lines = [open("a"), "host_open a".to_string(), closing_run(0)];
        let (e, log) = bad(&lines, 0);
        assert!(e.starts_with(&format!("{}:2: ", log.display())), "{e}");
    }

    #[test]
    fn a_log_with_no_closing_object_is_an_error_naming_the_file() {
        let (e, log) = bad(&[open("a")], 0);
        assert_eq!(
            e,
            format!(
                "{}: the last line is a \"host_open\" event, not the closing run or check object",
                log.display()
            )
        );
        // a closing object that is not the last line does not count
        let (e, _) = bad(&[closing_run(0), open("a")], 0);
        assert!(e.contains("\"host_open\" event"), "{e}");
        // the frozen apply log was written before there was a closing object
        let log = fixture("apply.jsonl");
        let e = read_run(&log, 0).unwrap_err().to_string();
        assert_eq!(
            e,
            format!(
                "{}: the last line is a \"host_status\" event, not the closing run or check object",
                log.display()
            )
        );
    }

    #[test]
    fn an_empty_log_is_an_error_naming_the_file() {
        let (e, log) = bad(&[], 0);
        assert_eq!(
            e,
            format!(
                "{} is empty: there is no closing run or check object",
                log.display()
            )
        );
    }

    #[test]
    fn a_closing_exit_that_is_not_the_process_exit_is_an_error_naming_the_file() {
        let (e, log) = bad(&[open("a"), closing_run(0)], 2);
        assert_eq!(
            e,
            format!(
                "{}: the closing object says exit 0, but the process exited 2",
                log.display()
            )
        );
        let check = Event::Check {
            exit: 1,
            will_change: 0,
            ok: 0,
            blocked: 0,
            not_checked: 0,
            hosts: Vec::new(),
        }
        .line();
        let (e, _) = bad(&[check], 0);
        assert!(e.ends_with("says exit 1, but the process exited 0"), "{e}");
    }

    #[test]
    fn a_log_that_cannot_be_read_is_an_error_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let e = read_run(dir.path(), 0).unwrap_err().to_string();
        assert!(
            e.starts_with(&format!("cannot read {}: ", dir.path().display())),
            "{e}"
        );
    }
}
