//! The test harness. A test that needs a machine or a Docker daemon gets it
//! from a provider: a command at a fixed place, called with a fixed set of
//! arguments, whose answer is one of two types, [`Machine`] and
//! [`DockerEndpoint`]. A provider written in Rust prints its answer with the
//! type, and the harness reads it into the same one (`provider`). The
//! contract's text is the two definition files, [`MACHINE_DEFINITION`] and
//! [`DOCKER_DEFINITION`]. Docker comes from the Docker provider only: with
//! none in place a Docker case fails with one line that names the path. A case
//! starts a container from a [`ContainerRequest`], which can publish ports
//! and carry variables and a command, and nothing else (`docker`). A test
//! binary's `main` calls [`main`] with its cases, which
//! runs them one at a time (`runner`). A case starts a site binary and reads
//! its run log back into the engine's event type (`site`). A comparison runs
//! Ansible on one machine and the site on the next, and compares what the two
//! hold (`ansible`, `comparison`). The binary `harness-compare` runs the
//! comparisons that a site's case file names (`cases`).

pub mod ansible;
pub mod cases;
pub mod cleanup;
pub mod comparison;
pub mod docker;
pub mod machine;
pub mod provider;
pub mod runner;
pub mod site;

pub use ansible::{Ansible, AnsibleError, AnsibleRun};
pub use cases::{CaseEntry, CaseFile, CaseFileError};
pub use cleanup::{Cleanup, DownError, DownErrors};
pub use comparison::{Compared, Comparison};
pub use docker::{Container, ContainerRequest, Docker, DockerError};
pub use machine::MachineError;
pub use provider::{
    DOCKER_DEFINITION, DOCKER_PROVIDER_ENV, DockerEndpoint, DockerProvider, MACHINE_DEFINITION,
    MACHINE_PROVIDER_ENV, Machine, MachineProvider, Ports, ProviderError, ProviderKind, Providers,
    docker_definition_hash, machine_definition_hash,
};
pub use runner::{Case, CaseError, CaseResult, Context, main, run_with};
pub use site::{Closing, Site, SiteError, SiteRun};

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
