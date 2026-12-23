//! The Ansible side of a comparison: one machine's inventory, `ansible-playbook`
//! started in the Ansible directory, and the changed count from its recap.
//!
//! [`Ansible::run`] writes `<case dir>/inventory.yml` for the case's machine,
//! then starts `ansible-playbook --inventory <that file> <playbook> --extra-vars
//! <json>` from PATH in the Ansible directory, with `ANSIBLE_ROLES_PATH`
//! set to its `roles` directory, stdin from `/dev/null`, and stdout and stderr
//! together in `<case dir>/ansible<N>.log`. `N` is the first number from 1 whose
//! log is not there yet. Nothing is written in the Ansible directory. A run
//! that exits non-zero is an error; a run that exits 0 gives the `changed=` of
//! the machine's line in the `PLAY RECAP`.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::provider::Machine;
use crate::runner::Context;

/// How many of the log's `fatal` and `FAILED` lines an error carries: the last.
const FAILED_LINES: usize = 10;

/// The inventory of one machine: the host is `host`, reached at the machine's
/// destination split into `ansible_host` and `ansible_user`, as root through
/// become, with the machine's ssh options as `ansible_ssh_common_args` when it
/// has any (their double quotes escaped for the YAML string).
pub fn inventory(host: &str, machine: &Machine) -> String {
    let (user, address) = machine
        .dest()
        .split_once('@')
        .expect("a machine's destination is user@host");
    let mut s = format!(
        "# Written by the test harness: the inventory of one machine, for one run.\n\
         all:\n  hosts:\n    {host}:\n      ansible_host: {address}\n      ansible_user: {user}\n      \
         ansible_become: true\n      ansible_python_interpreter: /usr/bin/python3\n"
    );
    let args = machine.ansible_ssh_args();
    if !args.is_empty() {
        s.push_str(&format!(
            "      ansible_ssh_common_args: \"{}\"\n",
            args.replace('"', "\\\"")
        ));
    }
    s
}

/// The `changed=` of `host`'s line in the last `PLAY RECAP` of the log at `log`.
pub fn recap_changed(log: &Path, host: &str) -> Result<usize, AnsibleError> {
    let text = std::fs::read(log).map_err(|error| AnsibleError::Read {
        log: log.to_path_buf(),
        error,
    })?;
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().collect();
    let Some(start) = lines.iter().rposition(|l| l.starts_with("PLAY RECAP")) else {
        return Err(AnsibleError::NoRecap {
            log: log.to_path_buf(),
        });
    };
    let line = lines[start + 1..]
        .iter()
        .find(|l| {
            let mut words = l.split_whitespace();
            words.next() == Some(host) && words.next() == Some(":")
        })
        .ok_or_else(|| AnsibleError::NoHost {
            log: log.to_path_buf(),
            host: host.to_string(),
        })?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("changed=")?.parse().ok())
        .ok_or_else(|| AnsibleError::NoChanged {
            log: log.to_path_buf(),
            host: host.to_string(),
            line: line.trim().to_string(),
        })
}

/// A playbook in an Ansible directory, with the extra vars it is given.
#[derive(Debug, Clone)]
pub struct Ansible {
    dir: PathBuf,
    playbook: String,
    extra_vars: serde_json::Value,
}

