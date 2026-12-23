//! A run takes down every name it brought up, on every exit: when the test
//! ends, when it panics, and on SIGINT and SIGTERM. Each test uses a stub
//! provider that logs its calls, and whose behaviour is set by marker files
//! in its directory.

mod support;

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

use support::{CHILD_DIR, ChildTest, calls, stub};
use telepatch_harness::{Cleanup, Providers};

const MACHINE: &str = r#"{"dest": "bot@192.0.2.10", "ssh_options": []}"#;
const DOCKER: &str = r#"{"docker_host": "unix:///run/example/docker.sock", "publish_addr": "127.0.0.1", "connect_addr": "127.0.0.1", "ports": {"first": 42201, "last": 42208}}"#;

/// A provider at `<dir>/provider`, for machines and Docker both, that logs
/// each call to `<dir>/provider.calls`. With `<dir>/up-waits`, `up` writes
/// `<dir>/up-started` and waits for `<dir>/up-go` before it answers; with
/// `<dir>/up-fails` it fails. `down` does the same with `down-waits`,
/// `down-started`, `down-go` and `down-fails`. A wait that ends writes
/// `<dir>/up-finished` or `<dir>/down-finished`.
fn provider(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
wait_for() {{
    : > "$d/$1-started"
    i=0
    while [ ! -f "$d/$1-go" ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done
    : > "$d/$1-finished"
}}
case "$1" in
up)
    if [ -f "$d/up-waits" ]; then wait_for up; fi
    if [ -f "$d/up-fails" ]; then echo "no room for $3" >&2; exit 1; fi
    if [ "$4" = --memory-gib ]; then printf '%s' '{MACHINE}'; else printf '%s' '{DOCKER}'; fi
    ;;
down)
    if [ -f "$d/down-waits" ]; then wait_for down; fi
    if [ -f "$d/down-fails" ]; then echo "cannot reach the host of $3" >&2; exit 1; fi
    ;;
esac"#
    );
    stub(dir, "provider", &body)
}

fn touch(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), "").unwrap();
}

fn providers(dir: &Path, provider: &Path) -> Providers {
    Providers::resolve(dir, Some(provider.as_os_str()), Some(provider.as_os_str()))
}

/// The `down` calls the provider logged.
fn downs(provider: &Path) -> Vec<String> {
    calls(provider)
        .into_iter()
        .filter(|c| c.starts_with("[down]"))
        .collect()
}

fn down(name: &str) -> String {
    format!("[down][--name][{name}]")
}

#[test]
fn a_failed_up_still_gets_its_down() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    touch(d.path(), "up-fails");
    let p = providers(d.path(), &s);
    let out = d.path().join("out");
    let c = Cleanup::new();
    let e = c
        .machine_up(&p.machine(), "case-a", 1, None, &out)
        .unwrap_err()
        .to_string();
    assert!(e.contains("no room for case-a"), "{e}");
    c.finish().unwrap();
    assert_eq!(
        calls(&s),
        vec![
            format!(
                "[up][--name][case-a][--memory-gib][1][--out][{}]",
                out.display()
            ),
            down("case-a"),
        ]
    );
}

#[test]
fn a_panic_between_up_and_the_end_takes_the_machine_down() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    let out = d.path().join("out");
    let r = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let c = Cleanup::new();
        c.machine_up(&p.machine(), "case-a", 1, None, &out).unwrap();
        panic!("the test body failed");
    }));
    assert!(r.is_err());
    assert_eq!(downs(&s), vec![down("case-a")]);
}

#[test]
fn a_test_that_ends_takes_down_its_machines_and_its_docker_endpoint() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    let out = d.path().join("out");
    {
        let c = Cleanup::new();
        let m = c.machine_up(&p.machine(), "case-a", 1, None, &out).unwrap();
        assert_eq!(m.dest(), "bot@192.0.2.10");
        let e = c.docker_up(&p.docker(), "case-b", &out).unwrap();
        assert_eq!(e.docker_host(), "unix:///run/example/docker.sock");
        assert_eq!(
            c.recorded(),
            vec!["case-a".to_string(), "case-b".to_string()]
        );
    }
    assert_eq!(downs(&s), vec![down("case-a"), down("case-b")]);
}

#[test]
fn a_released_name_is_not_taken_down_again() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    let out = d.path().join("out");
    {
        let c = Cleanup::new();
        c.machine_up(&p.machine(), "case-a", 1, None, &out).unwrap();
        c.machine_up(&p.machine(), "case-b", 1, Some(10), &out)
            .unwrap();
        c.release("case-a").unwrap();
        assert_eq!(c.recorded(), vec!["case-b".to_string()]);
        c.finish().unwrap();
        assert!(c.recorded().is_empty());
    }
    assert_eq!(downs(&s), vec![down("case-a"), down("case-b")]);
}

#[test]
fn a_failed_down_names_the_machine_and_is_tried_once_more_at_the_end() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    let out = d.path().join("out");
    {
        let c = Cleanup::new();
        c.machine_up(&p.machine(), "case-a", 1, None, &out).unwrap();
        c.docker_up(&p.docker(), "case-b", &out).unwrap();
        touch(d.path(), "down-fails");
        let e = c.release("case-a").unwrap_err().to_string();
        assert!(e.starts_with("machine case-a was not taken down: "), "{e}");
        assert!(e.contains(&s.display().to_string()), "{e}");
        assert!(e.contains("cannot reach the host of case-a"), "{e}");
        // the failed name stays recorded, and the end tries it once more
        assert_eq!(
            c.recorded(),
            vec!["case-a".to_string(), "case-b".to_string()]
        );
        let e = c.finish().unwrap_err().to_string();
        assert!(e.contains("machine case-a was not taken down: "), "{e}");
        assert!(
            e.contains("docker endpoint case-b was not taken down: "),
            "{e}"
        );
        assert!(c.recorded().is_empty());
    }
    // tried twice in all, and not a third time when the record is dropped
    assert_eq!(
        downs(&s),
        vec![down("case-a"), down("case-a"), down("case-b")]
    );
}

