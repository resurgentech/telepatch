//! Docker for a run: the one daemon the Docker provider brings up, and no
//! other.
//!
//! All Docker cases of a run share one daemon. The provider is called at the
//! run's first ask: `check`, then `up --name <label>-docker --out
//! <start>/target/harness/<label>/_docker`. Every later ask, in that case or a
//! later one, gets the same [`Docker`], and the provider is not called. Its
//! `down` comes once, when the run ends.
//!
//! With nothing at the provider's path a case that asks for Docker fails with
//! one line that names the path, and no `docker` command is run. A provider
//! that is in place and fails, at `check` or at `up`, fails the case that
//! asked; each later case that asks fails with the same reason, and the
//! provider is not called again. The harness checks nothing about the daemon
//! and labels nothing; whether the daemon is on this machine is the
//! provider's business.
//!
//! Every `docker` command the harness runs is given the endpoint on its
//! environment ([`Docker::set_env`]): `DOCKER_HOST` from the provider's
//! answer, and `DOCKER_CONTEXT` removed. The runner's own two variables are
//! never used. A case gets the endpoint the same way: [`Docker::command`] is
//! a `docker` command of its own with the endpoint on it, and
//! [`Docker::transport`] is the engine's Docker transport for the run's
//! daemon, so a playbook is applied to a container in the runner's own
//! process.
//!
//! A case starts a container from a [`ContainerRequest`]: an image, container
//! ports to publish, environment variables, and a command in place of `sleep
//! infinity`. A request has no other field, so no privilege, volume, network
//! or raw flag reaches `docker run`. With an image alone the line is `docker
//! run -d --rm --name <name> <image> sleep infinity`. For each published
//! port the harness picks a host port from the endpoint's range and passes
//! `-p <publish_addr>:<P>:<port>`; when Docker says the port is taken it
//! removes what the failed start left and tries the next. The case reads the
//! host port and where to dial back from the [`Container`]. Every container
//! is removed with `docker rm -f` when its case ends.

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};

use telepatch::transport::docker::DockerTransport;

use crate::cleanup::{Cleanup, DownErrors};
use crate::provider::{DockerEndpoint, DockerProvider, Ports, ProviderError, Providers};

const HOST_ENV: &str = "DOCKER_HOST";
const CONTEXT_ENV: &str = "DOCKER_CONTEXT";
/// A failed command's error carries at most this many of the last stderr lines.
const TAIL_LINES: usize = 10;
/// A word of a container's command longer than this is cut in an error.
const SHOWN_CHARS: usize = 80;

/// The Docker a case got: the endpoint the provider's `up` named for the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Docker {
    endpoint: DockerEndpoint,
}

impl Docker {
    pub(crate) fn provided(endpoint: DockerEndpoint) -> Docker {
        Docker { endpoint }
    }

    /// The provider's endpoint.
    pub fn endpoint(&self) -> &DockerEndpoint {
        &self.endpoint
    }

    /// Puts the endpoint on `cmd`'s environment: `DOCKER_HOST` is the
    /// provider's `docker_host` and `DOCKER_CONTEXT` is removed, whatever
    /// the runner's own variables are.
    pub fn set_env<'c>(&self, cmd: &'c mut Command) -> &'c mut Command {
        cmd.env(HOST_ENV, self.endpoint.docker_host())
            .env_remove(CONTEXT_ENV)
    }

    /// A `docker` command with the endpoint on its environment
    /// ([`Docker::set_env`]), stdin from /dev/null and no argument yet: the
    /// `docker` a case runs itself.
    pub fn command(&self) -> Command {
        let mut cmd = Command::new("docker");
        cmd.stdin(Stdio::null());
        self.set_env(&mut cmd);
        cmd
    }

    /// The engine's Docker transport for the run's daemon: its `docker exec`
    /// gets `DOCKER_HOST` as the provider's `docker_host` and an empty
    /// `DOCKER_CONTEXT`, which names no context, so it reaches the endpoint
    /// whatever the runner's own two variables are. A transport adds
    /// variables and removes none, so the context is emptied where
    /// [`Docker::set_env`] removes it. The caller maps its host names to
    /// containers on what this returns.
    pub fn transport(&self) -> DockerTransport {
        DockerTransport::new()
            .env(HOST_ENV, self.endpoint.docker_host())
            .env(CONTEXT_ENV, "")
    }

    /// Runs `docker <args>` with the endpoint and stdin from /dev/null, to
    /// its end. `call` is what an error names the command as.
    fn output<S: AsRef<OsStr>>(&self, call: &str, args: &[S]) -> Result<Output, DockerError> {
        let mut cmd = self.command();
        cmd.args(args);
        cmd.output().map_err(|error| DockerError::Start {
            call: call.to_string(),
            error,
        })
    }
}

