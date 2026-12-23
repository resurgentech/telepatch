//! `tp capture`: what a machine holds, taken over ssh.
//!
//! A port is proved by capturing what the Ansible machine and the telepatch
//! machine hold and comparing the two with `tp compare`. The capture is a
//! POSIX sh script that runs on the target as root. `tp` carries it
//! ([`IMAGE_STATE_SH`]) and sends it on the stdin of the person's own `ssh`:
//! nothing is installed on the target and `tp` adds no ssh option.
//!
//! [`capture`] is the whole command: it runs `ssh` twice (the state, then the
//! versions), checks both outputs, and only then writes
//! `<out>/<side>.state` and `<out>/<side>.versions`, the layout `tp compare`
//! reads. It prints nothing and reads no terminal.

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::compare::{ANSIBLE_STATE, ANSIBLE_VERSIONS, TELEPATCH_STATE, TELEPATCH_VERSIONS};

/// The capture script, sent to the target on ssh's stdin. A copy of
/// `scripts/harness/image-state.sh`, byte for byte.
pub const IMAGE_STATE_SH: &str = include_str!("image-state.sh");

/// The line every capture, state or versions, has: the first section's header.
pub const PACKAGES_HEADER: &str = "== packages ==";

/// Which machine of a port's proof is captured; it names the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// The machine Ansible ran on.
    Ansible,
    /// The machine the port ran on.
    Telepatch,
}

impl Side {
    /// The state capture's file name in the capture directory.
    pub fn state_file(self) -> &'static str {
        match self {
            Side::Ansible => ANSIBLE_STATE,
            Side::Telepatch => TELEPATCH_STATE,
        }
    }

    /// The versions capture's file name in the capture directory.
    pub fn versions_file(self) -> &'static str {
        match self {
            Side::Ansible => ANSIBLE_VERSIONS,
            Side::Telepatch => TELEPATCH_VERSIONS,
        }
    }
}

impl std::str::FromStr for Side {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ansible" => Ok(Side::Ansible),
            "telepatch" => Ok(Side::Telepatch),
            _ => Err(format!("side {s:?} is not ansible or telepatch")),
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Side::Ansible => "ansible",
            Side::Telepatch => "telepatch",
        })
    }
}

/// What `tp capture` is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureRequest {
    /// The ssh destination, as ssh takes it (`[user@]host` or a config alias).
    pub host: String,
    /// `Key=Value` options, each handed to ssh as `-o`, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_options: Vec<String>,
    /// Users whose account sections the state capture adds (`--users`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<String>,
    pub side: Side,
    /// The capture directory; made when missing.
    pub out: PathBuf,
}

/// What `tp capture` answers: the two files it wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureReport {
    pub side: Side,
    /// `<out>/<side>.state`.
    pub state: PathBuf,
    pub state_lines: usize,
    /// `<out>/<side>.versions`.
    pub versions: PathBuf,
    pub versions_lines: usize,
}

impl CaptureReport {
    /// The text face: one line per file written.
    pub fn to_text(&self) -> String {
        format!(
            "captured {} ({} lines)\ncaptured {} ({} lines)\n",
            self.state.display(),
            self.state_lines,
            self.versions.display(),
            self.versions_lines
        )
    }

    /// The JSON face: the report as one object on one line.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a report serializes")
    }
}

/// Which of the two captures a failure is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Which {
    State,
    Versions,
}

impl fmt::Display for Which {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Which::State => "state",
            Which::Versions => "versions",
        })
    }
}

/// Why nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// A request that is refused before ssh runs: exit 2.
    Usage(String),
    /// `ssh` could not be started, or exited non-zero: exit 1.
    Ssh {
        which: Which,
        /// The exit status as ssh's wait reports it, or why it did not start.
        status: String,
        /// The end of what ssh wrote on stderr.
        stderr: String,
    },
    /// The output has no `== packages ==` line: exit 1.
    NotACapture { which: Which, output: String },
    /// A file of the capture directory could not be written: exit 1.
    Write { path: PathBuf, message: String },
}

impl CaptureError {
    /// 2 for a refused request, 1 otherwise.
    pub fn exit_code(&self) -> u8 {
        match self {
            CaptureError::Usage(_) => 2,
            _ => 1,
        }
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Usage(m) => f.write_str(m),
            CaptureError::Ssh {
                which,
                status,
                stderr,
            } => {
                write!(f, "the {which} capture failed: ssh {status}")?;
                if !stderr.is_empty() {
                    write!(f, "\n{stderr}")?;
                }
                Ok(())
            }
            CaptureError::NotACapture { which, output } => {
                write!(
                    f,
                    "the {which} capture has no '{PACKAGES_HEADER}' line; nothing written"
                )?;
                if !output.is_empty() {
                    write!(f, "\n{output}")?;
                }
                Ok(())
            }
            CaptureError::Write { path, message } => write!(f, "{}: {message}", path.display()),
        }
    }
}

impl std::error::Error for CaptureError {}

