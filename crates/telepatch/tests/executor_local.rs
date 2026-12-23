//! The real executor over the local transport (uid injected as 0, so no
//! sudo): idempotent re-runs, failure semantics, prepare failures.

use std::rc::Rc;
use std::{cell::RefCell, path::PathBuf};

use telepatch::executor::{HostSpec, RunOpts, Stdout, Target, run};
use telepatch::report::{HostStatus, RebootCause, Report};
use telepatch::transport::local::LocalTransport;
use telepatch::{Host, Playbook, PlaybookFuture, TraceError, role, sh};

fn local(dir: &std::path::Path) -> Target {
    Target::Local(LocalTransport::new().uid(0).sandboxed_at(dir))
}

fn spec(name: &str, dir: &std::path::Path) -> HostSpec<PathBuf> {
    HostSpec {
        groups: Vec::new(),
        name: name.into(),
        target: local(dir),
        vars: dir.to_path_buf(),
    }
}

fn go(pb: &Playbook<PathBuf>, hosts: Vec<HostSpec<PathBuf>>) -> (Report, String) {
    let out = Rc::new(RefCell::new(String::new()));
    let report = run(
        pb,
        hosts,
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
    );
    let text = out.borrow().clone();
    (report, text)
}

fn p(h: &Host<PathBuf>, name: &str) -> String {
    h.vars.join(name).to_str().unwrap().to_string()
}

#[role]
async fn files(h: &Host<PathBuf>) -> Result<(), TraceError> {
    let x = p(h, "x.conf");
    let y = p(h, "y.conf");
    let made = p(h, "made");
    h.file(&x).content("hello\n");
    h.file(&y).line("A=1");
    sh!(h, "echo building; touch {made}", creates = "{made}");
    Ok(())
}

fn e2e_run(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move { files(&h).await })
}

fn scrub(s: &str, dir: &std::path::Path) -> String {
    s.replace(dir.to_str().unwrap(), "$TMP")
}

#[test]
fn e2e_local_twice_second_run_unchanged() {
    let d = tempfile::tempdir().unwrap();
    // The snapshots in tests/snapshots/executor_local__*.snap quote line
    // numbers of this file (the `sh!` warnings below), so keep the count of
    // lines above them when editing here.
    let pb = Playbook::new("e2e", e2e_run);
    let (r1, out1) = go(&pb, vec![spec("local", d.path())]);
    assert_eq!(r1.exit_code(), 0, "{}", r1.render());
    assert_eq!(r1.hosts[0].status, HostStatus::Changed);
    assert_eq!(
        std::fs::read_to_string(d.path().join("x.conf")).unwrap(),
        "hello\n"
    );
    let (r2, out2) = go(&pb, vec![spec("local", d.path())]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert!(r2.hosts[0].ops.iter().all(|o| !o.changed));
    insta::assert_snapshot!(
        "e2e_local_twice",
        format!(
            "-- run 1 table --\n{}\n-- run 1 stream --\n{}\n-- run 2 table --\n{}\n-- run 2 stream --\n{}",
            scrub(&r1.render(), d.path()),
            scrub(&out1, d.path()),
            scrub(&r2.render(), d.path()),
            scrub(&out2, d.path()),
        )
    );
}

#[role]
async fn first(h: &Host<PathBuf>) -> Result<(), TraceError> {
    let before = p(h, "before");
    let after = p(h, "after");
    sh!(h, "touch {before}");
    sh!(h, "echo one; echo two >&2; echo boom-last; exit 3");
    h.file(&after).content("x");
    Ok(())
}

#[role]
async fn second(h: &Host<PathBuf>) -> Result<(), TraceError> {
    let later = p(h, "later");
    h.file(&later).content("x");
    Ok(())
}

fn failing(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        first(&h).await?;
        second(&h).await
    })
}

#[test]
fn failure_fails_role_skips_rest_and_exits_nonzero() {
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("fail", failing);
    let (r, out) = go(&pb, vec![spec("h1", d.path())]);
    assert_eq!(r.exit_code(), 1);
    let HostStatus::Failed {
        role, tail, rc, op, ..
    } = &r.hosts[0].status
    else {
        panic!("{:?}", r.hosts[0].status)
    };
    assert_eq!(role, "first");
    assert_eq!(*rc, 3);
    assert!(op.contains("echo one"), "{op}");
    assert!(tail.contains("boom-last") && tail.contains("two"), "{tail}");
    assert_eq!(r.hosts[0].skipped_roles, vec!["second".to_string()]);
    assert!(d.path().join("before").exists());
    assert!(
        !d.path().join("after").exists(),
        "pipelined op must not run"
    );
    assert!(!d.path().join("later").exists());
    assert!(
        r.render().starts_with("HOST"),
        "table first: {}",
        r.render()
    );
    assert!(out.contains("not run"), "{out}");
    insta::assert_snapshot!("failure", scrub(&r.render(), d.path()));
}

#[test]
fn failure_tail_is_last_40_lines() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            sh!(h, "seq 1 100; exit 1");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("tail", run_);
    let (r, _) = go(&pb, vec![spec("h1", d.path())]);
    let HostStatus::Failed { tail, .. } = &r.hosts[0].status else {
        panic!()
    };
    let lines: Vec<&str> = tail.lines().collect();
    assert_eq!(lines.len(), 40, "{tail}");
    assert_eq!(lines[0], "61");
    assert_eq!(lines[39], "100");
}

#[test]
fn allow_fail_continues() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let ok = p(&h, "ok");
            sh!(h, "exit 5").allow_fail();
            h.file(&ok).content("y");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("af", run_);
    let (r, _) = go(&pb, vec![spec("h1", d.path())]);
    assert_eq!(r.exit_code(), 0, "{}", r.render());
    assert!(d.path().join("ok").exists());
}

#[test]
fn failure_spans_windows_and_skips_later_roles() {
    #[role]
    async fn a(h: &Host<PathBuf>) -> Result<(), TraceError> {
        sh!(h, "exit 1");
        // a read forces an implicit barrier: the failing op is applied here
        let _ = h.exists("/nonexistent-tp").await;
        Ok(())
    }
    #[role]
    async fn b(h: &Host<PathBuf>) -> Result<(), TraceError> {
        let f = p(h, "b-ran");
        h.file(&f).content("x");
        Ok(())
    }
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            a(&h).await?;
            b(&h).await
        })
    }
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("span", run_);
    let (r, _) = go(&pb, vec![spec("h1", d.path())]);
    assert!(matches!(r.hosts[0].status, HostStatus::Failed { .. }));
    assert_eq!(r.hosts[0].skipped_roles, vec!["b".to_string()]);
    assert!(!d.path().join("b-ran").exists());
}

#[test]
fn unknown_user_blocks_before_apply_other_hosts_continue() {
    fn bad(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let marker = p(&h, "marker");
            h.file(&marker).content("x");
            let u = h.as_user("tp_no_such_user_zz");
            sh!(u, "true");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("blocked", bad);
    let (r, _) = go(&pb, vec![spec("h1", d.path())]);
    let HostStatus::Blocked(why) = &r.hosts[0].status else {
        panic!("{:?}", r.hosts[0].status)
    };
    assert!(why.contains("tp_no_such_user_zz"), "{why}");
    assert!(!d.path().join("marker").exists(), "nothing applied");
    assert_eq!(r.exit_code(), 1);
}

#[test]
fn blocked_host_does_not_stop_others() {
    fn pbk(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let marker = p(&h, "m");
            h.file(&marker).content("x");
            if h.name() == "bad" {
                let u = h.as_user("tp_no_such_user_zz");
                sh!(u, "true");
            }
            Ok(())
        })
    }
    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    let pb = Playbook::new("two", pbk);
    let (r, _) = go(&pb, vec![spec("bad", d1.path()), spec("good", d2.path())]);
    assert!(matches!(r.hosts[0].status, HostStatus::Blocked(_)));
    assert_eq!(r.hosts[1].status, HostStatus::Changed);
    assert!(d2.path().join("m").exists());
    assert!(!d1.path().join("m").exists());
    assert_eq!(r.exit_code(), 1);
}

// Below the role bodies, whose line numbers the snapshots pin.
use telepatch::event::{Event, read_log};

#[test]
fn jsonl_log_has_events() {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("run.jsonl");
    let pb = Playbook::new("log", e2e_run);
    let r = run(
        &pb,
        vec![spec("local", d.path())],
        RunOpts {
            log: Some(log.clone()),
            stdout: Stdout::Quiet,
            ..Default::default()
        },
    );
    assert_eq!(r.exit_code(), 0);
    let evs = read_log(&log).unwrap_or_else(|e| panic!("{e}"));
    let kinds: Vec<&str> = evs.iter().map(Event::name).collect();
    let has = |f: fn(&Event) -> bool| evs.iter().any(f);
    for (want, found) in [
        ("host_open", has(|e| matches!(e, Event::HostOpen { .. }))),
        ("window", has(|e| matches!(e, Event::Window { .. }))),
        ("op_start", has(|e| matches!(e, Event::OpStart { .. }))),
        ("output", has(|e| matches!(e, Event::Output { .. }))),
        ("op_result", has(|e| matches!(e, Event::OpResult { .. }))),
        (
            "host_status",
            has(|e| matches!(e, Event::HostStatus { .. })),
        ),
    ] {
        assert!(found, "{want} in {kinds:?}");
    }
}

// ---- pkg[script] (T32): a fake installer in the temp dir, no network ----

/// Write an executable via a child `sh` so no write fd lives in this test
/// process (a sibling thread's fork could inherit it; exec then fails with
/// ETXTBSY).
fn write_exe(p: &std::path::Path, text: &str) {
    use std::io::Write;
    let mut c = std::process::Command::new("sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod 755 \"$1\"")
        .arg("sh")
        .arg(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    assert!(c.wait().unwrap().success());
}

/// A shell command that (re)writes `<dir>/tool` to print `tool <v>`, where
/// `<v>` is `$TP_WANT` when set, else `default`.
fn installer(dir: &str, default: &str) -> String {
    let tool = format!("{dir}/tool");
    format!(
        "v=${{TP_WANT:-{default}}}; printf '#!/bin/sh\\necho tool %s\\n' \"$v\" > {tool}.new && chmod 755 {tool}.new && mv {tool}.new {tool}"
    )
}

fn tool_spec(h: &Host<PathBuf>) -> telepatch::ops::pkg::InstallerScript {
    let dir = h.vars.to_str().unwrap().to_string();
    telepatch::ops::pkg::InstallerScript::new()
        .bin(format!("{dir}/tool"))
        .version(format!("{dir}/tool --version"))
        .install(installer(&dir, "1.2.3"))
}

fn tool_out(d: &std::path::Path) -> String {
    let o = std::process::Command::new(d.join("tool")).output().unwrap();
    String::from_utf8(o.stdout).unwrap()
}

#[test]
fn script_present_installs_once() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["tool"]).installer_script(tool_spec(&h));
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("script", run_);
    let (r1, out1) = go(&pb, vec![spec("h1", d.path())]);
    assert_eq!(r1.hosts[0].status, HostStatus::Changed, "{}", r1.render());
    let line = "h1: window 1 pkg[script] root tool: absent -> present";
    assert!(r1.render().contains(line), "{}", r1.render());
    assert!(
        out1.contains("== h1 [prepare] window 1 pkg[script] root tool: absent -> present =="),
        "{out1}"
    );
    assert!(out1.contains("pkg[script] install tool"), "{out1}");
    assert_eq!(tool_out(d.path()), "tool 1.2.3\n");
    let w = &r1.hosts[0].will_change[0];
    assert_eq!(
        (w.source.as_str(), w.user.as_str(), w.name.as_str()),
        ("script", "root", "tool")
    );
    assert_eq!(
        (w.installed.as_deref(), w.wanted.as_str()),
        (None, "present")
    );

    let (r2, out2) = go(&pb, vec![spec("h1", d.path())]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert!(r2.hosts[0].ops.iter().all(|o| !o.changed));
    assert!(r2.hosts[0].will_change.is_empty());
    assert!(!out2.contains("[prepare]"), "{out2}");
    assert!(!r2.render().contains("pkg[script]"), "{}", r2.render());
}

