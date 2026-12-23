//! The `timezone` primitive: `h.timezone(tz)`. The op script runs under bash
//! with `TP_TZ_ROOT` pointing at a fake root inside a test sandbox (two zone
//! files under its `usr/share/zoneinfo`), `TP_SVC_RUNDIR` standing for a
//! running systemd or not, and a `PATH` of only symlinks to the tools the
//! script needs plus a `timedatectl` stub that logs its arguments. The real
//! `timedatectl`, `/etc/localtime` and `/etc/timezone` are never reachable.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use telepatch::executor::{CheckOpts, HostSpec, RunOpts, Stdout, Target, run_check};
use telepatch::facts::os::Os;
use telepatch::ops::timezone::{TimezoneSpec, findings, probe, will_detail};
use telepatch::trailer::{TimezoneResult, render_op, split_stream};
use telepatch::transport::local::LocalTransport;
use telepatch::{Host, Key, Node, NodeId, OpSpec, Playbook, PlaybookFuture, TraceError, role};

const NONCE: &str = "t0n";

fn os(id: &str) -> Os {
    Os::parse(&format!("ID={id}\nVERSION_ID=12\n")).unwrap()
}

fn host(id: &str) -> Host<()> {
    Host::new("t", os(id), Rc::new(()))
}

fn errors(h: &Host<()>) -> Vec<String> {
    h.snapshot().errors.iter().map(|e| e.to_string()).collect()
}

fn spec_of(h: &Host<()>, id: NodeId) -> TimezoneSpec {
    match &h.snapshot().nodes[id.0] {
        Node::Op(op) => match &op.spec {
            OpSpec::Timezone(s) => s.clone(),
            _ => panic!("not a timezone op"),
        },
        _ => panic!("not an op"),
    }
}

// --- trace ---

#[test]
fn implausible_names_are_trace_errors() {
    for bad in [
        "",
        "/etc/passwd",
        "/usr/share/zoneinfo/UTC",
        "../etc/passwd",
        "Europe/../../x",
        "..",
        "Europe/Paris;rm",
        "Europe Paris",
        "Europe/Paris.x",
        "Europe/$x",
    ] {
        let h = host("debian");
        h.timezone(bad);
        let e = errors(&h);
        assert_eq!(e.len(), 1, "{bad:?}: {e:?}");
        assert!(e[0].contains("timezone("), "{bad:?}: {e:?}");
    }
}

#[test]
fn plausible_names_pass() {
    for ok in [
        "UTC",
        "Europe/Paris",
        "America/Port-au-Prince",
        "Etc/GMT+5",
        "America/Argentina/Buenos_Aires",
    ] {
        let h = host("debian");
        h.timezone(ok);
        assert!(errors(&h).is_empty(), "{ok}: {:?}", errors(&h));
    }
}

#[test]
fn as_user_is_a_trace_error() {
    let h = host("debian");
    h.as_user("bob").timezone("UTC");
    let e = errors(&h);
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(e[0].contains("root only"), "{e:?}");
}

#[test]
fn it_writes_the_timezone_and_the_link() {
    let h = host("debian");
    let id = h.timezone("Europe/Paris").id();
    let snap = h.snapshot();
    let Node::Op(op) = &snap.nodes[id.0] else {
        panic!()
    };
    assert!(op.writes.contains(&Key::Timezone));
    assert!(op.writes.contains(&Key::file("/etc/localtime")));
    assert_eq!(Key::Timezone.to_string(), "timezone");
    assert!(op.reads.contains(&Key::pkg("tzdata")));
    assert!(op.spec.has_inverse());
    assert_eq!(op.spec.kind(), "timezone");
}

#[test]
fn the_debian_family_is_read_from_the_os() {
    for (id, deb) in [
        ("debian", true),
        ("ubuntu", true),
        ("pop\nID_LIKE=\"ubuntu debian\"", true),
        ("fedora", false),
        ("arch", false),
    ] {
        let h = host(id);
        let i = h.timezone("UTC").id();
        assert_eq!(spec_of(&h, i).debian, deb, "{id}");
    }
}

// --- the scripts, under bash against a fake root ---

struct Fake {
    sb: telepatch::testing::Sandbox,
    root: PathBuf,
    bin: PathBuf,
    log: PathBuf,
}

const TOOLS: &[&str] = &[
    "bash",
    "sh",
    "env",
    "readlink",
    "ln",
    "mkdir",
    "cat",
    "rm",
    "mv",
    "sed",
    "tr",
    "dirname",
    "stat",
    "find",
    "cut",
    "sha256sum",
    "mktemp",
    "chmod",
    "chown",
    "date",
    "touch",
    "id",
];

