//! The two providers: where they are, how they are called, and what their
//! answers are read into.
//!
//! A machine comes from `tests/machine-provider` and a Docker daemon from
//! `tests/docker-provider`, both under the directory the runner was started
//! in. [`Providers`] resolves the two paths once, to absolute paths, and
//! hands them on to every process the harness starts as
//! `TP_MACHINE_PROVIDER` and `TP_DOCKER_PROVIDER`; a runner that finds them set
//! uses them and does not look again.
//!
//! A provider is an executable file, started directly with stdin from
//! `/dev/null`. Exit 0 is success. All of its stderr is appended to
//! `<dir>/provider.log`, and a failed call's error carries the end of it.
//! `up` prints one JSON object and nothing else; an unknown field, a missing
//! field or any other output is refused. `up` returns when the machine is
//! ready: the harness does not wait for it.
//!
//! The contract's text is one file for each provider, compiled in as
//! [`MACHINE_DEFINITION`] and [`DOCKER_DEFINITION`]. At `check` a provider
//! may print the hash of the one it was built for
//! ([`machine_definition_hash`], [`docker_definition_hash`]): the harness's
//! hash passes, another hash fails the case before any `up`, and a provider
//! that prints nothing is not compared.
//!
//! `up` and `down` are reached through [`crate::Cleanup`], which records a
//! name before its `up` and takes it down on every exit. Each call runs in a
//! process group of its own, and the harness waits for the process to exit,
//! not for its stdout to close.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::net::Ipv4Addr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The variable that hands the machine provider's path to a started process.
pub const MACHINE_PROVIDER_ENV: &str = "TP_MACHINE_PROVIDER";
/// The variable that hands the Docker provider's path to a started process.
pub const DOCKER_PROVIDER_ENV: &str = "TP_DOCKER_PROVIDER";

/// The machine provider's definition: the text of its contract. Its lines
/// are the provider's name, each call with its flags in the order the harness
/// passes them, what `check` and `up` print, the rules the harness refuses
/// on, when `up` returns, and what `down` does when nothing is left.
pub const MACHINE_DEFINITION: &str = include_str!("../machine-provider.definition");
/// The Docker provider's definition, with the same lines for its own calls.
pub const DOCKER_DEFINITION: &str = include_str!("../docker-provider.definition");

/// The hash of [`MACHINE_DEFINITION`]: the SHA-256 of its bytes, as 64
/// lowercase hex digits. A machine provider built for this contract may
/// print it at `check`.
pub fn machine_definition_hash() -> String {
    definition_hash(MACHINE_DEFINITION)
}

/// The hash of [`DOCKER_DEFINITION`]: the SHA-256 of its bytes, as 64
/// lowercase hex digits. A Docker provider built for this contract may print
/// it at `check`.
pub fn docker_definition_hash() -> String {
    definition_hash(DOCKER_DEFINITION)
}

fn definition_hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

const MACHINE_PROVIDER_PATH: &str = "tests/machine-provider";
const DOCKER_PROVIDER_PATH: &str = "tests/docker-provider";
const PROVIDER_LOG: &str = "provider.log";
/// A failed call's error carries at most this many of the last stderr lines,
const TAIL_LINES: usize = 10;
/// read from at most this many of the last bytes.
const TAIL_BYTES: u64 = 4096;
/// A refused answer is quoted up to this many characters.
const QUOTE_CHARS: usize = 2000;

/// The two providers' absolute paths, resolved once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Providers {
    machine: PathBuf,
    docker: PathBuf,
}

impl Providers {
    /// The paths from the directory the runner was started in (absolute) and
    /// the values of `TP_MACHINE_PROVIDER` and `TP_DOCKER_PROVIDER`. A value that
    /// is set wins for its own path; an absolute one is used as it is, a
    /// relative one is taken from `start`. An empty value counts as unset. No
    /// file is looked at: a missing provider is found when it is called.
    pub fn resolve(
        start: &Path,
        machine_env: Option<&OsStr>,
        docker_env: Option<&OsStr>,
    ) -> Providers {
        let pick = |v: Option<&OsStr>, default: &str| match v.filter(|v| !v.is_empty()) {
            Some(v) => start.join(v),
            None => start.join(default),
        };
        Providers {
            machine: pick(machine_env, MACHINE_PROVIDER_PATH),
            docker: pick(docker_env, DOCKER_PROVIDER_PATH),
        }
    }

    /// [`Providers::resolve`] with this process's working directory and
    /// environment.
    pub fn from_env() -> io::Result<Providers> {
        let start = std::env::current_dir()?;
        Ok(Providers::resolve(
            &start,
            std::env::var_os(MACHINE_PROVIDER_ENV).as_deref(),
            std::env::var_os(DOCKER_PROVIDER_ENV).as_deref(),
        ))
    }

    pub fn machine_path(&self) -> &Path {
        &self.machine
    }

    pub fn docker_path(&self) -> &Path {
        &self.docker
    }

    fn path(&self, kind: ProviderKind) -> &PathBuf {
        match kind {
            ProviderKind::Machine => &self.machine,
            ProviderKind::Docker => &self.docker,
        }
    }

    /// Sets both variables on `cmd`, whether or not a file is at either path.
    pub fn set_env<'c>(&self, cmd: &'c mut Command) -> &'c mut Command {
        cmd.env(MACHINE_PROVIDER_ENV, &self.machine)
            .env(DOCKER_PROVIDER_ENV, &self.docker)
    }

    pub fn machine(&self) -> MachineProvider {
        MachineProvider {
            providers: self.clone(),
        }
    }

    pub fn docker(&self) -> DockerProvider {
        DockerProvider {
            providers: self.clone(),
        }
    }
}

/// The machine provider. Each call's stderr is appended to
/// `<dir>/provider.log` of the directory it is given.
#[derive(Debug, Clone)]
pub struct MachineProvider {
    providers: Providers,
}

impl MachineProvider {
    pub fn path(&self) -> &Path {
        &self.providers.machine
    }

    /// Whether a file is at the path.
    pub fn is_present(&self) -> bool {
        self.path().is_file()
    }

    /// `check`. Exit 0 says the provider is ready, and what it printed is
    /// then read: nothing, or the hash of [`MACHINE_DEFINITION`], passes;
    /// another hash, or anything else, is an error.
    pub fn check(&self, log_dir: &Path) -> Result<(), ProviderError> {
        check(&self.providers, ProviderKind::Machine, log_dir)
    }

    /// Refuses a name, memory or disk the provider is not to be called with.
    pub(crate) fn check_request(
        name: &str,
        memory_gib: u32,
        disk_gib: Option<u32>,
    ) -> Result<(), ProviderError> {
        check_name(ProviderKind::Machine, name)?;
        if memory_gib == 0 || disk_gib == Some(0) {
            return Err(ProviderError::Request {
                provider: ProviderKind::Machine,
                why: format!(
                    "machine {name}: memory and disk are whole GiB, at least 1 (memory {memory_gib}, disk {})",
                    disk_gib.map_or("not given".to_string(), |d| d.to_string())
                ),
            });
        }
        Ok(())
    }

    /// `up --name <name> --memory-gib <n> [--disk-gib <n>] --out <out>`, and the
    /// machine its answer names. The name, memory and disk are checked before
    /// the provider is called. A signal reaches the running call through
    /// `running`.
    pub(crate) fn up(
        &self,
        name: &str,
        memory_gib: u32,
        disk_gib: Option<u32>,
        out: &Path,
        running: &Running,
    ) -> Result<Machine, ProviderError> {
        MachineProvider::check_request(name, memory_gib, disk_gib)?;
        let args = MachineCall::Up {
            name,
            memory_gib,
            disk_gib,
            out,
        }
        .args();
        let text = self.call(&args, out, running)?;
        Machine::read(&text)
            .map_err(|why| answer_error(ProviderKind::Machine, self.path(), &args, why, &text))
    }

    /// `down --name <name>`.
    pub(crate) fn down(&self, name: &str, log_dir: &Path) -> Result<(), ProviderError> {
        check_name(ProviderKind::Machine, name)?;
        self.call(
            &MachineCall::Down { name }.args(),
            log_dir,
            &Running::default(),
        )
        .map(drop)
    }

    fn call(
        &self,
        args: &[OsString],
        log_dir: &Path,
        running: &Running,
    ) -> Result<String, ProviderError> {
        call(
            &self.providers,
            ProviderKind::Machine,
            args,
            log_dir,
            running,
        )
    }
}

/// The Docker provider. Each call's stderr is appended to
/// `<dir>/provider.log` of the directory it is given.
#[derive(Debug, Clone)]
pub struct DockerProvider {
    providers: Providers,
}

impl DockerProvider {
    pub fn path(&self) -> &Path {
        &self.providers.docker
    }

    /// Whether a file is at the path.
    pub fn is_present(&self) -> bool {
        self.path().is_file()
    }

    /// `check`. Exit 0 says the provider is ready, and what it printed is
    /// then read: nothing, or the hash of [`DOCKER_DEFINITION`], passes;
    /// another hash, or anything else, is an error.
    pub fn check(&self, log_dir: &Path) -> Result<(), ProviderError> {
        check(&self.providers, ProviderKind::Docker, log_dir)
    }

    /// Refuses a name the provider is not to be called with.
    pub(crate) fn check_request(name: &str) -> Result<(), ProviderError> {
        check_name(ProviderKind::Docker, name)
    }