#[test]
fn script_will_change_is_a_json_event() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["tool"]).installer_script(tool_spec(&h)).pin("2.0.0");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    write_exe(&d.path().join("tool"), "#!/bin/sh\necho tool 1.0.0\n");
    let log = d.path().join("run.jsonl");
    let pb = Playbook::new("script", run_);
    let r = run(
        &pb,
        vec![spec("h1", d.path())],
        RunOpts {
            log: Some(log.clone()),
            stdout: Stdout::Quiet,
            ..Default::default()
        },
    );
    assert_eq!(r.exit_code(), 0, "{}", r.render());
    let ev = read_log(&log)
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .find(|e| matches!(e, Event::WillChange { .. }))
        .expect("a will_change event");
    assert_eq!(
        ev,
        Event::WillChange {
            host: "h1".into(),
            window: 1,
            source: "script".into(),
            user: "root".into(),
            name: "tool".into(),
            installed: Some("1.0.0".into()),
            wanted: "2.0.0".into(),
        }
    );
}

#[test]
fn script_pin_mismatch_runs_update() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let dir = h.vars.to_str().unwrap().to_string();
            h.pkg(["tool"])
                .installer_script(
                    tool_spec(&h)
                        .install("echo install-must-not-run; exit 9")
                        .update(installer(&dir, "never")),
                )
                .pin("2.0.0");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    write_exe(&d.path().join("tool"), "#!/bin/sh\necho tool 1.0.0\n");
    let pb = Playbook::new("pin", run_);
    let (r, out) = go(&pb, vec![spec("h1", d.path())]);
    assert_eq!(
        r.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out}",
        r.render()
    );
    assert!(
        r.render()
            .contains("h1: window 1 pkg[script] root tool: 1.0.0 -> 2.0.0"),
        "{}",
        r.render()
    );
    assert!(out.contains("pkg[script] pin 2.0.0 tool"), "{out}");
    assert!(!out.contains("install-must-not-run"), "{out}");
    assert_eq!(tool_out(d.path()), "tool 2.0.0\n");
    // Pinned and met: nothing to do.
    let (r2, _) = go(&pb, vec![spec("h1", d.path())]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert!(r2.hosts[0].will_change.is_empty());
}

#[test]
fn script_installer_that_creates_nothing_fails() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["tool"])
                .installer_script(tool_spec(&h).install("echo pretending"));
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("noop", run_);
    let (r, _) = go(&pb, vec![spec("h1", d.path())]);
    let HostStatus::Failed { tail, rc, .. } = &r.hosts[0].status else {
        panic!("{:?}", r.hosts[0].status)
    };
    assert_eq!(*rc, 1);
    assert!(tail.contains("installed absent, wanted present"), "{tail}");
}

#[test]
fn script_latest_command_drives_an_update() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let dir = h.vars.to_str().unwrap().to_string();
            h.pkg(["tool"])
                .installer_script(
                    tool_spec(&h)
                        .install("exit 9")
                        .update(installer(&dir, "never"))
                        .latest(telepatch::ops::pkg::Latest::command("echo 1.2.3")),
                )
                .latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    write_exe(&d.path().join("tool"), "#!/bin/sh\necho tool 1.0.0\n");
    let pb = Playbook::new("latest", run_);
    let (r, out) = go(&pb, vec![spec("h1", d.path())]);
    assert_eq!(
        r.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out}",
        r.render()
    );
    assert!(
        r.render()
            .contains("h1: window 1 pkg[script] root tool: 1.0.0 -> 1.2.3 (latest)"),
        "{}",
        r.render()
    );
    assert!(out.contains("pkg[script] latest tool"), "{out}");
    assert_eq!(tool_out(d.path()), "tool 1.2.3\n");
    let (r2, _) = go(&pb, vec![spec("h1", d.path())]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
}

#[test]
fn script_unresolvable_latest_fails_the_op() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["tool"])
                .installer_script(
                    tool_spec(&h).latest(telepatch::ops::pkg::Latest::command("exit 1")),
                )
                .latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("nolatest", run_);
    let (r, _) = go(&pb, vec![spec("h1", d.path())]);
    assert!(
        r.render()
            .contains("h1: window 1 pkg[script] root tool: absent -> unknown (latest)"),
        "{}",
        r.render()
    );
    let HostStatus::Failed { tail, .. } = &r.hosts[0].status else {
        panic!("{:?}", r.hosts[0].status)
    };
    assert!(
        tail.contains("could not resolve the latest version"),
        "{tail}"
    );
    assert!(!d.path().join("tool").exists());
}

// ---- pkg[cargo] (T33): a stub `cargo` first on PATH, keeping its install
// list in a temp file ----

/// `name version` per line: what the stub's `cargo install --list` shows.
const STUB_CARGO: &str = r##"#!/bin/sh
d='@D@'
case "$1" in
install)
  if [ "$2" = "--list" ]; then
    awk '{print $1 " v" $2 ":"; print "    " $1}' "$d/state"; exit 0
  fi
  shift
  echo "install $*" >> "$d/log"
  [ -e "$d/refuse" ] && exit 0
  names=; ver=
  while [ $# -gt 0 ]; do
    case "$1" in --version) ver=$2; shift 2;; *) names="$names $1"; shift;; esac
  done
  for n in $names; do
    v=$ver
    [ -n "$v" ] || v=$(awk -v n="$n" '$1==n {print $2}' "$d/latest")
    [ -n "$v" ] || v=0.1.0
    grep -v "^$n " "$d/state" > "$d/state.new"
    echo "$n $v" >> "$d/state.new"
    mv "$d/state.new" "$d/state"
  done ;;
search)
  echo "$2-extra = \"9.9.9\"    # a decoy"
  awk -v n="$2" '$1==n {print n " = \"" $2 "\"    # a crate"}' "$d/latest" ;;
esac
"##;

/// A fresh stub in `<dir>/bin`, with the installed list and the search
/// table (`name version` lines).
fn cargo_stub(d: &std::path::Path, installed: &str, latest: &str) {
    std::fs::create_dir_all(d.join("bin")).unwrap();
    std::fs::write(d.join("state"), installed).unwrap();
    std::fs::write(d.join("latest"), latest).unwrap();
    write_exe(
        &d.join("bin/cargo"),
        &STUB_CARGO.replace("@D@", d.to_str().unwrap()),
    );
}

fn cargo_log(d: &std::path::Path) -> String {
    std::fs::read_to_string(d.join("log")).unwrap_or_default()
}

fn cargo_host(name: &str, dir: &std::path::Path, path: &str) -> HostSpec<PathBuf> {
    HostSpec {
        groups: Vec::new(),
        name: name.into(),
        target: Target::Local(
            LocalTransport::new()
                .uid(0)
                .sandboxed_at(dir)
                .env("PATH", path),
        ),
        vars: dir.to_path_buf(),
    }
}

/// The stub's `bin` first, then the real PATH.
fn stub_path(d: &std::path::Path) -> String {
    format!(
        "{}/bin:{}",
        d.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[test]
fn cargo_present_installs_missing_in_one_command_then_changed_0() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["cargo-deb", "cargo-generate-rpm", "have"]).cargo();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(d.path(), "have 1.0.0\n", "");
    let path = stub_path(d.path());
    let pb = Playbook::new("cargo", run_);
    let (r1, out1) = go(&pb, vec![cargo_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(
        cargo_log(d.path()),
        "install cargo-deb cargo-generate-rpm\n"
    );
    let line = "window 1 pkg[cargo] root cargo-deb, cargo-generate-rpm: absent -> present";
    assert!(
        r1.render().contains(&format!("h1: {line}")),
        "{}",
        r1.render()
    );
    assert!(
        out1.contains(&format!("== h1 [prepare] {line} ==")),
        "{out1}"
    );
    assert!(
        out1.contains("pkg[cargo] install cargo-deb cargo-generate-rpm have"),
        "{out1}"
    );
    // The report keeps one item per name.
    assert_eq!(r1.hosts[0].will_change.len(), 2);
    assert_eq!(r1.hosts[0].will_change[0].source, "cargo");

    let (r2, out2) = go(&pb, vec![cargo_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert!(r2.hosts[0].ops.iter().all(|o| !o.changed));
    assert!(r2.hosts[0].will_change.is_empty());
    assert!(!out2.contains("[prepare]"), "{out2}");
    assert_eq!(cargo_log(d.path()).lines().count(), 1, "no second install");
}

#[test]
fn cargo_will_change_json_event_is_one_per_name() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a", "b"]).cargo();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(d.path(), "", "");
    let log = d.path().join("run.jsonl");
    let pb = Playbook::new("cargo", run_);
    let r = run(
        &pb,
        vec![cargo_host("h1", d.path(), &stub_path(d.path()))],
        RunOpts {
            log: Some(log.clone()),
            stdout: Stdout::Quiet,
            ..Default::default()
        },
    );
    assert_eq!(r.exit_code(), 0, "{}", r.render());
    // (name, source, installed, wanted) of each will_change.
    let evs: Vec<(String, String, Option<String>, String)> = read_log(&log)
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .filter_map(|e| match e {
            Event::WillChange {
                source,
                name,
                installed,
                wanted,
                ..
            } => Some((name, source, installed, wanted)),
            _ => None,
        })
        .collect();
    let names: Vec<&str> = evs.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(evs[0].1, "cargo");
    assert_eq!(evs[0].2, None);
    assert_eq!(evs[0].3, "present");
}

#[test]
fn cargo_pinned_installs_with_version_when_different() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["cargo-deb"]).cargo().pin("0.2.0");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(d.path(), "cargo-deb 0.1.0\n", "");
    let path = stub_path(d.path());
    let pb = Playbook::new("cargo", run_);
    let (r1, out1) = go(&pb, vec![cargo_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(cargo_log(d.path()), "install cargo-deb --version 0.2.0\n");
    assert!(
        r1.render()
            .contains("h1: window 1 pkg[cargo] root cargo-deb: 0.1.0 -> 0.2.0"),
        "{}",
        r1.render()
    );
    assert!(out1.contains("pkg[cargo] pin 0.2.0 cargo-deb"), "{out1}");
    let (r2, _) = go(&pb, vec![cargo_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert!(r2.hosts[0].will_change.is_empty());
    assert_eq!(cargo_log(d.path()).lines().count(), 1);
}

#[test]
fn cargo_latest_asks_cargo_search_on_the_host() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["cargo-deb", "cargo-generate-rpm"]).cargo().latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(
        d.path(),
        "cargo-deb 0.1.0\ncargo-generate-rpm 0.5.0\n",
        "cargo-deb 0.3.0\ncargo-generate-rpm 0.5.0\n",
    );
    let path = stub_path(d.path());
    let pb = Playbook::new("cargo", run_);
    let (r1, out1) = go(&pb, vec![cargo_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    // Only the outdated name is installed.
    assert_eq!(cargo_log(d.path()), "install cargo-deb\n");
    assert!(
        r1.render()
            .contains("h1: window 1 pkg[cargo] root cargo-deb: 0.1.0 -> 0.3.0 (latest)"),
        "{}",
        r1.render()
    );
    assert!(!r1.render().contains("generate-rpm"), "{}", r1.render());
    let (r2, _) = go(&pb, vec![cargo_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert_eq!(cargo_log(d.path()).lines().count(), 1);
}

#[test]
fn cargo_latest_lookup_failure_fails_the_op() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["nowhere"]).cargo().latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(d.path(), "", "");
    let pb = Playbook::new("cargo", run_);
    let (r, out) = go(&pb, vec![cargo_host("h1", d.path(), &stub_path(d.path()))]);
    assert!(
        matches!(r.hosts[0].status, HostStatus::Failed { .. }),
        "{}",
        r.render()
    );
    assert!(
        r.render()
            .contains("cargo nowhere: could not resolve the latest version"),
        "{}\n{out}",
        r.render()
    );
    assert!(r.render().contains("unknown (latest)"), "{}", r.render());
    assert_eq!(cargo_log(d.path()), "", "nothing installed");
}

#[test]
fn cargo_install_that_installs_nothing_fails() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a"]).cargo();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(d.path(), "", "");
    std::fs::write(d.path().join("refuse"), "").unwrap();
    let pb = Playbook::new("cargo", run_);
    let (r, _) = go(&pb, vec![cargo_host("h1", d.path(), &stub_path(d.path()))]);
    assert!(
        matches!(r.hosts[0].status, HostStatus::Failed { .. }),
        "{}",
        r.render()
    );
    assert!(
        r.render()
            .contains("cargo a: installed absent, wanted present"),
        "{}",
        r.render()
    );
}

#[test]
fn cargo_missing_fails_and_prepare_says_unknown() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a"]).cargo();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    // A PATH with the shell's tools but no cargo.
    let bin = d.path().join("nocargo");
    std::fs::create_dir_all(&bin).unwrap();
    let real = std::env::var("PATH").unwrap_or_default();
    for t in [
        "bash", "sh", "cat", "sed", "awk", "grep", "mv", "rm", "dirname", "head", "env", "id",
        "mktemp", "date", "sleep", "tr", "cut", "stty",
    ] {
        if let Some(p) = std::env::split_paths(&real)
            .map(|dir| dir.join(t))
            .find(|p| p.exists())
        {
            std::os::unix::fs::symlink(p, bin.join(t)).unwrap();
        }
    }
    let pb = Playbook::new("cargo", run_);
    let (r, out) = go(&pb, vec![cargo_host("h1", d.path(), bin.to_str().unwrap())]);
    assert!(
        matches!(r.hosts[0].status, HostStatus::Failed { .. }),
        "{}\n{out}",
        r.render()
    );
    assert!(r.render().contains("cargo not found"), "{}", r.render());
    assert!(
        r.render()
            .contains("window 1 pkg[cargo] root a: unknown -> present"),
        "{}",
        r.render()
    );
}

#[test]
fn cargo_adjacent_ops_merge_into_one_install() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a"]).cargo();
            h.pkg(["b"]).cargo();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(d.path(), "", "");
    let pb = Playbook::new("cargo", run_);
    let (r, out) = go(&pb, vec![cargo_host("h1", d.path(), &stub_path(d.path()))]);
    assert_eq!(
        r.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out}",
        r.render()
    );
    assert_eq!(cargo_log(d.path()), "install a b\n");
    assert_eq!(r.hosts[0].ops.len(), 1, "{:?}", r.hosts[0].ops);
    assert!(
        r.render()
            .contains("pkg[cargo] root a, b: absent -> present"),
        "{}",
        r.render()
    );
}

#[test]
fn cargo_ops_do_not_merge_across_a_star_writer() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a"]).cargo();
            sh!(h, "true");
            h.pkg(["b"]).cargo();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(d.path(), "", "");
    let pb = Playbook::new("cargo", run_);
    let (r, out) = go(&pb, vec![cargo_host("h1", d.path(), &stub_path(d.path()))]);
    assert_eq!(
        r.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out}",
        r.render()
    );
    assert_eq!(cargo_log(d.path()), "install a\ninstall b\n");
}

