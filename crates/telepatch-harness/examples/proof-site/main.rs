//! The one-role site of the harness's proofs: `proof-site plan proof --distro
//! ubuntu2404` prints the plan's sentences (`--shell` prints the windows, the
//! op ids and the shell instead), and `proof-site run proof --host
//! bot@192.0.2.10` installs the one package on a machine. `just prove-machine`
//! and `just prove-comparison` run it through the harness.

mod playbook;

use std::process::ExitCode;

fn main() -> ExitCode {
    telepatch::cli::main(&[playbook::playbook()]).run()
}
