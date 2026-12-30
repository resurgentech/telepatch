//! The run log read back through [`telepatch::event::Event`].
//!
//! `tests/fixtures/run-log/` holds four logs recorded from the engine
//! before the events were a type: an apply, a check with `--diff`, a reboot
//! at a barrier and a cache run. They are kept as they were written, with
//! the sandbox root as `$SANDBOX`: the proof that a log from before the
//! type still reads. Their keys are in alphabetical order and they have no
//! closing object. The one line of them that no longer reads as it is, is
//! the per-host `check`, which is `host_check` now. One line is not as it
//! was written: the version change of a package from another source was
//! `will_change` when the apply was recorded and is `will_update` in the
//! fixture, renamed with the event, since `will_change` is now an op of a
//! check that would change and the harness's tests read that log whole.
//! [`record_the_logs`] is how they were made.
//!
//! A check writes one `will_change` object for each op its text says will
//! change, and its closing `check` object has the numbers of the text's
//! count line: the tests under "the objects of a check" make that text again
//! from the objects.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use telepatch::event::{Event, HostState, read_log};
use telepatch::executor::{
    CacheAction, CheckOpts, Face, HostSpec, RebootWait, RunControls, RunOpts, Stdout, Target,
    run_cache, run_check, run_with,
};
use telepatch::plan::{ROLE_CAP, SUBJECT_CAP};
use telepatch::report::{Report, Verdict, op_line};
use telepatch::testing::Sandbox;
use telepatch::transport::local::LocalTransport;
use telepatch::transport::ssh::SshTransport;
use telepatch::{Host, Playbook, PlaybookFuture, sh};

/// The committed logs.
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/run-log");

/// What the sandbox root reads as in a committed log.
const ROOT: &str = "$SANDBOX";

// ---- the recorder ----

/// Write an executable through a child `sh`, so no write fd lives in this
/// process (a sibling thread's fork could inherit it; exec then fails with
/// ETXTBSY).
fn write_exe(p: &Path, body: &str) {
    use std::io::Write;
    let mut c = std::process::Command::new("sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod 755 \"$1\"")
        .arg("sh")
        .arg(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin
        .take()
        .unwrap()
        .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
        .unwrap();
    assert!(c.wait().unwrap().success());
}

/// A host's own sandbox under the run's root: `<root>/<name>`, its stage,
/// cache, run directory and filesystem root created.
fn host_sandbox(root: &Path, name: &str) -> Sandbox {
    let sb = Sandbox::at(&root.join(name));
    for d in [&sb.stage, &sb.cache, &sb.run, &sb.fs] {
        std::fs::create_dir_all(d).unwrap();
    }
    sb
}

fn p(h: &Host<PathBuf>, name: &str) -> String {
    h.vars.join(name).display().to_string()
}

/// Stubs in `<d>/bin`: a `systemctl` that keeps unit state in `<d>`, a
/// `systemd-analyze` that passes every unit, and a `curl` that serves
/// `http://fake/<name>` from `<d>/www/<name>`.
fn stub_bin(d: &Path) -> PathBuf {
    let bin = d.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(d.join("www")).unwrap();
    let dd = d.display();
    write_exe(
        &bin.join("systemctl"),
        &format!(
            r#"D={dd}
u=; for a in "$@"; do u=$a; done
s=$(cat "$D/state.$u" 2>/dev/null || echo disabled)
case "$1" in
  is-enabled) echo "$s"; case "$s" in enabled|static) exit 0;; *) exit 1;; esac;;
  enable) echo enabled > "$D/state.$u";;
  is-active) if [ -e "$D/active.$u" ]; then echo active; exit 0; else echo inactive; exit 3; fi;;
  show) case "$*" in *UnitFileState*) exit 1;; *) echo no;; esac;;
  daemon-reload) ;;
  start|restart) touch "$D/active.$u";;
  stop) rm -f "$D/active.$u";;
  disable) echo disabled > "$D/state.$u";;
  *) exit 64;;
esac"#
        ),
    );
    write_exe(
        &bin.join("systemd-analyze"),
        r#"if [ "$1" = --help ]; then echo "  --recursive-errors=MODE"; fi
exit 0"#,
    );
    write_exe(
        &bin.join("curl"),
        &format!(
            r#"D={dd}
out=; url=
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out=$2; shift 2;;
    --) url=$2; shift 2;;
    *) shift;;
  esac
done
n=${{url#http://fake/}}
if [ -f "$D/www/$n" ]; then cp "$D/www/$n" "$out"; else echo "curl: (22) The requested URL returned error: 404" >&2; exit 22; fi"#
        ),
    );
    bin
}

fn with_path(bin: &Path) -> String {
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())
}

/// A local host in its own sandbox, with the stubs first on its PATH and
/// the systemd directories under it.
fn local_host(root: &Path, name: &str) -> HostSpec<PathBuf> {
    let sb = host_sandbox(root, name);
    let d = sb.path().to_path_buf();
    let bin = stub_bin(&d);
    for s in ["etc-systemd-system", "run-systemd-system", "work"] {
        std::fs::create_dir_all(d.join(s)).unwrap();
    }
    HostSpec {
        groups: Vec::new(),
        name: name.into(),
        target: Target::Local(
            LocalTransport::new()
                .uid(0)
                .sandboxed(&sb)
                .env("PATH", &with_path(&bin))
                .env(
                    "TP_UNIT_DIR",
                    &d.join("etc-systemd-system").display().to_string(),
                )
                .env(
                    "TP_SVC_RUNDIR",
                    &d.join("run-systemd-system").display().to_string(),
                ),
        ),
        vars: d.join("work"),
    }
}

const FETCHED: &str = "fetched file contents\n";

/// `<dir>/tool`, installed by a script that writes it to print `tool <v>`,
/// where `<v>` is `$TP_WANT` when set, else `1.2.3`.
fn tool_spec(h: &Host<PathBuf>) -> telepatch::ops::pkg::InstallerScript {
    let tool = p(h, "tool");
    telepatch::ops::pkg::InstallerScript::new()
        .bin(tool.clone())
        .version(format!("{tool} --version"))
        .install(format!(
            "v=${{TP_WANT:-1.2.3}}; printf '#!/bin/sh\\necho tool %s\\n' \"$v\" > {tool}.new && chmod 755 {tool}.new && mv {tool}.new {tool}"
        ))
}

/// An apply on two local hosts. `web1` writes files, runs commands (one
/// retried, one allowed to fail), writes a unit and starts its service,
/// pins a scripted package and places a download; `web2` fails an op, so
/// the one after it does not run.
fn apply_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        if h.name() == "web2" {
            let _r = h.role_enter("broken");
            sh!(h, "echo about to fail; exit 4");
            sh!(h, "echo never runs");
            return Ok(());
        }
        {
            let _r = h.role_enter("web");
            h.file(&p(&h, "motd")).content("hello\n");
            let made = p(&h, "made");
            sh!(h, "echo building; touch {made}", creates = "{made}");
            h.unit("app.service")
                .content("[Service]\nExecStart=/bin/true\n");
            h.svc("app").enabled().started();
        }
        {
            let _r = h.role_enter("tools");
            h.pkg(["tool"]).installer_script(tool_spec(&h)).pin("2.0.0");
            let sum = telepatch::local::sha256_bytes(FETCHED.as_bytes());
            h.file(&p(&h, "fetched.txt"))
                .from(h.fetch("http://fake/fetched.txt").sha256(sum));
            let c = p(&h, "tries");
            sh!(h, "mkdir {c} && exit 1; :").retry(1);
            sh!(h, "echo allowed to fail; exit 3").allow_fail();
        }
        let found = h.bin_exists("tp-no-such-bin-zz").await;
        let seen = p(&h, "seen");
        sh!(h, "echo {found} > {seen}");
        Ok(())
    })
}