#[test]
fn pinned_cargo_ops_never_merge() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a"]).cargo().pin("1.0.0");
            h.pkg(["b"]).cargo().pin("1.0.0");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    cargo_stub(d.path(), "", "");
    let pb = Playbook::new("cargo", run_);
    let (r, out) = go(&pb, vec![cargo_host("h1", d.path(), &stub_path(d.path()))]);
    assert_eq!(
        r.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out}",
        r.render()
    );
    assert_eq!(
        cargo_log(d.path()),
        "install a --version 1.0.0\ninstall b --version 1.0.0\n"
    );
}

// ---- pkg[mise] (T39): a stub `mise` first on PATH, keeping the system
// installs, root's own installs and the config in a temp dir ----

/// `state`: `name version` per system install; `userstate`: root's own
/// installs (must be ignored); `latest`: `name version` for `mise latest`.
const STUB_MISE: &str = r##"#!/bin/sh
d='@D@'
cfg="$MISE_SYSTEM_CONFIG_DIR/config.toml"
case "$1" in
ls)
  { sed 's/$/ S/' "$d/state"; sed 's/$/ U/' "$d/userstate"; } | sort -k1,1 -s |
  awk -v sys="$MISE_SYSTEM_DATA_DIR" 'BEGIN {print "{"}
    { if ($1 != cur) { if (cur != "") print "  ],"; print "  \"" $1 "\": ["; cur = $1 }
      base = ($3 == "S") ? sys : "/root/.local/share/mise"
      print "    {"; print "      \"version\": \"" $2 "\","
      print "      \"install_path\": \"" base "/installs/" $1 "/" $2 "\","
      print "      \"installed\": true,"; print "      \"active\": false"; print "    }," }
    END { if (cur != "") print "  ]"; print "}" }' ;;
install)
  shift; [ "$1" = --system ] && shift
  echo "install $*" >> "$d/log"
  [ -e "$d/refuse" ] && exit 0
  for a in "$@"; do
    n=${a%%@*}; v=
    case "$a" in *@*) v=${a#*@};; esac
    [ -n "$v" ] || v=$(awk -v n="$n" '$1==n {print $2}' "$d/latest")
    [ -n "$v" ] || v=1.0.0
    grep -qx "$n $v" "$d/state" || echo "$n $v" >> "$d/state"
    # like mise: the tool's binary lands in the install dir, and
    # `install --system` writes no shim into the system shims dir
    mkdir -p "$MISE_SYSTEM_DATA_DIR/installs/$n/$v/bin"; : > "$MISE_SYSTEM_DATA_DIR/installs/$n/$v/bin/$n"
  done ;;
reshim)
  echo reshim >> "$d/log"
  mkdir -p "$MISE_SYSTEM_DATA_DIR/shims"
  for b in "$MISE_SYSTEM_DATA_DIR"/installs/*/*/bin/*; do [ -e "$b" ] && : > "$MISE_SYSTEM_DATA_DIR/shims/${b##*/}"; done ;;
latest)
  echo "latest $2" >> "$d/lookups"
  awk -v n="$2" '$1==n {print $2; f=1} END {exit !f}' "$d/latest" ||
    { echo "mise ERROR $2 not found in mise tool registry" >&2; exit 1; } ;;
config)
  sub=$2; shift 3; key=${1#tools.}
  case "$sub" in
  get) v=$(sed -n "s/^$key = \"\(.*\)\"\$/\1/p" "$cfg"); [ -n "$v" ] || exit 1; echo "$v" ;;
  set)
    echo "config set $key $2" >> "$d/log"
    { echo '[tools]'; grep -v '^\[tools\]$' "$cfg" | grep -v "^$key = "; echo "$key = \"$2\""; } > "$cfg.new"
    mv "$cfg.new" "$cfg" ;;
  esac ;;
esac
"##;

fn mise_stub(d: &std::path::Path, installed: &str, latest: &str) {
    std::fs::create_dir_all(d.join("bin")).unwrap();
    std::fs::create_dir_all(d.join("etc")).unwrap();
    std::fs::write(d.join("state"), installed).unwrap();
    std::fs::write(d.join("userstate"), "").unwrap();
    std::fs::write(d.join("latest"), latest).unwrap();
    write_exe(
        &d.join("bin/mise"),
        &STUB_MISE.replace("@D@", d.to_str().unwrap()),
    );
}

fn mise_cfg(d: &std::path::Path) -> String {
    std::fs::read_to_string(d.join("etc/config.toml")).unwrap_or_default()
}

fn mise_host(name: &str, dir: &std::path::Path, path: &str) -> HostSpec<PathBuf> {
    HostSpec {
        groups: Vec::new(),
        name: name.into(),
        target: Target::Local(
            LocalTransport::new()
                .uid(0)
                .sandboxed_at(dir)
                .env("PATH", path)
                .env("MISE_SYSTEM_CONFIG_DIR", dir.join("etc").to_str().unwrap())
                .env("MISE_SYSTEM_DATA_DIR", dir.join("sys").to_str().unwrap()),
        ),
        vars: dir.to_path_buf(),
    }
}

fn mise_failed(r: &Report, out: &str) {
    assert!(
        matches!(r.hosts[0].status, HostStatus::Failed { .. }),
        "{}\n{out}",
        r.render()
    );
}

