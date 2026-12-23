//! The test harness. A test that needs a machine or a Docker daemon gets it
//! from a provider: a command at a fixed place, called with a fixed set of
//! arguments, whose answer is read into a type (`provider`), or Docker from
//! local Docker when there is no Docker provider (`docker`). A test binary's
//! `main` calls [`main`] with its cases, which runs them one at a time
//! (`runner`). A case starts a site binary and reads its run log back
//! into the engine's event type (`site`). A comparison runs Ansible on one
//! machine and the site on the next, and compares what the two hold
//! (`ansible`, `comparison`).

pub mod ansible;
pub mod cleanup;
pub mod comparison;
pub mod docker;
pub mod machine;
pub mod provider;
pub mod runner;
pub mod site;

pub use ansible::{Ansible, AnsibleError, AnsibleRun};
pub use cleanup::{Cleanup, DownError, DownErrors};
pub use comparison::{Compared, Comparison};
pub use docker::{Container, Docker, DockerError};
pub use machine::MachineError;
pub use provider::{
    DOCKER_PROVIDER_ENV, DockerEndpoint, DockerProvider, MACHINE_PROVIDER_ENV, Machine,
    MachineProvider, Ports, ProviderError, ProviderKind, Providers,
};
pub use runner::{Case, CaseError, CaseResult, Context, main, run_with};
pub use site::{Closing, Site, SiteError, SiteRun};

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