/// A check with `--diff` on two local hosts. `plain` has a file to change
/// (with its diff), one to create, a unit to create, a command that always
/// runs and one its own test decides; `marked` marks a reboot before a
/// barrier, so the check stops there.
fn check_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        if h.name() == "marked" {
            {
                let _r = h.role_enter("kernel_update");
                h.file(&p(&h, "grub")).content("quiet\n").needs_reboot();
            }
            h.reboot().if_pending();
            sh!(h, "echo after the barrier");
            return Ok(());
        }
        let _r = h.role_enter("site");
        h.file(&p(&h, "app.conf"))
            .content("port = 8080\nworkers = 4\n");
        h.file(&p(&h, "new.conf")).content("fresh\n");
        h.unit("app.service")
            .content("[Service]\nExecStart=/bin/true\n");
        sh!(h, "echo always");
        let made = p(&h, "made");
        sh!(h, "touch {made}", creates = "{made}");
        Ok(())
    })
}

/// The stub `ssh` of `tests/executor_ssh.rs`, without its channel capture:
/// a master is a `sleep`, a channel runs its command in a local `bash`,
/// and a host that is down refuses the next masters.
const SSH: &str = r#"
d="$TP_STUB_DIR"
master=; cp=; ctl=
while [ $# -gt 0 ]; do
  case "$1" in
    -T) shift ;;
    -N) master=1; shift ;;
    -i) shift 2 ;;
    -O) ctl="$2"; shift 2 ;;
    -o) case "$2" in ControlPath=*) [ -n "$cp" ] || cp="${2#ControlPath=}" ;; esac; shift 2 ;;
    -*) echo "stub ssh: unknown flag $1" >&2; exit 2 ;;
    *) break ;;
  esac
done
shift
if [ -n "$ctl" ]; then
  [ "$ctl" = exit ] || exit 2
  [ -e "$cp.pid" ] && kill $(cat "$cp.pid") 2>/dev/null
  rm -f "$cp" "$cp.pid"
  exit 0
fi
echo $$ >> "$d/pids"
if [ -n "$master" ]; then
  if [ -e "$d/down" ] && [ "$(cat "$d/down")" -gt 0 ]; then
    echo $(( $(cat "$d/down") - 1 )) > "$d/down"
    echo "ssh: connect to host h port 22: Connection refused" >&2
    exit 255
  fi
  echo $$ > "$cp.pid"
  : > "$cp"
  exec sleep 100000
fi
[ -e "$cp" ] || { echo "stub ssh: no master at $cp" >&2; exit 255; }
exec bash -c "exec $*"
"#;

/// `id -u` is 0: the channel needs no sudo.
const ID: &str = r#"
if [ "$1" = -u ]; then echo 0; exit 0; fi
exec /usr/bin/id "$@"
"#;

/// `systemctl reboot` of the fake host (`tests/executor_ssh.rs`): a new
/// boot id, `/run` lost, down for two connection attempts, every ssh
/// process the stub started ended.
const SYSTEMCTL: &str = r#"
[ "$1" = reboot ] || exit 0
printf 'boot-2\n' > "$TP_BOOT_ID"
rm -r -f "$TP_RUN_DIR"
echo 2 > "$TP_STUB_DIR/down"
dying=$(cat "$TP_STUB_DIR/pids")
: > "$TP_STUB_DIR/pids"
kill -9 $dying 2>/dev/null
exit 0
"#;

/// A host over the stub ssh, in its own sandbox, that reboots at a barrier.
fn ssh_host(root: &Path, name: &str) -> HostSpec<PathBuf> {
    let sb = host_sandbox(root, "ssh");
    let d = sb.path().to_path_buf();
    let bin = d.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(d.join("work")).unwrap();
    write_exe(&d.join("ssh"), SSH);
    write_exe(&bin.join("id"), ID);
    write_exe(&bin.join("systemctl"), SYSTEMCTL);
    std::fs::write(d.join("boot_id"), "boot-1\n").unwrap();
    HostSpec {
        groups: Vec::new(),
        name: name.into(),
        target: Target::Ssh(
            SshTransport::new()
                .sandboxed(&sb)
                .ssh(&d.join("ssh").display().to_string())
                .env("TP_STUB_DIR", &d.display().to_string())
                .env("PATH", &with_path(&bin))
                .env("TP_BOOT_ID", &d.join("boot_id").display().to_string()),
        ),
        vars: d.join("work"),
    }
}

/// A marked change, a barrier, then a second marked change. Over ssh the
/// host reboots at the barrier and is still marked at the end; on the
/// local transport the run stops at the barrier.
fn reboot_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        {
            let _r = h.role_enter("kernel_update");
            h.file(&p(&h, "kernel")).content("1\n").needs_reboot();
        }
        h.reboot().if_pending();
        {
            let _r = h.role_enter("driver");
            h.file(&p(&h, "driver")).content("2\n").needs_reboot();
            sh!(h, "echo after the barrier");
        }
        Ok(())
    })
}

/// Keep a run's log under `$TP_RECORD_OUT`, with the root replaced by
/// [`ROOT`]; the log as written goes to `$TP_RECORD_RAW/<name>` when that
/// is set.
fn keep(root: &Path, log: &Path, name: &str) {
    let text = std::fs::read_to_string(log).unwrap();
    assert!(!text.is_empty(), "{name}: no events");
    if let Ok(raw) = std::env::var("TP_RECORD_RAW") {
        std::fs::create_dir_all(&raw).unwrap();
        std::fs::write(Path::new(&raw).join(name), &text).unwrap();
    }
    let out = std::env::var("TP_RECORD_OUT").expect("TP_RECORD_OUT: the directory to record into");
    let scrubbed = text.replace(&root.display().to_string(), ROOT);
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(Path::new(&out).join(name), scrubbed).unwrap();
}

fn opts(log: &Path) -> RunOpts {
    RunOpts {
        log: Some(log.to_path_buf()),
        stdout: Stdout::Capture(Rc::new(RefCell::new(String::new()))),
        ..Default::default()
    }
}

/// Record the four logs into `$TP_RECORD_OUT`. Not part of the gate: run it
/// by name with `--ignored`. The committed fixtures were made with it before
/// the events were a type and stay as they were recorded; it does not write
/// over them.
#[test]
#[ignore = "records the four logs; run by name with --ignored and TP_RECORD_OUT"]
fn record_the_logs() {
    // An apply.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("apply.jsonl");
    let web1 = local_host(root, "web1");
    std::fs::write(root.join("web1/www/fetched.txt"), FETCHED).unwrap();
    write_exe(&web1.vars.join("tool"), "echo tool 1.0.0");
    let hosts = vec![web1, local_host(root, "web2")];
    let r = run_with(
        &Playbook::new("apply", apply_pb),
        hosts,
        opts(&log),
        None,
        RunControls::default(),
    );
    assert_eq!(r.hosts[0].status.label(), "changed", "{}", r.render());
    assert_eq!(r.hosts[1].status.label(), "failed", "{}", r.render());
    keep(root, &log, "apply.jsonl");

    // A check with a diff.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("check-diff.jsonl");
    let plain = local_host(root, "plain");
    std::fs::write(plain.vars.join("app.conf"), "port = 80\nworkers = 4\n").unwrap();
    let hosts = vec![plain, local_host(root, "marked")];
    let r = run_check(
        &Playbook::new("check", check_pb),
        hosts,
        opts(&log),
        CheckOpts { diff: true },
    );
    assert_eq!(r.hosts[0].diffs.len(), 2, "{}", r.render());
    keep(root, &log, "check-diff.jsonl");

    // A reboot at a barrier: one host over ssh reboots, one local stops.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("reboot.jsonl");
    let hosts = vec![ssh_host(root, "bot@h"), local_host(root, "local")];
    let fast = RunControls {
        reboot_wait: RebootWait {
            deadline: std::time::Duration::from_secs(20),
            poll: std::time::Duration::from_millis(50),
            down: std::time::Duration::from_secs(5),
        },
        ..Default::default()
    };
    let r = run_with(
        &Playbook::new("reboot", reboot_pb),
        hosts,
        opts(&log),
        None,
        fast,
    );
    assert_eq!(r.hosts[0].reboots.len(), 1, "{}", r.render());
    assert_eq!(
        r.hosts[1].status.label(),
        "reboot pending",
        "{}",
        r.render()
    );
    keep(root, &log, "reboot.jsonl");

    // A cache run: one host measured, one that cannot be reached.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("cache.jsonl");
    let here = host_sandbox(root, "here");
    std::fs::write(here.cache.join(format!("{:064x}", 1)), "cached bytes\n").unwrap();
    let down = host_sandbox(root, "down");
    write_exe(
        &down.path().join("ssh"),
        "echo 'ssh: connect to host down port 22: Connection refused' >&2; exit 255",
    );
    let hosts = vec![
        (
            "local".to_string(),
            Target::Local(LocalTransport::new().uid(0).sandboxed(&here)),
        ),
        (
            "bot@down".to_string(),
            Target::Ssh(
                SshTransport::new()
                    .sandboxed(&down)
                    .ssh(&down.path().join("ssh").display().to_string()),
            ),
        ),
    ];
    let r = run_cache(hosts, CacheAction::Usage, Some(log.clone()), None);
    assert_eq!(r.exit_code(), 1);
    keep(root, &log, "cache.jsonl");
}