    /// `up --name <name> --out <out>`, and the endpoint its answer names. The
    /// name is checked before the provider is called. A signal reaches the
    /// running call through `running`.
    pub(crate) fn up(
        &self,
        name: &str,
        out: &Path,
        running: &Running,
    ) -> Result<DockerEndpoint, ProviderError> {
        DockerProvider::check_request(name)?;
        let args = DockerCall::Up { name, out }.args();
        let text = self.call(&args, out, running)?;
        DockerEndpoint::read(&text)
            .map_err(|why| answer_error(ProviderKind::Docker, self.path(), &args, why, &text))
    }

    /// `down --name <name>`.
    pub(crate) fn down(&self, name: &str, log_dir: &Path) -> Result<(), ProviderError> {
        check_name(ProviderKind::Docker, name)?;
        self.call(
            &DockerCall::Down { name }.args(),
            log_dir,
            &Running::default(),
        )
        .map(drop)
    }

    fn call(
        &self,
        args: &[OsString],
        log_dir: &Path,
        running: &Running,
    ) -> Result<String, ProviderError> {
        call(
            &self.providers,
            ProviderKind::Docker,
            args,
            log_dir,
            running,
        )
    }
}

/// The words of the calls and their flags. Each is spelled here and nowhere
/// else: [`MachineCall::args`] and [`DockerCall::args`] build every argument
/// list from them.
const CHECK: &str = "check";
const UP: &str = "up";
const DOWN: &str = "down";
const NAME_FLAG: &str = "--name";
const MEMORY_GIB_FLAG: &str = "--memory-gib";
const DISK_GIB_FLAG: &str = "--disk-gib";
const OUT_FLAG: &str = "--out";

/// A call of the machine provider, with what the harness passes.
#[derive(Debug, Clone, Copy)]
enum MachineCall<'a> {
    Check,
    Up {
        name: &'a str,
        memory_gib: u32,
        disk_gib: Option<u32>,
        out: &'a Path,
    },
    Down {
        name: &'a str,
    },
}

impl MachineCall<'_> {
    /// The call's arguments: the one place the machine provider's are built.
    /// The calls of `machine-provider.definition` are these, and a test holds
    /// the two together.
    fn args(self) -> Vec<OsString> {
        match self {
            MachineCall::Check => vec![CHECK.into()],
            MachineCall::Up {
                name,
                memory_gib,
                disk_gib,
                out,
            } => {
                let mut args: Vec<OsString> = vec![
                    UP.into(),
                    NAME_FLAG.into(),
                    name.into(),
                    MEMORY_GIB_FLAG.into(),
                    memory_gib.to_string().into(),
                ];
                if let Some(d) = disk_gib {
                    args.push(DISK_GIB_FLAG.into());
                    args.push(d.to_string().into());
                }
                args.push(OUT_FLAG.into());
                args.push(out.into());
                args
            }
            MachineCall::Down { name } => vec![DOWN.into(), NAME_FLAG.into(), name.into()],
        }
    }
}

/// A call of the Docker provider, with what the harness passes.
#[derive(Debug, Clone, Copy)]
enum DockerCall<'a> {
    Check,
    Up { name: &'a str, out: &'a Path },
    Down { name: &'a str },
}

impl DockerCall<'_> {
    /// The call's arguments: the one place the Docker provider's are built.
    /// The calls of `docker-provider.definition` are these, and a test holds
    /// the two together.
    fn args(self) -> Vec<OsString> {
        match self {
            DockerCall::Check => vec![CHECK.into()],
            DockerCall::Up { name, out } => vec![
                UP.into(),
                NAME_FLAG.into(),
                name.into(),
                OUT_FLAG.into(),
                out.into(),
            ],
            DockerCall::Down { name } => vec![DOWN.into(), NAME_FLAG.into(), name.into()],
        }
    }
}

/// A machine as its provider's `up` named it: the ssh destination
/// (`user@host`) and the ssh options (`Key=Value`), in order. The harness adds
/// no option of its own.
///
/// It is the machine provider's answer. `serde_json` prints it as the one
/// JSON object `up` prints, and the harness reads `up`'s stdout into it. A
/// value built with [`Machine::new`] or read with `serde` went through the
/// rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "MachineAnswer")]
pub struct Machine {
    dest: String,
    ssh_options: Vec<String>,
}

impl Machine {
    /// A destination is `user@host`: one `@`, neither side empty, no
    /// whitespace or control character, not starting with `-`. An option is
    /// `Key=Value`: the key a letter then letters and digits, the value not
    /// empty and with no double quote, backslash or control character.
    pub fn new(dest: impl Into<String>, ssh_options: Vec<String>) -> Result<Machine, String> {
        let dest = dest.into();
        let bad_char = |c: char| c.is_whitespace() || c.is_control();
        let dest_ok = !dest.starts_with('-')
            && !dest.chars().any(bad_char)
            && dest
                .split_once('@')
                .is_some_and(|(u, h)| !u.is_empty() && !h.is_empty() && !h.contains('@'));
        if !dest_ok {
            return Err(format!(
                "dest {dest:?} is not user@host (one @, no space or control character, not starting with -)"
            ));
        }
        for o in &ssh_options {
            let ok = o.split_once('=').is_some_and(|(k, v)| {
                k.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                    && k.chars().all(|c| c.is_ascii_alphanumeric())
                    && !v.is_empty()
                    && !v.chars().any(|c| c == '"' || c == '\\' || c.is_control())
            });
            if !ok {
                return Err(format!(
                    "ssh option {o:?} is not Key=Value with no double quote, backslash or control character in the value"
                ));
            }
        }
        Ok(Machine { dest, ssh_options })
    }

    pub fn dest(&self) -> &str {
        &self.dest
    }

    pub fn ssh_options(&self) -> &[String] {
        &self.ssh_options
    }

    /// The machine `text` names, `up`'s stdout: one JSON object and nothing
    /// else, with these fields and no other, then the rules of
    /// [`Machine::new`]. Why it is refused, otherwise.
    fn read(text: &str) -> Result<Machine, String> {
        let answer: MachineAnswer = serde_json::from_str(text).map_err(|e| e.to_string())?;
        Machine::try_from(answer)
    }
}

impl TryFrom<MachineAnswer> for Machine {
    type Error = String;

    fn try_from(a: MachineAnswer) -> Result<Machine, String> {
        Machine::new(a.dest, a.ssh_options)
    }
}

/// A range of TCP ports, each with the same number at both ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Ports {
    pub first: u16,
    pub last: u16,
}

/// A Docker daemon as its provider's `up` named it: the `DOCKER_HOST` that
/// reaches it, the address a container publishes on, the address this
/// machine connects to, and the ports a test may publish.
///
/// It is the Docker provider's answer. `serde_json` prints it as the one JSON
/// object `up` prints, and the harness reads `up`'s stdout into it. A value
/// built with [`DockerEndpoint::new`] or read with `serde` went through the
/// rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "DockerAnswer")]
pub struct DockerEndpoint {
    docker_host: String,
    publish_addr: Ipv4Addr,
    connect_addr: Ipv4Addr,
    ports: Ports,
}

impl DockerEndpoint {
    /// `docker_host` is not empty; neither address is unspecified
    /// (`0.0.0.0`); the ports are 1024 to 65535, first not above last.
    pub fn new(
        docker_host: impl Into<String>,
        publish_addr: Ipv4Addr,
        connect_addr: Ipv4Addr,
        ports: Ports,
    ) -> Result<DockerEndpoint, String> {
        let docker_host = docker_host.into();
        if docker_host.is_empty() {
            return Err("docker_host is empty".into());
        }
        for (field, a) in [
            ("publish_addr", publish_addr),
            ("connect_addr", connect_addr),
        ] {
            if a.is_unspecified() {
                return Err(format!("{field} {a} is the unspecified address"));
            }
        }
        if ports.first < 1024 || ports.first > ports.last {
            return Err(format!(
                "ports {}-{} are not first-last, 1024-65535, first <= last",
                ports.first, ports.last
            ));
        }
        Ok(DockerEndpoint {
            docker_host,
            publish_addr,
            connect_addr,
            ports,
        })
    }

    pub fn docker_host(&self) -> &str {
        &self.docker_host
    }

    pub fn publish_addr(&self) -> Ipv4Addr {
        self.publish_addr
    }

    pub fn connect_addr(&self) -> Ipv4Addr {
        self.connect_addr
    }

    pub fn ports(&self) -> Ports {
        self.ports
    }

    /// The endpoint `text` names, `up`'s stdout: one JSON object and nothing
    /// else, with these fields and no other, each address IPv4, then the
    /// rules of [`DockerEndpoint::new`]. Why it is refused, otherwise.
    fn read(text: &str) -> Result<DockerEndpoint, String> {
        let answer: DockerAnswer = serde_json::from_str(text).map_err(|e| e.to_string())?;
        DockerEndpoint::try_from(answer)
    }
}

impl TryFrom<DockerAnswer> for DockerEndpoint {
    type Error = String;

    fn try_from(a: DockerAnswer) -> Result<DockerEndpoint, String> {
        let addr = |field: &str, v: &str| match v.parse::<Ipv4Addr>() {
            Ok(a) => Ok(a),
            Err(_) => Err(format!("{field} {v:?} is not an IPv4 address")),
        };
        let publish = addr("publish_addr", &a.publish_addr)?;
        let connect = addr("connect_addr", &a.connect_addr)?;
        DockerEndpoint::new(
            a.docker_host,
            publish,
            connect,
            Ports {
                first: a.ports.first,
                last: a.ports.last,
            },
        )
    }
}