#[test]
fn a_name_the_provider_would_refuse_is_not_recorded_and_a_name_is_recorded_once() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    let out = d.path().join("out");
    let c = Cleanup::new();
    c.machine_up(&p.machine(), "Case_A", 1, None, &out)
        .unwrap_err();
    c.machine_up(&p.machine(), "case-a", 0, None, &out)
        .unwrap_err();
    c.docker_up(&p.docker(), "-a", &out).unwrap_err();
    assert!(c.recorded().is_empty());
    assert!(calls(&s).is_empty(), "{:?}", calls(&s));
    c.machine_up(&p.machine(), "case-a", 1, None, &out).unwrap();
    let e = c
        .docker_up(&p.docker(), "case-a", &out)
        .unwrap_err()
        .to_string();
    assert!(e.contains("case-a") && e.contains("already"), "{e}");
    c.finish().unwrap();
    assert_eq!(calls(&s).len(), 2, "{:?}", calls(&s));
    assert_eq!(downs(&s), vec![down("case-a")]);
}

/// Run by the signal tests as a child process, with `TP_HARNESS_TEST_CHILD_DIR`
/// naming a directory that holds a [`provider`]. It brings `case-a` up,
/// writes `<dir>/ready`, and waits to be signalled.
#[test]
#[ignore = "a child process of the signal tests"]
fn child_brings_a_machine_up_and_waits() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let p = Providers::resolve(&dir, Some(dir.join("provider").as_os_str()), None);
    let c = Cleanup::new();
    c.machine_up(&p.machine(), "case-a", 1, None, &dir.join("out"))
        .unwrap();
    touch(&dir, "ready");
    let waited = support::wait_until(120, || false);
    panic!("no signal came (waited: {waited})");
}

fn child(dir: &Path) -> ChildTest {
    ChildTest::start(
        dir,
        "child_brings_a_machine_up_and_waits",
        &[(CHILD_DIR, dir.as_os_str())],
        None,
    )
}

#[test]
fn sigterm_while_a_machine_is_up_takes_it_down() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let mut ch = child(d.path());
    ch.wait_for_file(&d.path().join("ready"), "the child to bring case-a up");
    ch.signal("TERM");
    let st = ch.wait("the child to exit after SIGTERM");
    let out = ch.output();
    assert_eq!(st.code(), Some(143), "{out}");
    assert!(out.contains("SIGTERM"), "{out}");
    assert_eq!(downs(&s), vec![down("case-a")], "{out}");
}

#[test]
fn sigint_to_the_whole_group_while_a_machine_is_up_takes_it_down() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let mut ch = child(d.path());
    ch.wait_for_file(&d.path().join("ready"), "the child to bring case-a up");
    ch.signal_group("INT");
    let st = ch.wait("the child to exit after SIGINT");
    let out = ch.output();
    assert_eq!(st.code(), Some(130), "{out}");
    assert!(out.contains("SIGINT"), "{out}");
    assert_eq!(downs(&s), vec![down("case-a")], "{out}");
}

#[test]
fn a_signal_while_up_is_running_stops_the_up_then_takes_the_name_down() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    touch(d.path(), "up-waits");
    let mut ch = child(d.path());
    ch.wait_for_file(&d.path().join("up-started"), "the provider's up to start");
    ch.signal("TERM");
    let st = ch.wait("the child to exit after SIGTERM during up");
    let out = ch.output();
    assert_eq!(st.code(), Some(143), "{out}");
    // the up was stopped, not waited for: it never finished, and never answered
    assert!(!d.path().join("up-finished").exists(), "{out}");
    assert!(!d.path().join("ready").exists(), "{out}");
    assert_eq!(calls(&s).len(), 2, "{:?}\n{out}", calls(&s));
    assert_eq!(downs(&s), vec![down("case-a")], "{out}");
}

#[test]
fn a_failed_down_on_the_signal_path_names_the_machine() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    touch(d.path(), "down-fails");
    let mut ch = child(d.path());
    ch.wait_for_file(&d.path().join("ready"), "the child to bring case-a up");
    ch.signal("TERM");
    let st = ch.wait("the child to exit after SIGTERM");
    let out = ch.output();
    assert_eq!(st.code(), Some(143), "{out}");
    assert!(out.contains("machine case-a was not taken down: "), "{out}");
    assert!(out.contains("cannot reach the host of case-a"), "{out}");
    assert_eq!(downs(&s), vec![down("case-a")], "{out}");
}

#[test]
fn a_second_signal_does_not_stop_a_running_down() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    touch(d.path(), "down-waits");
    let mut ch = child(d.path());
    ch.wait_for_file(&d.path().join("ready"), "the child to bring case-a up");
    ch.signal("TERM");
    ch.wait_for_file(
        &d.path().join("down-started"),
        "the provider's down to start",
    );
    ch.signal_group("TERM");
    ch.wait_for_output("SIGTERM again", "the child to see the second SIGTERM");
    touch(d.path(), "down-go");
    let st = ch.wait("the child to exit once its down ended");
    let out = ch.output();
    assert_eq!(st.code(), Some(143), "{out}");
    assert!(d.path().join("down-finished").exists(), "{out}");
    assert!(!out.contains("was not taken down"), "{out}");
    assert_eq!(downs(&s), vec![down("case-a")], "{out}");
}
