//! A machine handle reaches its machine through the person's own `ssh`, found
//! on PATH, with the provider's options and none of its own. The calls run in
//! a child process whose PATH starts with a directory holding a stub `ssh`;
//! the stub logs its arguments and its stdin, and prints and exits as the
//! files beside it say. One test of `put` has stubs that run the remote
//! command instead, so the file lands in a directory of the test's.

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

/// The remote command of `put` for `remote` and `mode`, as ssh gets it in one
/// argument.
fn put_command(remote: &str, mode: &str) -> String {
    format!(
        r#"sudo -n sh -c 'if [ -d "$1" ]; then echo "$1 is a directory" >&2; exit 1; fi; t=$(mktemp -- "$1.putXXXXXX") || exit 1; if cat > "$t" && chown -- 0:0 "$t" && chmod -- "$2" "$t" && mv -f -- "$t" "$1"; then exit 0; fi; rm -f -- "$t"; exit 1' sh {remote} {mode}"#
    )
}

/// The lines of `e` that start with `far line`, trimmed.
fn far_lines(e: &str) -> Vec<&str> {
    e.lines()
        .map(str::trim)
        .filter(|l| l.starts_with("far line"))
        .collect()
}

#[test]
#[ignore = "a child process of put_sends_the_file_on_stdin_and_names_the_path_and_the_mode"]
fn child_put() {
    let Some(d) = child_dir() else {
        return;
    };
    let s = d.join("ssh");
    // Every byte value, NUL and bytes that are no UTF-8 among them, and more
    // of it than a pipe holds, while ssh also prints a lot.
    let bytes: Vec<u8> = (0..=255u8).cycle().take(4 << 20).collect();
    let local = d.join("local.bin");
    std::fs::write(&local, &bytes).unwrap();
    std::fs::write(d.join("ssh.out"), "y".repeat(1 << 20)).unwrap();
    machine(&["IdentitiesOnly=yes"])
        .put(&local, "/usr/local/bin/site", 0o755)
        .unwrap();
    assert_eq!(
        calls(&s),
        vec![format!(
            "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][{}]",
            put_command("/usr/local/bin/site", "0755")
        )]
    );
    let got = std::fs::read(d.join("ssh.stdin")).unwrap();
    assert!(
        got == bytes,
        "the file arrived changed: {} bytes of {}",
        got.len(),
        bytes.len()
    );
    std::fs::remove_file(d.join("ssh.out")).unwrap();

    machine(&[]).put(&local, "etc/app.conf", 0o600).unwrap();
    assert_eq!(
        calls(&s)[1],
        format!(
            "[-T][bot@192.0.2.10][{}]",
            put_command("etc/app.conf", "0600")
        )
    );

    // A path the remote shell would split or read is refused, and ssh is
    // not started.
    for bad in ["two words", "it's", "a;b", "$HOME", "/tmp/a\nb", ""] {
        let e = machine(&[])
            .put(&local, bad, 0o644)
            .unwrap_err()
            .to_string();
        assert!(e.contains("bot@192.0.2.10"), "{e}");
        assert!(e.contains(&format!("{bad:?}")), "{e}");
        assert!(!e.contains('\n'), "{e}");
    }
    assert_eq!(calls(&s).len(), 2);

    // A local file that cannot be read, and a directory, are refused by
    // name, and ssh is not started.
    let missing = d.join("no-such-file");
    let e = machine(&[])
        .put(&missing, "/usr/local/bin/site", 0o755)
        .unwrap_err()
        .to_string();
    assert!(e.contains(missing.to_str().unwrap()), "{e}");
    let e = machine(&[])
        .put(&d, "/usr/local/bin/site", 0o755)
        .unwrap_err()
        .to_string();
    assert!(e.contains(d.to_str().unwrap()), "{e}");
    assert!(e.contains("directory"), "{e}");
    assert_eq!(calls(&s).len(), 2);

    // A remote side that exits non-zero is an error with the end of its
    // stderr: the last ten lines.
    let err: String = (1..=15).map(|n| format!("far line {n}\n")).collect();
    std::fs::write(d.join("ssh.err"), err).unwrap();
    std::fs::write(d.join("ssh.exit"), "3").unwrap();
    let e = machine(&[])
        .put(&local, "/usr/local/bin/site", 0o755)
        .unwrap_err()
        .to_string();
    assert!(e.contains("bot@192.0.2.10"), "{e}");
    assert!(e.contains("/usr/local/bin/site"), "{e}");
    assert!(e.contains("exit status: 3"), "{e}");
    let want: Vec<String> = (6..=15).map(|n| format!("far line {n}")).collect();
    assert_eq!(far_lines(&e), want, "{e}");

    std::fs::remove_file(d.join("ssh.err")).unwrap();
    let e = machine(&[])
        .put(&local, "/usr/local/bin/site", 0o755)
        .unwrap_err()
        .to_string();
    assert!(e.contains("exit status: 3"), "{e}");
    assert!(e.contains("nothing to stderr"), "{e}");
    assert!(!e.contains('\n'), "{e}");
    assert_eq!(calls(&s).len(), 4);
}

