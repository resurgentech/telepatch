//! A machine handle reaches its machine through the person's own `ssh`, found
//! on PATH, with the provider's options and none of its own. The calls run in
//! a child process whose PATH starts with a directory holding a stub `ssh`;
//! the stub logs its arguments and its stdin, and prints and exits as the
//! files beside it say.

mod support;

use std::path::{Path, PathBuf};

use support::{CHILD_DIR, ChildTest, calls, stub};
use telepatch_harness::Machine;

/// A stub `ssh` at `<dir>/ssh`. It logs its arguments to `<dir>/ssh.calls`
/// and its stdin to `<dir>/ssh.stdin`, prints `<dir>/ssh.out` on stdout and
/// `<dir>/ssh.err` on stderr when they exist, and exits with the number in
/// `<dir>/ssh.exit` (0 when there is none).
fn ssh_stub(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
cat > "$d/ssh.stdin"
if [ -f "$d/ssh.out" ]; then cat "$d/ssh.out"; fi
if [ -f "$d/ssh.err" ]; then cat "$d/ssh.err" >&2; fi
if [ -f "$d/ssh.exit" ]; then exit "$(cat "$d/ssh.exit")"; fi
exit 0"#
    );
    stub(dir, "ssh", &body)
}

/// Runs the ignored test `test` in a child whose PATH starts with `dir` (or,
/// with `only`, is `dir` alone), and asserts it passed.
fn in_child(dir: &Path, test: &str, only: bool) {
    let mut ch = if only {
        ChildTest::start(
            dir,
            test,
            &[(CHILD_DIR, dir.as_os_str()), ("PATH", dir.as_os_str())],
            None,
        )
    } else {
        ChildTest::start(dir, test, &[(CHILD_DIR, dir.as_os_str())], Some(dir))
    };
    let st = ch.wait("the child test to finish");
    let out = ch.output();
    assert!(st.success(), "{test} failed in the child:\n{out}");
    assert!(
        out.contains("1 passed"),
        "{test} did not run in the child:\n{out}"
    );
}

fn child_dir() -> Option<PathBuf> {
    std::env::var_os(CHILD_DIR).map(PathBuf::from)
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap()
}

fn machine(options: &[&str]) -> Machine {
    Machine::new(
        "bot@192.0.2.10",
        options.iter().map(|o| o.to_string()).collect(),
    )
    .unwrap()
}

#[test]
#[ignore = "a child process of run_passes_the_exact_argv_and_the_result_through"]
fn child_run() {
    let Some(d) = child_dir() else {
        return;
    };
    let s = d.join("ssh");

    let r = machine(&[]).run("echo a  b").unwrap();
    assert!(r.status.success());
    assert!(r.stdout.is_empty() && r.stderr.is_empty(), "{r:?}");
    assert_eq!(calls(&s), vec!["[-T][bot@192.0.2.10][echo a  b]"]);
    assert_eq!(read(&d, "ssh.stdin"), "", "run gives ssh no stdin");

    let r = machine(&["IdentitiesOnly=yes"]).run("true").unwrap();
    assert!(r.status.success());
    assert_eq!(
        calls(&s)[1],
        "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][true]"
    );

    machine(&["ProxyCommand=ssh -W %h:%p bot@192.0.2.1", "Port=2222"])
        .run("true")
        .unwrap();
    assert_eq!(
        calls(&s)[2],
        "[-T][-o][ProxyCommand=ssh -W %h:%p bot@192.0.2.1][-o][Port=2222][bot@192.0.2.10][true]"
    );

    std::fs::write(d.join("ssh.out"), "out line\n").unwrap();
    std::fs::write(d.join("ssh.err"), "err line\n").unwrap();
    std::fs::write(d.join("ssh.exit"), "3").unwrap();
    let r = machine(&[]).run("false").unwrap();
    assert_eq!(r.status.code(), Some(3));
    assert_eq!(r.stdout, b"out line\n");
    assert_eq!(r.stderr, b"err line\n");
    assert_eq!(calls(&s).len(), 4);
}

#[test]
fn run_passes_the_exact_argv_and_the_result_through() {
    let d = tempfile::tempdir().unwrap();
    ssh_stub(d.path());
    in_child(d.path(), "child_run", false);
}

