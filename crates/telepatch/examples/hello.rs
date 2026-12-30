//! A tiny playbook binary: `hello plan hello --distro ubuntu2404` prints
//! what the playbook asks for in sentences (`--shell` prints the windows, the
//! op ids and the shell instead), and `hello run hello --local` applies it.
//! Built static by `just musl-example`.

use serde::Deserialize;
use std::process::ExitCode;
use telepatch::{Host, Playbook, playbook, role, sh};

#[derive(Deserialize, Default)]
struct Vars {
    #[serde(default)]
    greeting: String,
}

#[role]
fn hello(h: &Host<Vars>) {
    sh!(h, "echo hello from telepatch");
    h.file("/tmp/telepatch-hello")
        .content(format!("{}\n", h.vars.greeting));
}

#[playbook]
fn site(h: &Host<Vars>) {
    hello(h).await;
}

fn main() -> ExitCode {
    telepatch::cli::main(&[Playbook::new("hello", site)]).run()
}