/// The error of a `docker` command that exited non-zero: the end of its stderr.
fn failed(call: String, status: ExitStatus, stderr: &str) -> DockerError {
    let lines: Vec<&str> = stderr.lines().collect();
    DockerError::Exit {
        call,
        status,
        tail: lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n"),
    }
}

/// What a case asks for when it starts a container: an image, container
/// ports to publish, environment variables, and a command in place of `sleep
/// infinity`. There is no other field, so a request cannot carry a
/// privilege, a volume, a network or a raw flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerRequest {
    image: String,
    ports: Vec<u16>,
    env: Vec<(String, String)>,
    command: Vec<String>,
}

impl ContainerRequest {
    /// A container of `image` that publishes nothing, has no variable of the
    /// case's and runs `sleep infinity`.
    pub fn new(image: impl Into<String>) -> ContainerRequest {
        ContainerRequest {
            image: image.into(),
            ports: Vec::new(),
            env: Vec::new(),
            command: Vec::new(),
        }
    }

    /// Publishes the container's TCP port `port` on a host port the harness
    /// picks from the endpoint's range. [`Container::host_port`] and
    /// [`Container::dial`] read it back.
    pub fn publish(mut self, port: u16) -> ContainerRequest {
        self.ports.push(port);
        self
    }

    /// Sets the variable `name` to `value` in the container.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> ContainerRequest {
        self.env.push((name.into(), value.into()));
        self
    }

    /// Runs `program` with `args` in place of `sleep infinity`. Every word
    /// comes after the image, so Docker reads none of them as a flag of its
    /// own.
    pub fn command<I, S>(mut self, program: impl Into<String>, args: I) -> ContainerRequest
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.command = std::iter::once(program.into())
            .chain(args.into_iter().map(Into::into))
            .collect();
        self
    }

    /// Refuses, whatever the endpoint is: an image that is not one plain
    /// argument, a port of 0, a port given twice, and a variable whose name
    /// is empty or holds `=`.
    pub(crate) fn check(&self) -> Result<(), DockerError> {
        check_image(&self.image)?;
        let refuse = |why: String| Err(DockerError::Request { why });
        for (i, port) in self.ports.iter().enumerate() {
            if *port == 0 {
                return refuse("port 0 cannot be published".to_string());
            }
            if self.ports[..i].contains(port) {
                return refuse(format!("container port {port} is published twice"));
            }
        }
        for (name, _) in &self.env {
            if name.is_empty() {
                return refuse("a variable has an empty name".to_string());
            }
            if name.contains('=') {
                return refuse(format!("variable name {name:?} holds ="));
            }
        }
        Ok(())
    }

    /// The arguments of the `docker run` that starts the request as `name`,
    /// with the nth published port on the nth of `host`, and the one line an
    /// error names that command as. The line leaves out each variable's
    /// value and cuts a long or many-line word of the command.
    fn run_line(&self, name: &str, publish: Ipv4Addr, host: &[u16]) -> (Vec<String>, String) {
        let mut args: Vec<String> = ["run", "-d", "--rm", "--name", name]
            .map(String::from)
            .to_vec();
        for (port, at) in self.ports.iter().zip(host) {
            args.extend(["-p".to_string(), format!("{publish}:{at}:{port}")]);
        }
        let mut shown = args.clone();
        for (k, v) in &self.env {
            args.extend(["-e".to_string(), format!("{k}={v}")]);
            shown.extend(["-e".to_string(), format!("{k}=...")]);
        }
        args.push(self.image.clone());
        shown.push(self.image.clone());
        if self.command.is_empty() {
            args.extend(["sleep", "infinity"].map(String::from));
            shown.extend(["sleep", "infinity"].map(String::from));
        } else {
            args.extend(self.command.iter().cloned());
            shown.extend(self.command.iter().map(|w| shown_word(w)));
        }
        (args, format!("docker {}", shown.join(" ")))
    }
}