#[test]
#[ignore = "a child process of run_script_sends_the_script_on_stdin_to_sudo_sh"]
fn child_run_script() {
    let Some(d) = child_dir() else {
        return;
    };
    let s = d.join("ssh");
    let script = b"#!/bin/sh\necho \"state $*\"\nprintf 'x\\ty'\n";
    std::fs::write(d.join("ssh.out"), "packages: 3\n").unwrap();
    let r = machine(&["IdentitiesOnly=yes"])
        .run_script(script, &["--users", "bot,root"])
        .unwrap();
    assert!(r.status.success());
    assert_eq!(r.stdout, b"packages: 3\n");
    assert_eq!(
        calls(&s),
        vec!["[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --users bot,root]"]
    );
    assert_eq!(std::fs::read(d.join("ssh.stdin")).unwrap(), script);

    machine(&[]).run_script(b"true\n", &[]).unwrap();
    assert_eq!(calls(&s)[1], "[-T][bot@192.0.2.10][sudo -n sh -s --]");

    // A big script while ssh also prints a lot: neither side may block.
    let big = "echo line\n".repeat(100_000);
    std::fs::write(d.join("ssh.out"), "y".repeat(1 << 20)).unwrap();
    let r = machine(&[])
        .run_script(big.as_bytes(), &["--versions"])
        .unwrap();
    assert_eq!(r.stdout.len(), 1 << 20);
    assert_eq!(std::fs::read(d.join("ssh.stdin")).unwrap(), big.as_bytes());

    // An argument the remote shell would split or read is refused, and ssh
    // is not started.
    for bad in ["two words", "it's", "a;b", "$HOME", ""] {
        let e = machine(&[])
            .run_script(b"true\n", &[bad])
            .unwrap_err()
            .to_string();
        assert!(e.contains("bot@192.0.2.10"), "{e}");
        assert!(e.contains(&format!("{bad:?}")), "{e}");
        assert!(!e.contains('\n'), "{e}");
    }
    assert_eq!(calls(&s).len(), 3);
}

#[test]
fn run_script_sends_the_script_on_stdin_to_sudo_sh() {
    let d = tempfile::tempdir().unwrap();
    ssh_stub(d.path());
    in_child(d.path(), "child_run_script", false);
}

#[test]
#[ignore = "a child process of an_ssh_that_cannot_be_started_is_an_error"]
fn child_no_ssh() {
    if child_dir().is_none() {
        return;
    }
    let e = machine(&[]).run("true").unwrap_err().to_string();
    assert!(e.contains("ssh") && e.contains("bot@192.0.2.10"), "{e}");
    assert!(!e.contains('\n'), "{e}");
    let e = machine(&[])
        .run_script(b"true\n", &[])
        .unwrap_err()
        .to_string();
    assert!(e.contains("ssh") && e.contains("bot@192.0.2.10"), "{e}");
}

#[test]
fn an_ssh_that_cannot_be_started_is_an_error() {
    // PATH is this empty directory alone: there is no ssh on it.
    let d = tempfile::tempdir().unwrap();
    in_child(d.path(), "child_no_ssh", true);
}

#[test]
fn site_args_are_the_host_then_one_ssh_option_each() {
    assert_eq!(machine(&[]).site_args(), vec!["--host", "bot@192.0.2.10"]);
    assert_eq!(
        machine(&[
            "IdentitiesOnly=yes",
            "ProxyCommand=ssh -W %h:%p bot@192.0.2.1"
        ])
        .site_args(),
        vec![
            "--host",
            "bot@192.0.2.10",
            "--ssh-option",
            "IdentitiesOnly=yes",
            "--ssh-option",
            "ProxyCommand=ssh -W %h:%p bot@192.0.2.1",
        ]
    );
}

#[test]
fn ansible_ssh_args_quote_only_a_value_that_needs_it() {
    assert_eq!(machine(&[]).ansible_ssh_args(), "");
    assert_eq!(
        machine(&["IdentityFile=/path/to/your/test-key", "IdentitiesOnly=yes"]).ansible_ssh_args(),
        "-o IdentityFile=/path/to/your/test-key -o IdentitiesOnly=yes"
    );
    assert_eq!(
        machine(&[
            "UserKnownHostsFile=/dev/null",
            "ProxyCommand=ssh -W %h:%p bot@192.0.2.1",
            "LocalCommand=echo 'hi'",
            "User=a+b,c@d:e-f.g_h",
        ])
        .ansible_ssh_args(),
        "-o UserKnownHostsFile=/dev/null -o \"ProxyCommand=ssh -W %h:%p bot@192.0.2.1\" -o \"LocalCommand=echo 'hi'\" -o User=a+b,c@d:e-f.g_h"
    );
}