fn which(t: &str) -> PathBuf {
    for d in ["/usr/bin", "/bin"] {
        let p = Path::new(d).join(t);
        if p.exists() {
            return p;
        }
    }
    panic!("no {t}");
}

/// A fake root with zoneinfo `UTC` and `Europe/Paris`, and a `bin` dir of
/// tool symlinks. With `stub`, a `timedatectl` that logs and does what the
/// real one does to the link.
fn fake(stub: bool) -> Fake {
    let sb = telepatch::testing::sandbox();
    let base = sb.path().to_path_buf();
    let root = base.join("tzroot");
    for z in ["UTC", "Europe/Paris", "Asia/Tokyo"] {
        let p = root.join("usr/share/zoneinfo").join(z);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, format!("TZif {z}\n")).unwrap();
    }
    std::fs::create_dir_all(root.join("etc")).unwrap();
    let bin = base.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for t in TOOLS {
        std::os::unix::fs::symlink(which(t), bin.join(t)).unwrap();
    }
    let log = base.join("tdctl.log");
    if stub {
        let body = format!(
            "#!/bin/sh\necho \"timedatectl $*\" >> '{}'\nif [ \"$1\" = set-timezone ]; then ln -sf \"../usr/share/zoneinfo/$2\" \"$TP_TZ_ROOT/etc/localtime\"; fi\n",
            log.display()
        );
        let p = bin.join("timedatectl");
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    Fake { sb, root, bin, log }
}

impl Fake {
    fn link(&self, target: &str) {
        let p = self.root.join("etc/localtime");
        let _ = std::fs::remove_file(&p);
        std::os::unix::fs::symlink(target, p).unwrap();
    }
    fn localtime(&self) -> String {
        std::fs::read_link(self.root.join("etc/localtime"))
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "<none>".into())
    }
    fn etc_timezone(&self) -> Option<String> {
        std::fs::read_to_string(self.root.join("etc/timezone")).ok()
    }
    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
    fn systemd(&self, running: bool) -> PathBuf {
        let d = self.sb.path().join("run-systemd");
        if running {
            std::fs::create_dir_all(&d).unwrap();
        }
        d
    }
    fn bash(&self, script: &str, rundir: &Path, set_root: bool) -> std::process::Output {
        let mut c = Command::new(self.bin.join("bash"));
        c.arg("-c")
            .arg(telepatch::trailer::with_helpers(script))
            .env_clear()
            .env("PATH", &self.bin)
            .env("TP_SVC_RUNDIR", rundir)
            .env("TP_SANDBOX", self.sb.path())
            .env("TP_SANDBOX_REQUIRED", "1")
            .env_remove("__tp_run");
        if set_root {
            c.env("TP_TZ_ROOT", &self.root);
        }
        c.output().unwrap()
    }
}

fn op_script(h: &Host<()>, id: NodeId) -> String {
    match &h.snapshot().nodes[id.0] {
        Node::Op(op) => render_op(op, id.0, NONCE, &h.os),
        _ => panic!("not an op"),
    }
}

