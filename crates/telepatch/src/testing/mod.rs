//! Snapshot harness: trace a playbook against fixture hosts and render the
//! plan text. Later engine steps extend this module.

use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use crate::facts::os::Os;
use crate::host::Host;
use crate::plan::render_host;
use crate::role::Playbook;

pub mod fake;
mod sandbox;

pub use fake::{FakeExecutor, run_engine};
pub use sandbox::{Sandbox, sandbox};

/// A host description for tests: a name, an `Os` and variables.
pub struct FixtureHost<V> {
    pub name: String,
    pub os: Os,
    pub vars: Rc<V>,
}

impl<V> FixtureHost<V> {
    pub fn new(name: impl Into<String>, os: Os, vars: Rc<V>) -> FixtureHost<V> {
        FixtureHost {
            name: name.into(),
            os,
            vars,
        }
    }
}

/// Trace `playbook` on one host and return the plan text. Panics if the
/// playbook errors or ever returns `Pending` (nothing can wake it yet).
pub fn trace<V>(playbook: &Playbook<V>, host: &FixtureHost<V>) -> String {
    let h = Host::new(host.name.clone(), host.os.clone(), host.vars.clone());
    let mut fut = (playbook.run)(h.clone());
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(Ok(())) => {}
        Poll::Ready(Err(e)) => panic!("playbook {} failed on {}: {e}", playbook.name, host.name),
        Poll::Pending => panic!(
            "playbook {} returned Pending on {}; the harness has no resolver yet",
            playbook.name, host.name
        ),
    }
    drop(fut);
    if let Some(e) = h.snapshot().errors.first() {
        panic!("playbook {} failed on {}: {e}", playbook.name, host.name);
    }
    render_host(&host.name, &host.os, &h.snapshot())
}

/// Trace on several hosts, in order, separated by a blank line.
pub fn trace_all<V>(playbook: &Playbook<V>, hosts: &[FixtureHost<V>]) -> String {
    hosts
        .iter()
        .map(|h| trace(playbook, h))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Poll `fut` to completion on this thread. The futures the fake executor
/// produces are always ready, so a `Pending` means a bug and panics.
pub fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("block_on: future returned Pending with nothing to wake it"),
    }
}

/// Run `playbook` on one host through the engine (fake executor, every fact
/// absent) and render the optimized plan: the windows the executor received,
/// merged ops annotated with their member roles.
///
/// Does not resolve secrets. The fake executor never asks the store, so a
/// reference stays `<secret>` and a missing value is not an error.
pub fn plan<V>(playbook: &Playbook<V>, host: &FixtureHost<V>) -> String {
    plan_with(playbook, host, FakeExecutor::new())
}

/// Like [`plan`] with fixture answers for facts.
pub fn plan_with<V>(playbook: &Playbook<V>, host: &FixtureHost<V>, fake: FakeExecutor) -> String {
    let (blocking_reads, windows, reboots) = optimized(playbook, host, fake);
    crate::plan::render_windows_with(&host.name, &host.os, blocking_reads, &windows, &reboots)
}

/// The plan of [`plan`] as its sentences ([`crate::plan::Sentences::render`]):
/// the system, one line for each op after the merges with its role, its
/// subject and a verb, the reboot barriers in their places, the `sh!`
/// warnings and a count line. No window, op id, key or script is in it;
/// [`plan`] is the text that has them. The same input gives the same bytes.
pub fn plan_sentences<V>(playbook: &Playbook<V>, host: &FixtureHost<V>) -> String {
    plan_sentences_with(playbook, host, FakeExecutor::new())
}

/// Like [`plan_sentences`] with fixture answers for facts.
pub fn plan_sentences_with<V>(
    playbook: &Playbook<V>,
    host: &FixtureHost<V>,
    fake: FakeExecutor,
) -> String {
    sentences_with(playbook, host, fake).render()
}

/// The parts [`plan_sentences_with`] renders (see
/// [`crate::plan::sentences`]): the system line's words, the lines in
/// order with the barriers in place, and the warnings; the count terms are
/// [`crate::plan::Sentences::counts`].
pub fn sentences_with<V>(
    playbook: &Playbook<V>,
    host: &FixtureHost<V>,
    fake: FakeExecutor,
) -> crate::plan::Sentences {
    let (_, windows, reboots) = optimized(playbook, host, fake);
    crate::plan::sentences(&host.os, &windows, &reboots)
}

/// The plan of [`plan`] as the events `plan --json` prints (see
/// [`crate::plan::plan_events`]): one `plan_op` per op, the `plan`
/// object last. The same input gives the same events.
pub fn plan_events<V>(playbook: &Playbook<V>, host: &FixtureHost<V>) -> Vec<crate::event::Event> {
    plan_events_with(playbook, host, FakeExecutor::new())
}

/// Like [`plan_events`] with fixture answers for facts.
pub fn plan_events_with<V>(
    playbook: &Playbook<V>,
    host: &FixtureHost<V>,
    fake: FakeExecutor,
) -> Vec<crate::event::Event> {
    let (blocking_reads, windows, reboots) = optimized(playbook, host, fake);
    crate::plan::plan_events(&host.name, &host.os, blocking_reads, &windows, &reboots)
}