#[test]
fn mise_present_installs_missing_in_one_command_then_changed_0() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["just", "fd", "have"]).mise();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    mise_stub(d.path(), "have 1.0.0\n", "");
    // Root's own install of `just` does not count; the system layer is read.
    std::fs::write(d.path().join("userstate"), "just 0.9.0\n").unwrap();
    // Other entries stay; `fd` is already right.
    std::fs::write(
        d.path().join("etc/config.toml"),
        "[tools]\nother = \"1.2.3\"\nfd = \"latest\"\n",
    )
    .unwrap();
    let path = stub_path(d.path());
    let pb = Playbook::new("mise", run_);
    let (r1, out1) = go(&pb, vec![mise_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(
        cargo_log(d.path()),
        "config set just latest\nconfig set have latest\ninstall just fd\nreshim\n"
    );
    let cfg = mise_cfg(d.path());
    for l in [
        "other = \"1.2.3\"",
        "fd = \"latest\"",
        "just = \"latest\"",
        "have = \"latest\"",
    ] {
        assert!(cfg.contains(l), "{l} missing from:\n{cfg}");
    }
    let line = "window 1 pkg[mise] root just, fd: absent -> present";
    assert!(
        r1.render().contains(&format!("h1: {line}")),
        "{}",
        r1.render()
    );
    assert!(
        out1.contains(&format!("== h1 [prepare] {line} ==")),
        "{out1}"
    );
    assert!(out1.contains("pkg[mise] install just fd have"), "{out1}");
    assert_eq!(r1.hosts[0].will_change.len(), 2);
    assert_eq!(r1.hosts[0].will_change[0].source, "mise");

    let mtime = std::fs::metadata(d.path().join("etc/config.toml"))
        .unwrap()
        .modified()
        .unwrap();
    let (r2, out2) = go(&pb, vec![mise_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert!(r2.hosts[0].ops.iter().all(|o| !o.changed));
    assert!(r2.hosts[0].will_change.is_empty());
    assert!(!out2.contains("[prepare]"), "{out2}");
    assert_eq!(cargo_log(d.path()).lines().count(), 4, "nothing ran again");
    assert_eq!(
        std::fs::metadata(d.path().join("etc/config.toml"))
            .unwrap()
            .modified()
            .unwrap(),
        mtime,
        "config.toml untouched on the second run"
    );
    assert!(!d.path().join("lookups").exists(), "Present never looks up");
}

#[test]
fn mise_pinned_installs_when_the_pin_is_not_installed() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["just"]).mise().pin("1.36.0");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    mise_stub(d.path(), "just 1.59.0\n", "");
    let path = stub_path(d.path());
    let pb = Playbook::new("mise", run_);
    let (r1, out1) = go(&pb, vec![mise_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(
        cargo_log(d.path()),
        "config set just 1.36.0\ninstall just@1.36.0\nreshim\n"
    );
    assert!(
        r1.render()
            .contains("h1: window 1 pkg[mise] root just: 1.59.0 -> 1.36.0"),
        "{}",
        r1.render()
    );
    assert!(out1.contains("pkg[mise] pin 1.36.0 just"), "{out1}");
    // Both versions stay installed; the pin is met, so a rerun is a no-op.
    let (r2, out2) = go(&pb, vec![mise_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert!(!out2.contains("[prepare]"), "{out2}");
    assert_eq!(cargo_log(d.path()).lines().count(), 3);
}

#[test]
fn mise_latest_asks_mise_latest_on_the_host() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["just", "fd"]).mise().latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    mise_stub(
        d.path(),
        "just 1.36.0\nfd 10.5.0\n",
        "just 1.59.0\nfd 10.5.0\n",
    );
    let path = stub_path(d.path());
    let pb = Playbook::new("mise", run_);
    let (r1, out1) = go(&pb, vec![mise_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(
        cargo_log(d.path()),
        "config set just latest\nconfig set fd latest\ninstall just@1.59.0\nreshim\n"
    );
    assert!(
        r1.render()
            .contains("h1: window 1 pkg[mise] root just: 1.36.0 -> 1.59.0 (latest)"),
        "{}",
        r1.render()
    );
    let (r2, _) = go(&pb, vec![mise_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert_eq!(cargo_log(d.path()).lines().count(), 4);
}

#[test]
fn mise_latest_lookup_failure_fails_the_op_before_anything_changes() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["nowhere"]).mise().latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    mise_stub(d.path(), "", "");
    let pb = Playbook::new("mise", run_);
    let (r, out) = go(&pb, vec![mise_host("h1", d.path(), &stub_path(d.path()))]);
    mise_failed(&r, &out);
    assert!(
        r.render()
            .contains("mise nowhere: could not resolve the latest version"),
        "{}",
        r.render()
    );
    assert!(r.render().contains("unknown (latest)"), "{}", r.render());
    assert_eq!(cargo_log(d.path()), "", "no install, no config entry");
    assert_eq!(mise_cfg(d.path()), "");
}

/// A tool installed in the system layer whose binary has no shim (a run
/// died between install and reshim, or the shims were lost): the op
/// reshims and reports a change; the rerun finds the shim and does nothing.
#[test]
fn mise_reshims_when_an_installed_tool_has_no_shim() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["just"]).mise();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    mise_stub(d.path(), "just 1.59.0\n", "");
    std::fs::create_dir_all(d.path().join("sys/installs/just/1.59.0/bin")).unwrap();
    std::fs::write(d.path().join("sys/installs/just/1.59.0/bin/just"), "").unwrap();
    std::fs::write(
        d.path().join("etc/config.toml"),
        "[tools]\njust = \"latest\"\n",
    )
    .unwrap();
    let path = stub_path(d.path());
    let pb = Playbook::new("mise", run_);
    let (r1, out1) = go(&pb, vec![mise_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(cargo_log(d.path()), "reshim\n", "only a reshim, no install");
    assert!(d.path().join("sys/shims/just").exists());
    let (r2, out2) = go(&pb, vec![mise_host("h1", d.path(), &path)]);
    assert_eq!(
        r2.hosts[0].status,
        HostStatus::Ok,
        "{}\n{out2}",
        r2.render()
    );
    assert_eq!(cargo_log(d.path()), "reshim\n", "nothing ran again");
}

#[test]
fn mise_install_that_installs_nothing_fails() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a"]).mise();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    mise_stub(d.path(), "", "");
    std::fs::write(d.path().join("refuse"), "").unwrap();
    let pb = Playbook::new("mise", run_);
    let (r, out) = go(&pb, vec![mise_host("h1", d.path(), &stub_path(d.path()))]);
    mise_failed(&r, &out);
    assert!(
        r.render()
            .contains("mise a: installed absent, wanted present"),
        "{}",
        r.render()
    );
}

#[test]
fn mise_missing_fails_and_prepare_says_unknown() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a"]).mise();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("nomise");
    std::fs::create_dir_all(&bin).unwrap();
    let real = std::env::var("PATH").unwrap_or_default();
    for t in [
        "bash", "sh", "cat", "sed", "awk", "grep", "mv", "rm", "dirname", "head", "env", "id",
        "mktemp", "date", "sleep", "tr", "cut", "stty", "sort", "tail", "touch", "mkdir",
    ] {
        if let Some(p) = std::env::split_paths(&real)
            .map(|dir| dir.join(t))
            .find(|p| p.exists())
        {
            std::os::unix::fs::symlink(p, bin.join(t)).unwrap();
        }
    }
    let pb = Playbook::new("mise", run_);
    let (r, out) = go(&pb, vec![mise_host("h1", d.path(), bin.to_str().unwrap())]);
    mise_failed(&r, &out);
    assert!(r.render().contains("mise not found"), "{}", r.render());
    assert!(
        r.render()
            .contains("window 1 pkg[mise] root a: unknown -> present"),
        "{}",
        r.render()
    );
}

#[test]
fn mise_adjacent_ops_merge_into_one_install() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["a"]).mise();
            h.pkg(["b"]).mise();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    mise_stub(d.path(), "", "");
    let pb = Playbook::new("mise", run_);
    let (r, out) = go(&pb, vec![mise_host("h1", d.path(), &stub_path(d.path()))]);
    assert_eq!(
        r.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out}",
        r.render()
    );
    assert!(
        cargo_log(d.path()).contains("install a b\n"),
        "{}",
        cargo_log(d.path())
    );
    assert_eq!(r.hosts[0].ops.len(), 1, "{:?}", r.hosts[0].ops);
    assert!(
        r.render()
            .contains("pkg[mise] root a, b: absent -> present"),
        "{}",
        r.render()
    );
}

// ---- pkg[rustup] (T34): a stub `rustup` keeping its state in temp files,
// and a stub installer that drops the stub into `$HOME/.cargo/bin` ----

/// State lives in `$d`: `toolchains` (`<tc> <version>`), `default` (a
/// toolchain name), `targets` and `components` (`<tc> <name>`), `latest`
/// (`<tc> <version>` an install or update lands on), `check` and `checkrc`
/// (what `rustup check` prints and exits with). `log` has every call.
const STUB_RUSTUP: &str = r##"#!/bin/sh
d='@D@'
echo "$*" >> "$d/log"
dflt() { cat "$d/default" 2>/dev/null; }
lat() { v=$(awk -v t="$1" '$1==t {print $2}' "$d/latest"); echo "${v:-1.0.0}"; }
setver() {
  grep -v "^$1 " "$d/toolchains" > "$d/t.new"
  echo "$1 $2" >> "$d/t.new"
  mv "$d/t.new" "$d/toolchains"
}
case "$1" in
run) v=$(awk -v t="$2" '$1==t {print $2}' "$d/toolchains"); [ -n "$v" ] || exit 1
  echo "rustc $v (abc 2026-01-01)" ;;
toolchain)
  case "$2" in
  list)
    if [ -s "$d/toolchains" ]; then
      dd=$(dflt)
      awk -v dd="$dd" '{print $1 "-x86_64-unknown-linux-gnu" ($1==dd ? " (default)" : "")}' "$d/toolchains"
    else echo "no installed toolchains"; fi ;;
  install) setver "$3" "$(lat "$3")" ;;
  esac ;;
default)
  if [ $# -eq 1 ]; then
    dd=$(dflt)
    if [ -n "$dd" ]; then echo "$dd-x86_64-unknown-linux-gnu (default)"
    else echo "no default toolchain configured" >&2; exit 1; fi
  else echo "$2" > "$d/default"; fi ;;
target)
  case "$2" in
  list) awk -v t="$5" '$1==t {print $2}' "$d/targets" ;;
  add) tc=$4; shift 4; for t in "$@"; do echo "$tc $t" >> "$d/targets"; done ;;
  esac ;;
component)
  case "$2" in
  list) awk -v t="$5" '$1==t {print $2}' "$d/components" ;;
  add) tc=$4; shift 4
    for c in "$@"; do
      case "$c" in rust-src) n=$c;; *) n=$c-x86_64-unknown-linux-gnu;; esac
      echo "$tc $n" >> "$d/components"
    done ;;
  esac ;;
check) cat "$d/check"; rc=$(cat "$d/checkrc" 2>/dev/null); exit "${rc:-0}" ;;
update) v=$(lat "$2"); setver "$2" "$v"
  echo "$2-x86_64-unknown-linux-gnu - Up to date : $v (abc 2026-01-01)" > "$d/check"
  echo "$2 updated" ;;
esac
"##;

/// Called as `installer.sh --default-toolchain <tc> --profile <p>`.
const STUB_INSTALLER: &str = r##"d='@D@'
echo "installer $*" >> "$d/inst.log"
tc=$2
v=$(awk -v t="$tc" '$1==t {print $2}' "$d/latest")
echo "$tc ${v:-1.0.0}" >> "$d/toolchains"
echo "$tc" > "$d/default"
ch=${CARGO_HOME:-$HOME/.cargo}
mkdir -p "$ch/bin"
cp "$d/bin/rustup" "$ch/bin/rustup"
"##;

#[derive(Default)]
struct RustupState<'a> {
    toolchains: &'a str,
    default: &'a str,
    targets: &'a str,
    components: &'a str,
    latest: &'a str,
    check: &'a str,
    checkrc: &'a str,
}

fn rustup_stub(d: &std::path::Path, st: RustupState) {
    std::fs::create_dir_all(d.join("bin")).unwrap();
    std::fs::create_dir_all(d.join("home")).unwrap();
    for (f, v) in [
        ("toolchains", st.toolchains),
        ("targets", st.targets),
        ("components", st.components),
        ("latest", st.latest),
        ("check", st.check),
        ("checkrc", st.checkrc),
        ("default", st.default),
    ] {
        std::fs::write(d.join(f), v).unwrap();
    }
    let dir = d.to_str().unwrap();
    write_exe(&d.join("bin/rustup"), &STUB_RUSTUP.replace("@D@", dir));
    std::fs::write(d.join("installer.sh"), STUB_INSTALLER.replace("@D@", dir)).unwrap();
}

/// What the stub saw, minus the read-only queries.
fn rustup_mutations(d: &std::path::Path) -> String {
    std::fs::read_to_string(d.join("log"))
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            !(l.starts_with("run ")
                || l.starts_with("toolchain list")
                || *l == "default"
                || l.starts_with("target list")
                || l.starts_with("component list")
                || *l == "check")
        })
        .map(|l| format!("{l}\n"))
        .collect()
}