/// What the harness reads `up`'s stdout into before the rules: the fields of
/// [`Machine`] as JSON has them, and no other field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineAnswer {
    dest: String,
    ssh_options: Vec<String>,
}

/// The fields of [`DockerEndpoint`] as JSON has them, each address a string,
/// and no other field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DockerAnswer {
    docker_host: String,
    publish_addr: String,
    connect_addr: String,
    ports: PortsAnswer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PortsAnswer {
    first: u16,
    last: u16,
}

/// Which of the two providers an error is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    Machine,
    Docker,
}

impl ProviderKind {
    /// The hash of this provider's definition.
    fn definition_hash(self) -> String {
        match self {
            ProviderKind::Machine => machine_definition_hash(),
            ProviderKind::Docker => docker_definition_hash(),
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ProviderKind::Machine => "machine provider",
            ProviderKind::Docker => "docker provider",
        })
    }
}

/// Why a provider call failed. Each displays as a sentence for a person,
/// naming the provider's path.
#[derive(Debug)]
pub enum ProviderError {
    /// No file at the path. One line.
    Missing {
        provider: ProviderKind,
        path: PathBuf,
    },
    /// The path is a link, and what it points to is not there. One line.
    DanglingLink {
        provider: ProviderKind,
        path: PathBuf,
        target: PathBuf,
    },
    /// A file is there but could not be started (not executable, say).
    Start {
        provider: ProviderKind,
        path: PathBuf,
        call: String,
        error: io::Error,
    },
    /// The harness could not wait for the started provider, or could not read
    /// what it printed.
    Wait {
        provider: ProviderKind,
        path: PathBuf,
        call: String,
        error: io::Error,
    },
    /// The provider exited non-zero; `tail` is the end of its stderr.
    Exit {
        provider: ProviderKind,
        path: PathBuf,
        call: String,
        status: ExitStatus,
        tail: String,
        log: PathBuf,
    },
    /// `up` or `check` exited 0 and its stdout was refused.
    Answer {
        provider: ProviderKind,
        path: PathBuf,
        call: String,
        why: String,
        text: String,
    },
    /// `check` exited 0 and printed the hash of another definition than the
    /// harness's: the provider was built for another contract.
    Definition {
        provider: ProviderKind,
        path: PathBuf,
        printed: String,
        harness: String,
    },
    /// The harness refused the request before calling the provider.
    Request { provider: ProviderKind, why: String },
    /// The log file could not be opened or read.
    Log { path: PathBuf, error: io::Error },
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::Missing { provider, path } => {
                write!(f, "no {provider} at {}", path.display())
            }
            ProviderError::DanglingLink {
                provider,
                path,
                target,
            } => write!(
                f,
                "{provider} {} is a link to {}, which is not there",
                path.display(),
                target.display()
            ),
            ProviderError::Start {
                provider,
                path,
                call,
                error,
            } => write!(
                f,
                "{provider} {} is there but cannot be started ({call}): {error}",
                path.display()
            ),
            ProviderError::Wait {
                provider,
                path,
                call,
                error,
            } => write!(
                f,
                "{provider} {}: lost track of {call}: {error}",
                path.display()
            ),
            ProviderError::Exit {
                provider,
                path,
                call,
                status,
                tail,
                log,
            } => {
                write!(f, "{provider} {}: {call} failed ({status})", path.display())?;
                if tail.is_empty() {
                    write!(f, "; it wrote nothing to stderr")
                } else {
                    write!(
                        f,
                        "; the end of its stderr (all of it is in {}):",
                        log.display()
                    )?;
                    for l in tail.lines() {
                        write!(f, "\n  {l}")?;
                    }
                    Ok(())
                }
            }
            ProviderError::Answer {
                provider,
                path,
                call,
                why,
                text,
            } => write!(
                f,
                "{provider} {}: the answer to {call} is refused: {why}; it printed {}",
                path.display(),
                quote(text)
            ),
            ProviderError::Definition {
                provider,
                path,
                printed,
                harness,
            } => write!(
                f,
                "{provider} {}: check printed the definition hash {printed}, and the harness's is {harness}: the provider was built for another definition",
                path.display()
            ),
            ProviderError::Request { provider, why } => {
                write!(f, "refused before calling the {provider}: {why}")
            }
            ProviderError::Log { path, error } => {
                write!(f, "provider log {}: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for ProviderError {}

/// A name is `[a-z0-9][a-z0-9-]*`.
fn check_name(kind: ProviderKind, name: &str) -> Result<(), ProviderError> {
    let ok = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(ProviderError::Request {
            provider: kind,
            why: format!(
                "name {name:?}: lowercase letters, digits and - only, not starting with -"
            ),
        })
    }
}

fn call_text(args: &[OsString]) -> String {
    args.iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn answer_error(
    kind: ProviderKind,
    path: &Path,
    args: &[OsString],
    why: String,
    text: &str,
) -> ProviderError {
    ProviderError::Answer {
        provider: kind,
        path: path.to_path_buf(),
        call: call_text(args),
        why,
        text: text.to_string(),
    }
}

/// `check` of either provider, and what follows from what it printed. A
/// `check` that exits non-zero fails by its exit, whatever it printed. On
/// exit 0, with whitespace around the text not counted: nothing passes, and
/// nothing is compared; the hash of the provider's definition passes; another
/// hash is [`ProviderError::Definition`]; anything else is refused as a bad
/// answer is.
fn check(providers: &Providers, kind: ProviderKind, log_dir: &Path) -> Result<(), ProviderError> {
    let args = match kind {
        ProviderKind::Machine => MachineCall::Check.args(),
        ProviderKind::Docker => DockerCall::Check.args(),
    };
    let text = call(providers, kind, &args, log_dir, &Running::default())?;
    let printed = text.trim();
    let harness = kind.definition_hash();
    if printed.is_empty() || printed == harness {
        return Ok(());
    }
    let path = providers.path(kind);
    let is_hash = printed.len() == harness.len()
        && printed
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if is_hash {
        return Err(ProviderError::Definition {
            provider: kind,
            path: path.clone(),
            printed: printed.to_string(),
            harness,
        });
    }
    Err(answer_error(
        kind,
        path,
        &args,
        "check prints nothing, or one line that is the SHA-256 of the provider's definition as 64 lowercase hex digits".to_string(),
        &text,
    ))
}

/// `text` in double quotes with its escapes, cut at [`QUOTE_CHARS`].
fn quote(text: &str) -> String {
    if text.chars().count() <= QUOTE_CHARS {
        format!("{text:?}")
    } else {
        let cut: String = text.chars().take(QUOTE_CHARS).collect();
        format!("{cut:?} (cut at {QUOTE_CHARS} characters)")
    }
}

/// Runs the provider with `args` in a process group of its own, stdin from
/// /dev/null, stdout to an unnamed temporary file, stderr appended to
/// `<log_dir>/provider.log`, both paths in its environment. Its stdout when it
/// exits 0. The call ends when the process exits, so a background process it
/// leaves holding its stdout does not keep the call waiting.
fn call(
    providers: &Providers,
    kind: ProviderKind,
    args: &[OsString],
    log_dir: &Path,
    running: &Running,
) -> Result<String, ProviderError> {
    let path = providers.path(kind);
    if fs::metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        // a link is followed above, so a link whose target is gone lands here
        return Err(match fs::read_link(path) {
            Ok(target) => ProviderError::DanglingLink {
                provider: kind,
                path: path.clone(),
                target,
            },
            Err(_) => ProviderError::Missing {
                provider: kind,
                path: path.clone(),
            },
        });
    }
    let log = log_dir.join(PROVIDER_LOG);
    let log_err = |error| ProviderError::Log {
        path: log.clone(),
        error,
    };
    let wait_err = |error| ProviderError::Wait {
        provider: kind,
        path: path.clone(),
        call: call_text(args),
        error,
    };
    fs::create_dir_all(log_dir).map_err(log_err)?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(log_err)?;
    let start = file.metadata().map_err(log_err)?.len();
    let mut stdout = tempfile::tempfile().map_err(wait_err)?;
    let mut cmd = Command::new(path);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().map_err(wait_err)?)
        .stderr(Stdio::from(file))
        .process_group(0);
    providers.set_env(&mut cmd);
    let status = match running.run(&mut cmd) {
        Ok(status) => status,
        Err(Run::Stopping(sig)) => {
            return Err(ProviderError::Request {
                provider: kind,
                why: format!(
                    "{} was not started: the run is stopping on {}",
                    call_text(args),
                    crate::cleanup::signal_name(sig)
                ),
            });
        }
        Err(Run::Start(error)) => {
            return Err(ProviderError::Start {
                provider: kind,
                path: path.clone(),
                call: call_text(args),
                error,
            });
        }
        Err(Run::Wait(error)) => return Err(wait_err(error)),
    };
    if !status.success() {
        return Err(ProviderError::Exit {
            provider: kind,
            path: path.clone(),
            call: call_text(args),
            status,
            tail: tail(&log, start).map_err(log_err)?,
            log,
        });
    }
    let mut text = Vec::new();
    stdout
        .seek(SeekFrom::Start(0))
        .and_then(|_| stdout.read_to_end(&mut text))
        .map_err(wait_err)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// A provider process the harness is waiting for, where a signal can reach
/// it. A signal that comes before the process is started keeps it from
/// starting.
#[derive(Debug, Default)]
pub(crate) struct Running(Mutex<RunningState>);

#[derive(Debug, Default)]
struct RunningState {
    child: Option<Child>,
    signal: Option<i32>,
}

enum Run {
    Stopping(i32),
    Start(io::Error),
    Wait(io::Error),
}

impl Running {
    /// Sends `sig` to the process group of the call, if it is running, and
    /// keeps a call that has not started from starting.
    pub(crate) fn signal(&self, sig: i32) {
        let mut s = lock(&self.0);
        s.signal = Some(sig);
        // try_wait under the lock: a child not yet reaped keeps its id
        if let Some(child) = s.child.as_mut()
            && matches!(child.try_wait(), Ok(None))
        {
            kill_group(child.id(), sig);
        }
    }

    /// Starts `cmd` and waits for it to exit, checking every few
    /// milliseconds, so that a signal can be sent to it meanwhile.
    fn run(&self, cmd: &mut Command) -> Result<ExitStatus, Run> {
        {
            let mut s = lock(&self.0);
            if let Some(sig) = s.signal {
                return Err(Run::Stopping(sig));
            }
            s.child = Some(cmd.spawn().map_err(Run::Start)?);
        }
        let mut pause = Duration::from_millis(1);
        loop {
            {
                let mut s = lock(&self.0);
                let waited = match s.child.as_mut() {
                    Some(child) => child.try_wait(),
                    None => Err(io::Error::other("the started process was lost")),
                };
                match waited {
                    Ok(Some(status)) => {
                        s.child = None;
                        return Ok(status);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        s.child = None;
                        return Err(Run::Wait(e));
                    }
                }
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(50));
        }
    }
}

/// The guarded value, also after a thread panicked while holding it: the
/// cleanup must still run then.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends `sig` to the process group `pgid`.
fn kill_group(pgid: u32, sig: i32) {
    if let Ok(pgid) = libc::pid_t::try_from(pgid) {
        // SAFETY: kill(2) takes no pointer. The group is one this process
        // started, and its leader is not reaped yet (the caller holds the
        // lock its waiter takes), so the id names no other group.
        unsafe {
            libc::kill(-pgid, sig);
        }
    }
}

/// The last [`TAIL_LINES`] lines written to `log` after byte `start`.
fn tail(log: &Path, start: u64) -> io::Result<String> {
    let mut f = File::open(log)?;
    let end = f.metadata()?.len();
    let from = start.max(end.saturating_sub(TAIL_BYTES));
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().collect();
    // a line cut by the byte bound is dropped, unless it is the only one
    let skip = usize::from(from > start && lines.len() > 1);
    let lines = &lines[skip..];
    Ok(lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::{calls, stub};
    use std::ffi::OsStr;

    const GOOD_MACHINE: &str = r#"{"dest": "bot@192.0.2.10", "ssh_options": ["IdentityFile=/k/key", "IdentitiesOnly=yes"]}"#;
    const GOOD_DOCKER: &str = r#"{"docker_host": "unix:///run/tp/docker.sock", "publish_addr": "127.0.0.1", "connect_addr": "192.0.2.20", "ports": {"first": 42201, "last": 42208}}"#;

    /// Both providers in one stub whose `up` prints `answer` (every other call exits 0).
    fn printing(dir: &Path, name: &str, answer: &str) -> Providers {
        let ans = dir.join(format!("{name}.answer"));
        std::fs::write(&ans, answer).unwrap();
        let p = stub(
            dir,
            name,
            &format!("if [ \"$1\" = up ]; then cat '{}'; fi", ans.display()),
        );
        Providers::resolve(dir, Some(p.as_os_str()), Some(p.as_os_str()))
    }

    fn machine_err(answer: &str) -> (PathBuf, String) {
        let d = tempfile::tempdir().unwrap();
        let p = printing(d.path(), "prov", answer);
        let e = p
            .machine()
            .up(
                "case-a",
                1,
                None,
                &d.path().join("out"),
                &Running::default(),
            )
            .expect_err(answer)
            .to_string();
        (p.machine_path().to_path_buf(), e)
    }

    fn docker_err(answer: &str) -> (PathBuf, String) {
        let d = tempfile::tempdir().unwrap();
        let p = printing(d.path(), "prov", answer);
        let e = p
            .docker()
            .up("case-a", &d.path().join("out"), &Running::default())
            .expect_err(answer)
            .to_string();
        (p.docker_path().to_path_buf(), e)
    }

    #[test]
    fn the_two_paths_are_under_the_start_directory() {
        let d = tempfile::tempdir().unwrap();
        let p = Providers::resolve(d.path(), None, None);
        assert_eq!(p.machine_path(), d.path().join("tests/machine-provider"));
        assert_eq!(p.docker_path(), d.path().join("tests/docker-provider"));
        assert!(p.machine_path().is_absolute() && p.docker_path().is_absolute());
    }

    #[test]
    fn the_variables_win_each_for_its_own_path() {
        let d = tempfile::tempdir().unwrap();
        let p = Providers::resolve(d.path(), Some(OsStr::new("/elsewhere/m")), None);
        assert_eq!(p.machine_path(), Path::new("/elsewhere/m"));
        assert_eq!(p.docker_path(), d.path().join("tests/docker-provider"));
        let p = Providers::resolve(d.path(), None, Some(OsStr::new("/elsewhere/d")));
        assert_eq!(p.machine_path(), d.path().join("tests/machine-provider"));
        assert_eq!(p.docker_path(), Path::new("/elsewhere/d"));
        // an empty value is not set; a relative one is taken from the start directory
        let p = Providers::resolve(d.path(), Some(OsStr::new("")), Some(OsStr::new("x/d")));
        assert_eq!(p.machine_path(), d.path().join("tests/machine-provider"));
        assert_eq!(p.docker_path(), d.path().join("x/d"));
    }

    #[test]
    fn the_variables_are_set_on_a_command() {
        let p = Providers::resolve(Path::new("/start"), None, Some(OsStr::new("/d/prov")));
        let mut c = std::process::Command::new("true");
        p.set_env(&mut c);
        let envs: Vec<(String, String)> = c
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.unwrap().to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert!(
            envs.contains(&(
                "TP_MACHINE_PROVIDER".into(),
                "/start/tests/machine-provider".into()
            )),
            "{envs:?}"
        );
        assert!(
            envs.contains(&("TP_DOCKER_PROVIDER".into(), "/d/prov".into())),
            "{envs:?}"
        );
    }

    #[test]
    fn each_machine_call_has_its_exact_arguments_and_the_variables() {
        let d = tempfile::tempdir().unwrap();
        let env_log = d.path().join("env");
        let body = format!(
            "printf '%s %s\\n' \"$TP_MACHINE_PROVIDER\" \"$TP_DOCKER_PROVIDER\" >> '{}'\nif [ \"$1\" = up ]; then printf '%s' '{GOOD_MACHINE}'; fi",
            env_log.display()
        );
        let s = stub(d.path(), "m", &body);
        let p = Providers::resolve(d.path(), Some(s.as_os_str()), None);
        let mp = p.machine();
        let out = d.path().join("out");
        mp.check(&out).unwrap();
        mp.up("case-a", 2, Some(20), &out, &Running::default())
            .unwrap();
        mp.up("case-b", 1, None, &out, &Running::default()).unwrap();
        mp.down("case-a", &out).unwrap();
        let o = out.display();
        assert_eq!(
            calls(&s),
            vec![
                "[check]".to_string(),
                format!("[up][--name][case-a][--memory-gib][2][--disk-gib][20][--out][{o}]"),
                format!("[up][--name][case-b][--memory-gib][1][--out][{o}]"),
                "[down][--name][case-a]".to_string(),
            ]
        );
        let env = std::fs::read_to_string(&env_log).unwrap();
        let want = format!(
            "{} {}",
            s.display(),
            d.path().join("tests/docker-provider").display()
        );
        assert_eq!(env.lines().collect::<Vec<_>>(), vec![want.as_str(); 4]);
    }

    #[test]
    fn each_docker_call_has_its_exact_arguments() {
        let d = tempfile::tempdir().unwrap();
        let s = stub(
            d.path(),
            "dk",
            &format!("if [ \"$1\" = up ]; then printf '%s' '{GOOD_DOCKER}'; fi"),
        );
        let p = Providers::resolve(d.path(), None, Some(s.as_os_str()));
        let dp = p.docker();
        let out = d.path().join("out");
        dp.check(&out).unwrap();
        dp.up("case-a", &out, &Running::default()).unwrap();
        dp.down("case-a", &out).unwrap();
        assert_eq!(
            calls(&s),
            vec![
                "[check]".to_string(),
                format!("[up][--name][case-a][--out][{}]", out.display()),
                "[down][--name][case-a]".to_string(),
            ]
        );
    }

    #[test]
    fn a_good_machine_answer_is_read() {
        let d = tempfile::tempdir().unwrap();
        let p = printing(d.path(), "m", &format!("{GOOD_MACHINE}\n"));
        let m = p
            .machine()
            .up("case-a", 1, None, &d.path().join("o"), &Running::default())
            .unwrap();
        assert_eq!(m.dest(), "bot@192.0.2.10");
        assert_eq!(
            m.ssh_options(),
            ["IdentityFile=/k/key", "IdentitiesOnly=yes"]
        );
        // no options is an answer too
        let p = printing(d.path(), "n", r#"{"dest": "u@h", "ssh_options": []}"#);
        let m = p
            .machine()
            .up("case-a", 1, None, &d.path().join("o"), &Running::default())
            .unwrap();
        assert!(m.ssh_options().is_empty());
    }

    #[test]
    fn a_good_docker_answer_is_read() {
        let d = tempfile::tempdir().unwrap();
        let p = printing(d.path(), "dk", GOOD_DOCKER);
        let e = p
            .docker()
            .up("case-a", &d.path().join("o"), &Running::default())
            .unwrap();
        assert_eq!(e.docker_host(), "unix:///run/tp/docker.sock");
        assert_eq!(e.publish_addr(), Ipv4Addr::new(127, 0, 0, 1));
        assert_eq!(e.connect_addr(), Ipv4Addr::new(192, 0, 2, 20));
        assert_eq!(
            e.ports(),
            Ports {
                first: 42201,
                last: 42208
            }
        );
    }

    #[test]
    fn an_answer_that_is_not_exactly_one_object_is_refused_naming_the_provider_and_quoting_it() {
        for text in [
            r#"{"dest": "bot@h", "ssh_options": [], "port": 22}"#,
            r#"{"dest": "bot@h"}"#,
            r#"{"dest": 7, "ssh_options": []}"#,
            r#"{"dest": "bot@h", "ssh_options": []} trailing"#,
            r#"{"dest": "bot@h", "ssh_options": []}{"dest": "bot@h", "ssh_options": []}"#,
            r#"ready {"dest": "bot@h", "ssh_options": []}"#,
            "",
            "not json at all",
        ] {
            let (path, e) = machine_err(text);
            assert!(e.contains(&path.display().to_string()), "{e}");
            assert!(e.contains(&format!("{text:?}")), "{e}");
            assert!(e.starts_with("machine provider "), "{e}");
        }
        let (path, e) = docker_err(
            r#"{"docker_host": "x", "publish_addr": "127.0.0.1", "connect_addr": "127.0.0.1", "ports": {"first": 2000, "last": 2001, "step": 1}}"#,
        );
        assert!(
            e.contains(&path.display().to_string()) && e.contains("step"),
            "{e}"
        );
        assert!(e.starts_with("docker provider "), "{e}");
        let (_, e) = docker_err(
            r#"{"docker_host": "x", "publish_addr": "127.0.0.1", "ports": {"first": 2000, "last": 2001}}"#,
        );
        assert!(e.contains("connect_addr"), "{e}");
    }

    #[test]
    fn a_bad_destination_or_ssh_option_is_refused() {
        for (dest, opt) in [
            ("bot@192.0.2.10", "IdentityFile"),
            ("bot@192.0.2.10", "=x"),
            ("bot@192.0.2.10", "1Key=x"),
            ("bot@192.0.2.10", "Ke-y=x"),
            ("bot@192.0.2.10", "Key="),
            ("bot@192.0.2.10", "Key=a\\\"b"),
            ("bot@192.0.2.10", "Key=a\\\\b"),
            ("bot@192.0.2.10", "Key=a\\tb"),
            ("192.0.2.10", "Key=v"),
            ("@h", "Key=v"),
            ("u@", "Key=v"),
            ("u@h@x", "Key=v"),
            ("u@h x", "Key=v"),
            ("-oProxyCommand=x@h", "Key=v"),
        ] {
            let text = format!(r#"{{"dest": "{dest}", "ssh_options": ["{opt}"]}}"#);
            let (path, e) = machine_err(&text);
            assert!(e.contains(&path.display().to_string()), "{text}: {e}");
            assert!(e.contains("refused"), "{text}: {e}");
        }
        assert!(Machine::new("u@h", vec!["Key=a\u{1}b".into()]).is_err());
        assert!(Machine::new("u@h\u{7f}", vec![]).is_err());
        // a value may hold = and spaces
        assert!(Machine::new("u@h", vec!["ProxyCommand=ssh -W %h:%p j=1".into()]).is_ok());
    }

    #[test]
    fn a_bad_address_or_port_range_is_refused() {
        for (publish, connect, first, last) in [
            ("0.0.0.0", "127.0.0.1", 2000, 2001),
            ("127.0.0.1", "0.0.0.0", 2000, 2001),
            ("::1", "127.0.0.1", 2000, 2001),
            ("localhost", "127.0.0.1", 2000, 2001),
            ("127.0.0.1", "", 2000, 2001),
            ("127.0.0.1", "127.0.0.1", 80, 2001),
            ("127.0.0.1", "127.0.0.1", 1023, 2001),
            ("127.0.0.1", "127.0.0.1", 2002, 2001),
            ("127.0.0.1", "127.0.0.1", 2000, 70000),
        ] {
            let text = format!(
                r#"{{"docker_host": "unix:///s", "publish_addr": "{publish}", "connect_addr": "{connect}", "ports": {{"first": {first}, "last": {last}}}}}"#
            );
            let (path, e) = docker_err(&text);
            assert!(e.contains(&path.display().to_string()), "{text}: {e}");
            assert!(e.contains("refused"), "{text}: {e}");
        }
        let (_, e) = docker_err(
            r#"{"docker_host": "", "publish_addr": "127.0.0.1", "connect_addr": "127.0.0.1", "ports": {"first": 1024, "last": 1024}}"#,
        );
        assert!(e.contains("docker_host"), "{e}");
        assert!(
            DockerEndpoint::new(
                "unix:///s",
                Ipv4Addr::LOCALHOST,
                Ipv4Addr::LOCALHOST,
                Ports {
                    first: 1024,
                    last: 65535
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn a_bad_name_is_refused_before_the_provider_is_called() {
        let d = tempfile::tempdir().unwrap();
        let s = stub(d.path(), "m", &format!("printf '%s' '{GOOD_MACHINE}'"));
        let p = Providers::resolve(d.path(), Some(s.as_os_str()), Some(s.as_os_str()));
        let out = d.path().join("o");
        for name in ["", "-a", "Case", "case_a", "a b", "a/b", "a.b"] {
            let e = p
                .machine()
                .up(name, 1, None, &out, &Running::default())
                .unwrap_err()
                .to_string();
            assert!(e.contains(&format!("{name:?}")), "{e}");
            p.machine().down(name, &out).unwrap_err();
            p.docker().up(name, &out, &Running::default()).unwrap_err();
            p.docker().down(name, &out).unwrap_err();
        }
        // a memory or disk of 0 GiB is refused too
        p.machine()
            .up("a", 0, None, &out, &Running::default())
            .unwrap_err();
        p.machine()
            .up("a", 1, Some(0), &out, &Running::default())
            .unwrap_err();
        assert!(calls(&s).is_empty(), "{:?}", calls(&s));
        p.machine()
            .up("0-a-9", 1, None, &out, &Running::default())
            .unwrap();
        assert_eq!(calls(&s).len(), 1);
    }

    #[test]
    fn a_failed_call_carries_the_end_of_stderr_and_the_log_holds_all_of_it() {
        let d = tempfile::tempdir().unwrap();
        let s = stub(
            d.path(),
            "m",
            "i=1; while [ $i -le 30 ]; do printf 'line %s of %s\\n' $i \"$1\" >&2; i=$((i+1)); done; exit 3",
        );
        let p = Providers::resolve(d.path(), Some(s.as_os_str()), None);
        let out = d.path().join("out");
        let e = p
            .machine()
            .up("case-a", 1, None, &out, &Running::default())
            .unwrap_err()
            .to_string();
        assert!(e.contains(&s.display().to_string()), "{e}");
        assert!(e.contains("exit status: 3"), "{e}");
        assert!(e.contains("line 30 of up"), "{e}");
        assert!(!e.contains("line 1 of up"), "{e}");
        assert!(
            e.contains(&out.join("provider.log").display().to_string()),
            "{e}"
        );
        // a second call appends; it does not wipe the first call's lines
        let e = p.machine().down("case-a", &out).unwrap_err().to_string();
        assert!(e.contains("line 30 of down") && !e.contains("of up"), "{e}");
        let log = std::fs::read_to_string(out.join("provider.log")).unwrap();
        for i in 1..=30 {
            assert!(log.contains(&format!("line {i} of up\n")), "{log}");
            assert!(log.contains(&format!("line {i} of down\n")), "{log}");
        }
        // check writes its stderr to the directory it is given
        let e = p
            .machine()
            .check(&d.path().join("c"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("line 30 of check"), "{e}");
        let log = std::fs::read_to_string(d.path().join("c/provider.log")).unwrap();
        assert!(log.contains("line 1 of check"), "{log}");
    }

    #[test]
    fn stderr_of_a_good_call_goes_to_the_log_too() {
        let d = tempfile::tempdir().unwrap();
        let s = stub(
            d.path(),
            "m",
            &format!("echo booting >&2; printf '%s' '{GOOD_MACHINE}'"),
        );
        let p = Providers::resolve(d.path(), Some(s.as_os_str()), None);
        let out = d.path().join("out");
        p.machine()
            .up("case-a", 1, None, &out, &Running::default())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(out.join("provider.log")).unwrap(),
            "booting\n"
        );
    }

    #[test]
    fn no_machine_provider_is_one_line_naming_the_absolute_path() {
        let d = tempfile::tempdir().unwrap();
        let p = Providers::resolve(d.path(), None, None);
        let want = d.path().join("tests/machine-provider");
        for e in [
            p.machine().check(d.path()).unwrap_err(),
            p.machine()
                .up("a", 1, None, d.path(), &Running::default())
                .unwrap_err(),
            p.machine().down("a", d.path()).unwrap_err(),
        ] {
            let e = e.to_string();
            assert!(!e.contains('\n'), "{e}");
            assert_eq!(e, format!("no machine provider at {}", want.display()));
        }
        assert!(!p.machine().is_present());
        let e = p
            .docker()
            .up("a", d.path(), &Running::default())
            .unwrap_err()
            .to_string();
        assert_eq!(
            e,
            format!(
                "no docker provider at {}",
                d.path().join("tests/docker-provider").display()
            )
        );
    }

    /// A link at `<dir>/links/<name>` to `target`.
    fn link(dir: &Path, name: &str, target: &Path) -> PathBuf {
        let at = dir.join("links");
        std::fs::create_dir_all(&at).unwrap();
        let l = at.join(name);
        std::os::unix::fs::symlink(target, &l).unwrap();
        l
    }

    #[test]
    fn a_provider_can_be_a_link_to_a_program_kept_elsewhere() {
        let d = tempfile::tempdir().unwrap();
        let kept = d.path().join("kept");
        std::fs::create_dir_all(&kept).unwrap();
        let m_real = stub(
            &kept,
            "machine",
            &format!("if [ \"$1\" = up ]; then echo '{GOOD_MACHINE}'; fi"),
        );
        let d_real = stub(
            &kept,
            "docker",
            &format!("if [ \"$1\" = up ]; then echo '{GOOD_DOCKER}'; fi"),
        );
        let m_link = link(d.path(), "machine-provider", &m_real);
        let d_link = link(d.path(), "docker-provider", &d_real);
        let p = Providers::resolve(d.path(), Some(m_link.as_os_str()), Some(d_link.as_os_str()));
        let out = d.path().join("out");
        assert_eq!(p.machine_path(), m_link.as_path());
        assert!(p.machine().is_present());
        p.machine().check(&out).unwrap();
        p.machine()
            .up("case-a", 1, None, &out, &Running::default())
            .unwrap();
        p.machine().down("case-a", &out).unwrap();
        assert_eq!(calls(&m_real).len(), 3);
        assert!(p.docker().is_present());
        p.docker().check(&out).unwrap();
        p.docker().up("case-a", &out, &Running::default()).unwrap();
        p.docker().down("case-a", &out).unwrap();
        assert_eq!(calls(&d_real).len(), 3);
    }

    #[test]
    fn an_error_through_a_link_names_the_link_and_not_its_target() {
        let d = tempfile::tempdir().unwrap();
        let kept = d.path().join("kept");
        std::fs::create_dir_all(&kept).unwrap();
        let real = stub(&kept, "prov", "echo boom >&2; exit 3");
        let l = link(d.path(), "machine-provider", &real);
        let p = Providers::resolve(d.path(), Some(l.as_os_str()), Some(l.as_os_str()));
        for e in [
            p.machine().check(d.path()).unwrap_err().to_string(),
            p.docker().check(d.path()).unwrap_err().to_string(),
        ] {
            assert!(e.contains(&l.display().to_string()), "{e}");
            assert!(!e.contains(&real.display().to_string()), "{e}");
            assert!(e.contains("boom"), "{e}");
        }
    }

    #[test]
    fn a_link_whose_target_is_gone_says_so_in_one_line() {
        let d = tempfile::tempdir().unwrap();
        let gone = d.path().join("elsewhere/gone");
        let m = link(d.path(), "machine-provider", &gone);
        let k = link(d.path(), "docker-provider", &gone);
        let p = Providers::resolve(d.path(), Some(m.as_os_str()), Some(k.as_os_str()));
        let out = d.path().join("out");
        let mut errs = vec![
            ("machine", m.clone(), p.machine().check(&out).unwrap_err()),
            (
                "machine",
                m.clone(),
                p.machine()
                    .up("a", 1, None, &out, &Running::default())
                    .unwrap_err(),
            ),
            (
                "machine",
                m.clone(),
                p.machine().down("a", &out).unwrap_err(),
            ),
        ];
        errs.push(("docker", k.clone(), p.docker().check(&out).unwrap_err()));
        errs.push((
            "docker",
            k.clone(),
            p.docker().up("a", &out, &Running::default()).unwrap_err(),
        ));
        errs.push(("docker", k.clone(), p.docker().down("a", &out).unwrap_err()));
        for (kind, at, e) in errs {
            let e = e.to_string();
            assert!(!e.contains('\n'), "{e}");
            assert_eq!(
                e,
                format!(
                    "{kind} provider {} is a link to {}, which is not there",
                    at.display(),
                    gone.display()
                )
            );
        }
        assert!(!p.machine().is_present());
    }

    #[test]
    fn a_link_holds_what_it_was_made_with_in_the_error() {
        let d = tempfile::tempdir().unwrap();
        let l = d.path().join("machine-provider");
        std::os::unix::fs::symlink("../gone", &l).unwrap();
        let p = Providers::resolve(d.path(), Some(l.as_os_str()), None);
        let e = p.machine().check(d.path()).unwrap_err().to_string();
        assert_eq!(
            e,
            format!(
                "machine provider {} is a link to ../gone, which is not there",
                l.display()
            )
        );
    }

    #[test]
    fn a_provider_that_cannot_be_started_says_so() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("m");
        std::fs::write(&f, "#!/bin/sh\nexit 0\n").unwrap(); // not executable
        let p = Providers::resolve(d.path(), Some(f.as_os_str()), None);
        assert!(p.machine().is_present());
        let e = p.machine().check(d.path()).unwrap_err().to_string();
        assert!(e.contains(&f.display().to_string()), "{e}");
        assert!(e.contains("cannot be started"), "{e}");
        assert!(!e.contains('\n'), "{e}");
    }

    #[test]
    fn the_example_provider_runs_through_the_same_code() {
        let ex = Path::new(env!("CARGO_MANIFEST_DIR")).join("machine-provider.example");
        let d = tempfile::tempdir().unwrap();
        let p = Providers::resolve(d.path(), Some(ex.as_os_str()), None);
        let mp = p.machine();
        let out = d.path().join("out");
        mp.check(&out).unwrap();
        let m = mp.up("case-a", 1, None, &out, &Running::default()).unwrap();
        assert_eq!(m.dest(), "bot@192.0.2.10");
        assert!(
            m.ssh_options()
                .iter()
                .any(|o| o.starts_with("IdentityFile=")),
            "{:?}",
            m.ssh_options()
        );
        mp.up("case-a", 2, Some(10), &out, &Running::default())
            .unwrap();
        mp.down("case-a", &out).unwrap();
        // a call it does not know fails
        let st = std::process::Command::new(&ex)
            .arg("bogus")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!st.success());
    }

    #[test]
    fn the_example_docker_provider_runs_through_the_same_code() {
        let ex = Path::new(env!("CARGO_MANIFEST_DIR")).join("docker-provider.example");
        let d = tempfile::tempdir().unwrap();
        let p = Providers::resolve(d.path(), None, Some(ex.as_os_str()));
        let dp = p.docker();
        let out = d.path().join("out");
        dp.check(&out).unwrap();
        let e = dp.up("case-a", &out, &Running::default()).unwrap();
        // the daemon the person's docker reaches: DOCKER_HOST, else the socket
        let want = match std::env::var("DOCKER_HOST") {
            Ok(v) if !v.is_empty() => v,
            _ => "unix:///var/run/docker.sock".to_string(),
        };
        assert_eq!(e.docker_host(), want);
        assert_eq!(e.publish_addr(), Ipv4Addr::new(127, 0, 0, 1));
        assert_eq!(e.connect_addr(), Ipv4Addr::new(127, 0, 0, 1));
        assert!(e.ports().first <= e.ports().last);
        dp.down("case-a", &out).unwrap();
        // with DOCKER_HOST set or unset, up names that daemon
        for (env, want) in [
            (Some("tcp://192.0.2.30:2375"), "tcp://192.0.2.30:2375"),
            (None, "unix:///var/run/docker.sock"),
        ] {
            let mut c = std::process::Command::new(&ex);
            c.args(["up", "--name", "case-a", "--out"]).arg(&out);
            match env {
                Some(v) => c.env("DOCKER_HOST", v),
                None => c.env_remove("DOCKER_HOST"),
            };
            let o = c.stdin(std::process::Stdio::null()).output().unwrap();
            assert!(o.status.success());
            let text = String::from_utf8(o.stdout).unwrap();
            assert!(
                text.contains(&format!("\"docker_host\": \"{want}\"")),
                "{text}"
            );
        }
        // a call it does not know fails, with a line on stderr
        let o = std::process::Command::new(&ex)
            .arg("bogus")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(2));
        assert!(!o.stderr.is_empty());
    }

    const BOTH: [ProviderKind; 2] = [ProviderKind::Machine, ProviderKind::Docker];
    /// A hash that is no definition's.
    const OTHER_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn harness_hash(kind: ProviderKind) -> String {
        match kind {
            ProviderKind::Machine => machine_definition_hash(),
            ProviderKind::Docker => docker_definition_hash(),
        }
    }

    /// `check` of the `kind` provider, against a stub whose `check` writes a
    /// line to stderr, prints `printed` and exits with `exit`: the stub's path
    /// and what the harness made of it. The stub was called once, with `check`.
    fn check_printing(
        kind: ProviderKind,
        printed: &str,
        exit: u8,
    ) -> (PathBuf, Result<(), String>) {
        let d = tempfile::tempdir().unwrap();
        let text = d.path().join("check-prints");
        std::fs::write(&text, printed).unwrap();
        let s = stub(
            d.path(),
            "prov",
            &format!(
                "if [ \"$1\" = check ]; then echo 'the provider checked itself' >&2; cat '{}'; exit {exit}; fi",
                text.display()
            ),
        );
        let p = Providers::resolve(d.path(), Some(s.as_os_str()), Some(s.as_os_str()));
        let log_dir = d.path().join("out");
        let r = match kind {
            ProviderKind::Machine => p.machine().check(&log_dir),
            ProviderKind::Docker => p.docker().check(&log_dir),
        };
        assert_eq!(calls(&s), ["[check]"]);
        (s, r.map_err(|e| e.to_string()))
    }

    #[test]
    fn a_definitions_hash_is_the_sha256_of_its_file_as_64_lowercase_hex_digits() {
        for (file, text, hash) in [
            (
                "machine-provider.definition",
                MACHINE_DEFINITION,
                machine_definition_hash(),
            ),
            (
                "docker-provider.definition",
                DOCKER_DEFINITION,
                docker_definition_hash(),
            ),
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{file}");
            assert!(text.ends_with('\n') && !text.contains('\r'), "{file}");
            // what sha256sum says of the file
            let o = std::process::Command::new("sha256sum")
                .arg(&path)
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(o.status.success(), "{file}: {o:?}");
            let said = String::from_utf8(o.stdout).unwrap();
            assert_eq!(hash, said.split_whitespace().next().unwrap(), "{file}");
            assert_eq!(hash.len(), 64, "{file}: {hash}");
            assert!(
                hash.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "{file}: {hash}"
            );
        }
        assert_ne!(machine_definition_hash(), docker_definition_hash());
    }

    #[test]
    fn a_check_that_prints_nothing_passes_with_no_comparison() {
        for kind in BOTH {
            for printed in ["", "\n", " \t\n\n"] {
                let (_, r) = check_printing(kind, printed, 0);
                assert_eq!(r, Ok(()), "{kind}: {printed:?}");
            }
        }
    }

    #[test]
    fn a_check_that_prints_the_harnesss_hash_passes() {
        for kind in BOTH {
            let hash = harness_hash(kind);
            assert_eq!(hash.len(), 64, "{kind}: {hash:?}");
            for printed in [format!("{hash}\n"), hash.clone()] {
                let (_, r) = check_printing(kind, &printed, 0);
                assert_eq!(r, Ok(()), "{kind}: {printed:?}");
            }
        }
    }

    #[test]
    fn a_check_that_prints_another_hash_fails_with_the_path_and_both_hashes() {
        for kind in BOTH {
            let (path, r) = check_printing(kind, &format!("{OTHER_HASH}\n"), 0);
            assert_eq!(
                r.expect_err("another hash"),
                format!(
                    "{kind} {}: check printed the definition hash {OTHER_HASH}, and the harness's is {}: the provider was built for another definition",
                    path.display(),
                    harness_hash(kind)
                )
            );
        }
        // the other provider's hash is another hash
        let (_, r) = check_printing(ProviderKind::Machine, &docker_definition_hash(), 0);
        let e = r.expect_err("the docker definition's hash");
        assert!(e.contains("built for another definition"), "{e}");
    }

    #[test]
    fn a_check_that_prints_anything_else_is_refused_quoting_it() {
        for kind in BOTH {
            let hash = harness_hash(kind);
            assert_eq!(hash.len(), 64, "{kind}: {hash:?}");
            for printed in [
                "ready\n".to_string(),
                hash.to_uppercase(),
                format!("{hash}\n{hash}\n"),
                format!("sha256:{hash}\n"),
                format!("{hash}  {kind}\n"),
                hash[..63].to_string(),
                format!("{hash}0"),
            ] {
                let (path, r) = check_printing(kind, &printed, 0);
                let e = r.expect_err(&printed);
                assert!(
                    e.starts_with(&format!(
                        "{kind} {}: the answer to check is refused: ",
                        path.display()
                    )),
                    "{e}"
                );
                assert!(e.ends_with(&format!("; it printed {printed:?}")), "{e}");
            }
        }
    }

    #[test]
    fn a_check_that_exits_non_zero_fails_by_its_exit_whatever_it_printed() {
        for kind in BOTH {
            for printed in [
                harness_hash(kind),
                OTHER_HASH.to_string(),
                "ready".to_string(),
            ] {
                let (path, r) = check_printing(kind, &printed, 3);
                let e = r.expect_err("exit 3");
                assert!(
                    e.starts_with(&format!(
                        "{kind} {}: check failed (exit status: 3)",
                        path.display()
                    )),
                    "{e}"
                );
                assert!(e.contains("the provider checked itself"), "{e}");
            }
        }
    }

    #[test]
    fn the_shell_examples_print_nothing_at_check() {
        for example in ["machine-provider.example", "docker-provider.example"] {
            let o = std::process::Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join(example))
                .arg("check")
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(o.status.success(), "{example}: {o:?}");
            assert!(o.stdout.is_empty(), "{example}: {o:?}");
        }
    }

    #[test]
    fn an_answer_built_with_new_and_printed_with_serde_json_is_read_back_equal() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("o");
        let machine = Machine::new(
            "bot@192.0.2.10",
            vec!["IdentityFile=/k/key".into(), "IdentitiesOnly=yes".into()],
        )
        .unwrap();
        let text = serde_json::to_string(&machine).unwrap();
        assert_eq!(
            text,
            r#"{"dest":"bot@192.0.2.10","ssh_options":["IdentityFile=/k/key","IdentitiesOnly=yes"]}"#
        );
        let endpoint = DockerEndpoint::new(
            "unix:///run/tp/docker.sock",
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(192, 0, 2, 20),
            Ports {
                first: 42201,
                last: 42208,
            },
        )
        .unwrap();
        let docker_text = serde_json::to_string(&endpoint).unwrap();
        assert_eq!(
            docker_text,
            r#"{"docker_host":"unix:///run/tp/docker.sock","publish_addr":"127.0.0.1","connect_addr":"192.0.2.20","ports":{"first":42201,"last":42208}}"#
        );
        // a stub provider's up prints the text, on one line or over several
        for (n, (machine_text, docker_text)) in [
            (text, docker_text),
            (
                serde_json::to_string_pretty(&machine).unwrap(),
                serde_json::to_string_pretty(&endpoint).unwrap(),
            ),
        ]
        .iter()
        .enumerate()
        {
            let p = printing(d.path(), &format!("m{n}"), machine_text);
            let got = p
                .machine()
                .up("case-a", 1, None, &out, &Running::default())
                .unwrap();
            assert_eq!(got, machine);
            let p = printing(d.path(), &format!("dk{n}"), docker_text);
            let got = p.docker().up("case-a", &out, &Running::default()).unwrap();
            assert_eq!(got, endpoint);
        }
    }

    #[test]
    fn an_answer_read_with_serde_json_went_through_the_rules() {
        let m: Machine = serde_json::from_str(GOOD_MACHINE).unwrap();
        assert_eq!(m.dest(), "bot@192.0.2.10");
        for bad in [
            r#"{"dest": "-oProxyCommand=x@h", "ssh_options": []}"#,
            r#"{"dest": "u@h", "ssh_options": ["Key="]}"#,
            r#"{"dest": "u@h", "ssh_options": [], "port": 22}"#,
            r#"{"dest": "u@h"}"#,
        ] {
            assert!(serde_json::from_str::<Machine>(bad).is_err(), "{bad}");
        }
        let e: DockerEndpoint = serde_json::from_str(GOOD_DOCKER).unwrap();
        assert_eq!(e.connect_addr(), Ipv4Addr::new(192, 0, 2, 20));
        for bad in [
            r#"{"docker_host": "", "publish_addr": "127.0.0.1", "connect_addr": "127.0.0.1", "ports": {"first": 2000, "last": 2001}}"#,
            r#"{"docker_host": "unix:///s", "publish_addr": "0.0.0.0", "connect_addr": "127.0.0.1", "ports": {"first": 2000, "last": 2001}}"#,
            r#"{"docker_host": "unix:///s", "publish_addr": "127.0.0.1", "connect_addr": "localhost", "ports": {"first": 2000, "last": 2001}}"#,
            r#"{"docker_host": "unix:///s", "publish_addr": "127.0.0.1", "connect_addr": "127.0.0.1", "ports": {"first": 80, "last": 2001}}"#,
            r#"{"docker_host": "unix:///s", "publish_addr": "127.0.0.1", "connect_addr": "127.0.0.1", "ports": {"first": 2000, "last": 2001, "step": 1}}"#,
        ] {
            assert!(
                serde_json::from_str::<DockerEndpoint>(bad).is_err(),
                "{bad}"
            );
        }
    }

    /// The fields of a JSON text and the JSON type of each, as a definition
    /// writes them: an object as `{"name": type, ..}` in the text's order, an
    /// array as `[the type of its items]`.
    struct Shape(String);

    impl<'de> Deserialize<'de> for Shape {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Shape, D::Error> {
            struct Types;
            impl<'de> serde::de::Visitor<'de> for Types {
                type Value = Shape;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a string, a number, an array or an object")
                }

                fn visit_str<E>(self, _: &str) -> Result<Shape, E> {
                    Ok(Shape("string".to_string()))
                }

                fn visit_u64<E>(self, _: u64) -> Result<Shape, E> {
                    Ok(Shape("number".to_string()))
                }

                fn visit_i64<E>(self, _: i64) -> Result<Shape, E> {
                    Ok(Shape("number".to_string()))
                }

                fn visit_f64<E>(self, _: f64) -> Result<Shape, E> {
                    Ok(Shape("number".to_string()))
                }

                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Shape, A::Error> {
                    let mut items = Vec::new();
                    while let Some(Shape(item)) = seq.next_element()? {
                        items.push(item);
                    }
                    items.dedup();
                    Ok(Shape(format!("[{}]", items.join(", "))))
                }

                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Shape, A::Error> {
                    let mut fields = Vec::new();
                    while let Some((name, Shape(value))) = map.next_entry::<String, Shape>()? {
                        fields.push(format!("{name:?}: {value}"));
                    }
                    Ok(Shape(format!("{{{}}}", fields.join(", "))))
                }
            }
            d.deserialize_any(Types)
        }
    }

    /// The line of a definition that says what `up` prints, from the answer
    /// as `serde_json` prints it.
    fn answer_line<T: serde::Serialize>(answer: &T) -> String {
        let text = serde_json::to_string(answer).unwrap();
        let Shape(shape) = serde_json::from_str(&text).unwrap();
        format!("up prints one JSON object: {shape}")
    }

    /// The values the definition tests pass, and what a definition calls each.
    const NAME_VALUE: &str = "a-name";
    const MEMORY_VALUE: u32 = 3;
    const DISK_VALUE: u32 = 7;
    const OUT_VALUE: &str = "/an/out";
    const PLACEHOLDERS: [(&str, &str); 4] = [
        (NAME_VALUE, "<name>"),
        ("3", "<n>"),
        ("7", "<n>"),
        (OUT_VALUE, "<dir>"),
    ];

    /// The line of a definition for one call, from the arguments the harness
    /// passes with every flag (`all`) and with the optional ones left out
    /// (`fewest`): the call, then each flag in order with what its value is
    /// called, a flag that `fewest` lacks in brackets.
    fn call_line(all: &[OsString], fewest: &[OsString]) -> String {
        let strings = |args: &[OsString]| -> Vec<String> {
            args.iter()
                .map(|a| a.to_str().unwrap().to_string())
                .collect()
        };
        let (all, fewest) = (strings(all), strings(fewest));
        let mut line = all[0].clone();
        let mut required = vec![all[0].clone()];
        for pair in all[1..].chunks(2) {
            let [flag, value] = pair else {
                panic!("a flag with no value in {all:?}");
            };
            assert!(flag.starts_with("--"), "{flag:?} in {all:?}");
            let called = PLACEHOLDERS
                .iter()
                .find(|(v, _)| v == value)
                .unwrap_or_else(|| panic!("the value {value:?} in {all:?}"))
                .1;
            if fewest.contains(flag) {
                line.push_str(&format!(" {flag} {called}"));
                required.extend([flag.clone(), value.clone()]);
            } else {
                line.push_str(&format!(" [{flag} {called}]"));
            }
        }
        // with the optional flags left out, the rest keep their order
        assert_eq!(fewest, required);
        line
    }

    /// The lines of a definition that are a call, and the ones that say what
    /// `up` prints.
    fn call_and_answer_lines(definition: &str) -> (Vec<&str>, Vec<&str>) {
        let is_call = |l: &&str| {
            let mut words = l.split(' ');
            matches!(words.next(), Some("check" | "up" | "down"))
                && words
                    .next()
                    .is_none_or(|w| w.starts_with("--") || w.starts_with("[--"))
        };
        (
            definition.lines().filter(is_call).collect(),
            definition
                .lines()
                .filter(|l| l.starts_with("up prints "))
                .collect(),
        )
    }

    #[test]
    fn the_machine_definition_has_the_calls_the_harness_makes_and_the_answer_it_prints() {
        let lines: Vec<&str> = MACHINE_DEFINITION.lines().collect();
        assert_eq!(lines[0], format!("telepatch {}", ProviderKind::Machine));
        let up = |disk_gib| {
            MachineCall::Up {
                name: NAME_VALUE,
                memory_gib: MEMORY_VALUE,
                disk_gib,
                out: Path::new(OUT_VALUE),
            }
            .args()
        };
        let down = MachineCall::Down { name: NAME_VALUE }.args();
        let check = MachineCall::Check.args();
        let (calls, answers) = call_and_answer_lines(MACHINE_DEFINITION);
        assert_eq!(
            calls,
            [
                call_line(&check, &check),
                call_line(&up(Some(DISK_VALUE)), &up(None)),
                call_line(&down, &down),
            ]
        );
        // the calls come first, after the name
        assert_eq!(lines[1..4], calls);
        let answer = Machine::new("bot@192.0.2.10", vec!["IdentitiesOnly=yes".into()]).unwrap();
        assert_eq!(answers, [answer_line(&answer)]);
    }

    #[test]
    fn the_docker_definition_has_the_calls_the_harness_makes_and_the_answer_it_prints() {
        let lines: Vec<&str> = DOCKER_DEFINITION.lines().collect();
        assert_eq!(lines[0], format!("telepatch {}", ProviderKind::Docker));
        let up = DockerCall::Up {
            name: NAME_VALUE,
            out: Path::new(OUT_VALUE),
        }
        .args();
        let down = DockerCall::Down { name: NAME_VALUE }.args();
        let check = DockerCall::Check.args();
        let (calls, answers) = call_and_answer_lines(DOCKER_DEFINITION);
        assert_eq!(
            calls,
            [
                call_line(&check, &check),
                call_line(&up, &up),
                call_line(&down, &down),
            ]
        );
        assert_eq!(lines[1..4], calls);
        let answer = DockerEndpoint::new(
            "unix:///run/tp/docker.sock",
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::LOCALHOST,
            Ports {
                first: 42201,
                last: 42208,
            },
        )
        .unwrap();
        assert_eq!(answers, [answer_line(&answer)]);
    }

    #[test]
    fn the_note_says_what_a_provider_written_in_rust_prints() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let note = std::fs::read_to_string(root.join("docs/execution-model.html")).unwrap();
        let from = note.find(r#"id="harness""#).unwrap();
        let harness = &note[from..];
        let harness = &harness[..harness.find("</section>").unwrap()];
        for want in [
            "A provider written in Rust",
            "<code>serde_json</code>",
            "<code>Machine::new</code>",
            "<code>DockerEndpoint::new</code>",
        ] {
            assert!(harness.contains(want), "the note lacks {want:?}");
        }
        for gone in ["MachineAnswer", "DockerAnswer", "PortsAnswer"] {
            assert!(!harness.contains(gone), "the note names {gone}");
        }
    }

    #[test]
    fn the_note_names_the_definition_files_and_what_check_may_print() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let note = std::fs::read_to_string(root.join("docs/execution-model.html")).unwrap();
        let from = note.find(r#"id="harness""#).unwrap();
        let harness = &note[from..];
        let harness = &harness[..harness.find("</section>").unwrap()];
        for want in [
            "<h3>The definition</h3>",
            "crates/telepatch-harness/machine-provider.definition",
            "crates/telepatch-harness/docker-provider.definition",
            "MACHINE_DEFINITION",
            "DOCKER_DEFINITION",
            "64 lowercase hex digits",
            "the provider was built for another definition",
        ] {
            assert!(harness.contains(want), "the note lacks {want:?}");
        }
        // the README says nothing of the definition or its hash
        let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
        assert!(!readme.contains(".definition"));
    }

    #[test]
    fn up_returns_when_the_provider_exits_not_when_its_stdout_closes() {
        let d = tempfile::tempdir().unwrap();
        let go = d.path().join("go");
        // a background process the provider leaves behind holds its stdout
        let s = stub(
            d.path(),
            "m",
            &format!(
                "( i=0; while [ ! -f '{}' ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done ) &\nprintf '%s' '{GOOD_MACHINE}'",
                go.display()
            ),
        );
        let p = Providers::resolve(d.path(), Some(s.as_os_str()), None);
        let started = std::time::Instant::now();
        let r = p.machine().up(
            "case-a",
            1,
            None,
            &d.path().join("out"),
            &Running::default(),
        );
        let took = started.elapsed();
        std::fs::write(&go, "").unwrap();
        assert_eq!(r.unwrap().dest(), "bot@192.0.2.10");
        assert!(
            took < std::time::Duration::from_secs(30),
            "up took {took:?}: it waited for the background process to close stdout"
        );
    }

    #[test]
    fn a_call_signalled_before_it_starts_is_not_started() {
        let d = tempfile::tempdir().unwrap();
        let s = stub(d.path(), "m", &format!("printf '%s' '{GOOD_MACHINE}'"));
        let p = Providers::resolve(d.path(), Some(s.as_os_str()), None);
        let running = Running::default();
        running.signal(libc::SIGTERM);
        let e = p
            .machine()
            .up("case-a", 1, None, &d.path().join("out"), &running)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("not started: the run is stopping on SIGTERM"),
            "{e}"
        );
        assert!(calls(&s).is_empty(), "{:?}", calls(&s));
    }
}
