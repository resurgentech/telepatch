//! Reaching a machine: the person's own `ssh`, found on PATH, run with the
//! provider's options in order and none of the harness's own.
//!
//! `run` is `ssh -T -o <option>... <dest> <cmd>`, the remote command one
//! argument. `run_script` sends a script on ssh's stdin to
//! `sudo -n sh -s -- <args>`. `site_args` and `ansible_ssh_args` give the
//! same destination and options to a site binary and to Ansible.

use std::fmt;
use std::io::{self, Write};
use std::process::{Command, Output, Stdio};

use crate::provider::Machine;

/// The characters an argument of [`Machine::run_script`] may hold, and an ssh
/// option may hold unquoted in [`Machine::ansible_ssh_args`]: none of them is
/// special to a shell.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/:=@+,-".contains(c))
}

impl Machine {
    /// Runs `cmd` on the machine: `ssh -T -o <option>... <dest> <cmd>`, with
    /// stdin from `/dev/null`. The remote shell reads `cmd`. A non-zero exit
    /// is in the returned status; an ssh that cannot be started is an error.
    pub fn run(&self, cmd: &str) -> Result<Output, MachineError> {
        self.ssh(cmd)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| self.start_error(error))
    }

    /// Runs `script` on the machine as root: its bytes go to ssh's stdin and
    /// the remote command is `sudo -n sh -s -- <args>`, the args joined with
    /// spaces. An argument that is empty or holds a character outside
    /// `[A-Za-z0-9._/:=@+,-]` is refused, since the remote shell would split
    /// or read it; ssh is then not started.
    pub fn run_script(&self, script: &[u8], args: &[&str]) -> Result<Output, MachineError> {
        let mut cmd = String::from("sudo -n sh -s --");
        for a in args {
            if !plain(a) {
                return Err(MachineError::Arg {
                    dest: self.dest().to_string(),
                    arg: a.to_string(),
                });
            }
            cmd.push(' ');
            cmd.push_str(a);
        }
        let mut child = self
            .ssh(&cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| self.start_error(error))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let script = script.to_vec();
        // The script is written from its own thread while this one reads
        // stdout and stderr, so a long script and a long answer cannot block
        // each other. A remote side that stops reading early closes the pipe;
        // its exit status says what happened.
        let writer = std::thread::spawn(move || match stdin.write_all(&script) {
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e),
            _ => Ok(()),
        });
        let out = child.wait_with_output();
        let wrote = writer.join().expect("the stdin writer does not panic");
        let out = out.map_err(|error| self.io_error(error))?;
        wrote.map_err(|error| self.io_error(error))?;
        Ok(out)
    }

    /// The arguments of a site binary's `run` that reach this machine:
    /// `--host <dest>`, then `--ssh-option <option>` for each option in order.
    pub fn site_args(&self) -> Vec<String> {
        let mut v = vec!["--host".to_string(), self.dest().to_string()];
        for o in self.ssh_options() {
            v.push("--ssh-option".to_string());
            v.push(o.clone());
        }
        v
    }

    /// The options as the text of Ansible's `ansible_ssh_common_args`, which
    /// Ansible splits as a shell would: `-o Key=Value` each, separated by one
    /// space, a value with a character outside `[A-Za-z0-9._/:=@+,-]` in double
    /// quotes. [`Machine::new`] admits no double quote, backslash or control
    /// character, so the quotes always hold the option whole.
    pub fn ansible_ssh_args(&self) -> String {
        let parts: Vec<String> = self
            .ssh_options()
            .iter()
            .map(|o| {
                if plain(o) {
                    format!("-o {o}")
                } else {
                    format!("-o \"{o}\"")
                }
            })
            .collect();
        parts.join(" ")
    }

    /// `ssh -T -o <option>... <dest> <remote>`. Nothing else is added.
    fn ssh(&self, remote: &str) -> Command {
        let mut c = Command::new("ssh");
        c.arg("-T");
        for o in self.ssh_options() {
            c.arg("-o").arg(o);
        }
        c.arg(self.dest()).arg(remote);
        c
    }

    fn start_error(&self, error: io::Error) -> MachineError {
        MachineError::Start {
            dest: self.dest().to_string(),
            error,
        }
    }

    fn io_error(&self, error: io::Error) -> MachineError {
        MachineError::Io {
            dest: self.dest().to_string(),
            error,
        }
    }
}

/// Why a command did not reach a machine. A remote command that ran and
/// failed is not one: its status is in the returned [`Output`].
#[derive(Debug)]
pub enum MachineError {
    /// `ssh` could not be started (none on PATH, say).
    Start { dest: String, error: io::Error },
    /// An argument of `run_script` the remote shell would split or read.
    Arg { dest: String, arg: String },
    /// Sending the script, or reading ssh's output, failed.
    Io { dest: String, error: io::Error },
}

impl fmt::Display for MachineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MachineError::Start { dest, error } => {
                write!(f, "cannot start ssh (from PATH) to reach {dest}: {error}")
            }
            MachineError::Arg { dest, arg } => write!(
                f,
                "script argument {arg:?} for {dest} is refused: it must be non-empty and hold only A-Z a-z 0-9 . _ / : = @ + , -"
            ),
            MachineError::Io { dest, error } => write!(f, "ssh to {dest}: {error}"),
        }
    }
}

impl std::error::Error for MachineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MachineError::Start { error, .. } | MachineError::Io { error, .. } => Some(error),
            MachineError::Arg { .. } => None,
        }
    }
}