// ---- the type ----

fn fixtures() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(FIXTURES)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    v.sort();
    v
}

/// The lines of the fixtures that are the per-host check under its old
/// name, by file and 1-based line.
const OLD_HOST_CHECK: [(&str, usize); 2] = [("check-diff.jsonl", 7), ("check-diff.jsonl", 17)];

#[test]
fn every_line_of_every_fixture_parses_and_writes_back_the_same_json() {
    let files = fixtures();
    let names: Vec<String> = files
        .iter()
        .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "apply.jsonl",
            "cache.jsonl",
            "check-diff.jsonl",
            "reboot.jsonl"
        ]
    );
    let mut renamed = 0;
    for (f, name) in files.iter().zip(&names) {
        let text = std::fs::read_to_string(f).unwrap();
        for (i, line) in text.lines().enumerate() {
            let at = format!("{}:{}", f.display(), i + 1);
            let mut was: serde_json::Value = serde_json::from_str(line).unwrap();
            let e = if OLD_HOST_CHECK.contains(&(name.as_str(), i + 1)) {
                // The per-host check as it was named: not an event any
                // more. Under its new name it reads, its fields unchanged.
                assert!(serde_json::from_str::<Event>(line).is_err(), "{at}");
                was.as_object_mut()
                    .unwrap()
                    .insert("ev".into(), "host_check".into());
                let e: Event =
                    serde_json::from_value(was.clone()).unwrap_or_else(|e| panic!("{at}: {e}"));
                assert!(matches!(e, Event::HostCheck { .. }), "{at}: {e:?}");
                renamed += 1;
                e
            } else {
                serde_json::from_str(line).unwrap_or_else(|e| panic!("{at}: {e}"))
            };
            let now: serde_json::Value = serde_json::from_str(&e.line()).unwrap();
            assert_eq!(now, was, "{at}");
        }
    }
    assert_eq!(renamed, OLD_HOST_CHECK.len());
    // Read whole, the old check log stops at its first per-host check.
    let e = read_log(Path::new(FIXTURES).join("check-diff.jsonl"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("check-diff.jsonl:7: "), "{e}");
    for name in ["apply.jsonl", "cache.jsonl", "reboot.jsonl"] {
        read_log(Path::new(FIXTURES).join(name)).unwrap_or_else(|e| panic!("{e}"));
    }
    // The apply log's version change of its scripted package, under the
    // name the event has now.
    let apply = read_log(Path::new(FIXTURES).join("apply.jsonl")).unwrap();
    let updates = apply
        .iter()
        .filter(|e| matches!(e, Event::WillUpdate { name, .. } if name == "tool"))
        .count();
    assert_eq!(updates, 1);
    assert!(!apply.iter().any(|e| e.name() == "will_change"));
}

/// The names the engine emits, as scripts in other repos read them, the
/// two closing objects, the usage error of `run --json`, and the three
/// objects of `plan --json`. `will_change` is an op of a check that would
/// change; the version change of a package from another source, which had
/// that name, is `will_update`.
const NAMES: [&str; 31] = [
    "host_open",
    "host_status",
    "shell_close_killed",
    "login_reopened",
    "window_split",
    "will_create",
    "file_diff",
    "op_retry",
    "op_start",
    "output",
    "daemon_reload",
    "op_result",
    "undo_prepare",
    "host_check",
    "facts",
    "window",
    "will_install",
    "will_remove",
    "fetch",
    "will_update",
    "will_change",
    "pkg_removed",
    "reboot_pending",
    "reboot_stopped",
    "reboot",
    "run",
    "check",
    "error",
    "plan_op",
    "plan_reboot",
    "plan",
];

/// The closing objects: the last line of an apply and of a check.
const CLOSING: [&str; 2] = ["run", "check"];

#[test]
fn there_is_one_variant_per_name_and_the_names_are_todays() {
    let mut have: Vec<&str> = Event::SHAPES.iter().map(|(n, _)| *n).collect();
    let mut want = NAMES.to_vec();
    have.sort_unstable();
    want.sort_unstable();
    assert_eq!(have, want);
    for (name, fields) in Event::SHAPES {
        if CLOSING.contains(name) || *name == "error" {
            assert_eq!(fields.first(), Some(&"exit"), "{name}: exit comes first");
            assert!(!fields.contains(&"host"), "{name} has no host");
        } else if *name == "plan" {
            assert_eq!(fields[..2], ["exit", "host"], "plan: exit, then host");
        } else {
            assert_eq!(fields.first(), Some(&"host"), "{name}: host comes first");
        }
    }
}

