//! Docker for a case: the daemon the Docker provider brings up, or local
//! Docker when there is no file at the provider's path.
//!
//! The source is decided at a run's first ask, and the run says which in one
//! line before anything is started. A provider that is in place and fails, at
//! `check` or at `up`, fails the case: local Docker is not tried. The harness
//! checks nothing about the daemon, labels nothing and has no flag that
//! allows or forbids local Docker; where Docker work runs is decided by
//! whoever puts the provider in place.
//!
//! Every `docker` command the harness runs is given the endpoint on its
//! environment ([`Docker::set_env`]), and a case puts it on a process of its
//! own the same way. A container is started one way only, `docker run -d --rm
//! --name <name> <image> sleep infinity`, and removed with `docker rm -f`
//! when the case ends.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

use crate::cleanup::Cleanup;
use crate::provider::{DockerEndpoint, DockerProvider, ProviderError, Providers};

const HOST_ENV: &str = "DOCKER_HOST";
const CONTEXT_ENV: &str = "DOCKER_CONTEXT";
/// A failed command's error carries at most this many of the last stderr lines.
const TAIL_LINES: usize = 10;

/// The Docker a case got: the endpoint a provider's `up` named, or local
/// Docker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Docker {
    via: Via,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Via {
    Provider(DockerEndpoint),
    /// The runner's own `DOCKER_HOST` and `DOCKER_CONTEXT`, as they were at the
    /// run's first ask; `None` for a variable that was not set.
    Local {
        host: Option<OsString>,
        context: Option<OsString>,
    },
}

impl Docker {
    /// Local Docker as a `docker` command with this `DOCKER_HOST` and
    /// `DOCKER_CONTEXT` reaches it.
    pub(crate) fn local(host: Option<OsString>, context: Option<OsString>) -> Docker {
        Docker {
            via: Via::Local { host, context },
        }
    }

    /// Local Docker as this process's `docker` command reaches it.
    fn local_from_env() -> Docker {
        Docker::local(std::env::var_os(HOST_ENV), std::env::var_os(CONTEXT_ENV))
    }

    pub(crate) fn provided(endpoint: DockerEndpoint) -> Docker {
        Docker {
            via: Via::Provider(endpoint),
        }
    }

    /// The provider's endpoint; `None` for local Docker, for which nothing
    /// names a publish address, a connect address or ports.
    pub fn endpoint(&self) -> Option<&DockerEndpoint> {
        match &self.via {
            Via::Provider(e) => Some(e),
            Via::Local { .. } => None,
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self.via, Via::Local { .. })
    }

    /// Puts the endpoint on `cmd`'s environment. For a provider's endpoint,
    /// `DOCKER_HOST` is its `docker_host` and `DOCKER_CONTEXT` is removed. For local
    /// Docker, each of the two is set to the runner's own value, or removed
    /// when the runner had none, so the command reaches the daemon the
    /// person's `docker` reaches: their `DOCKER_HOST`, their context, or the
    /// default socket.
    pub fn set_env<'c>(&self, cmd: &'c mut Command) -> &'c mut Command {
        match &self.via {
            Via::Provider(e) => cmd.env(HOST_ENV, e.docker_host()).env_remove(CONTEXT_ENV),
            Via::Local { host, context } => {
                set_or_remove(cmd, HOST_ENV, host.as_deref());
                set_or_remove(cmd, CONTEXT_ENV, context.as_deref())
            }
        }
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