/// Checks the request: each ssh option `Key=Value` with a key of letters
/// and digits, each user a plain name (it goes into the remote command,
/// which the remote shell parses), a destination that is not an option.
pub fn check(req: &CaptureRequest) -> Result<(), CaptureError> {
    if req.host.is_empty() || req.host.starts_with('-') {
        return Err(CaptureError::Usage(format!(
            "--host {:?} is not an ssh destination",
            req.host
        )));
    }
    for o in &req.ssh_options {
        let ok = o
            .split_once('=')
            .is_some_and(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric()));
        if !ok {
            return Err(CaptureError::Usage(format!(
                "--ssh-option {o:?} is not Key=Value"
            )));
        }
    }
    for u in &req.users {
        let ok = !u.is_empty()
            && !u.starts_with('-')
            && u.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.');
        if !ok {
            return Err(CaptureError::Usage(format!(
                "--users member {u:?} is not a plain user name ([A-Za-z0-9._-], not starting with -)"
            )));
        }
    }
    Ok(())
}

/// The remote command: the script on stdin as root, with its arguments.
pub fn remote_command(script_args: &[String]) -> String {
    let mut s = "sudo -n sh -s --".to_string();
    for a in script_args {
        s.push(' ');
        s.push_str(a);
    }
    s
}

/// The arguments of the two captures: the state (with `--users` when
/// there are users), then the versions (never with `--users`).
pub fn script_args(req: &CaptureRequest) -> [(Which, Vec<String>); 2] {
    let state = if req.users.is_empty() {
        Vec::new()
    } else {
        vec!["--users".to_string(), req.users.join(",")]
    };
    [
        (Which::State, state),
        (Which::Versions, vec!["--versions".to_string()]),
    ]
}

/// The argv after `ssh`: `-T`, `-o <option>` for each option in order,
/// the destination, the remote command. Nothing else.
pub fn ssh_argv(req: &CaptureRequest, script_args: &[String]) -> Vec<String> {
    let mut v = vec!["-T".to_string()];
    for o in &req.ssh_options {
        v.push("-o".to_string());
        v.push(o.clone());
    }
    v.push(req.host.clone());
    v.push(remote_command(script_args));
    v
}

/// Takes the capture: both ssh runs, both checks, then both files. On any
/// failure no file is written and an earlier capture in `out` is left as
/// it was. Prints nothing.
pub fn capture(req: &CaptureRequest) -> Result<CaptureReport, CaptureError> {
    check(req)?;
    let mut outputs = Vec::with_capacity(2);
    for (which, args) in script_args(req) {
        let out = run_ssh(which, &ssh_argv(req, &args))?;
        if !has_packages_line(&out) {
            return Err(CaptureError::NotACapture {
                which,
                output: tail(&out),
            });
        }
        outputs.push(out);
    }
    let state = req.out.join(req.side.state_file());
    let versions = req.out.join(req.side.versions_file());
    std::fs::create_dir_all(&req.out).map_err(|e| CaptureError::Write {
        path: req.out.clone(),
        message: e.to_string(),
    })?;
    write_files(&[(&state, &outputs[0]), (&versions, &outputs[1])])?;
    Ok(CaptureReport {
        side: req.side,
        state_lines: line_count(&outputs[0]),
        state,
        versions_lines: line_count(&outputs[1]),
        versions,
    })
}

/// Runs `ssh <argv>` with the script on stdin; its stdout on success.
fn run_ssh(which: Which, argv: &[String]) -> Result<Vec<u8>, CaptureError> {
    let failed = |status: String, stderr: &[u8]| CaptureError::Ssh {
        which,
        status,
        stderr: tail(stderr),
    };
    let mut child = Command::new("ssh")
        .args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(format!("did not start: {e}"), b""))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // Written from a thread so a full stdout pipe cannot stall the write. A
    // write error (ssh gone before reading it all) shows as ssh's exit.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(IMAGE_STATE_SH.as_bytes());
    });
    let out = child
        .wait_with_output()
        .map_err(|e| failed(format!("could not be waited for: {e}"), b""))?;
    let _ = writer.join();
    if !out.status.success() {
        return Err(failed(out.status.to_string(), &out.stderr));
    }
    Ok(out.stdout)
}

fn has_packages_line(out: &[u8]) -> bool {
    out.split(|&b| b == b'\n')
        .any(|l| l == PACKAGES_HEADER.as_bytes())
}

fn line_count(out: &[u8]) -> usize {
    let n = out.iter().filter(|&&b| b == b'\n').count();
    if out.last().is_some_and(|&b| b != b'\n') {
        n + 1
    } else {
        n
    }
}

/// The last lines of an output, for a message.
fn tail(out: &[u8]) -> String {
    let text = String::from_utf8_lossy(out);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

/// Each file is written to a temporary name beside it, then every one is
/// renamed into place; a failure removes the temporary files.
fn write_files(files: &[(&PathBuf, &Vec<u8>)]) -> Result<(), CaptureError> {
    let tmp_of = |p: &Path| {
        let name = p.file_name().expect("a file name").to_string_lossy();
        p.with_file_name(format!(".{name}.tmp-{}", std::process::id()))
    };
    let mut written = Vec::new();
    for (path, bytes) in files {
        let tmp = tmp_of(path);
        if let Err(e) = std::fs::write(&tmp, bytes) {
            let _ = std::fs::remove_file(&tmp);
            for t in &written {
                let _ = std::fs::remove_file(t);
            }
            return Err(CaptureError::Write {
                path: tmp,
                message: e.to_string(),
            });
        }
        written.push(tmp);
    }
    for ((path, _), tmp) in files.iter().zip(&written) {
        if let Err(e) = std::fs::rename(tmp, path) {
            for t in &written {
                let _ = std::fs::remove_file(t);
            }
            return Err(CaptureError::Write {
                path: (*path).clone(),
                message: e.to_string(),
            });
        }
    }
    Ok(())
}