fn rustup_calls(d: &std::path::Path, prefix: &str) -> usize {
    std::fs::read_to_string(d.join("log"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with(prefix))
        .count()
}

fn inst_log(d: &std::path::Path) -> String {
    std::fs::read_to_string(d.join("inst.log")).unwrap_or_default()
}

/// A host whose HOME is `<d>/home` (so the installer's `~/.cargo/bin` is
/// private to the test) and whose CARGO_HOME is unset (empty).
fn rustup_host(name: &str, dir: &std::path::Path, path: &str) -> HostSpec<PathBuf> {
    rustup_host_with(name, dir, path, "")
}

fn rustup_host_with(
    name: &str,
    dir: &std::path::Path,
    path: &str,
    cargo_home: &str,
) -> HostSpec<PathBuf> {
    HostSpec {
        groups: Vec::new(),
        name: name.into(),
        target: Target::Local(
            LocalTransport::new()
                .uid(0)
                .sandboxed_at(dir)
                .env("PATH", path)
                .env("HOME", dir.join("home").to_str().unwrap())
                .env("CARGO_HOME", cargo_home),
        ),
        vars: dir.to_path_buf(),
    }
}

/// The shell's tools only: no `rustup` (the machine may have a real one).
fn tools_path(d: &std::path::Path) -> String {
    let bin = d.join("tools");
    std::fs::create_dir_all(&bin).unwrap();
    let real = std::env::var("PATH").unwrap_or_default();
    for t in [
        "bash", "sh", "cat", "sed", "awk", "grep", "mv", "rm", "dirname", "head", "env", "id",
        "mktemp", "date", "sleep", "tr", "cut", "stty", "mkdir", "cp", "chmod", "tee", "sort",
    ] {
        if let Some(p) = std::env::split_paths(&real)
            .map(|dir| dir.join(t))
            .find(|p| p.exists())
        {
            std::os::unix::fs::symlink(p, bin.join(t)).unwrap();
        }
    }
    bin.to_str().unwrap().to_string()
}

const CHECK_UPDATE: &str = "stable-x86_64-unknown-linux-gnu - update available: 1.99.1 (abc 2026-01-01) -> 1.100.0 (def 2026-02-01)\nrustup - Up to date : 1.28.0\n";
const CHECK_UPTODATE: &str = "stable-x86_64-unknown-linux-gnu - Up to date : 1.99.1 (abc 2026-01-01)\nrustup - Up to date : 1.28.0\n";

#[test]
fn rustup_fresh_install_with_target_then_changed_0() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["stable"])
                .rustup()
                .targets(["x86_64-unknown-linux-musl"])
                .installer(format!("sh {}", p(&h, "installer.sh")));
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    rustup_stub(
        d.path(),
        RustupState {
            latest: "stable 1.99.1\n",
            ..Default::default()
        },
    );
    let path = tools_path(d.path());
    let pb = Playbook::new("rustup", run_);
    let (r1, out1) = go(&pb, vec![rustup_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(
        inst_log(d.path()),
        "installer --default-toolchain stable --profile default\n"
    );
    // The installer's rustup is only in $HOME/.cargo/bin: the op found it.
    assert_eq!(
        rustup_mutations(d.path()),
        "target add --toolchain stable x86_64-unknown-linux-musl\n"
    );
    let line =
        "window 1 pkg[rustup] root stable: absent -> present (+target x86_64-unknown-linux-musl)";
    assert!(
        r1.render().contains(&format!("h1: {line}")),
        "{}",
        r1.render()
    );
    assert!(out1.contains("pkg[rustup] install stable"), "{out1}");
    assert_eq!(r1.hosts[0].will_change.len(), 1);
    assert_eq!(r1.hosts[0].will_change[0].source, "rustup");

    let (r2, out2) = go(&pb, vec![rustup_host("h1", d.path(), &path)]);
    assert_eq!(
        r2.hosts[0].status,
        HostStatus::Ok,
        "{}\n{out2}",
        r2.render()
    );
    assert!(r2.hosts[0].ops.iter().all(|o| !o.changed));
    assert!(r2.hosts[0].will_change.is_empty());
    assert_eq!(inst_log(d.path()).lines().count(), 1, "no second install");
    assert_eq!(rustup_calls(d.path(), "target add"), 1);
}

#[test]
fn rustup_toolchain_missing_with_rustup_present_installs_it() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["stable"])
                .rustup()
                .profile("minimal")
                .components(["rust-src", "rustfmt"])
                .installer("exit 99");
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    // The YAML's repair state: the proxy exists, no toolchain behind it.
    rustup_stub(
        d.path(),
        RustupState {
            latest: "stable 1.99.1\n",
            ..Default::default()
        },
    );
    let path = stub_path(d.path());
    let pb = Playbook::new("rustup", run_);
    let (r1, out1) = go(&pb, vec![rustup_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(
        rustup_mutations(d.path()),
        "toolchain install stable --profile minimal\ncomponent add --toolchain stable rust-src rustfmt\n"
    );
    assert!(
        r1.render().contains(
            "h1: window 1 pkg[rustup] root stable: absent -> present (+component rust-src, rustfmt)"
        ),
        "{}",
        r1.render()
    );
    assert_eq!(inst_log(d.path()), "", "the installer never ran");
    let (r2, _) = go(&pb, vec![rustup_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert_eq!(rustup_calls(d.path(), "toolchain install"), 1);
    assert_eq!(rustup_calls(d.path(), "component add"), 1);
}

#[test]
fn rustup_latest_updates_when_check_says_so() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["stable"]).rustup().latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    rustup_stub(
        d.path(),
        RustupState {
            toolchains: "stable 1.99.1\n",
            default: "stable\n",
            latest: "stable 1.100.0\n",
            check: CHECK_UPDATE,
            // rustup check exits 100 when an update is available.
            checkrc: "100",
            ..Default::default()
        },
    );
    let path = stub_path(d.path());
    let pb = Playbook::new("rustup", run_);
    let (r1, out1) = go(&pb, vec![rustup_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(rustup_mutations(d.path()), "update stable\n");
    assert!(
        r1.render()
            .contains("h1: window 1 pkg[rustup] root stable: 1.99.1 -> 1.100.0 (latest)"),
        "{}",
        r1.render()
    );
    assert!(out1.contains("pkg[rustup] latest stable"), "{out1}");
    let (r2, _) = go(&pb, vec![rustup_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert!(r2.hosts[0].will_change.is_empty());
    assert_eq!(rustup_calls(d.path(), "update"), 1);
}

#[test]
fn rustup_latest_without_an_update_changes_nothing() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["stable"]).rustup().latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    rustup_stub(
        d.path(),
        RustupState {
            toolchains: "stable 1.99.1\n",
            default: "stable\n",
            check: CHECK_UPTODATE,
            ..Default::default()
        },
    );
    let pb = Playbook::new("rustup", run_);
    let (r, out) = go(&pb, vec![rustup_host("h1", d.path(), &stub_path(d.path()))]);
    assert_eq!(r.hosts[0].status, HostStatus::Ok, "{}\n{out}", r.render());
    assert!(r.hosts[0].will_change.is_empty());
    assert_eq!(rustup_mutations(d.path()), "");
    assert_eq!(rustup_calls(d.path(), "check"), 2, "prepare and the op");
}

#[test]
fn rustup_check_failure_fails_the_op() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["stable"]).rustup().latest();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    rustup_stub(
        d.path(),
        RustupState {
            toolchains: "stable 1.99.1\n",
            default: "stable\n",
            checkrc: "1",
            ..Default::default()
        },
    );
    let pb = Playbook::new("rustup", run_);
    let (r, _) = go(&pb, vec![rustup_host("h1", d.path(), &stub_path(d.path()))]);
    let HostStatus::Failed { tail, .. } = &r.hosts[0].status else {
        panic!("{:?}\n{}", r.hosts[0].status, r.render())
    };
    assert!(tail.contains("rustup check failed"), "{tail}");
    assert!(
        r.render()
            .contains("window 1 pkg[rustup] root stable: 1.99.1 -> unknown (latest)"),
        "{}",
        r.render()
    );
    assert_eq!(rustup_mutations(d.path()), "");
}

#[test]
fn rustup_default_is_set_only_when_needed() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["stable"]).rustup().set_default();
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    // Installed, but another toolchain is the default.
    rustup_stub(
        d.path(),
        RustupState {
            toolchains: "stable 1.99.1\nnightly 1.101.0\n",
            default: "nightly\n",
            ..Default::default()
        },
    );
    let path = stub_path(d.path());
    let pb = Playbook::new("rustup", run_);
    let (r1, out1) = go(&pb, vec![rustup_host("h1", d.path(), &path)]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert_eq!(rustup_mutations(d.path()), "default stable\n");
    assert!(
        r1.render()
            .contains("h1: window 1 pkg[rustup] root stable: 1.99.1 -> present (+default)"),
        "{}",
        r1.render()
    );
    let (r2, _) = go(&pb, vec![rustup_host("h1", d.path(), &path)]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert_eq!(rustup_calls(d.path(), "default stable"), 1);

    // The default is unset (rustup default fails): set it too.
    let d2 = tempfile::tempdir().unwrap();
    rustup_stub(
        d2.path(),
        RustupState {
            toolchains: "stable 1.99.1\n",
            ..Default::default()
        },
    );
    let (r3, _) = go(
        &pb,
        vec![rustup_host("h1", d2.path(), &stub_path(d2.path()))],
    );
    assert_eq!(r3.hosts[0].status, HostStatus::Changed, "{}", r3.render());
    assert_eq!(rustup_mutations(d2.path()), "default stable\n");
}

/// The installer honours CARGO_HOME, and so does the op's PATH fix.
#[test]
fn rustup_finds_the_installer_s_rustup_under_cargo_home() {
    fn run_(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            h.pkg(["stable"])
                .rustup()
                .installer(format!("sh {}", p(&h, "installer.sh")));
            Ok(())
        })
    }
    let d = tempfile::tempdir().unwrap();
    rustup_stub(
        d.path(),
        RustupState {
            latest: "stable 1.99.1\n",
            ..Default::default()
        },
    );
    let path = tools_path(d.path());
    let ch = d.path().join("elsewhere");
    let pb = Playbook::new("rustup", run_);
    let host = || rustup_host_with("h1", d.path(), &path, ch.to_str().unwrap());
    let (r1, out1) = go(&pb, vec![host()]);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "{}\n{out1}",
        r1.render()
    );
    assert!(ch.join("bin/rustup").exists());
    assert!(!d.path().join("home/.cargo").exists());
    let (r2, _) = go(&pb, vec![host()]);
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    assert_eq!(inst_log(d.path()).lines().count(), 1);
}

// --- T101: .timeout, enforced by the controller ---

mod limits {
    use super::*;
    use std::time::{Duration, Instant};
    use telepatch::Host;

    fn failed(r: &Report) -> (&String, &String) {
        let HostStatus::Failed { op, tail, .. } = &r.hosts[0].status else {
            panic!("{:?}", r.hosts[0].status)
        };
        (op, tail)
    }

    fn slow(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let later = p(&h, "later");
            sh!(h, "echo started; sleep 20").timeout(Duration::from_secs(1));
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn a_timed_out_op_is_reported_as_a_timeout_fails_its_role_and_skips_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let (r, out) = go(&Playbook::new("slow", slow), vec![spec("h1", d.path())]);
        assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
        assert_eq!(r.exit_code(), 1);
        let (op, tail) = failed(&r);
        assert!(op.ends_with(", timed out after 1s"), "{op}");
        assert!(tail.contains("started"), "{tail}");
        assert!(out.contains("-> FAILED (timed out after 1s)"), "{out}");
        assert!(!d.path().join("later").exists());
        assert!(r.render().contains("timed out after 1s"), "{}", r.render());
        // The role failed and the rest of the run did not run.
        let ops = &r.hosts[0].ops;
        assert_eq!(format!("{:?}", ops[0].outcome), "Failed");
        assert_eq!(format!("{:?}", ops[1].outcome), "NotRun");
    }

