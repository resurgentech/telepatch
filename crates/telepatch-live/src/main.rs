//! The live runner: the tests of this repo that touch a real system, as
//! cases of the test harness. Its `main` gives every case to
//! [`telepatch_harness::main`], which runs them in this process, one at a
//! time. `cargo test` compiles this binary and starts no case.
//!
//! A case's name says what it needs. `docker_<name>` runs on the Docker
//! daemon the Docker provider brings up (`tests/docker-provider` in the
//! directory the runner is started in), and every Docker case of a run
//! shares that one daemon. `machine_<name>` runs the fixture site against a
//! machine of its own, which it gets from the machine provider
//! (`tests/machine-provider`). The cases are the Docker cases and then the
//! machine cases. The runner takes `--list` and one name, matched as a
//! substring: `live docker_` runs every Docker case, `live machine_` every
//! machine case, `live pkg_` the package ones, and `live --list` prints the
//! names. `just test-live [name]` builds the runner and starts it from the
//! root of the repo.
//!
//! One more argument is not for a person: `--read-openbao` is how the
//! OpenBao case starts this binary again as its child, to read through the
//! backend with the dev server's variables on that process only. It runs no
//! case.
//!
//! No path of the machine that built the runner is compiled in: what a case
//! reads from a checkout it finds from the directory the runner was started
//! in.

mod docker;
mod machine;

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut cases = docker::cases();
    cases.extend(machine::cases());
    telepatch_harness::main(&cases)
}
