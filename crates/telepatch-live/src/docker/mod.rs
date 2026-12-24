//! The Docker cases, `docker_<name>`: what the engine does in a real
//! container, on the daemon the run's Docker provider brought up. There is
//! one file for each group of cases, and each gives its cases in the order
//! they run. What they share is here:
//!
//! - [`case`] names a case and asks for the run's Docker before its body
//!   starts.
//! - [`Container`] is a plain container from the case's context. The case's
//!   own `docker` commands and the engine's transport come from it, so both
//!   reach the run's daemon.
//! - `sshd_container` is a container that runs sshd, with port 22 published.
//! - `openbao` starts its own, with port 8200 published, and reads through
//!   the OpenBao backend in a child of the runner.
//! - [`block_on`] gives an async body a runtime of its own.
//! - [`fixture`] is an os-release fixture of the engine.
//!
//! A body fails by panicking, on an `assert!` or an `expect`: the runner
//! prints the panic's message as the case's reason.

mod container;
mod sshd_container;

mod fetch;
mod git;
mod group;
mod inventory;
mod mise;
mod openbao;
mod os;
mod pkg;
mod repo;
mod resource;
mod ssh_exec;
mod sshd;
mod svc;
mod unit;
mod user;

use std::future::Future;

use telepatch::facts::os::Os;
use telepatch_harness::{Case, Context};

pub use container::Container;

/// Every Docker case, in the order `--list` prints them and a whole run
/// runs them.
///
/// The OpenBao case starts the runner again as its reading child, and that
/// child ends in here, at [`openbao::read_if_asked`]: it gets no case and
/// never reaches the harness.
pub fn cases() -> Vec<Case> {
    openbao::read_if_asked();
    [
        os::cases(),
        pkg::cases(),
        fetch::cases(),
        svc::cases(),
        unit::cases(),
        group::cases(),
        user::cases(),
        repo::cases(),
        resource::cases(),
        git::cases(),
        mise::cases(),
        sshd::cases(),
        ssh_exec::cases(),
        inventory::cases(),
        openbao::cases(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The case `docker_<name>`. It asks for the run's Docker before `body`
/// starts, so with no Docker provider the case fails with the harness's one
/// line, `no docker provider at <path>`, and `body` does not run.
pub fn case(name: &str, body: impl Fn(&mut Context) + 'static) -> Case {
    Case::new(format!("docker_{name}"), move |cx| {
        cx.docker()?;
        body(cx);
        Ok(())
    })
}

/// Runs an async body to its end on a runtime of its own, on this thread.
pub fn block_on<F: Future>(body: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime")
        .block_on(body)
}

/// The engine's os-release fixture `name` (`ubuntu2404`), parsed. Panics
/// when the engine has none of that name.
pub fn fixture(name: &str) -> Os {
    Os::fixture(name).unwrap_or_else(|| panic!("the engine has no os-release fixture {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn an_async_body(_cx: &mut Context<'_>) {}

    #[test]
    fn a_case_is_named_docker_and_its_name_and_takes_a_plain_body_or_an_async_one() {
        fn a_body(_cx: &mut Context) {}
        let plain = case("a_body", a_body);
        assert_eq!(plain.name(), "docker_a_body");
        let with_a_runtime = case("an_async_body", |cx| block_on(an_async_body(cx)));
        assert_eq!(with_a_runtime.name(), "docker_an_async_body");
    }

    #[test]
    fn block_on_runs_an_async_body_that_sleeps_to_its_end() {
        let got = block_on(async {
            tokio::time::sleep(Duration::from_millis(1)).await;
            7
        });
        assert_eq!(got, 7);
    }

    #[test]
    fn fixture_is_the_engines_own_for_the_name() {
        assert_eq!(fixture("ubuntu2404").codename(), Some("noble"));
    }

    #[test]
    #[should_panic(expected = "the engine has no os-release fixture ubuntu0000")]
    fn a_fixture_the_engine_does_not_have_is_a_panic_that_names_it() {
        fixture("ubuntu0000");
    }
}