    fn ghost(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let g = p(&h, "ghost");
            // The background child must die with the op's process group.
            sh!(h, "(sleep 2; touch {g}) & wait").timeout(Duration::from_millis(500));
            Ok(())
        })
    }

    #[test]
    fn a_timeout_kills_the_whole_process_group_including_a_background_child() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("ghost", ghost), vec![spec("h1", d.path())]);
        assert!(failed(&r).0.contains("timed out after 500ms"), "{out}");
        std::thread::sleep(Duration::from_secs(3));
        assert!(!d.path().join("ghost").exists(), "a child outlived its op");
    }

    fn ignores_term(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let later = p(&h, "later");
            // TERM is ignored by the op and its child: only KILL ends it.
            sh!(
                h,
                "trap '' TERM; echo hung; (trap '' TERM; sleep 30); echo never"
            )
            .timeout(Duration::from_secs(1));
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn an_op_that_ignores_term_is_killed_after_the_grace_and_is_still_a_timeout() {
        let d = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let (r, out) = go(
            &Playbook::new("term", ignores_term),
            vec![spec("h1", d.path())],
        );
        let e = t.elapsed();
        // 1 s limit + 5 s grace before KILL.
        assert!(
            e >= Duration::from_secs(6) && e < Duration::from_secs(20),
            "{e:?}"
        );
        let (op, tail) = failed(&r);
        assert!(op.ends_with(", timed out after 1s"), "{op}");
        assert!(tail.contains("hung") && !tail.contains("never"), "{tail}");
        assert!(out.contains("-> FAILED (timed out after 1s)"), "{out}");
        assert!(!d.path().join("later").exists());
    }

    fn late_child(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let pidf = p(&h, "ign.pid");
            let later = p(&h, "later");
            // The foreground `sleep` dies on the first TERM and the op's
            // own rc-143 trailer comes at once; the background child
            // ignores TERM and outlives that trailer. Both sleeps carry
            // this process's id (see [`Reaper`]).
            let one = late_mark(1);
            let two = late_mark(2);
            sh!(
                h,
                "(trap '' TERM; echo $BASHPID > {pidf}; exec sleep {one}) &\nwhile [ ! -s {pidf} ]; do sleep 0.05; done\necho up\nsleep {two}"
            )
            .timeout(Duration::from_secs(1));
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    /// The `sleep` length of [`late_child`]'s `n`th sleep: `3077<n>.<pid>`,
    /// unique to this process, so no other run's sleep has it.
    fn late_mark(n: u32) -> String {
        format!("3077{n}.{}", std::process::id())
    }

    /// Kills the sleeps a test started, by their exact command line
    /// (`^sleep <mark>$`), so it never kills another run's.
    struct Reaper(Vec<String>);
    impl Drop for Reaper {
        fn drop(&mut self) {
            for m in &self.0 {
                let _ = std::process::Command::new("pkill")
                    .args(["-KILL", "-f", &format!("^sleep {}$", m.replace('.', "\\."))])
                    .status();
            }
        }
    }

    #[test]
    fn a_child_that_outlives_the_ops_trailer_is_still_killed_after_the_grace() {
        let _reap = Reaper(vec![late_mark(1), late_mark(2)]);
        let d = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let (r, out) = go(
            &Playbook::new("late", late_child),
            vec![spec("h1", d.path())],
        );
        let e = t.elapsed();
        let (op, tail) = failed(&r);
        assert!(op.ends_with(", timed out after 1s"), "{op}\n{out}");
        assert!(tail.contains("up"), "{tail}");
        assert!(!d.path().join("later").exists());
        // The trailer comes at about 1 s; the TERM-ignoring child keeps the
        // group, so the stop waits for the grace and the KILL (1 s + 5 s).
        assert!(e >= Duration::from_secs(6), "stopped too early: {e:?}");
        assert!(e < Duration::from_secs(20), "{e:?}");
        let pid: i32 = std::fs::read_to_string(d.path().join("ign.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let alive = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| !s.rsplit(") ").next().unwrap_or("").starts_with('Z'))
            .unwrap_or(false);
        assert!(!alive, "the TERM-ignoring child {pid} survived the run");
    }

    fn lost_term(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            // The first TERM is absorbed (and re-arms the trap), the second
            // ends the op with its own rc-143 trailer.
            sh!(
                h,
                "trap 'trap \"exit 143\" TERM' TERM\necho looping\nwhile :; do sleep 0.05; done"
            )
            .timeout(Duration::from_millis(500));
            Ok(())
        })
    }

    #[test]
    fn a_lost_term_is_repeated_and_the_op_ends_inside_the_grace() {
        let d = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let (r, out) = go(
            &Playbook::new("lost", lost_term),
            vec![spec("h1", d.path())],
        );
        let e = t.elapsed();
        // KILL would come at 0.5 s + 5 s; the repeated TERM (1 s) ends it.
        assert!(
            e < Duration::from_secs(4),
            "{e:?} (a single TERM then KILL?)"
        );
        assert!(failed(&r).0.ends_with(", timed out after 500ms"), "{out}");
    }

    fn fast(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let later = p(&h, "later");
            sh!(h, "echo quick").timeout(Duration::from_secs(30));
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn an_op_inside_its_timeout_is_untouched() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("fast", fast), vec![spec("h1", d.path())]);
        assert_eq!(
            r.hosts[0].status,
            HostStatus::Changed,
            "{}\n{out}",
            r.render()
        );
        assert!(d.path().join("later").exists());
        assert!(!out.contains("timed out"), "{out}");
    }

    fn no_trailer(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            // Its start line is printed, then `exec` replaces the op's
            // subshell, so the EXIT trap (the trailer) never runs.
            sh!(h, "exec true").timeout(Duration::from_millis(500));
            Ok(())
        })
    }

    #[test]
    fn an_op_that_ends_with_no_trailer_is_bounded_and_reported_as_ended_without_a_result() {
        let d = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let (r, out) = go(&Playbook::new("nt", no_trailer), vec![spec("h1", d.path())]);
        // About the limit plus the grace, rather than hanging.
        assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
        assert_eq!(r.exit_code(), 1);
        let (op, _) = failed(&r);
        assert!(op.ends_with(", ended without a result"), "{op}");
        assert!(out.contains("-> FAILED (ended without a result)"), "{out}");
        assert!(!out.contains("timed out"), "{out}");
    }

    fn allowed_then_next_window(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let later = p(&h, "later");
            sh!(h, "sleep 20")
                .timeout(Duration::from_millis(500))
                .allow_fail();
            // A fact read ends the window: what follows is a later one.
            let _ = h.bin_exists("tp-no-such-bin-zz").await;
            sh!(h, "echo second window; touch {later}");
            Ok(())
        })
    }

    #[test]
    fn the_persistent_shell_runs_a_later_window_after_a_kill() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(
            &Playbook::new("aw", allowed_then_next_window),
            vec![spec("h1", d.path())],
        );
        assert_ne!(r.exit_code(), 1, "{}\n{out}", r.render());
        assert!(
            out.contains("-> failed (timed out after 500ms, allowed)"),
            "{out}"
        );
        assert!(d.path().join("later").exists(), "{out}");
        assert!(out.contains("second window"), "{out}");
    }

    fn zero(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            sh!(h, "true").timeout(Duration::ZERO);
            Ok(())
        })
    }

    #[test]
    fn a_zero_timeout_is_a_trace_error() {
        let d = tempfile::tempdir().unwrap();
        let (r, _) = go(&Playbook::new("zero", zero), vec![spec("h1", d.path())]);
        let HostStatus::Error(e) = &r.hosts[0].status else {
            panic!("{:?}", r.hosts[0].status)
        };
        assert!(e.contains("the duration must be more than zero"), "{e}");
    }

    fn twice(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            // The second call replaces the first.
            sh!(h, "sleep 20")
                .timeout(Duration::from_secs(600))
                .timeout(Duration::from_millis(500));
            Ok(())
        })
    }

    #[test]
    fn a_second_timeout_call_replaces_the_first() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("tw", twice), vec![spec("h1", d.path())]);
        assert!(failed(&r).0.ends_with(", timed out after 500ms"), "{out}");
    }

    fn limited_plan(h: Host<()>) {
        sh!(h, "echo a").timeout(Duration::from_secs(90));
        sh!(h, "echo b");
    }

    #[test]
    fn the_plan_shows_an_explicit_limit_and_hides_a_default() {
        use telepatch::facts::os::Os;
        let h = Host::new(
            "t",
            Os::parse("ID=debian\nVERSION_ID=12\n").unwrap(),
            Rc::new(()),
        );
        limited_plan(h.clone());
        let plan = telepatch::plan::render_host("t", &h.os, &h.snapshot());
        let lines: Vec<&str> = plan.lines().filter(|l| l.starts_with("  #")).collect();
        assert!(lines[0].ends_with(" timeout 1m30s"), "{}", lines[0]);
        assert!(!lines[1].contains("timeout"), "{}", lines[1]);
    }

    fn big_file(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let f = p(&h, "big.txt");
            let body: String = (0..30000)
                .map(|i| format!("line {i} of the big file\n"))
                .collect();
            h.file(&f).content(body).timeout(Duration::from_secs(60));
            Ok(())
        })
    }

    #[test]
    fn a_file_over_two_hundred_kib_applies_byte_exact_with_a_timeout_set() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("big", big_file), vec![spec("h1", d.path())]);
        assert_eq!(
            r.hosts[0].status,
            HostStatus::Changed,
            "{}\n{out}",
            r.render()
        );
        let want: String = (0..30000)
            .map(|i| format!("line {i} of the big file\n"))
            .collect();
        assert!(want.len() > 200 * 1024);
        let got = std::fs::read_to_string(d.path().join("big.txt")).unwrap();
        assert!(
            got == want,
            "content differs ({} vs {})",
            got.len(),
            want.len()
        );
    }

    fn sentinel(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let leak = p(&h, "leak");
            // The pattern's own argv does not match itself; the comment
            // matches the op's script, were it ever in an argv.
            sh!(
                h,
                "# ZQXJ_SENTINEL_42\nsleep 1\ngrep -la 'ZQXJ_SENTINE[L]_42' /proc/[0-9]*/cmdline | tee {leak}; true"
            )
            .timeout(Duration::from_secs(30));
            Ok(())
        })
    }

    #[test]
    fn a_running_op_s_script_is_in_no_process_s_argv_with_a_timeout_set() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("s", sentinel), vec![spec("h1", d.path())]);
        assert_eq!(
            r.hosts[0].status,
            HostStatus::Changed,
            "{}\n{out}",
            r.render()
        );
        let leak = std::fs::read_to_string(d.path().join("leak")).unwrap_or_default();
        assert_eq!(leak, "", "the script is readable in /proc cmdline");
    }
}

// --- T113: .retry, wait_for ---

mod retry_and_wait {
    use super::*;
    use std::time::{Duration, Instant};
    use telepatch::executor::{CheckOpts, run_check};
    use telepatch::facts::os::Os;
    use telepatch::{Port, Wait};

    fn failed(r: &Report) -> (&String, &String, i32) {
        let HostStatus::Failed { op, tail, rc, .. } = &r.hosts[0].status else {
            panic!("{:?}", r.hosts[0].status)
        };
        (op, tail, *rc)
    }