impl Ansible {
    /// `playbook` is taken from `dir`, where `ansible-playbook` starts. The extra
    /// vars are a JSON object; any other value is refused.
    pub fn new(
        dir: impl Into<PathBuf>,
        playbook: impl Into<String>,
        extra_vars: serde_json::Value,
    ) -> Result<Ansible, AnsibleError> {
        let playbook = playbook.into();
        if !extra_vars.is_object() {
            return Err(AnsibleError::ExtraVars {
                playbook,
                text: extra_vars.to_string(),
            });
        }
        Ok(Ansible {
            dir: dir.into(),
            playbook,
            extra_vars,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn playbook(&self) -> &str {
        &self.playbook
    }

    /// Runs the playbook on the case's machine from a case: [`Ansible::run_in`]
    /// with the case's directory and the machine's name.
    pub fn run(&self, cx: &Context<'_>, machine: &Machine) -> Result<AnsibleRun, AnsibleError> {
        self.run_in(cx.dir(), &cx.machine_name(), machine)
    }

    /// Runs the playbook on `machine`, named `host` in the inventory, its files
    /// in `case_dir`.
    pub fn run_in(
        &self,
        case_dir: &Path,
        host: &str,
        machine: &Machine,
    ) -> Result<AnsibleRun, AnsibleError> {
        let inventory = absolute(&case_dir.join("inventory.yml"));
        std::fs::write(&inventory, self::inventory(host, machine)).map_err(|error| {
            AnsibleError::Inventory {
                path: inventory.clone(),
                error,
            }
        })?;
        let (log, file) = claim(case_dir)?;
        let err = file.try_clone().map_err(|error| AnsibleError::Log {
            path: log.clone(),
            error,
        })?;
        let mut cmd = Command::new("ansible-playbook");
        cmd.arg("--inventory")
            .arg(&inventory)
            .arg(&self.playbook)
            .arg("--extra-vars")
            .arg(self.extra_vars.to_string())
            .current_dir(&self.dir)
            .env("ANSIBLE_ROLES_PATH", absolute(&self.dir).join("roles"))
            .stdin(Stdio::null())
            .stdout(file)
            .stderr(err);
        let mut child = cmd.spawn().map_err(|error| AnsibleError::Start {
            dir: self.dir.clone(),
            error,
        })?;
        // the parent's copies of the log close here
        drop(cmd);
        let status = child.wait().map_err(|error| AnsibleError::Wait {
            log: log.clone(),
            error,
        })?;
        let Some(code) = status.code() else {
            return Err(AnsibleError::Signal {
                signal: status.signal().unwrap_or(0),
                log,
            });
        };
        if code != 0 {
            return Err(AnsibleError::Exit {
                playbook: self.playbook.clone(),
                code,
                lines: failed_lines(&log),
                log,
            });
        }
        let changed = recap_changed(&log, host)?;
        Ok(AnsibleRun { log, changed })
    }
}

/// `p` from the working directory when it is relative, since
/// `ansible-playbook` starts in another one.
fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The first `ansible<N>.log` of `dir` that is not there, made new.
fn claim(dir: &Path) -> Result<(PathBuf, File), AnsibleError> {
    for n in 1.. {
        let log = dir.join(format!("ansible{n}.log"));
        match OpenOptions::new().write(true).create_new(true).open(&log) {
            Ok(f) => return Ok((log, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(AnsibleError::Log { path: log, error }),
        }
    }
    unreachable!("a log number is always free")
}

/// The last lines of the log that start with `fatal` or hold `FAILED`.
fn failed_lines(log: &Path) -> Vec<String> {
    let text = std::fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let hits: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("fatal") || l.contains("FAILED"))
        .collect();
    hits[hits.len().saturating_sub(FAILED_LINES)..]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

/// The result of an `ansible-playbook` run that exited 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnsibleRun {
    log: PathBuf,
    changed: usize,
}

impl AnsibleRun {
    /// `ansible<N>.log`: what it printed on stdout and stderr.
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// The `changed=` of the machine's line in the recap.
    pub fn changed(&self) -> usize {
        self.changed
    }
}

/// Why the Ansible side failed. Each displays as a sentence for a person,
/// naming the file to read.
#[derive(Debug)]
pub enum AnsibleError {
    /// The extra vars are not a JSON object.
    ExtraVars { playbook: String, text: String },
    /// The inventory could not be written.
    Inventory { path: PathBuf, error: io::Error },
    /// The log could not be made.
    Log { path: PathBuf, error: io::Error },
    /// `ansible-playbook` could not be started.
    Start { dir: PathBuf, error: io::Error },
    /// Waiting for it failed.
    Wait { log: PathBuf, error: io::Error },
    /// It was ended by a signal.
    Signal { signal: i32, log: PathBuf },
    /// It exited non-zero: the log's last `fatal` and `FAILED` lines.
    Exit {
        playbook: String,
        code: i32,
        log: PathBuf,
        lines: Vec<String>,
    },
    /// The log could not be read.
    Read { log: PathBuf, error: io::Error },
    /// The log has no `PLAY RECAP`.
    NoRecap { log: PathBuf },
    /// The recap has no line for the host.
    NoHost { log: PathBuf, host: String },
    /// The host's recap line has no `changed=<n>`.
    NoChanged {
        log: PathBuf,
        host: String,
        line: String,
    },
}

impl fmt::Display for AnsibleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnsibleError::ExtraVars { playbook, text } => write!(
                f,
                "the extra vars of {playbook} are not a JSON object: {text}"
            ),
            AnsibleError::Inventory { path, error } => {
                write!(f, "cannot write the inventory {}: {error}", path.display())
            }
            AnsibleError::Log { path, error } => {
                write!(f, "cannot create {}: {error}", path.display())
            }
            AnsibleError::Start { dir, error } => write!(
                f,
                "cannot start ansible-playbook (from PATH) in {}: {error}",
                dir.display()
            ),
            AnsibleError::Wait { log, error } => write!(
                f,
                "waiting for ansible-playbook (its log is {}): {error}",
                log.display()
            ),
            AnsibleError::Signal { signal, log } => write!(
                f,
                "ansible-playbook was ended by signal {signal}; its log is {}",
                log.display()
            ),
            AnsibleError::Exit {
                playbook,
                code,
                log,
                lines,
            } => {
                write!(
                    f,
                    "ansible-playbook {playbook} exited {code}; its log is {}",
                    log.display()
                )?;
                if !lines.is_empty() {
                    f.write_str(":")?;
                }
                for l in lines {
                    write!(f, "\n  {l}")?;
                }
                Ok(())
            }
            AnsibleError::Read { log, error } => {
                write!(f, "cannot read {}: {error}", log.display())
            }
            AnsibleError::NoRecap { log } => write!(f, "{} has no PLAY RECAP", log.display()),
            AnsibleError::NoHost { log, host } => write!(
                f,
                "{}: the PLAY RECAP has no line for {host}",
                log.display()
            ),
            AnsibleError::NoChanged { log, host, line } => write!(
                f,
                "{}: the PLAY RECAP line for {host} has no changed=<n>: {line:?}",
                log.display()
            ),
        }
    }
}

impl std::error::Error for AnsibleError {}