#[test]
fn an_unknown_ev_or_an_unknown_field_fails_to_parse() {
    let good = r#"{"ev":"host_open","host":"h1"}"#;
    assert_eq!(
        serde_json::from_str::<Event>(good).unwrap(),
        Event::HostOpen { host: "h1".into() }
    );
    assert_eq!(
        serde_json::from_str::<Event>(r#"{"ev":"run","exit":0,"hosts":[]}"#).unwrap(),
        Event::Run {
            exit: 0,
            hosts: vec![]
        }
    );
    for bad in [
        r#"{"ev":"host_opened","host":"h1"}"#,
        r#"{"ev":"host_open","host":"h1","extra":1}"#,
        r#"{"host":"h1"}"#,
        r#"{"ev":"op_result","host":"h1","id":1,"rc":0,"changed":true,"outcome":"Done"}"#,
        r#"{"ev":"host_status","host":"h1","status":"fine","detail":""}"#,
        r#"{"ev":"window","host":"h1","n":"1","kind":"final","ops":[]}"#,
        r#"{"ev":"run","exit":0,"hosts":[],"host":"h1"}"#,
        r#"{"ev":"run","exit":0,"hosts":[{"name":"h1","status":"ok","ok":0,"changed":0,"failed":0,"not_run":0,"detail":"","extra":1}]}"#,
        r#"{"ev":"check","exit":0,"will_change":0,"ok":0,"blocked":0,"not_checked":0,"hosts":[{"name":"h1","status":"ok","will_change":0,"ok":0,"blocked":0,"not_checked":0,"detail":"","rc":0}]}"#,
        // A closing object of a check, and a host of one, without the count
        // of the ops that were not checked.
        r#"{"ev":"check","exit":0,"will_change":0,"ok":0,"blocked":0,"hosts":[]}"#,
        r#"{"ev":"check","exit":0,"will_change":0,"ok":0,"blocked":0,"not_checked":0,"hosts":[{"name":"h1","status":"ok","will_change":0,"ok":0,"blocked":0,"detail":""}]}"#,
        // The version change of a package under the name it had.
        r#"{"ev":"will_change","host":"h1","window":1,"source":"script","user":"root","name":"tool","installed":null,"wanted":"2.0.0"}"#,
        // An op that would change without its verb, and with a key it
        // does not have.
        r#"{"ev":"will_change","host":"h1","window":1,"id":1,"role":"r","op":"o"}"#,
        r#"{"ev":"will_change","host":"h1","window":1,"id":1,"role":"r","op":"o","verb":"will run","desc":"d"}"#,
        r#"{"ev":"check","host":"h1","pending":0,"ops":0,"unchecked":0,"will_ops":0,"ok_ops":0,"coverage":[],"stopped":null,"may_mark":null,"host_marked":null}"#,
        r#"{"ev":"error","exit":2,"message":"m","host":"h1"}"#,
        r#"{"ev":"plan_op","host":"h1","window":1,"id":1,"role":"r","desc":"d","op":"o","verb":"v","script":"s"}"#,
        // A line of the plan without its subject and its verb.
        r#"{"ev":"plan_op","host":"h1","window":1,"id":1,"role":"r","desc":"d"}"#,
        r#"{"ev":"plan_reboot","host":"h1","window":1,"at":1}"#,
        r#"{"ev":"plan","exit":0,"host":"h1","os":"o","blocking_reads":0,"local":false,"counts":[],"warnings":[],"at":1}"#,
        // A closing object without the count line's terms.
        r#"{"ev":"plan","exit":0,"host":"h1","os":"o","blocking_reads":0,"local":false,"warnings":[]}"#,
        r#"{"ev":"plan","exit":0,"host":"h1","os":"o","blocking_reads":0,"local":false,"counts":[{"what":"file","n":1,"plural":"files"}],"warnings":[]}"#,
    ] {
        assert!(serde_json::from_str::<Event>(bad).is_err(), "{bad} parsed");
    }
}

/// The three objects of `plan --json`: each line reads back as an event
/// and writes the same bytes, so its keys are these, in this order.
#[test]
fn the_objects_of_a_plan_read_back_and_write_the_same_line() {
    for line in [
        r#"{"ev":"plan_op","host":"h1","window":1,"id":3,"role":"base, web","desc":"pkg apt install curl nginx","op":"pkg curl, nginx","verb":"install, needs reboot"}"#,
        r#"{"ev":"plan_reboot","host":"h1","window":0}"#,
        r#"{"ev":"plan","exit":0,"host":"h1","os":"ubuntu 24.04","blocking_reads":0,"local":true,"counts":[{"what":"package install","n":1},{"what":"file","n":2}],"warnings":["warning: sh! in a role body at src/roles/a.rs:3"]}"#,
        r#"{"ev":"plan","exit":0,"host":"h1","os":"arch rolling","blocking_reads":2,"local":false,"counts":[],"warnings":[]}"#,
    ] {
        let e: Event = serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        assert_eq!(e.line(), line);
    }
    let fields = |name: &str| -> Vec<&str> {
        Event::SHAPES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, f)| f.to_vec())
            .unwrap_or_else(|| panic!("no event {name}"))
    };
    assert_eq!(
        fields("plan_op"),
        ["host", "window", "id", "role", "desc", "op", "verb"]
    );
    assert_eq!(fields("plan_reboot"), ["host", "window"]);
    assert_eq!(
        fields("plan"),
        [
            "exit",
            "host",
            "os",
            "blocking_reads",
            "local",
            "counts",
            "warnings"
        ]
    );
}

/// The objects of a check: an op that would change, the version change of
/// a package from another source under its new name, and the closing
/// object with the count of the ops that were not checked. Each line reads
/// back as an event and writes the same bytes, so its keys are these, in
/// this order.
#[test]
fn the_objects_of_a_check_read_back_and_write_the_same_line() {
    for line in [
        r#"{"ev":"will_change","host":"h1","window":1,"id":3,"role":"base, web","op":"pkg curl, nginx","verb":"will install"}"#,
        r#"{"ev":"will_change","host":"h1","window":2,"id":7,"role":"accounts","op":"user deploy <secret>","verb":"will change (groups +docker)"}"#,
        r#"{"ev":"will_update","host":"h1","window":1,"source":"script","user":"root","name":"tool","installed":null,"wanted":"2.0.0"}"#,
        r#"{"ev":"check","exit":2,"will_change":1,"ok":2,"blocked":0,"not_checked":3,"hosts":[{"name":"h1","status":"changed","will_change":1,"ok":2,"blocked":0,"not_checked":3,"detail":""}]}"#,
    ] {
        let e: Event = serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        assert_eq!(e.line(), line);
    }
    let fields = |name: &str| -> Vec<&str> {
        Event::SHAPES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, f)| f.to_vec())
            .unwrap_or_else(|| panic!("no event {name}"))
    };
    assert_eq!(
        fields("will_change"),
        ["host", "window", "id", "role", "op", "verb"]
    );
    // Renamed, its fields as they were.
    assert_eq!(
        fields("will_update"),
        [
            "host",
            "window",
            "source",
            "user",
            "name",
            "installed",
            "wanted"
        ]
    );
    assert_eq!(
        fields("check"),
        [
            "exit",
            "will_change",
            "ok",
            "blocked",
            "not_checked",
            "hosts"
        ]
    );
    // Nothing else of prepare is renamed or gone.
    for name in [
        "will_create",
        "will_install",
        "will_remove",
        "fetch",
        "file_diff",
        "host_check",
    ] {
        assert!(!fields(name).is_empty(), "{name}");
    }
}