    fn runs(d: &std::path::Path) -> usize {
        std::fs::read_to_string(d.join("count"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// The op fails until its second run; a later op follows it.
    fn flaky(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let c = p(&h, "count");
            let later = p(&h, "later");
            sh!(h, "echo run >> {c}; [ \"$(wc -l < {c})\" -ge 2 ]").retry(2);
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn a_retried_op_that_fails_then_succeeds_ends_ok_after_two_runs() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("flaky", flaky), vec![spec("h1", d.path())]);
        assert_eq!(
            r.hosts[0].status,
            HostStatus::Changed,
            "{}\n{out}",
            r.render()
        );
        assert_eq!(runs(d.path()), 2, "{out}");
        assert!(
            out.contains("attempt 1 of 3 failed (rc 1); retrying in 1s"),
            "{out}"
        );
        assert!(!out.contains("attempt 2 of 3"), "{out}");
        // Nothing was queued behind the retried op: the next op ran.
        assert!(d.path().join("later").exists(), "{out}");
        // One result per op: the failed first attempt is not reported.
        assert_eq!(r.hosts[0].ops.len(), 2);
        assert_eq!(r.hosts[0].ops[0].rc, 0);
    }

    fn always_fails(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let c = p(&h, "count");
            let later = p(&h, "later");
            sh!(h, "echo run >> {c}; exit 3").retry(1);
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn retry_exhausted_fails_with_the_last_rc_and_ran_n_plus_one_times() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(
            &Playbook::new("always", always_fails),
            vec![spec("h1", d.path())],
        );
        assert_eq!(r.exit_code(), 1);
        assert_eq!(failed(&r).2, 3, "{out}");
        assert_eq!(runs(d.path()), 2, "{out}");
        assert_eq!(out.matches("attempt ").count(), 1, "{out}");
        assert!(
            out.contains("attempt 1 of 2 failed (rc 3); retrying in 1s"),
            "{out}"
        );
        assert!(!d.path().join("later").exists());
        assert_eq!(r.hosts[0].ops.len(), 2, "{}", r.render());
    }

    fn once_only(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let c = p(&h, "count");
            sh!(h, "echo run >> {c}").retry(3);
            // Skipped by `creates` (rc 0): not a failure either.
            sh!(h, "echo run >> {c}", creates = "{c}").retry(3);
            Ok(())
        })
    }

    #[test]
    fn a_succeeded_or_skipped_op_is_never_sent_again() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(
            &Playbook::new("once", once_only),
            vec![spec("h1", d.path())],
        );
        assert_eq!(
            r.hosts[0].status,
            HostStatus::Changed,
            "{}\n{out}",
            r.render()
        );
        assert_eq!(runs(d.path()), 1, "{out}");
        assert!(!out.contains("attempt"), "{out}");
    }

    fn halted_skip(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let c = p(&h, "count");
            sh!(h, "exit 5");
            // Halt-skipped (the op before it failed), never retried.
            sh!(h, "echo run >> {c}").retry(3);
            Ok(())
        })
    }

    #[test]
    fn an_op_the_halt_skipped_is_never_sent_again() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(
            &Playbook::new("halt", halted_skip),
            vec![spec("h1", d.path())],
        );
        assert_eq!(failed(&r).2, 5, "{out}");
        assert_eq!(runs(d.path()), 0, "{out}");
        assert!(!out.contains("attempt"), "{out}");
    }

    fn timed_retry(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let c = p(&h, "count");
            sh!(h, "echo run >> {c}; sleep 20")
                .retry(1)
                .timeout(Duration::from_secs(1));
            Ok(())
        })
    }

    #[test]
    fn each_attempt_gets_its_own_timeout_and_the_last_one_decides() {
        let d = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let (r, out) = go(
            &Playbook::new("tr", timed_retry),
            vec![spec("h1", d.path())],
        );
        let (op, _, _) = failed(&r);
        assert!(op.ends_with(", timed out after 1s"), "{op}\n{out}");
        assert_eq!(runs(d.path()), 2, "{out}");
        assert!(
            out.contains("attempt 1 of 2 failed (timed out after 1s); retrying in 1s"),
            "{out}"
        );
        // Two 1 s clocks, one 1 s wait, and the kills: not one 2 s clock.
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
        assert!(out.contains("-> FAILED (timed out after 1s)"), "{out}");
    }

    fn killed_retry(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let c = p(&h, "count");
            let later = p(&h, "later");
            // TERM is ignored: each attempt ends by KILL, with no trailer.
            // The second attempt is sent under the same id as the first.
            sh!(
                h,
                "trap '' TERM; echo run >> {c}; [ \"$(wc -l < {c})\" -ge 2 ] && exit 0; (trap '' TERM; sleep 30)"
            )
            .retry(1)
            .timeout(Duration::from_secs(1));
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn a_killed_attempt_with_no_trailer_is_retried_and_the_new_attempt_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(
            &Playbook::new("kr", killed_retry),
            vec![spec("h1", d.path())],
        );
        assert_eq!(runs(d.path()), 2, "{out}");
        assert_eq!(
            r.hosts[0].status,
            HostStatus::Changed,
            "{}\n{out}",
            r.render()
        );
        assert!(
            out.contains("attempt 1 of 2 failed (timed out after 1s); retrying in 1s"),
            "{out}"
        );
        assert!(d.path().join("later").exists(), "{out}");
    }

    fn allowed(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let c = p(&h, "count");
            let later = p(&h, "later");
            sh!(h, "echo run >> {c}; exit 3").allow_fail().retry(1);
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn an_allow_fail_op_is_retried_and_the_run_goes_on() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("af", allowed), vec![spec("h1", d.path())]);
        assert_eq!(runs(d.path()), 2, "{out}");
        assert!(d.path().join("later").exists(), "{}\n{out}", r.render());
        assert_eq!(format!("{:?}", r.hosts[0].ops[0].outcome), "AllowedFail");
        assert_eq!(r.hosts[0].ops.len(), 2);
    }

    fn guarded(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let c = p(&h, "count");
            let later = p(&h, "later");
            let flaky = sh!(h, "echo run >> {c}; [ \"$(wc -l < {c})\" -ge 2 ]").retry(1);
            sh!(h, "touch {later}").when(flaky.ok());
            Ok(())
        })
    }

    #[test]
    fn a_guard_reading_a_retried_op_sees_its_last_attempt() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("g", guarded), vec![spec("h1", d.path())]);
        assert_eq!(runs(d.path()), 2, "{out}");
        assert!(d.path().join("later").exists(), "{}\n{out}", r.render());
    }

    fn wait_path(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let f = p(&h, "ready");
            let later = p(&h, "later");
            sh!(h, "(sleep 1; touch {f}) >/dev/null 2>&1 &");
            h.wait_for(Wait::path(&f)).timeout(Duration::from_secs(20));
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn wait_for_a_path_that_appears_in_time_is_ok_and_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (r, out) = go(&Playbook::new("wp", wait_path), vec![spec("h1", d.path())]);
        assert_eq!(
            r.hosts[0].status,
            HostStatus::Changed,
            "{}\n{out}",
            r.render()
        );
        let w = &r.hosts[0].ops[1];
        assert!(w.desc.starts_with("wait_for path "), "{}", w.desc);
        assert!(!w.changed, "wait_for reports no change");
        assert_eq!(format!("{:?}", w.outcome), "Unchanged");
        assert!(d.path().join("later").exists());
    }

    fn wait_never(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let f = p(&h, "never");
            let later = p(&h, "later");
            h.wait_for(Wait::path(&f)).timeout(Duration::from_secs(2));
            sh!(h, "touch {later}");
            Ok(())
        })
    }

    #[test]
    fn wait_for_that_never_holds_fails_the_role_reported_as_timed_out() {
        let d = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let (r, out) = go(&Playbook::new("wn", wait_never), vec![spec("h1", d.path())]);
        assert!(t.elapsed() < Duration::from_secs(15));
        assert_eq!(r.exit_code(), 1);
        let (op, tail, rc) = failed(&r);
        assert_eq!(rc, 124, "{out}");
        assert!(op.starts_with("wait_for path "), "{op}");
        assert!(op.ends_with(", timed out after 2s"), "{op}");
        assert!(tail.contains("not reached within 2s"), "{tail}");
        assert!(out.contains("-> FAILED (timed out after 2s)"), "{out}");
        assert!(!d.path().join("later").exists());
    }

    struct Ports {
        open: u16,
        shut: u16,
        dir: PathBuf,
    }

    fn wait_port(h: Host<Ports>) -> PlaybookFuture {
        Box::pin(async move {
            let v = &h.vars;
            let later = v.dir.join("later").to_str().unwrap().to_string();
            h.wait_for(Port::tcp(v.open))
                .timeout(Duration::from_secs(5));
            sh!(h, "touch {later}");
            h.wait_for(Port::tcp(v.shut))
                .timeout(Duration::from_secs(2));
            Ok(())
        })
    }

    #[test]
    fn wait_for_a_tcp_port_sees_a_listener_and_times_out_on_a_closed_port() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = l.local_addr().unwrap().port();
        let shut = {
            let s = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            s.local_addr().unwrap().port()
        };
        let d = tempfile::tempdir().unwrap();
        let v = Ports {
            open,
            shut,
            dir: d.path().to_path_buf(),
        };
        let out = Rc::new(RefCell::new(String::new()));
        let r = run(
            &Playbook::new("port", wait_port),
            vec![HostSpec {
                groups: Vec::new(),
                name: "h1".into(),
                target: local(d.path()),
                vars: v,
            }],
            RunOpts {
                stdout: Stdout::Capture(out.clone()),
                ..Default::default()
            },
        );
        let out = out.borrow().clone();
        // The open port passes at once (the touch ran); the closed one fails.
        assert!(d.path().join("later").exists(), "{out}");
        let (op, _, rc) = failed(&r);
        assert_eq!(rc, 124, "{out}");
        assert_eq!(op, &format!("wait_for port tcp/{shut}, timed out after 2s"));
        drop(l);
    }

    fn wait_in_check(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            let never = p(&h, "never");
            h.wait_for(Wait::path(&never))
                .timeout(Duration::from_secs(30));
            h.wait_for(Port::tcp(1)).timeout(Duration::from_secs(30));
            Ok(())
        })
    }

    #[test]
    fn check_neither_runs_nor_lists_wait_for_and_exits_clean() {
        let d = tempfile::tempdir().unwrap();
        let out = Rc::new(RefCell::new(String::new()));
        let t = Instant::now();
        let r = run_check(
            &Playbook::new("c", wait_in_check),
            vec![spec("h1", d.path())],
            RunOpts {
                stdout: Stdout::Capture(out.clone()),
                ..Default::default()
            },
            CheckOpts { diff: false },
        );
        assert!(t.elapsed() < Duration::from_secs(10), "it waited");
        assert_eq!(r.exit_code(), 0, "{}\n{}", r.render(), out.borrow());
        let out = out.borrow();
        assert!(!out.contains("wait_for"), "check lists nothing: {out}");
    }

    fn limited_plan(h: Host<()>) {
        sh!(h, "echo a").retry(2).timeout(Duration::from_secs(90));
        sh!(h, "echo b");
        h.wait_for(Port::tcp(5432)).timeout(Duration::from_secs(60));
        h.wait_for(Wait::unit("pg.service"));
    }

    #[test]
    fn the_plan_shows_retry_and_wait_for_and_defaults_show_nothing() {
        let h = Host::new(
            "t",
            Os::parse("ID=debian\nVERSION_ID=12\n").unwrap(),
            Rc::new(()),
        );
        limited_plan(h.clone());
        let plan = telepatch::plan::render_host("t", &h.os, &h.snapshot());
        let lines: Vec<&str> = plan.lines().filter(|l| l.starts_with("  #")).collect();
        assert!(lines[0].ends_with(" retry 2 timeout 1m30s"), "{}", lines[0]);
        assert!(!lines[1].contains("timeout") && !lines[1].contains("retry"));
        assert!(lines[2].starts_with("  #2 wait as shell:root reads [*] writes []"));
        assert!(lines[2].ends_with(" timeout 1m"), "{}", lines[2]);
        assert!(plan.contains("      | wait_for port tcp/5432\n"), "{plan}");
        assert!(
            plan.contains("      | wait_for unit pg.service\n"),
            "{plan}"
        );
    }
}

// ---- a pending reboot barrier under --local (T102) ----

fn reboot_local_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        let before = p(&h, "before");
        let after = p(&h, "after");
        {
            let _r = h.role_enter("kernel_update");
            h.file(&before).content("1\n").needs_reboot();
        }
        h.reboot().if_pending();
        {
            let _r = h.role_enter("cuda_workloads");
            sh!(h, "touch {after}");
        }
        Ok(())
    })
}

