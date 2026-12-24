//! Reaching a machine: the person's own `ssh`, found on PATH, run with the
//! provider's options in order and none of the harness's own.
//!
//! `run` is `ssh -T -o <option>... <dest> <cmd>`, the remote command one
//! argument. `run_script` sends a script on ssh's stdin to
//! `sudo -n sh -s -- <args>`. `put` sends a local file on ssh's stdin to a
//! root shell that leaves it at a path. `site_args` and `ansible_ssh_args`
//! give the same destination and options to a site binary and to Ansible.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};

use crate::provider::Machine;

/// How many lines of a failed [`Machine::put`]'s stderr its error carries.
const TAIL_LINES: usize = 10;

/// What the root shell of [`Machine::put`] runs, with the path as `$1` and
/// the mode as `$2`: its stdin goes to a new file beside the path, which gets
/// root's ownership and the mode and is then moved over the path. It holds no
/// single quote, since the command line wraps it in a pair.
const PUT_SCRIPT: &str = r#"if [ -d "$1" ]; then echo "$1 is a directory" >&2; exit 1; fi; t=$(mktemp -- "$1.putXXXXXX") || exit 1; if cat > "$t" && chown -- 0:0 "$t" && chmod -- "$2" "$t" && mv -f -- "$t" "$1"; then exit 0; fi; rm -f -- "$t"; exit 1"#;

/// The characters an argument of [`Machine::run_script`] and the path of
/// [`Machine::put`] may hold, and an ssh option may hold unquoted in
/// [`Machine::ansible_ssh_args`]: none of them is special to a shell.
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

    /// Puts the bytes of the file `local` at `remote` on the machine, owned
    /// by root (`0:0`), with `mode`. The bytes go on ssh's stdin, a piece at
    /// a time, and the remote command is
    /// `sudo -n sh -c '<script>' sh <remote> <mode>`, the mode in octal. The
    /// script writes its stdin to a new file beside `remote`, gives it the
    /// owner and the mode, and moves it over `remote`, so `remote` is never
    /// there half-written or at another mode, and a program that is running
    /// from it can be replaced. A relative `remote` is from the login's home
    /// directory.
    ///
    /// A `remote` that is empty or holds a character outside
    /// `[A-Za-z0-9._/:=@+,-]` is refused, and so is a `local` that cannot be
    /// opened or is a directory; ssh is then not started. A remote side that
    /// exits non-zero (ssh's own 255 among them) is an error that carries the
    /// end of its stderr. The far side cannot tell a connection that was cut
    /// from the file's end: that is an error here, and `remote` may then hold
    /// the part that arrived.
    pub fn put(&self, local: &Path, remote: &str, mode: u32) -> Result<(), MachineError> {
        if !plain(remote) {
            return Err(MachineError::RemotePath {
                dest: self.dest().to_string(),
                path: remote.to_string(),
            });
        }
        let local_error = |error| MachineError::Local {
            path: local.to_path_buf(),
            error,
        };
        let mut file = File::open(local).map_err(local_error)?;
        if file.metadata().map_err(local_error)?.is_dir() {
            return Err(local_error(io::ErrorKind::IsADirectory.into()));
        }
        let cmd = format!("sudo -n sh -c '{PUT_SCRIPT}' sh {remote} {mode:04o}");
        let mut child = self
            .ssh(&cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| self.start_error(error))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        // As in `run_script`, the bytes are written from their own thread
        // while this one reads stdout and stderr. The file is read a piece at
        // a time and is never whole in memory. `Err(Ok(e))` is a failed read
        // of the file, `Err(Err(e))` a failed write to ssh.
        let writer = std::thread::spawn(move || -> Result<(), Result<io::Error, io::Error>> {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = match file.read(&mut buf) {
                    Ok(0) => return Ok(()),
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(Ok(e)),
                };
                match stdin.write_all(&buf[..n]) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                    Err(e) => return Err(Err(e)),
                }
            }
        });
        let out = child.wait_with_output();
        let wrote = writer.join().expect("the stdin writer does not panic");
        let out = out.map_err(|error| self.io_error(error))?;
        match wrote {
            Ok(()) => {}
            Err(Ok(error)) => return Err(local_error(error)),
            Err(Err(error)) => return Err(self.io_error(error)),
        }
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        Err(MachineError::Put {
            dest: self.dest().to_string(),
            remote: remote.to_string(),
            status: out.status,
            tail: lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n"),
        })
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

/// Why a command did not reach a machine, or a file was not put on it. A
/// remote command of `run` or `run_script` that ran and failed is not one:
/// its status is in the returned [`Output`]. `put` returns no output, so its
/// remote side's failure is one.
#[derive(Debug)]
pub enum MachineError {
    /// `ssh` could not be started (none on PATH, say).
    Start { dest: String, error: io::Error },
    /// An argument of `run_script` the remote shell would split or read.
    Arg { dest: String, arg: String },
    /// A remote path of `put` the remote shell would split or read.
    RemotePath { dest: String, path: String },
    /// The local file of `put` could not be opened or read.
    Local { path: PathBuf, error: io::Error },
    /// Sending the script or the file, or reading ssh's output, failed.
    Io { dest: String, error: io::Error },
    /// The remote side of `put` exited non-zero; `tail` is the end of its
    /// stderr.
    Put {
        dest: String,
        remote: String,
        status: ExitStatus,
        tail: String,
    },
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
            MachineError::RemotePath { dest, path } => write!(
                f,
                "remote path {path:?} for {dest} is refused: it must be non-empty and hold only A-Z a-z 0-9 . _ / : = @ + , -"
            ),
            MachineError::Local { path, error } => {
                write!(f, "cannot read {}: {error}", path.display())
            }
            MachineError::Io { dest, error } => write!(f, "ssh to {dest}: {error}"),
            MachineError::Put {
                dest,
                remote,
                status,
                tail,
            } => {
                write!(f, "putting a file at {remote} on {dest} failed ({status})")?;
                if tail.is_empty() {
                    write!(f, "; it wrote nothing to stderr")
                } else {
                    write!(f, "; the end of its stderr:")?;
                    for l in tail.lines() {
                        write!(f, "\n  {l}")?;
                    }
                    Ok(())
                }
            }
        }
    }
}

impl std::error::Error for MachineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MachineError::Start { error, .. }
            | MachineError::Local { error, .. }
            | MachineError::Io { error, .. } => Some(error),
            MachineError::Arg { .. }
            | MachineError::RemotePath { .. }
            | MachineError::Put { .. } => None,
        }
    }
}