#[test]
fn a_line_is_compact_and_starts_with_its_tag() {
    let reboot = Event::Reboot {
        host: "h1".into(),
        down_s: 12,
        old_boot_id: "a".into(),
        new_boot_id: "b".into(),
        items: vec!["file /etc/default/grub".into()],
    };
    let reload = Event::DaemonReload {
        host: "h1".into(),
        window: 1,
        rc: 0,
        reason: "end of window 1".into(),
        op: None,
    };
    // Scripts in other repos count these two texts.
    assert_eq!(
        reboot.line(),
        r#"{"ev":"reboot","host":"h1","down_s":12,"old_boot_id":"a","new_boot_id":"b","items":["file /etc/default/grub"]}"#
    );
    assert_eq!(
        reload.line(),
        r#"{"ev":"daemon_reload","host":"h1","window":1,"rc":0,"reason":"end of window 1","op":null}"#
    );
    assert!(reboot.line().contains(r#""ev":"reboot""#));
    assert!(reload.line().contains(r#""ev":"daemon_reload""#));
}

#[test]
fn a_reboot_pending_at_the_end_has_no_role_key() {
    let end = Event::RebootPending {
        host: "h1".into(),
        at: telepatch::event::RebootAt::End,
        role: None,
        barrier_site: None,
        cause: None,
        items: vec![],
    };
    assert_eq!(
        end.line(),
        r#"{"ev":"reboot_pending","host":"h1","at":"end","barrier_site":null,"cause":null,"items":[]}"#
    );
    let barrier = Event::RebootPending {
        host: "h1".into(),
        at: telepatch::event::RebootAt::Barrier,
        role: Some("kernel_update".into()),
        barrier_site: Some("src/main.rs:3".into()),
        cause: Some(telepatch::report::RebootCause::Never),
        items: vec![telepatch::report::RebootItem::bare("pkg linux-generic")],
    };
    assert_eq!(
        barrier.line(),
        r#"{"ev":"reboot_pending","host":"h1","at":"barrier","role":"kernel_update","barrier_site":"src/main.rs:3","cause":"never","items":[{"subject":"pkg linux-generic","role":null,"site":null}]}"#
    );
}

#[test]
fn read_log_names_the_file_and_the_line_that_does_not_parse() {
    let sb = telepatch::testing::sandbox();
    let path = sb.path().join("run.jsonl");
    std::fs::write(
        &path,
        "{\"ev\":\"host_open\",\"host\":\"h1\"}\n{\"ev\":\"host_open\",\"host\":\"h2\"}\n{\"ev\":\"host_gone\",\"host\":\"h1\"}\n",
    )
    .unwrap();
    let e = read_log(&path).unwrap_err().to_string();
    assert!(e.starts_with(&format!("{}:3: ", path.display())), "{e}");
    assert!(e.contains("host_gone"), "{e}");
    let missing = sb.path().join("no-such.jsonl");
    let e = read_log(&missing).unwrap_err().to_string();
    assert!(e.contains(&missing.display().to_string()), "{e}");
    std::fs::write(&path, "{\"ev\":\"host_open\",\"host\":\"h1\"}\n").unwrap();
    assert_eq!(read_log(&path).unwrap().len(), 1);
}

// ---- the closing object ----

/// The log's last event. It is the log's only `run` or `check`.
fn closing(log: &Path) -> Event {
    let evs = read_log(log).unwrap_or_else(|e| panic!("{e}"));
    let n = evs.iter().filter(|e| CLOSING.contains(&e.name())).count();
    assert_eq!(n, 1, "one closing object in {evs:#?}");
    evs.last().cloned().expect("an empty log")
}

/// The `detail` of each host's `host_status` line.
fn status_detail(log: &Path, host: &str) -> String {
    let evs = read_log(log).unwrap_or_else(|e| panic!("{e}"));
    let d: Vec<String> = evs
        .into_iter()
        .filter_map(|e| match e {
            Event::HostStatus {
                host: h, detail, ..
            } if h == host => Some(detail),
            _ => None,
        })
        .collect();
    assert_eq!(d.len(), 1, "{host}: one host_status");
    d[0].clone()
}

/// The status table's row for `host`: its STATUS and its OK, CHANGED,
/// FAILED and NOT RUN cells.
fn table_row(r: &telepatch::report::Report, host: &str, status: &str) -> [usize; 4] {
    let table = r.table();
    let row = table
        .lines()
        .skip(1)
        .find(|l| l.split_whitespace().next() == Some(host))
        .unwrap_or_else(|| panic!("no row for {host}:\n{table}"));
    let rest = row[host.len()..].trim_start();
    let rest = rest
        .strip_prefix(status)
        .unwrap_or_else(|| panic!("{host} is not {status}:\n{table}"));
    let n: Vec<usize> = rest
        .split_whitespace()
        .take(4)
        .map(|c| c.parse().unwrap())
        .collect();
    [n[0], n[1], n[2], n[3]]
}

/// The `run` object of `log`: last, its exit the report's, and per host,
/// in the order given, the report's status, the table's counts and the
/// detail of `host_status`.
fn run_object(r: &telepatch::report::Report, log: &Path) -> Vec<telepatch::event::RunHost> {
    let Event::Run { exit, hosts } = closing(log) else {
        panic!("the last line is not a run: {:?}", closing(log));
    };
    assert_eq!(exit, r.exit_code());
    let names: Vec<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
    let want: Vec<&str> = r.hosts.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, want);
    for (o, h) in hosts.iter().zip(&r.hosts) {
        assert_eq!(o.status, h.status.state(), "{}", o.name);
        assert_eq!(
            [o.ok, o.changed, o.failed, o.not_run],
            table_row(r, &o.name, h.status.label()),
            "{}",
            o.name
        );
        assert_eq!(o.detail, status_detail(log, &o.name), "{}", o.name);
    }
    hosts
}

#[test]
fn an_apply_ends_with_a_run_object_whose_counts_are_the_tables() {
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("apply.jsonl");
    let web1 = local_host(root, "web1");
    std::fs::write(root.join("web1/www/fetched.txt"), FETCHED).unwrap();
    write_exe(&web1.vars.join("tool"), "echo tool 1.0.0");
    let hosts = vec![web1, local_host(root, "web2")];
    let r = run_with(
        &Playbook::new("apply", apply_pb),
        hosts,
        opts(&log),
        None,
        RunControls::default(),
    );
    assert_eq!(r.exit_code(), 1, "{}", r.render());
    let hosts = run_object(&r, &log);
    let web1 = &hosts[0];
    assert_eq!(web1.status, HostState::Changed);
    assert!(
        web1.changed > 0 && web1.failed == 0 && web1.not_run == 0,
        "{web1:?}"
    );
    assert_eq!(web1.detail, "");
    let web2 = &hosts[1];
    assert_eq!(
        (
            web2.status,
            web2.ok,
            web2.changed,
            web2.failed,
            web2.not_run
        ),
        (HostState::Failed, 0, 0, 1, 1),
        "{web2:?}"
    );
    assert!(web2.detail.starts_with("role broken: "), "{web2:?}");
    assert!(web2.detail.ends_with(" (rc 4)"), "{web2:?}");
}

fn clean_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        let _r = h.role_enter("site");
        h.file(&p(&h, "motd")).content("hello\n");
        Ok(())
    })
}

/// `first` fails; with `--serial 1 --max-fail 0` `second` never starts.
fn first_fails_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        let _r = h.role_enter("site");
        if h.name() == "first" {
            sh!(h, "exit 4");
        }
        h.file(&p(&h, "motd")).content("hello\n");
        Ok(())
    })
}

#[test]
fn every_way_an_apply_ends_writes_the_run_object_last() {
    // A clean apply.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("clean.jsonl");
    let r = run_with(
        &Playbook::new("clean", clean_pb),
        vec![local_host(root, "one")],
        opts(&log),
        None,
        RunControls::default(),
    );
    assert_eq!(r.exit_code(), 0, "{}", r.render());
    let hosts = run_object(&r, &log);
    assert_eq!(
        (hosts[0].status, hosts[0].ok, hosts[0].changed),
        (HostState::Changed, 0, 1)
    );

    // Stopped at a reboot barrier the local transport cannot cross.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("barrier.jsonl");
    let r = run_with(
        &Playbook::new("reboot", reboot_pb),
        vec![local_host(root, "local")],
        opts(&log),
        None,
        RunControls::default(),
    );
    assert_eq!(r.exit_code(), 1, "{}", r.render());
    let hosts = run_object(&r, &log);
    assert_eq!(hosts[0].status, HostState::RebootPending);
    assert_eq!(hosts[0].detail, "reboot pending at barrier");
    assert!(hosts[0].not_run > 0, "{:?}", hosts[0]);

    // A host that never started.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("max-fail.jsonl");
    let r = run_with(
        &Playbook::new("first", first_fails_pb),
        vec![local_host(root, "first"), local_host(root, "second")],
        opts(&log),
        None,
        RunControls {
            serial: Some(1),
            max_fail: Some(0),
            ..Default::default()
        },
    );
    assert_eq!(r.exit_code(), 1, "{}", r.render());
    let hosts = run_object(&r, &log);
    assert_eq!(hosts[0].status, HostState::Failed);
    assert_eq!(
        (
            hosts[1].status,
            hosts[1].ok,
            hosts[1].changed,
            hosts[1].failed,
            hosts[1].not_run
        ),
        (HostState::Skipped, 0, 0, 0, 0)
    );
    assert_eq!(hosts[1].detail, "max-fail 0 reached");
}

/// A host over a stub `ssh` that cannot connect: blocked before its check.
fn unreachable_host(root: &Path, name: &str) -> HostSpec<PathBuf> {
    let down = host_sandbox(root, "down");
    write_exe(
        &down.path().join("ssh"),
        "echo 'ssh: connect to host down port 22: Connection refused' >&2; exit 255",
    );
    HostSpec {
        groups: Vec::new(),
        name: name.into(),
        target: Target::Ssh(
            SshTransport::new()
                .sandboxed(&down)
                .ssh(&down.path().join("ssh").display().to_string()),
        ),
        vars: down.path().join("work"),
    }
}

/// The three numbers of `host`'s `[prepare] N will change, N ok, N blocked`
/// line, if it printed one.
fn prepare_line(out: &str, host: &str) -> Option<[usize; 3]> {
    let head = format!("== {host} [prepare] ");
    let lines: Vec<[usize; 3]> = out
        .lines()
        .filter_map(|l| l.strip_prefix(&head)?.strip_suffix(" =="))
        .filter_map(|l| {
            let w: Vec<&str> = l.split(' ').collect();
            match w.as_slice() {
                [a, "will", "change,", b, "ok,", c, "blocked"] => {
                    Some([a.parse().ok()?, b.parse().ok()?, c.parse().ok()?])
                }
                _ => None,
            }
        })
        .collect();
    assert!(lines.len() <= 1, "{host}: {lines:?}");
    lines.first().copied()
}