fn reboot_local_host(d: &std::path::Path) -> HostSpec<PathBuf> {
    HostSpec {
        groups: Vec::new(),
        name: "local".into(),
        // The mark goes under the test's directory, never `/run`.
        target: Target::Local(
            LocalTransport::new()
                .uid(0)
                .sandboxed_at(d)
                .env("TP_RUN_DIR", d.join("run").to_str().unwrap()),
        ),
        vars: d.to_path_buf(),
    }
}

#[test]
fn a_pending_barrier_under_local_stops_with_reboot_pending_at_barrier() {
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("rebootable", reboot_local_pb);
    let (r, out) = go(&pb, vec![reboot_local_host(d.path())]);
    let before = d.path().join("before").display().to_string();
    let HostStatus::RebootPending(stop) = &r.hosts[0].status else {
        panic!("{:?}\n{out}", r.hosts[0].status)
    };
    assert_eq!(stop.items[0].subject, format!("file {before}"), "{out}");
    assert_eq!(r.exit_code(), 1);
    // Before the barrier applied, after it not run.
    assert_eq!(
        std::fs::read_to_string(d.path().join("before")).unwrap(),
        "1\n"
    );
    assert!(!d.path().join("after").exists());
    assert!(
        out.contains("reboot pending at barrier: stopped, not rebooted =="),
        "{out}"
    );
    assert!(
        r.render().contains("reboot pending at barrier"),
        "{}",
        r.render()
    );
    let mark = std::fs::read_to_string(d.path().join("run/reboot-pending")).unwrap();
    assert!(mark.starts_with(&format!("file {before}\t")), "{mark}");
    assert_eq!(
        r.hosts[0].skipped_roles,
        ["cuda_workloads".to_string()],
        "{out}"
    );
    // The next run, after "the reboot" (the mark gone), goes past it.
    std::fs::remove_file(d.path().join("run/reboot-pending")).unwrap();
    let (r2, out2) = go(&pb, vec![reboot_local_host(d.path())]);
    assert_eq!(r2.hosts[0].status, HostStatus::Changed, "{out2}");
    assert!(d.path().join("after").exists());
}

// ---- the reboot stop says why, where and who marked it (T118) ----

/// The 1-based line of the first line containing `needle` after the line
/// containing `after` in this file.
fn line_in_self(after: &str, needle: &str) -> usize {
    let src = include_str!("executor_local.rs");
    let start = src
        .lines()
        .position(|l| l.contains(after) && l.contains("fn "))
        .unwrap();
    src.lines()
        .enumerate()
        .skip(start)
        .find(|(_, l)| l.contains(needle))
        .map(|(i, _)| i + 1)
        .unwrap()
}

fn events(log: &std::path::Path) -> Vec<Event> {
    read_log(log).unwrap_or_else(|e| panic!("{e}"))
}

fn run_logged(
    pb: &Playbook<PathBuf>,
    hosts: Vec<HostSpec<PathBuf>>,
    log: &std::path::Path,
) -> (Report, String) {
    let out = Rc::new(RefCell::new(String::new()));
    let r = run(
        pb,
        hosts,
        RunOpts {
            log: Some(log.to_path_buf()),
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
    );
    let text = out.borrow().clone();
    (r, text)
}

#[test]
fn a_local_stop_says_why_where_who_marked_and_how_to_finish() {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("run.jsonl");
    let pb = Playbook::new("rebootable", reboot_local_pb);
    let (r, out) = run_logged(&pb, vec![reboot_local_host(d.path())], &log);
    let before = d.path().join("before").display().to_string();
    let barrier = line_in_self("fn reboot_local_pb", "h.reboot().if_pending()");
    let op = line_in_self("fn reboot_local_pb", ".needs_reboot()");
    assert_eq!(r.exit_code(), 1);
    let block = "== local [rebootable] reboot pending at barrier: stopped, not rebooted ==\n   why:       the --local transport cannot reboot this machine\n".to_string();
    assert!(out.contains(&block), "{out}");
    for want in [
        "   barrier:   h.reboot().if_pending() at ".to_string(),
        format!("executor_local.rs:{barrier} (playbook rebootable)\n"),
        format!("   marked by: file {before}   role kernel_update, "),
        format!("executor_local.rs:{op}\n"),
        "   not run:   1 op after the barrier\n".to_string(),
        "   to finish: reboot this machine yourself, then run again\n".to_string(),
    ] {
        assert!(out.contains(&want), "missing {want:?} in\n{out}");
    }
    // The report gives the same block.
    let text = r.render();
    assert!(text.contains(&block), "{text}");
    assert!(text.contains("   to finish: reboot this machine yourself"));
    // The events.
    let evs = events(&log);
    let pending = evs.iter().find_map(|e| match e {
        Event::RebootPending {
            cause,
            barrier_site,
            items,
            ..
        } => Some((e, *cause, barrier_site, items)),
        _ => None,
    });
    let stopped = evs.iter().find_map(|e| match e {
        Event::RebootStopped {
            cause,
            barrier_site,
            items,
            ..
        } => Some((e, Some(*cause), barrier_site, items)),
        _ => None,
    });
    for (ev, found) in [("reboot_pending", pending), ("reboot_stopped", stopped)] {
        let (e, cause, barrier_site, items) = found.unwrap_or_else(|| panic!("no {ev}"));
        assert_eq!(cause, Some(RebootCause::Local), "{e:?}");
        assert!(
            barrier_site
                .as_deref()
                .unwrap()
                .ends_with(&format!("executor_local.rs:{barrier}")),
            "{e:?}"
        );
        let item = &items[0];
        assert_eq!(item.subject, format!("file {before}"), "{e:?}");
        assert_eq!(item.role.as_deref(), Some("kernel_update"), "{e:?}");
        assert!(
            item.site
                .as_deref()
                .unwrap()
                .ends_with(&format!("executor_local.rs:{op}")),
            "{e:?}"
        );
    }
}

#[test]
fn an_old_format_mark_is_shown_as_an_earlier_runs_and_its_json_fields_are_null() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("run")).unwrap();
    // An old mark (no tabs), through the sandbox's run directory.
    std::fs::write(
        d.path().join("run/reboot-pending"),
        "file /etc/default/grub\n",
    )
    .unwrap();
    let log = d.path().join("run.jsonl");
    let pb = Playbook::new("rebootable", reboot_local_pb);
    let (r, out) = run_logged(&pb, vec![reboot_local_host(d.path())], &log);
    let before = d.path().join("before").display().to_string();
    assert_eq!(r.exit_code(), 1, "{out}");
    assert!(
        out.contains("   marked by: file /etc/default/grub  ")
            && out.contains("  marked by an earlier run; role and site not recorded\n"),
        "{out}"
    );
    // The new mark of this run is listed after it, with its role.
    assert!(
        out.contains(&format!("              file {before}  "))
            && out.contains("  role kernel_update, "),
        "{out}"
    );
    let items = events(&log)
        .into_iter()
        .find_map(|e| match e {
            Event::RebootStopped { items, .. } => Some(items),
            _ => None,
        })
        .expect("a reboot_stopped event");
    assert_eq!(items[0].subject, "file /etc/default/grub");
    assert!(items[0].role.is_none() && items[0].site.is_none());
    assert!(items[1].role.is_some());
}

#[derive(askama::Template, Clone)]
#[template(source = "token={{ token }}\n", ext = "txt")]
struct SecretConf {
    token: telepatch::Secret,
}

fn secret_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        {
            let _r = h.role_enter("telegraf");
            h.file(&p(&h, "secret.conf"))
                .content(SecretConf {
                    token: telepatch::Secret::literal("t118-not-in-the-stream"),
                })
                .needs_reboot();
        }
        h.reboot().if_pending();
        Ok(())
    })
}

#[test]
fn a_secret_files_mark_says_secret_and_never_the_body() {
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("sec", secret_pb);
    let (r, out) = go(&pb, vec![reboot_local_host(d.path())]);
    let f = d.path().join("secret.conf").display().to_string();
    assert_eq!(r.exit_code(), 1, "{out}");
    assert!(
        out.contains(&format!(
            "   marked by: file {f} (secret)   role telegraf, "
        )),
        "{out}"
    );
    let mark = std::fs::read_to_string(d.path().join("run/reboot-pending")).unwrap();
    assert!(mark.starts_with(&format!("file {f} (secret)\t")), "{mark}");
    assert!(!out.contains("t118-not-in-the-stream") && !mark.contains("t118-not-in-the-stream"));
}

/// A `docker` that records its arguments and runs a local bash with the
/// test's sandbox in its environment (no daemon, no container). The
/// transport is given its absolute path, so a real `docker` cannot be
/// reached instead.
fn fake_docker(d: &std::path::Path) -> std::path::PathBuf {
    let sb = telepatch::testing::Sandbox::at(d);
    let exports: String = sb
        .env()
        .iter()
        .map(|(k, v)| format!("export {k}='{v}'\n"))
        .collect();
    let stub = d.join("docker");
    write_exe(
        &stub,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}/docker.calls'\n{exports}exec bash\n",
            d.display()
        ),
    );
    stub
}

#[test]
fn a_docker_stop_says_a_container_cannot_be_rebooted() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("run")).unwrap();
    let stub = fake_docker(d.path());
    let log = d.path().join("run.jsonl");
    let host = HostSpec {
        groups: Vec::new(),
        name: "ctr".into(),
        target: Target::Docker(
            telepatch::transport::docker::DockerTransport::new()
                .docker(stub.to_str().unwrap())
                .container("ctr", "c1"),
        ),
        vars: d.path().to_path_buf(),
    };
    let pb = Playbook::new("rebootable", reboot_local_pb);
    let (r, out) = run_logged(&pb, vec![host], &log);
    // The fake was the docker that ran.
    let calls = std::fs::read_to_string(d.path().join("docker.calls")).unwrap_or_default();
    assert!(
        calls.contains("exec -i c1 bash"),
        "fake docker unused: {out}"
    );
    assert_eq!(r.exit_code(), 1, "{out}");
    for want in [
        "== ctr [rebootable] reboot pending at barrier: stopped, not rebooted ==\n",
        "   why:       the docker transport cannot reboot a container\n",
        "   marked by: file ",
        "   not run:   1 op after the barrier\n",
        "   to finish: restart the container yourself, then run again\n",
    ] {
        assert!(out.contains(want), "missing {want:?} in\n{out}");
    }
    let cause = events(&log)
        .into_iter()
        .find_map(|e| match e {
            Event::RebootStopped { cause, .. } => Some(cause),
            _ => None,
        })
        .expect("a reboot_stopped event");
    assert_eq!(cause, RebootCause::Docker);
}

fn marked_end_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        {
            let _r = h.role_enter("kernel_update");
            h.file(&p(&h, "k")).content("k\n").needs_reboot();
        }
        sh!(h, "true");
        Ok(())
    })
}

#[test]
fn the_end_list_names_who_marked_and_how_to_finish() {
    let d = tempfile::tempdir().unwrap();
    let pb = Playbook::new("end", marked_end_pb);
    let (r, out) = go(&pb, vec![reboot_local_host(d.path())]);
    let k = d.path().join("k").display().to_string();
    assert_eq!(r.exit_code(), 0, "{out}");
    assert_eq!(r.hosts[0].status, HostStatus::Changed);
    assert!(
        out.contains("== local [reboot] reboot pending at the end of the run: ==\n"),
        "{out}"
    );
    assert!(
        out.contains(&format!("   marked by: file {k}   role kernel_update, ")),
        "{out}"
    );
    assert!(
        out.contains("   to finish: reboot this machine yourself, then run again\n"),
        "{out}"
    );
    let text = r.render();
    assert!(
        text.contains("reboot pending at the end of the run: ==")
            && text.contains("   to finish: reboot this machine yourself"),
        "{text}"
    );
}