/// `word` as an error shows it: whole when it is one line of at most
/// [`SHOWN_CHARS`] characters, and otherwise the start of its first line
/// and `...`.
fn shown_word(word: &str) -> String {
    let line = word.split(char::is_control).next().unwrap_or_default();
    if line.len() == word.len() && word.chars().count() <= SHOWN_CHARS {
        return word.to_string();
    }
    let start: String = line.chars().take(SHOWN_CHARS).collect();
    format!("{start}...")
}

/// A container a case started through its context. It is removed when the
/// case ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    name: String,
    /// The endpoint's `connect_addr`.
    connect_addr: Ipv4Addr,
    /// Each published container port and the host port it is on.
    published: Vec<(u16, u16)>,
}

impl Container {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The host port the container's `container_port` is published on; none
    /// when the request did not publish it.
    pub fn host_port(&self, container_port: u16) -> Option<u16> {
        self.published
            .iter()
            .find(|(port, _)| *port == container_port)
            .map(|(_, at)| *at)
    }

    /// Where the machine the cases run on connects to reach the container's
    /// `container_port`: the endpoint's `connect_addr` and the host port,
    /// printed as `<connect_addr>:<P>`. None when the request did not publish
    /// it.
    pub fn dial(&self, container_port: u16) -> Option<SocketAddrV4> {
        self.host_port(container_port)
            .map(|at| SocketAddrV4::new(self.connect_addr, at))
    }
}

/// Why a case could not get Docker, or a container could not be started or
/// removed.
#[derive(Debug)]
pub enum DockerError {
    /// The provider failed when this case asked for the run's Docker.
    Provider(ProviderError),
    /// The provider failed when an earlier case asked, and was not called
    /// again; `why` is what that case was told.
    Earlier { why: String },
    /// The harness refused the request before running `docker`.
    Request { why: String },
    /// `docker` could not be started.
    Start { call: String, error: io::Error },
    /// `docker` exited non-zero; `tail` is the end of its stderr.
    Exit {
        call: String,
        status: ExitStatus,
        tail: String,
    },
    /// The endpoint's `range` has no host port left for the `wanted` ports
    /// a request publishes: `held` of its ports are published by the case's
    /// own containers, and Docker said `refused` more were taken.
    PortsTaken {
        range: Ports,
        wanted: usize,
        held: usize,
        refused: usize,
    },
}

impl fmt::Display for DockerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DockerError::Provider(e) => write!(f, "{e}"),
            DockerError::Earlier { why } => write!(f, "{why}"),
            DockerError::Request { why } => write!(f, "refused before running docker: {why}"),
            DockerError::Start { call, error } => {
                write!(f, "{call}: cannot start docker: {error}")
            }
            DockerError::Exit { call, status, tail } => {
                write!(f, "{call} failed ({status})")?;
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
            DockerError::PortsTaken {
                range,
                wanted,
                held,
                refused,
            } => {
                let Ports { first, last } = *range;
                let left = range_size(*range).saturating_sub(held + refused);
                if left == 0 {
                    write!(
                        f,
                        "every port of the endpoint's range {first}-{last} is taken: {held}"
                    )?;
                } else {
                    write!(
                        f,
                        "{wanted} ports to publish, and the endpoint's range {first}-{last} has {left} left: {held} are taken"
                    )?;
                }
                write!(f, " by this case's containers, {refused} as docker said")
            }
        }
    }
}