fn set_or_remove<'c>(cmd: &'c mut Command, key: &str, value: Option<&OsStr>) -> &'c mut Command {
    match value {
        Some(v) => cmd.env(key, v),
        None => cmd.env_remove(key),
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

/// Why a container could not be started or removed.
#[derive(Debug)]
pub enum DockerError {
    /// The case could not get its Docker.
    Provider(ProviderError),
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

/// Which Docker a run uses, decided at its first ask, and whether the
/// provider's `check` passed in the run.
#[derive(Debug, Default)]
pub(crate) struct DockerRun {
    source: Option<Source>,
    checked: bool,
}

#[derive(Debug, Clone)]
enum Source {
    Provider,
    Local(Docker),
}

/// The line a run prints at its first ask: the provider's path, or that no
/// provider was found there.
pub(crate) fn source_line(provider: &Path, present: bool) -> String {
    if present {
        format!("docker: the provider at {}", provider.display())
    } else {
        format!(
            "docker: local, as the docker command reaches it (no provider at {})",
            provider.display()
        )
    }
}

/// Whether anything is at the provider's path. Only a path where nothing is
/// found means local Docker; anything else there, a dangling link or a file
/// that cannot be read, is a provider, whose call then fails.
fn present(path: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// The Docker of a case: at the run's first ask the source is decided and
/// its line said. With a provider, its `check` runs unless it already passed
/// in the run, then `up --name <name> --out <dir>` through the record.
pub(crate) fn ask(
    run: &mut DockerRun,
    providers: &Providers,
    cleanup: &Cleanup,
    name: &str,
    dir: &Path,
    say: &mut dyn FnMut(&str),
) -> Result<Docker, ProviderError> {
    let provider = providers.docker();
    let source = match &run.source {
        Some(s) => s.clone(),
        None => {
            let here = present(provider.path());
            say(&source_line(provider.path(), here));
            let s = if here {
                Source::Provider
            } else {
                Source::Local(Docker::local_from_env())
            };
            run.source = Some(s.clone());
            s
        }
    };
    match source {
        Source::Local(d) => Ok(d),
        Source::Provider => {
            DockerProvider::check_request(name)?;
            if !run.checked {
                provider.check(dir)?;
                run.checked = true;
            }
            cleanup
                .docker_up(&provider, name, dir)
                .map(Docker::provided)
        }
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
        let mut cmd = Command::new("docker");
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
        assert_eq!(d.endpoint(), Some(&e));
        assert!(!d.is_local());
    }

    #[test]
    fn local_docker_is_the_runners_own_variables_each_set_or_removed() {
        let mut cmd = Command::new("docker");
        cmd.env(HOST_ENV, "tcp://192.0.2.99:2375");
        Docker::local(None, Some("example".into())).set_env(&mut cmd);
        assert_eq!(
            envs(&cmd),
            vec![
                (CONTEXT_ENV.to_string(), Some("example".to_string())),
                (HOST_ENV.to_string(), None),
            ]
        );
        let d = Docker::local(Some("tcp://192.0.2.30:2375".into()), None);
        let mut cmd = Command::new("docker");
        d.set_env(&mut cmd);
        assert_eq!(
            envs(&cmd),
            vec![
                (CONTEXT_ENV.to_string(), None),
                (
                    HOST_ENV.to_string(),
                    Some("tcp://192.0.2.30:2375".to_string())
                ),
            ]
        );
        assert!(d.is_local() && d.endpoint().is_none());
    }

    #[test]
    fn the_line_names_the_absolute_path_for_both_sources() {
        let p = Path::new("/start/tests/docker-provider");
        assert_eq!(
            source_line(p, true),
            "docker: the provider at /start/tests/docker-provider"
        );
        assert_eq!(
            source_line(p, false),
            "docker: local, as the docker command reaches it (no provider at /start/tests/docker-provider)"
        );
    }

    #[test]
    fn a_dangling_link_at_the_path_is_a_provider_not_local_docker() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("docker-provider");
        assert!(!present(&p));
        std::os::unix::fs::symlink(d.path().join("gone"), &p).unwrap();
        assert!(present(&p));
    }

    #[test]
    fn an_image_that_is_not_one_plain_argument_is_refused() {
        for image in ["", "-v", "a b", "a\nb"] {
            assert!(check_image(image).is_err(), "{image:?}");
        }
        check_image("example/image:1").unwrap();
    }
}