/// The closing object counts the lines of the check
/// (`HostReport::line_counts`), a host at a time and summed. The stream's
/// `[prepare]` line keeps the numbers it had.
#[test]
fn a_check_ends_with_a_check_object_whose_counts_are_the_count_lines() {
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("check.jsonl");
    let plain = local_host(root, "plain");
    std::fs::write(plain.vars.join("app.conf"), "port = 80\nworkers = 4\n").unwrap();
    let hosts = vec![
        plain,
        local_host(root, "marked"),
        unreachable_host(root, "bot@down"),
    ];
    let out = Rc::new(RefCell::new(String::new()));
    let r = run_check(
        &Playbook::new("check", check_pb),
        hosts,
        RunOpts {
            log: Some(log.clone()),
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
        CheckOpts { diff: true },
    );
    let out = out.borrow().clone();
    assert_eq!(r.exit_code(), 1, "{out}\n{}", r.render());
    let Event::Check {
        exit,
        will_change,
        ok,
        blocked,
        not_checked,
        hosts,
    } = closing(&log)
    else {
        panic!("the last line is not a check: {:?}", closing(&log));
    };
    assert_eq!(exit, r.exit_code());
    let names: Vec<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, ["plain", "marked", "bot@down"]);
    for (o, h) in hosts.iter().zip(&r.hosts) {
        assert_eq!(o.status, h.status.state(), "{}", o.name);
        assert_eq!(o.detail, status_detail(&log, &o.name), "{}", o.name);
        let c = h.line_counts();
        assert_eq!(
            [o.will_change, o.ok, o.blocked, o.not_checked],
            [c.will_change, c.ok, c.blocked, c.not_checked],
            "{}\n{out}",
            o.name
        );
    }
    // The stream's line of each host that was checked, as it was: the `sh`
    // its own test decides is in none of its three numbers.
    assert_eq!(prepare_line(&out, "plain"), Some([4, 0, 0]), "{out}");
    assert_eq!(prepare_line(&out, "marked"), Some([1, 0, 0]), "{out}");
    assert_eq!(prepare_line(&out, "bot@down"), None, "{out}");
    assert_eq!(
        [
            hosts[0].will_change,
            hosts[0].ok,
            hosts[0].blocked,
            hosts[0].not_checked
        ],
        [4, 0, 0, 1]
    );
    // A host blocked before its check has no line and counts as blocked.
    assert_eq!(hosts[2].status, HostState::Blocked);
    assert_eq!(
        [
            hosts[2].will_change,
            hosts[2].ok,
            hosts[2].blocked,
            hosts[2].not_checked
        ],
        [0, 0, 1, 0]
    );
    assert_eq!(
        will_change,
        hosts.iter().map(|h| h.will_change).sum::<usize>()
    );
    assert_eq!(ok, hosts.iter().map(|h| h.ok).sum::<usize>());
    assert_eq!(blocked, hosts.iter().map(|h| h.blocked).sum::<usize>());
    assert_eq!(
        not_checked,
        hosts.iter().map(|h| h.not_checked).sum::<usize>()
    );
    assert_eq!((will_change, ok, blocked, not_checked), (5, 0, 1, 1));
    // Each host that was checked has its own host_check line.
    let checked: Vec<String> = read_log(&log)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e {
            Event::HostCheck { host, .. } => Some(host),
            _ => None,
        })
        .collect();
    assert_eq!(checked.len(), 2, "{checked:?}");
    assert!(checked.iter().any(|h| h == "plain") && checked.iter().any(|h| h == "marked"));
}

/// A password hash and a file's secret: never in the log.
const HASH: &str = "$6$closingfixture$notarealhash";
const TOKEN: &str = "closing-secret-token";

#[derive(askama::Template, Clone)]
#[template(source = "token={{ token }}\n", ext = "txt")]
struct TokenConf {
    token: telepatch::Secret,
}

/// A user with a password hash whose `useradd` fails, and a file whose
/// body holds a secret.
fn secret_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        let _r = h.role_enter("accounts");
        h.file(&p(&h, "token.conf")).content(TokenConf {
            token: telepatch::Secret::literal(TOKEN),
        });
        h.user("tpdev")
            .password_hash(&telepatch::Secret::literal(HASH));
        Ok(())
    })
}

/// A local host whose `getent` knows no `tpdev` and whose `useradd`
/// fails.
fn no_useradd_host(root: &Path, name: &str) -> HostSpec<PathBuf> {
    let spec = local_host(root, name);
    let bin = spec.vars.parent().unwrap().join("bin");
    write_exe(
        &bin.join("getent"),
        r#"[ "$2" = tpdev ] && exit 2
for d in /usr/bin /bin; do [ -x "$d/getent" ] && exec "$d/getent" "$@"; done
exit 2"#,
    );
    write_exe(
        &bin.join("useradd"),
        "echo 'useradd: cannot lock /etc/passwd' >&2; exit 9",
    );
    spec
}

#[test]
fn a_secret_is_secret_in_the_closing_object_and_a_secret_file_has_no_diff() {
    // An apply: the user op fails, and its sentence is the host's detail.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("secret-run.jsonl");
    let r = run_with(
        &Playbook::new("secret", secret_pb),
        vec![no_useradd_host(root, "h1")],
        opts(&log),
        None,
        RunControls::default(),
    );
    assert_eq!(r.exit_code(), 1, "{}", r.render());
    let hosts = run_object(&r, &log);
    assert_eq!(hosts[0].status, HostState::Failed, "{:?}", hosts[0]);
    assert!(
        hosts[0].detail.contains("user tpdev <secret>"),
        "{:?}",
        hosts[0]
    );
    let text = std::fs::read_to_string(&log).unwrap();
    let last = text.lines().last().unwrap();
    assert!(
        last.starts_with(r#"{"ev":"run","exit":1,"hosts":["#),
        "{last}"
    );
    assert!(last.contains("<secret>"), "{last}");
    for leak in [HASH, TOKEN] {
        assert!(!text.contains(leak), "{leak} in the log:\n{text}");
    }

    // A check with --diff: the secret file will change and has no diff.
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("secret-check.jsonl");
    let spec = no_useradd_host(root, "h1");
    let conf = spec.vars.join("token.conf");
    std::fs::write(&conf, "token=old-marker-value\n").unwrap();
    let r = run_check(
        &Playbook::new("secret", secret_pb),
        vec![spec],
        opts(&log),
        CheckOpts { diff: true },
    );
    assert_eq!(r.exit_code(), 2, "{}", r.render());
    let Event::Check { exit, hosts, .. } = closing(&log) else {
        panic!("the last line is not a check: {:?}", closing(&log));
    };
    assert_eq!(exit, 2);
    assert_eq!(hosts[0].status, HostState::Changed);
    let conf = conf.display().to_string();
    let evs = read_log(&log).unwrap();
    assert!(
        !evs.iter()
            .any(|e| matches!(e, Event::FileDiff { path, .. } if *path == conf)),
        "{evs:#?}"
    );
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.lines()
            .last()
            .unwrap()
            .starts_with(r#"{"ev":"check","exit":2,"#)
    );
    for leak in [HASH, TOKEN, "old-marker-value", "@@"] {
        assert!(!text.contains(leak), "{leak} in the log:\n{text}");
    }
}

// ---- the objects of a check ----

/// A package manager of every distro family in `bin` that has no package
/// installed: `dpkg-query`, `rpm` and `pacman` answer as for a name they
/// do not know. A check of a package op then says the same on any machine.
fn no_packages(bin: &Path) {
    let body = r#"#!/bin/sh
case "${0##*/}" in
  pacman) if [ "$1" = -T ]; then shift; echo "$@"; exit 127; fi; exit 1;;
  *) exit 1;;
esac
"#;
    for t in ["dpkg-query", "rpm", "pacman"] {
        telepatch::testing::write_exe(&bin.join(t), body);
    }
}