#[test]
fn put_sends_the_file_on_stdin_and_names_the_path_and_the_mode() {
    let d = tempfile::tempdir().unwrap();
    ssh_stub(d.path());
    in_child(d.path(), "child_put", false);
}

/// Stubs in `<dir>` that stand in for the far side. `ssh` runs its last
/// argument as the machine's login shell would, `sh -c <command>`, with its
/// own stdin. `sudo` takes `-n` and runs the rest as whoever runs the test.
/// `chown` changes nothing. Each logs its calls.
fn far_side_stubs(dir: &Path) {
    stub(
        dir,
        "ssh",
        "for a in \"$@\"; do remote=$a; done\nsh -c \"$remote\"",
    );
    stub(
        dir,
        "sudo",
        "if [ \"$1\" != -n ]; then echo 'stub sudo: no -n' >&2; exit 97; fi\nshift\nexec \"$@\"",
    );
    stub(dir, "chown", "exit 0");
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

fn mode_of(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

#[test]
#[ignore = "a child process of put_leaves_the_file_at_the_path_with_its_mode"]
fn child_put_far_side() {
    let Some(d) = child_dir() else {
        return;
    };
    let far = d.join("far");
    std::fs::create_dir(&far).unwrap();
    let remote = far.join("site");
    let remote_s = remote.to_str().unwrap();
    let local = d.join("local.bin");
    let bytes = b"\x00\xff\xfe\x80 a site binary\r\n\x00".repeat(50_000);
    std::fs::write(&local, &bytes).unwrap();

    machine(&[]).put(&local, remote_s, 0o750).unwrap();
    assert!(
        std::fs::read(&remote).unwrap() == bytes,
        "the file arrived changed"
    );
    assert_eq!(mode_of(&remote), 0o750);
    // Root's ownership is asked for the file that is then moved into place,
    // and nothing else is left beside it.
    let chown = calls(&d.join("chown"));
    assert_eq!(chown.len(), 1, "{chown:?}");
    assert!(
        chown[0].starts_with(&format!("[--][0:0][{remote_s}.put")),
        "{chown:?}"
    );
    assert_eq!(names(&far), ["site"]);

    // Over a file that is there: its bytes and its mode are replaced.
    std::fs::write(&local, b"second\x00\xff").unwrap();
    machine(&[]).put(&local, remote_s, 0o600).unwrap();
    assert_eq!(std::fs::read(&remote).unwrap(), b"second\x00\xff");
    assert_eq!(mode_of(&remote), 0o600);
    assert_eq!(names(&far), ["site"]);

    // A path that is a directory is not written into.
    let e = machine(&[])
        .put(&local, far.to_str().unwrap(), 0o644)
        .unwrap_err()
        .to_string();
    assert!(e.contains("is a directory"), "{e}");
    assert_eq!(names(&far), ["site"]);

    // A directory that is not there: the far side's own words come back.
    let e = machine(&[])
        .put(&local, far.join("none/site").to_str().unwrap(), 0o644)
        .unwrap_err()
        .to_string();
    assert!(e.contains("the end of its stderr"), "{e}");
    assert!(e.contains("none/site"), "{e}");

    // A mode chmod refuses: an error, and no file is left behind.
    let e = machine(&[])
        .put(&local, far.join("other").to_str().unwrap(), 0o100644)
        .unwrap_err()
        .to_string();
    assert!(e.contains("100644"), "{e}");
    assert_eq!(names(&far), ["site"]);
    assert_eq!(std::fs::read(&remote).unwrap(), b"second\x00\xff");
}

#[test]
fn put_leaves_the_file_at_the_path_with_its_mode() {
    let d = tempfile::tempdir().unwrap();
    far_side_stubs(d.path());
    in_child(d.path(), "child_put_far_side", false);
}

#[test]
fn the_note_says_how_a_case_reaches_its_machine() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let note = std::fs::read_to_string(root.join("docs/execution-model.html")).unwrap();
    let from = note.find(r#"id="harness""#).unwrap();
    let harness = &note[from..];
    let harness = &harness[..harness.find("</section>").unwrap()];
    for want in [
        "<code>ssh -T -o &lt;option&gt;.. &lt;dest&gt; &lt;command&gt;</code>",
        "<code>run</code>",
        "<code>run_script</code>",
        "<code>sudo -n sh -s</code>",
        "<code>put</code>",
        "owned by root",
        "the end of its stderr",
    ] {
        assert!(harness.contains(want), "the note lacks {want:?}");
    }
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