/// (result, stderr)
fn run(f: &Fake, h: &Host<()>, id: NodeId, rundir: &Path) -> (TimezoneResult, String) {
    let out = f.bash(&op_script(h, id), rundir, true);
    let stream = String::from_utf8(out.stdout).unwrap();
    let mut v = split_stream(&stream, NONCE);
    assert_eq!(v.len(), 1, "stream: {stream:?}");
    (
        v.remove(0).1.typed::<TimezoneResult>().unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn probed(f: &Fake, spec: &TimezoneSpec) -> Vec<(String, String)> {
    let out = f.bash(&probe(&[spec]), &f.systemd(false), true);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    findings(&String::from_utf8(out.stdout).unwrap())
}

#[test]
fn without_systemd_it_links_and_never_calls_timedatectl() {
    let f = fake(true);
    f.link("/usr/share/zoneinfo/UTC");
    let h = host("fedora");
    let id = h.timezone("Europe/Paris").id();
    let (r, err) = run(&f, &h, id, &f.systemd(false));
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert_eq!(r.was, "UTC");
    assert_eq!(f.localtime(), "/usr/share/zoneinfo/Europe/Paris");
    assert_eq!(f.calls(), "", "timedatectl was called without systemd");
    assert_eq!(
        f.etc_timezone(),
        None,
        "/etc/timezone is Debian family only"
    );
}

#[test]
fn without_systemd_on_debian_it_also_writes_etc_timezone() {
    let f = fake(true);
    let h = host("ubuntu");
    let id = h.timezone("Europe/Paris").id();
    let (r, err) = run(&f, &h, id, &f.systemd(false));
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert_eq!(r.was, "", "no link before: unknown");
    assert_eq!(f.localtime(), "/usr/share/zoneinfo/Europe/Paris");
    assert_eq!(f.etc_timezone().as_deref(), Some("Europe/Paris\n"));
    assert_eq!(f.calls(), "");
}

#[test]
fn with_systemd_it_calls_timedatectl_and_nothing_else() {
    let f = fake(true);
    f.link("../usr/share/zoneinfo/UTC");
    let h = host("fedora");
    let id = h.timezone("Asia/Tokyo").id();
    let (r, err) = run(&f, &h, id, &f.systemd(true));
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert_eq!(r.was, "UTC", "a relative link reads as its zone");
    assert_eq!(f.calls(), "timedatectl set-timezone Asia/Tokyo\n");
    assert_eq!(f.localtime(), "../usr/share/zoneinfo/Asia/Tokyo");
    assert_eq!(f.etc_timezone(), None);
}

#[test]
fn with_systemd_on_debian_etc_timezone_is_written_too() {
    let f = fake(true);
    let h = host("debian");
    let id = h.timezone("Asia/Tokyo").id();
    let (r, err) = run(&f, &h, id, &f.systemd(true));
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert_eq!(f.calls(), "timedatectl set-timezone Asia/Tokyo\n");
    assert_eq!(f.etc_timezone().as_deref(), Some("Asia/Tokyo\n"));
}

#[test]
fn systemd_without_timedatectl_falls_back_to_the_link() {
    let f = fake(false);
    f.link("/usr/share/zoneinfo/UTC");
    let h = host("fedora");
    let id = h.timezone("Asia/Tokyo").id();
    let (r, err) = run(&f, &h, id, &f.systemd(true));
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert_eq!(f.localtime(), "/usr/share/zoneinfo/Asia/Tokyo");
}

#[test]
fn a_settled_host_is_untouched() {
    for rel in [
        "/usr/share/zoneinfo/Europe/Paris",
        "../usr/share/zoneinfo/Europe/Paris",
    ] {
        for running in [false, true] {
            let f = fake(true);
            f.link(rel);
            let h = host("debian");
            let id = h.timezone("Europe/Paris").id();
            let (r, err) = run(&f, &h, id, &f.systemd(running));
            assert_eq!((r.rc, r.changed), (0, false), "{rel}: {err}");
            assert_eq!(r.was, "Europe/Paris");
            assert_eq!(f.localtime(), rel);
            assert_eq!(f.calls(), "");
            assert_eq!(f.etc_timezone(), None, "an unchanged host writes nothing");
            assert!(probed(&f, &spec_of(&h, id)).is_empty());
        }
    }
}

#[test]
fn a_copied_localtime_is_unknown_and_unsettled() {
    let f = fake(true);
    std::fs::copy(
        f.root.join("usr/share/zoneinfo/Europe/Paris"),
        f.root.join("etc/localtime"),
    )
    .unwrap();
    let h = host("fedora");
    let id = h.timezone("Europe/Paris").id();
    assert_eq!(
        probed(&f, &spec_of(&h, id)),
        [("Europe/Paris".to_string(), String::new())]
    );
    let (r, err) = run(&f, &h, id, &f.systemd(false));
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert_eq!(r.was, "");
    assert_eq!(f.localtime(), "/usr/share/zoneinfo/Europe/Paris");
}

#[test]
fn a_missing_zone_fails_with_the_tzdata_message() {
    let f = fake(true);
    f.link("/usr/share/zoneinfo/UTC");
    let h = host("debian");
    let id = h.timezone("Mars/Olympus").id();
    let (r, err) = run(&f, &h, id, &f.systemd(true));
    assert_eq!((r.rc, r.changed), (1, false));
    assert!(
        err.contains("telepatch: timezone Mars/Olympus: no zoneinfo (install tzdata)"),
        "{err}"
    );
    assert_eq!(f.calls(), "");
    assert_eq!(f.localtime(), "/usr/share/zoneinfo/UTC");
    assert_eq!(f.etc_timezone(), None);
}

#[test]
fn a_directory_is_not_a_zone() {
    let f = fake(true);
    let h = host("debian");
    let id = h.timezone("Europe").id();
    let (r, err) = run(&f, &h, id, &f.systemd(false));
    assert_eq!(r.rc, 1, "{err}");
    assert!(err.contains("no zoneinfo (install tzdata)"), "{err}");
}

#[test]
fn a_failing_timedatectl_fails_the_op() {
    let f = fake(true);
    std::fs::write(f.bin.join("timedatectl"), "#!/bin/sh\nexit 1\n").unwrap();
    let h = host("debian");
    let id = h.timezone("Asia/Tokyo").id();
    let (r, _) = run(&f, &h, id, &f.systemd(true));
    assert_eq!((r.rc, r.changed), (1, false));
    assert_eq!(f.etc_timezone(), None, "nothing is written after a failure");
}

#[test]
fn the_probe_says_what_it_would_change() {
    let f = fake(true);
    f.link("../usr/share/zoneinfo/UTC");
    let h = host("debian");
    let id = h.timezone("Europe/Paris").id();
    assert_eq!(
        probed(&f, &spec_of(&h, id)),
        [("Europe/Paris".to_string(), "UTC".to_string())]
    );
    assert_eq!(
        will_detail("Europe/Paris", "UTC"),
        "will set Europe/Paris (was UTC)"
    );
    assert_eq!(
        will_detail("Europe/Paris", ""),
        "will set Europe/Paris (was <unknown>)"
    );
}

#[test]
fn the_prepare_line_reads_as_specified() {
    let w = telepatch::report::WillCreate {
        window: 1,
        kind: "timezone".into(),
        name: String::new(),
        detail: Some(will_detail("Europe/Paris", "UTC")),
    };
    assert_eq!(w.line(), "timezone: will set Europe/Paris (was UTC)");
}

// --- the sandbox ---

#[test]
fn a_root_outside_the_sandbox_is_refused_before_anything_is_touched() {
    let f = fake(true);
    // A zone no real host has, so a broken guard still fails harmlessly.
    let h = host("debian");
    let id = h.timezone("Test/Nonexistent_Zone").id();
    // No TP_TZ_ROOT: the paths are the real /etc and /usr/share/zoneinfo.
    let out = f.bash(&op_script(&h, id), &f.systemd(true), false);
    let stream = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    let mut v = split_stream(&stream, NONCE);
    let r = v.remove(0).1.typed::<TimezoneResult>().unwrap();
    assert_eq!(r.rc, 1, "{err}");
    assert!(
        err.contains("telepatch: sandbox: refusing /etc/localtime"),
        "{err}"
    );
    assert_eq!(f.calls(), "");
    // The probe is refused the same way and prints nothing.
    let out = f.bash(&probe(&[&spec_of(&h, id)]), &f.systemd(false), false);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
    assert!(String::from_utf8_lossy(&out.stderr).contains("sandbox: refusing"));
}

// --- the plan and the scripts ---

#[test]
fn the_plan_shows_the_op() {
    let h = host("debian");
    h.pkg(["tzdata"]);
    h.timezone("Europe/Paris");
    insta::assert_snapshot!(telepatch::plan::render_host("h", &h.os, &h.snapshot()));
}

#[test]
fn the_script_snapshot() {
    for id in ["debian", "fedora"] {
        let h = host(id);
        let i = h.timezone("Europe/Paris").id();
        let spec = spec_of(&h, i);
        insta::assert_snapshot!(
            format!("script_{id}"),
            format!(
                "{}\n--- probe\n{}",
                OpSpec::Timezone(spec.clone()).script(&h.os),
                probe(&[&spec])
            )
        );
    }
}

// --- the engine: a --check run on this machine against the fake root ---

#[role]
async fn zone(h: &Host<()>) -> Result<(), TraceError> {
    h.timezone("Europe/Paris");
    Ok(())
}

fn zone_entry(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move { zone(&h).await })
}

#[test]
fn check_reports_the_unsettled_zone_and_a_settled_one_is_quiet() {
    let f = fake(true);
    f.link("../usr/share/zoneinfo/UTC");
    let pb = Playbook::new("zone", zone_entry);
    let check = |f: &Fake| {
        let out = Rc::new(RefCell::new(String::new()));
        let report = run_check(
            &pb,
            vec![HostSpec {
                groups: Vec::new(),
                name: "h1".into(),
                target: Target::Local(
                    LocalTransport::new()
                        .uid(0)
                        .sandboxed(&f.sb)
                        .env("TP_TZ_ROOT", &f.root.display().to_string())
                        .env("TP_SVC_RUNDIR", &f.systemd(false).display().to_string()),
                ),
                vars: (),
            }],
            RunOpts {
                stdout: Stdout::Capture(out.clone()),
                ..Default::default()
            },
            CheckOpts { diff: false },
        );
        let text = format!("{}{}", out.borrow(), report.render());
        (report.exit_code(), text)
    };
    let (code, text) = check(&f);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("timezone: will set Europe/Paris (was UTC)"),
        "{text}"
    );
    assert_eq!(
        f.localtime(),
        "../usr/share/zoneinfo/UTC",
        "check applies nothing"
    );
    f.link("/usr/share/zoneinfo/Europe/Paris");
    let (code, text) = check(&f);
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("timezone: will set"), "{text}");
}