impl std::error::Error for DockerError {}

impl From<ProviderError> for DockerError {
    fn from(e: ProviderError) -> DockerError {
        DockerError::Provider(e)
    }
}

/// The Docker of a run: the one daemon its cases share.
pub(crate) struct DockerRun {
    /// The daemon's name, `<label>-docker`. A machine's name ends in the
    /// label, so the two never meet.
    name: String,
    /// The daemon's directory, `_docker` in the run's: its `--out`, and where
    /// the provider's calls are logged. A case name starts with a letter or a
    /// digit, so no case's directory is this one.
    dir: PathBuf,
    /// The daemon's own record. The record of the cases' machines is finished
    /// when each case ends; this one when the run ends.
    record: Cleanup,
    /// What the run's one ask of the provider got: the Docker, or why there
    /// is none. Nothing until a case asks.
    asked: Option<Result<Docker, String>>,
}

impl DockerRun {
    /// For the run `label`, whose files are under `base`. Nothing is called
    /// and no directory is made.
    pub(crate) fn new(label: &str, base: &Path) -> DockerRun {
        DockerRun {
            name: format!("{label}-docker"),
            dir: base.join("_docker"),
            record: Cleanup::new(),
            asked: None,
        }
    }

    /// The run's Docker. The first ask calls the provider: `check`, then `up
    /// --name <label>-docker --out <dir>` through the record. Every later ask
    /// gets what the first got, the same Docker or the same reason, and the
    /// provider is not called. With nothing at the provider's path the reason
    /// is `no docker provider at <path>`, and no `docker` command is run.
    pub(crate) fn ask(&mut self, providers: &Providers) -> Result<Docker, DockerError> {
        match &self.asked {
            Some(Ok(d)) => return Ok(d.clone()),
            Some(Err(why)) => return Err(DockerError::Earlier { why: why.clone() }),
            None => {}
        }
        let got = self.bring_up(providers);
        self.asked = Some(match &got {
            Ok(d) => Ok(d.clone()),
            Err(e) => Err(e.to_string()),
        });
        got.map_err(DockerError::Provider)
    }

    fn bring_up(&self, providers: &Providers) -> Result<Docker, ProviderError> {
        let provider = providers.docker();
        DockerProvider::check_request(&self.name)?;
        provider.check(&self.dir)?;
        self.record
            .docker_up(&provider, &self.name, &self.dir)
            .map(Docker::provided)
    }

    /// The run's Docker, if a case asked for it and got it.
    pub(crate) fn docker(&self) -> Option<&Docker> {
        self.asked.as_ref()?.as_ref().ok()
    }

    /// Takes the daemon down when the run ends: one `down` if its `up` was
    /// started, whether or not the `up` succeeded, and none otherwise. A
    /// `down` that failed is not tried again.
    pub(crate) fn finish(&self) -> Result<(), DownErrors> {
        self.record.finish()
    }
}

/// An image is not empty, has no whitespace or control character, and does
/// not start with `-`, so it is one argument that `docker run` reads as the image.
fn check_image(image: &str) -> Result<(), DockerError> {
    if image.is_empty()
        || image.starts_with('-')
        || image.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(DockerError::Request {
            why: format!(
                "image {image:?}: not empty, no space or control character, not starting with -"
            ),
        });
    }
    Ok(())
}

/// How many ports `range` holds.
fn range_size(range: Ports) -> usize {
    usize::from(range.last.saturating_sub(range.first)) + 1
}

/// The `wanted` lowest ports of `range` that are in neither list; none when
/// the range has fewer.
fn free_ports(range: Ports, held: &[u16], refused: &[u16], wanted: usize) -> Option<Vec<u16>> {
    let free: Vec<u16> = (range.first..=range.last)
        .filter(|p| !held.contains(p) && !refused.contains(p))
        .take(wanted)
        .collect();
    (free.len() == wanted).then_some(free)
}

