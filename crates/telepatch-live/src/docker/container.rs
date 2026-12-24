//! A plain container of a Docker case: `docker run -d --rm --name <name>
//! <image> sleep infinity` on the run's daemon, started through the case's
//! context. The runner removes it when the case ends. It carries the run's
//! Docker, so the case's own `docker` commands and the engine's transport
//! reach the daemon the container is on.

use std::process::Command;

use telepatch::transport::docker::DockerTransport;
use telepatch_harness::{Context, Docker, DockerError};

pub struct Container {
    /// The container's name on the run's daemon.
    pub name: String,
    docker: Docker,
}

impl Container {
    /// Starts a container of `image` through the case's context (the daemon
    /// pulls the image when it is missing). Panics with the harness's error
    /// on failure.
    pub fn start(cx: &mut Context, image: &str) -> Container {
        Container::try_start(cx, image).unwrap_or_else(|e| panic!("{e}"))
    }

    /// [`Container::start`] that returns the harness's error.
    pub fn try_start(cx: &mut Context, image: &str) -> Result<Container, DockerError> {
        let docker = cx.docker()?;
        let started = cx.container(image)?;
        Ok(Container {
            name: started.name().to_string(),
            docker,
        })
    }

    /// A `docker` command of the case's own on the run's daemon
    /// ([`Docker::command`]): the endpoint is on its environment, its stdin
    /// is /dev/null and it has no argument yet.
    pub fn docker(&self) -> Command {
        self.docker.command()
    }

    /// The engine's Docker transport for the run's daemon
    /// ([`Docker::transport`]). The caller maps its host name to this
    /// container: `.container("c", &ctr.name)`.
    pub fn transport(&self) -> DockerTransport {
        self.docker.transport()
    }
}