/// A host as [`local_host`] makes it, with no package installed.
fn bare_host(root: &Path, name: &str) -> HostSpec<PathBuf> {
    let spec = local_host(root, name);
    no_packages(&root.join(name).join("bin"));
    spec
}

/// The example of the end-state page: one role `tmux` that installs two
/// packages.
fn tmux_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        let _r = h.role_enter("tmux");
        h.pkg(["tmux", "tmuxp"]);
        Ok(())
    })
}

/// Two roles that each install one package: one op after the merge.
fn two_roles_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        {
            let _r = h.role_enter("tmux");
            h.pkg(["tmux"]);
        }
        let _r = h.role_enter("tools");
        h.pkg(["tmuxp"]);
        Ok(())
    })
}

/// A check of `pb` on `hosts` with the lines as its text: the report, what
/// a command prints (the lines, a blank line, the closing block), and the
/// log.
fn check_as_lines(
    pb: &Playbook<PathBuf>,
    hosts: Vec<HostSpec<PathBuf>>,
    log: &Path,
    diff: bool,
) -> (Report, String, Vec<Event>) {
    let out = Rc::new(RefCell::new(String::new()));
    let r = run_check(
        pb,
        hosts,
        RunOpts {
            log: Some(log.to_path_buf()),
            stdout: Stdout::Capture(out.clone()),
            face: Face::Lines,
        },
        CheckOpts { diff },
    );
    let text = format!("{}\n{}", out.borrow(), r.closing());
    let evs = read_log(log).unwrap_or_else(|e| panic!("{e}"));
    (r, text, evs)
}

/// One `will_change` object without its host: window, id, role, op, verb.
type Will = (usize, usize, String, String, String);

/// The `will_change` objects of `host`, in the order the log has them.
fn will_changes(evs: &[Event], host: &str) -> Vec<Will> {
    evs.iter()
        .filter_map(|e| match e {
            Event::WillChange {
                host: h,
                window,
                id,
                role,
                op,
                verb,
            } if h == host => Some((*window, *id, role.clone(), op.clone(), verb.clone())),
            _ => None,
        })
        .collect()
}

/// The lines of `text` that say an op will change: the lines before the
/// blank one that are no line of a diff and whose last column begins
/// `will `.
fn will_lines<'a>(text: &'a str, hosts: &[&str]) -> Vec<&'a str> {
    text.lines()
        .take_while(|l| !l.is_empty())
        .filter(|l| !hosts.iter().any(|h| l.starts_with(&format!("{h} | "))))
        .filter(|l| {
            l.rsplit("   ")
                .next()
                .is_some_and(|said| said.starts_with("will "))
        })
        .collect()
}

/// The count lines of `text`: the lines after the blank one that begin
/// `[prepare] `, or a host and then that.
fn count_lines<'a>(text: &'a str, hosts: &[&str]) -> Vec<&'a str> {
    text.lines()
        .skip_while(|l| !l.is_empty())
        .filter(|l| {
            l.starts_with("[prepare] ")
                || hosts
                    .iter()
                    .any(|h| l.starts_with(&format!("{h} [prepare] ")))
        })
        .collect()
}

/// The four numbers of a closing object, or of a host of one, as a count
/// line says them.
fn count_words(will_change: usize, ok: usize, blocked: usize, not_checked: usize) -> String {
    let term = |n: usize, what: &str| match n {
        0 => String::new(),
        n => format!(", {n} {what}"),
    };
    format!(
        "{will_change} will change, {ok} ok{}{}",
        term(blocked, "blocked"),
        term(not_checked, "not checked")
    )
}

/// How wide the lines make a column: its widest cell of at most `cap`
/// characters.
fn column<'a>(cells: impl Iterator<Item = &'a str>, cap: usize) -> usize {
    cells
        .map(|c| c.chars().count())
        .filter(|n| *n <= cap)
        .max()
        .unwrap_or(0)
}