/// Docker's words for a host port that is already bound.
fn says_port_taken(stderr: &str) -> bool {
    stderr.contains("port is already allocated") || stderr.contains("address already in use")
}

/// Which of the host ports `tried` a failed start's stderr names, as
/// `:<port>` with no digit after it. All of them when it names none.
fn ports_named(stderr: &str, tried: &[u16]) -> Vec<u16> {
    let named: Vec<u16> = tried
        .iter()
        .copied()
        .filter(|p| {
            let at = format!(":{p}");
            stderr
                .match_indices(&at)
                .any(|(i, _)| !stderr[i + at.len()..].starts_with(|c: char| c.is_ascii_digit()))
        })
        .collect();
    if named.is_empty() {
        tried.to_vec()
    } else {
        named
    }
}

/// The containers of one case: every name it gave to `docker run`, and the
/// host ports the ones that started are published on.
#[derive(Debug, Default)]
pub(crate) struct Containers {
    /// In the order given. A name whose run failed is here too.
    names: Vec<String>,
    held: Vec<u16>,
}

impl Containers {
    /// How many names the case gave to `docker run`.
    pub(crate) fn given(&self) -> usize {
        self.names.len()
    }

    /// Starts `request` as `name`: `docker run -d --rm --name <name> [-p
    /// <publish_addr>:<P>:<port>]... [-e <NAME>=<value>]... <image>
    /// <command>`, where the command is `sleep infinity` when the request
    /// has none.
    ///
    /// Each `<P>` is the lowest port of the endpoint's range that no
    /// container of the case is published on and that Docker has not said is
    /// taken. When a run fails with `port is already allocated` or `address
    /// already in use`, what it left is removed with `docker rm -f <name>`
    /// and the ports its stderr names are passed over, all of the run's when
    /// it names none; then the run is made again. Whether that removal
    /// succeeded is not looked at: Docker may have removed the container
    /// itself, and a name that is still there fails the next run. Any other
    /// failure is returned at once.
    ///
    /// Refused before `docker` runs: what [`ContainerRequest::check`]
    /// refuses, more ports than the range holds, and more than it has left.
    /// The name is the case's only once it was given to `docker run`.
    pub(crate) fn start(
        &mut self,
        docker: &Docker,
        name: &str,
        request: &ContainerRequest,
    ) -> Result<Container, DockerError> {
        request.check()?;
        let endpoint = docker.endpoint();
        let range = endpoint.ports();
        let wanted = request.ports.len();
        if wanted > range_size(range) {
            return Err(DockerError::Request {
                why: format!(
                    "{wanted} ports to publish, and the endpoint's range {}-{} holds {}",
                    range.first,
                    range.last,
                    range_size(range)
                ),
            });
        }
        let mut refused: Vec<u16> = Vec::new();
        let mut given = false;
        loop {
            let Some(host) = free_ports(range, &self.held, &refused, wanted) else {
                return Err(DockerError::PortsTaken {
                    range,
                    wanted,
                    held: self.held.len(),
                    refused: refused.len(),
                });
            };
            // kept before the first run, so a run that failed half way is
            // removed too
            if !given {
                self.names.push(name.to_string());
                given = true;
            }
            let (args, call) = request.run_line(name, endpoint.publish_addr(), &host);
            let out = docker.output(&call, &args)?;
            if out.status.success() {
                self.held.extend(&host);
                return Ok(Container {
                    name: name.to_string(),
                    connect_addr: endpoint.connect_addr(),
                    published: request.ports.iter().copied().zip(host).collect(),
                });
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            if host.is_empty() || !says_port_taken(&stderr) {
                return Err(failed(call, out.status, &stderr));
            }
            let _ = remove(docker, name);
            refused.extend(ports_named(&stderr, &host));
        }
    }

    /// Removes every container whose name was given to `docker run`, the
    /// last first, and holds no port after. Why each removal that failed did.
    pub(crate) fn remove_all(&mut self, docker: &Docker) -> Vec<String> {
        self.held.clear();
        self.names
            .drain(..)
            .rev()
            .filter_map(|n| {
                remove(docker, &n)
                    .err()
                    .map(|e| format!("container {n} was not removed: {e}"))
            })
            .collect()
    }
}

/// `docker rm -f <name>`.
fn remove(docker: &Docker, name: &str) -> Result<(), DockerError> {
    let args = ["rm", "-f", name];
    let call = format!("docker {}", args.join(" "));
    let out = docker.output(&call, &args)?;
    if out.status.success() {
        return Ok(());
    }
    Err(failed(
        call,
        out.status,
        &String::from_utf8_lossy(&out.stderr),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envs(cmd: &Command) -> Vec<(String, Option<String>)> {
        let mut v: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_providers_endpoint_is_its_docker_host_and_no_context() {
        let e = DockerEndpoint::new(
            "unix:///run/tp/docker.sock",
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(192, 0, 2, 20),
            Ports {
                first: 42201,
                last: 42208,
            },
        )
        .unwrap();
        let d = Docker::provided(e.clone());
        // the runner's own values on the command are replaced or removed
        let mut cmd = Command::new("docker");
        cmd.env(HOST_ENV, "tcp://192.0.2.99:2375")
            .env(CONTEXT_ENV, "example");
        d.set_env(&mut cmd);
        assert_eq!(
            envs(&cmd),
            vec![
                (CONTEXT_ENV.to_string(), None),
                (
                    HOST_ENV.to_string(),
                    Some("unix:///run/tp/docker.sock".to_string())
                ),
            ]
        );
        assert_eq!(d.endpoint(), &e);
    }

    #[test]
    fn a_command_is_docker_with_the_endpoint_and_no_argument() {
        let e = DockerEndpoint::new(
            "unix:///run/tp/docker.sock",
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(192, 0, 2, 20),
            Ports {
                first: 42201,
                last: 42208,
            },
        )
        .unwrap();
        let cmd = Docker::provided(e).command();
        assert_eq!(cmd.get_program(), "docker");
        assert_eq!(cmd.get_args().count(), 0);
        assert_eq!(
            envs(&cmd),
            vec![
                (CONTEXT_ENV.to_string(), None),
                (
                    HOST_ENV.to_string(),
                    Some("unix:///run/tp/docker.sock".to_string())
                ),
            ]
        );
    }

    #[test]
    fn an_image_that_is_not_one_plain_argument_is_refused() {
        for image in ["", "-v", "a b", "a\nb"] {
            assert!(check_image(image).is_err(), "{image:?}");
        }
        check_image("example/image:1").unwrap();
    }

    const IMAGE: &str = "example/image:1";

    #[test]
    fn a_request_has_an_image_ports_variables_and_a_command_and_no_other_field() {
        // every field by name: one more field is a compile error here
        let ContainerRequest {
            image,
            ports,
            env,
            command,
        } = ContainerRequest::new(IMAGE)
            .publish(22)
            .publish(8200)
            .env("A", "b")
            .command("bash", ["-c", "true"]);
        assert_eq!(image, IMAGE);
        assert_eq!(ports, [22, 8200]);
        assert_eq!(env, [("A".to_string(), "b".to_string())]);
        assert_eq!(command, ["bash", "-c", "true"]);
    }

    #[test]
    fn the_run_of_an_image_alone_is_sleep_infinity_with_no_flag_more() {
        let (args, call) = ContainerRequest::new(IMAGE).run_line("one", Ipv4Addr::LOCALHOST, &[]);
        assert_eq!(
            args,
            [
                "run", "-d", "--rm", "--name", "one", IMAGE, "sleep", "infinity"
            ]
        );
        assert_eq!(
            call,
            "docker run -d --rm --name one example/image:1 sleep infinity"
        );
    }

    #[test]
    fn a_run_has_p_for_each_port_e_for_each_variable_and_the_command_after_the_image() {
        let script = "set -e\napt-get update -qq\nexec /usr/sbin/sshd -D -e $TP_SSHD_ARGS\n";
        let request = ContainerRequest::new(IMAGE)
            .publish(22)
            .publish(8200)
            .env("TP_PUBKEY", "ssh-ed25519 AAAA example")
            .env("TP_SSHD_ARGS", "")
            .command("bash", ["-c", script]);
        let (args, call) = request.run_line("one", Ipv4Addr::new(192, 0, 2, 7), &[42203, 42201]);
        assert_eq!(
            args,
            [
                "run",
                "-d",
                "--rm",
                "--name",
                "one",
                "-p",
                "192.0.2.7:42203:22",
                "-p",
                "192.0.2.7:42201:8200",
                "-e",
                "TP_PUBKEY=ssh-ed25519 AAAA example",
                "-e",
                "TP_SSHD_ARGS=",
                IMAGE,
                "bash",
                "-c",
                script,
            ]
        );
        // what an error names it as: one line, no variable's value, and the
        // script cut where its first line ends
        assert_eq!(
            call,
            "docker run -d --rm --name one -p 192.0.2.7:42203:22 -p 192.0.2.7:42201:8200 -e TP_PUBKEY=... -e TP_SSHD_ARGS=... example/image:1 bash -c set -e..."
        );
    }

    #[test]
    fn a_word_of_a_command_is_shown_whole_unless_it_is_long_or_has_more_than_one_line() {
        assert_eq!(shown_word("true"), "true");
        assert_eq!(shown_word(""), "");
        let long = "x".repeat(SHOWN_CHARS);
        assert_eq!(shown_word(&long), long);
        assert_eq!(shown_word(&format!("{long}y")), format!("{long}..."));
        assert_eq!(shown_word("a b\nc"), "a b...");
        assert_eq!(shown_word(&format!("{long}y\nz")), format!("{long}..."));
    }

    fn why_refused(request: &ContainerRequest) -> String {
        match request.check() {
            Err(DockerError::Request { why }) => why,
            other => panic!("{request:?}: {other:?}"),
        }
    }

    #[test]
    fn a_port_of_0_a_port_given_twice_and_a_variable_with_a_bad_name_are_refused() {
        let plain = || ContainerRequest::new(IMAGE);
        assert_eq!(
            why_refused(&plain().publish(22).publish(0)),
            "port 0 cannot be published"
        );
        assert_eq!(
            why_refused(&plain().publish(22).publish(80).publish(22)),
            "container port 22 is published twice"
        );
        assert_eq!(
            why_refused(&plain().env("A", "b").env("", "c")),
            "a variable has an empty name"
        );
        assert_eq!(
            why_refused(&plain().env("A=B", "c")),
            "variable name \"A=B\" holds ="
        );
        assert!(why_refused(&ContainerRequest::new("--privileged").publish(22)).contains("image"));
        // a value may be empty or hold =, and a port may be the last there is
        plain()
            .publish(65535)
            .env("A", "")
            .env("B", "c=d")
            .command("bash", ["-c", "true"])
            .check()
            .unwrap();
    }

    #[test]
    fn docker_says_a_port_is_taken_in_two_ways() {
        for taken in [
            "docker: Error response from daemon: driver failed programming external connectivity on endpoint example (0123456789ab): Bind for 127.0.0.1:42201 failed: port is already allocated.",
            "docker: Error response from daemon: failed to bind host port for 127.0.0.1:42201:172.17.0.2:22/tcp: address already in use",
        ] {
            assert!(says_port_taken(taken), "{taken}");
        }
        for other in [
            "",
            "Unable to find image 'example/image:1' locally",
            "docker: Error response from daemon: Conflict. The container name \"/one\" is already in use by container \"0123456789ab\".",
        ] {
            assert!(!says_port_taken(other), "{other}");
        }
    }

    #[test]
    fn the_ports_a_failed_start_names_are_passed_over_and_all_of_them_when_it_names_none() {
        let tried = [42201, 42202];
        assert_eq!(
            ports_named(
                "Bind for 127.0.0.1:42202 failed: port is already allocated.",
                &tried
            ),
            [42202]
        );
        assert_eq!(
            ports_named(
                "failed to bind host port for 127.0.0.1:42201:172.17.0.2:22/tcp: address already in use",
                &tried
            ),
            [42201]
        );
        assert_eq!(
            ports_named("Bind for :42201 failed; Bind for :42202", &tried),
            tried
        );
        // a longer number is another port, and the same digits with no colon
        // before them are no port
        for unnamed in [
            "port is already allocated",
            "Bind for 127.0.0.1:422021 failed: port is already allocated.",
            "endpoint 42201 of 42202: address already in use",
        ] {
            assert_eq!(ports_named(unnamed, &tried), tried, "{unnamed}");
        }
        assert_eq!(ports_named(":42201", &tried), [42201]);
    }

    #[test]
    fn the_host_ports_picked_are_the_lowest_of_the_range_that_nothing_holds() {
        let range = Ports {
            first: 42201,
            last: 42204,
        };
        assert_eq!(range_size(range), 4);
        assert_eq!(free_ports(range, &[], &[], 1), Some(vec![42201]));
        assert_eq!(
            free_ports(range, &[42201], &[42203], 2),
            Some(vec![42202, 42204])
        );
        assert_eq!(free_ports(range, &[42201], &[42203], 3), None);
        assert_eq!(
            free_ports(range, &[42201, 42202, 42203, 42204], &[], 1),
            None
        );
        // a request that publishes nothing needs none
        assert_eq!(
            free_ports(range, &[42201, 42202, 42203, 42204], &[], 0),
            Some(vec![])
        );
        // a range of one port, the last there is
        let one = Ports {
            first: 65535,
            last: 65535,
        };
        assert_eq!(range_size(one), 1);
        assert_eq!(free_ports(one, &[], &[], 1), Some(vec![65535]));
        assert_eq!(free_ports(one, &[], &[65535], 1), None);
    }

    #[test]
    fn a_container_reads_back_each_host_port_and_where_to_dial() {
        let c = Container {
            name: "one".to_string(),
            connect_addr: Ipv4Addr::new(192, 0, 2, 20),
            published: vec![(22, 42203), (8200, 42201)],
        };
        assert_eq!(c.host_port(22), Some(42203));
        assert_eq!(c.host_port(8200), Some(42201));
        let dial = c.dial(22).unwrap();
        assert_eq!(dial.to_string(), "192.0.2.20:42203");
        assert_eq!(
            (*dial.ip(), dial.port()),
            (Ipv4Addr::new(192, 0, 2, 20), 42203)
        );
        assert_eq!(c.dial(8200).unwrap().to_string(), "192.0.2.20:42201");
        // a port the request did not publish, and a host port asked for as
        // a container's
        for port in [80, 42203] {
            assert_eq!((c.host_port(port), c.dial(port)), (None, None), "{port}");
        }
    }

    #[test]
    fn the_error_for_no_port_left_names_the_range_and_who_holds_it() {
        let range = Ports {
            first: 42201,
            last: 42208,
        };
        let e = |wanted, held, refused| {
            DockerError::PortsTaken {
                range,
                wanted,
                held,
                refused,
            }
            .to_string()
        };
        assert_eq!(
            e(1, 2, 6),
            "every port of the endpoint's range 42201-42208 is taken: 2 by this case's containers, 6 as docker said"
        );
        assert_eq!(
            e(3, 5, 1),
            "3 ports to publish, and the endpoint's range 42201-42208 has 2 left: 5 are taken by this case's containers, 1 as docker said"
        );
    }
}
