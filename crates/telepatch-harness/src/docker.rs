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
//! never used. A case puts the endpoint on a process of its own the same way.
//! A container is started one way only, `docker run -d --rm --name <name>
//! <image> sleep infinity`, and removed with `docker rm -f` when the case
//! ends.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use crate::cleanup::{Cleanup, DownErrors};
use crate::provider::{DockerEndpoint, DockerProvider, ProviderError, Providers};

const HOST_ENV: &str = "DOCKER_HOST";
const CONTEXT_ENV: &str = "DOCKER_CONTEXT";
/// A failed command's error carries at most this many of the last stderr lines.
const TAIL_LINES: usize = 10;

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

    /// Runs `docker <args>` with the endpoint, stdin from /dev/null, and
    /// fails with the end of its stderr when it exits non-zero.
    fn run(&self, args: &[&str]) -> Result<(), DockerError> {
        let call = format!("docker {}", args.join(" "));
        let mut cmd = Command::new("docker");
        cmd.args(args).stdin(Stdio::null());
        self.set_env(&mut cmd);
        let out = cmd.output().map_err(|error| DockerError::Start {
            call: call.clone(),
            error,
        })?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        Err(DockerError::Exit {
            call,
            status: out.status,
            tail: lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n"),
        })
    }
}

/// A container a case started through its context. It is removed when the
/// case ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    name: String,
}

impl Container {
    pub fn name(&self) -> &str {
        &self.name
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
pub(crate) fn check_image(image: &str) -> Result<(), DockerError> {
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

/// `docker run -d --rm --name <name> <image> sleep infinity`.
pub(crate) fn start(docker: &Docker, name: &str, image: &str) -> Result<Container, DockerError> {
    check_image(image)?;
    docker.run(&[
        "run", "-d", "--rm", "--name", name, image, "sleep", "infinity",
    ])?;
    Ok(Container {
        name: name.to_string(),
    })
}

/// `docker rm -f <name>`.
pub(crate) fn remove(docker: &Docker, name: &str) -> Result<(), DockerError> {
    docker.run(&["rm", "-f", name])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    use crate::provider::Ports;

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
    fn an_image_that_is_not_one_plain_argument_is_refused() {
        for image in ["", "-v", "a b", "a\nb"] {
            assert!(check_image(image).is_err(), "{image:?}");
        }
        check_image("example/image:1").unwrap();
    }
}