/// Run `playbook` on one host through the engine with `fake`: the blocking
/// reads, the windows the executor received, and the reboot barriers
/// crossed (each the number of the window before it).
fn optimized<V>(
    playbook: &Playbook<V>,
    host: &FixtureHost<V>,
    fake: FakeExecutor,
) -> (usize, Vec<crate::engine::Window>, Vec<usize>) {
    let h = Host::new(host.name.clone(), host.os.clone(), host.vars.clone());
    let mut engine = crate::engine::Engine::new(fake);
    block_on(engine.run_host(playbook, h.clone()))
        .unwrap_or_else(|e| panic!("playbook {} on {}: {e}", playbook.name, host.name));
    let windows: Vec<crate::engine::Window> = engine
        .executor
        .windows
        .iter()
        .map(|(_, w)| w.clone())
        .collect();
    let reboots: Vec<usize> = engine.executor.reboots.iter().map(|(_, n)| *n).collect();
    (engine.executor.blocking_reads(), windows, reboots)
}

/// [`plan`] for several hosts, separated by a blank line.
pub fn plan_all<V>(playbook: &Playbook<V>, hosts: &[FixtureHost<V>]) -> String {
    hosts
        .iter()
        .map(|h| plan(playbook, h))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render the optimized plan of `playbook` for the embedded os-release
/// fixture `distro` (see [`crate::facts::os::FIXTURES`]), every fact
/// answered absent. The host is named after the distro. Panics on an
/// unknown distro or a failing playbook; meant for downstream snapshot tests.
pub fn plan_for<V>(distro: &str, playbook: &Playbook<V>, vars: V) -> String {
    let os = Os::fixture(distro).unwrap_or_else(|| {
        let names: Vec<&str> = crate::facts::os::FIXTURES.iter().map(|(n, _)| *n).collect();
        panic!("unknown distro `{distro}`; fixtures: {}", names.join(", "))
    });
    plan(playbook, &FixtureHost::new(distro, os, Rc::new(vars)))
}

/// [`plan_for`] with vars built by the four layers (see [`crate::vars`])
/// from `vars_toml` (a vars file's text, `""` for none) and the playbook's
/// own defaults. Panics with the loader's message when the vars are invalid.
pub fn plan_for_layers<V: serde::de::DeserializeOwned>(
    distro: &str,
    playbook: &Playbook<V>,
    vars_toml: &str,
) -> String {
    let vars = crate::vars::load_for(playbook, "vars", vars_toml).unwrap_or_else(|e| panic!("{e}"));
    plan_for(distro, playbook, vars)
}

/// [`plan_for_layers`] with the vars file read from `vars_file` (none: no
/// file): the layers exactly as `tp plan <name> [--vars f] --distro D` runs
/// them. Panics with the loader's message when the vars are invalid.
pub fn plan_for_playbook<V: serde::de::DeserializeOwned + Default>(
    distro: &str,
    playbook: &Playbook<V>,
    vars_file: Option<&std::path::Path>,
) -> String {
    let vars = crate::vars::load_file_for(playbook, vars_file).unwrap_or_else(|e| panic!("{e}"));
    plan_for(distro, playbook, vars)
}

/// Write `text` to `path` as a program (mode 755) a test can start at once,
/// through a child `sh` that has ended before this returns. Panics naming
/// `path` when the child fails.
///
/// Linux will not run a file that any process holds open for writing ("Text
/// file busy"), and a child that another thread of the test process starts
/// while the file is open keeps its copy of the open file until its own exec.
/// So this process never opens `path` for writing: only the child does.
pub fn write_exe(path: &std::path::Path, text: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod 755 \"$1\"")
        .arg("sh")
        .arg(path)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("write_exe: {}: starting sh: {e}", path.display()));
    // The pipe closes at the end of this statement, which ends `cat`. A
    // child that failed before reading shows as a write error here; its exit
    // status and its words say why, so the panic waits for them.
    let sent = child
        .stdin
        .take()
        .expect("write_exe: stdin is piped")
        .write_all(text.as_bytes());
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| panic!("write_exe: {}: waiting for sh: {e}", path.display()));
    assert!(
        out.status.success() && sent.is_ok(),
        "write_exe: {}: the child sh failed ({}; writing the text: {sent:?}): {}",
        path.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn write_exe_leaves_a_program_that_runs_when_started_at_once() {
        let sb = super::sandbox();
        let path = sb.path().join("greet");
        let text = "#!/bin/sh\necho \"hello $1\"\n";
        super::write_exe(&path, text);
        // Started straight after the write, with nothing in between.
        let out = std::process::Command::new(&path)
            .arg("there")
            .output()
            .unwrap_or_else(|e| panic!("starting {}: {e}", path.display()));
        assert!(out.status.success(), "{:?}", out.status);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hello there\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o755, "{mode:o}");
    }

    #[test]
    #[should_panic(expected = "no-such-dir/stub")]
    fn write_exe_panics_naming_the_path_when_the_child_fails() {
        let sb = super::sandbox();
        super::write_exe(&sb.path().join("no-such-dir/stub"), "#!/bin/sh\n");
    }
}