/// From the objects of a check, the lines of its text that say an op will
/// change, and its count lines. The hosts are in the order the closing
/// object gives them and a host's lines in the order of its objects. An
/// object holds the cells of its line and the closing object the numbers.
/// How wide a host's role and subject columns are is not in an object: the
/// `ok` and the not checked lines widen them too, so the two widths are
/// measured on the lines of `report`.
fn text_again(evs: &[Event], report: &Report) -> (Vec<String>, Vec<String>) {
    let Some(Event::Check {
        will_change,
        ok,
        blocked,
        not_checked,
        hosts,
        ..
    }) = evs.last()
    else {
        panic!("the last line is not a check: {:?}", evs.last());
    };
    let host_w = hosts
        .iter()
        .map(|h| h.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut lines = Vec::new();
    for h in hosts {
        let all = report
            .hosts
            .iter()
            .find(|r| r.name == h.name)
            .and_then(|r| r.check.as_ref())
            .map_or(&[][..], |c| &c.lines);
        let roles = column(all.iter().map(|l| l.role.as_str()), ROLE_CAP);
        let subjects = column(all.iter().map(|l| l.subject.as_str()), SUBJECT_CAP);
        for (_, _, role, op, verb) in will_changes(evs, &h.name) {
            lines.push(op_line(&h.name, host_w, &role, roles, &op, subjects, &verb));
        }
    }
    let counts = match hosts.as_slice() {
        [_] => vec![format!(
            "[prepare] {}",
            count_words(*will_change, *ok, *blocked, *not_checked)
        )],
        several => several
            .iter()
            .map(|h| {
                format!(
                    "{} [prepare] {}",
                    h.name,
                    count_words(h.will_change, h.ok, h.blocked, h.not_checked)
                )
            })
            .collect(),
    };
    (lines, counts)
}

/// Every line of a check's text that says an op will change, and its count
/// lines, made again from the `will_change` objects and the closing object:
/// three hosts, one of them stopped at a barrier and one blocked before its
/// check, with the diffs asked for.
#[test]
fn the_objects_of_a_check_make_its_will_change_lines_and_its_count_lines_again() {
    let names = ["plain", "marked", "bot@down"];
    let run = || {
        let sb = telepatch::testing::sandbox();
        let root = sb.path().to_path_buf();
        let log = root.join("check.jsonl");
        let plain = local_host(&root, "plain");
        std::fs::write(plain.vars.join("app.conf"), "port = 80\nworkers = 4\n").unwrap();
        let hosts = vec![
            plain,
            local_host(&root, "marked"),
            unreachable_host(&root, "bot@down"),
        ];
        let (r, text, evs) = check_as_lines(&Playbook::new("check", check_pb), hosts, &log, true);
        (sb, r, text, evs)
    };
    let (sb, r, text, evs) = run();
    assert_eq!(r.exit_code(), 1, "{text}");

    let (lines, counts) = text_again(&evs, &r);
    assert_eq!(lines, will_lines(&text, &names), "{text}");
    assert_eq!(counts, count_lines(&text, &names), "{text}");
    // Four ops of `plain` and one of `marked` will change; one line for each
    // host that was given ends the text.
    assert_eq!(lines.len(), 5, "{text}");
    assert_eq!(counts.len(), 3, "{text}");
    assert_eq!(
        counts[0],
        "plain [prepare] 4 will change, 0 ok, 1 not checked"
    );
    assert_eq!(
        counts[2],
        "bot@down [prepare] 0 will change, 0 ok, 1 blocked"
    );

    for (h, name) in r.hosts.iter().zip(names) {
        // An object is its line of the report: the window and the id that
        // join it to a plan and a run, the role, the subject and the words.
        // An op that is ok, or was not checked, has no object.
        let said: Vec<Will> = h
            .check
            .iter()
            .flat_map(|c| &c.lines)
            .filter(|l| matches!(l.verdict, Verdict::Will(_)))
            .map(|l| {
                (
                    l.window,
                    l.id,
                    l.role.clone(),
                    l.subject.clone(),
                    l.verdict.words(),
                )
            })
            .collect();
        let objects = will_changes(&evs, name);
        assert_eq!(objects, said, "{name}");
        // A host's objects stand together, in the order of its lines, just
        // before its `host_check`.
        let Some(at) = evs
            .iter()
            .position(|e| matches!(e, Event::HostCheck { host, .. } if host == name))
        else {
            assert_eq!(name, "bot@down", "no host_check of {name}");
            assert!(objects.is_empty(), "{objects:?}");
            continue;
        };
        let before = &evs[at - objects.len()..at];
        assert!(
            before
                .iter()
                .all(|e| matches!(e, Event::WillChange { host, .. } if host == name)),
            "{name}: {before:#?}"
        );
    }
    let plain = will_changes(&evs, "plain");
    assert!(
        plain.iter().any(|(_, _, role, op, verb)| role == "site"
            && op == "sh echo always"
            && verb == "will run"),
        "{plain:?}"
    );
    assert!(
        text.contains("not checked: its own test decides at run time"),
        "{text}"
    );
    assert!(
        !plain.iter().any(|w| w.3.starts_with("sh touch ")),
        "{plain:?}"
    );

    // One input checked again writes the same objects, each host's in the
    // same order.
    let (sb2, _, _, evs2) = run();
    for name in names {
        let scrubbed = |evs: &[Event], root: &Path| -> Vec<Will> {
            will_changes(evs, name)
                .into_iter()
                .map(|(w, id, role, op, verb)| {
                    (
                        w,
                        id,
                        role,
                        op.replace(&root.display().to_string(), ROOT),
                        verb,
                    )
                })
                .collect()
        };
        assert_eq!(
            scrubbed(&evs, sb.path()),
            scrubbed(&evs2, sb2.path()),
            "{name}"
        );
    }
}

/// A package op merged from two roles is one line, so it is one
/// `will_change` object and 1 in the closing object. The stream's
/// `[prepare]` line and `host_check` count it once for each role's op, as
/// they did.
#[test]
fn a_merged_op_is_one_in_the_check_object_and_one_for_each_role_in_the_streams_line() {
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let pb = Playbook::new("two", two_roles_pb);

    // The stream.
    let log = root.join("stream.jsonl");
    let out = Rc::new(RefCell::new(String::new()));
    let r = run_check(
        &pb,
        vec![bare_host(root, "web1")],
        RunOpts {
            log: Some(log.clone()),
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
        CheckOpts::default(),
    );
    let out = out.borrow().clone();
    assert_eq!(r.exit_code(), 2, "{out}");
    assert_eq!(prepare_line(&out, "web1"), Some([2, 0, 0]), "{out}");
    let evs = read_log(&log).unwrap_or_else(|e| panic!("{e}"));
    let per_role: Vec<(usize, usize)> = evs
        .iter()
        .filter_map(|e| match e {
            Event::HostCheck {
                will_ops, ok_ops, ..
            } => Some((*will_ops, *ok_ops)),
            _ => None,
        })
        .collect();
    assert_eq!(per_role, [(2, 0)], "{evs:#?}");
    let one = [(
        1,
        1,
        "tmux, tools".to_string(),
        "pkg tmux, tmuxp".to_string(),
        "will install".to_string(),
    )];
    assert_eq!(will_changes(&evs, "web1"), one, "{evs:#?}");
    let Some(Event::Check {
        will_change,
        ok,
        blocked,
        not_checked,
        hosts,
        ..
    }) = evs.last()
    else {
        panic!("the last line is not a check: {:?}", evs.last());
    };
    assert_eq!((*will_change, *ok, *blocked, *not_checked), (1, 0, 0, 0));
    assert_eq!(
        (
            hosts[0].will_change,
            hosts[0].ok,
            hosts[0].blocked,
            hosts[0].not_checked
        ),
        (1, 0, 0, 0)
    );

    // The lines: the same objects whatever the text, and one host's count
    // line has no host before it.
    let log = root.join("lines.jsonl");
    let (r, text, evs) = check_as_lines(&pb, vec![bare_host(root, "web1")], &log, false);
    assert_eq!(will_changes(&evs, "web1"), one, "{text}");
    let (lines, counts) = text_again(&evs, &r);
    assert_eq!(lines, will_lines(&text, &["web1"]), "{text}");
    assert_eq!(
        lines,
        ["web1  tmux, tools   pkg tmux, tmuxp   will install"],
        "{text}"
    );
    assert_eq!(counts, count_lines(&text, &["web1"]), "{text}");
    assert_eq!(counts, ["[prepare] 1 will change, 0 ok"], "{text}");
}

/// The design note, which shows the example.
const NOTE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/execution-model.html"
);

/// The example of the end-state page through the command: a playbook of
/// one role `tmux` on a host with neither package. `--check --json` has one
/// `will_change` line, the role's op, and ends with a `check` object whose
/// `exit` is 2, the code the command exits with. The log holds the same
/// lines, and the note shows the two.
#[test]
fn a_check_of_one_role_that_installs_two_packages_is_the_pages_example() {
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let host = host_sandbox(root, "local");
    let bin = stub_bin(host.path());
    no_packages(&bin);
    let path = with_path(&bin);
    let log = root.join("check.jsonl");
    let args: Vec<String> = [
        "site",
        "run",
        "tmux",
        "--local",
        "--check",
        "--json",
        "--log",
        log.to_str().unwrap(),
    ]
    .iter()
    .map(|a| a.to_string())
    .collect();
    let (out, code) = telepatch::cli::run_with_args(
        &args,
        &[Playbook::new("tmux", tmux_pb)],
        || {
            LocalTransport::new()
                .uid(0)
                .sandboxed(&host)
                .env("PATH", &path)
        },
        SshTransport::new,
    );
    assert_eq!(code, 2, "{out}");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), out);
    let will: Vec<&str> = out
        .lines()
        .filter(|l| l.starts_with(r#"{"ev":"will_change","#))
        .collect();
    let example = r#"{"ev":"will_change","host":"local","window":1,"id":1,"role":"tmux","op":"pkg tmux, tmuxp","verb":"will install"}"#;
    assert_eq!(will, [example], "{out}");
    let last = out.lines().last().unwrap();
    let closing = r#"{"ev":"check","exit":2,"will_change":1,"ok":0,"blocked":0,"not_checked":0,"hosts":[{"name":"local","status":"changed","will_change":1,"ok":0,"blocked":0,"not_checked":0,"detail":""}]}"#;
    assert_eq!(last, closing, "{out}");
    let note = std::fs::read_to_string(NOTE).unwrap();
    for line in [example, closing] {
        assert!(note.contains(line), "the note does not show {line}");
    }
}

/// A secret is in no object of a check: the subject of a file whose body
/// formats one ends `(secret)`, a user with a password hash is
/// `<secret>`, as the text has them. `--json` prints the lines the log
/// holds.
#[test]
fn a_secret_is_secret_in_the_will_change_objects_and_json_prints_the_logs_lines() {
    let sb = telepatch::testing::sandbox();
    let root = sb.path();
    let log = root.join("secret-check.jsonl");
    let spec = no_useradd_host(root, "h1");
    let conf = spec.vars.join("token.conf");
    std::fs::write(&conf, "token=old-marker-value\n").unwrap();
    let out = Rc::new(RefCell::new(String::new()));
    let r = run_check(
        &Playbook::new("secret", secret_pb),
        vec![spec],
        RunOpts {
            log: Some(log.clone()),
            stdout: Stdout::Capture(out.clone()),
            face: Face::Json,
        },
        CheckOpts { diff: true },
    );
    assert_eq!(r.exit_code(), 2, "{}", r.render());
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(*out.borrow(), text);
    let evs = read_log(&log).unwrap_or_else(|e| panic!("{e}"));
    let objects = will_changes(&evs, "h1");
    let ops: Vec<&str> = objects.iter().map(|w| w.3.as_str()).collect();
    assert_eq!(
        ops,
        [
            format!("file {} (secret)", conf.display()).as_str(),
            "user tpdev <secret>"
        ],
        "{text}"
    );
    assert!(objects.iter().all(|w| w.4.starts_with("will ")), "{text}");
    for leak in [HASH, TOKEN, "old-marker-value", "@@"] {
        assert!(!text.contains(leak), "{leak} in the log:\n{text}");
    }
}
