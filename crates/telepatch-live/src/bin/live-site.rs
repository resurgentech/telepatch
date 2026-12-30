//! The fixture site of the live runner: the engine's command line over the
//! playbooks of [`telepatch_live::site`]. `live-site list` prints their
//! names, `live-site plan services --distro ubuntu2404` prints a plan as its
//! sentences (`--shell` prints the windows, the op ids and the shell
//! instead), and
//! `live-site run reboot --host bot@192.0.2.10 --vars vars/reboot.toml`
//! applies one to a machine. `just live-bin` and `just test-live` build it
//! static, for `x86_64-unknown-linux-musl`, and put it beside the runner:
//! one playbook is run on the machine itself, with `--local`.

use std::process::ExitCode;

fn main() -> ExitCode {
    telepatch::cli::main(&telepatch_live::site::playbooks()).run()
}
