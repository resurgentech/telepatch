//! The `kernel_args` primitive: `h.kernel_args().set("reboot", "efi")`. The
//! op script runs under bash with `TP_GRUB_ROOT` pointing at a fake root
//! inside a test sandbox (the drop-in directory and a seeded
//! `/proc/cmdline`), and a `PATH` of only symlinks to the tools the script
//! needs plus an `update-grub` stub that logs its calls. The real
//! `/etc/default/grub*`, `/boot`, `/proc/cmdline` and `update-grub` are never
//! reachable. The generated drop-in is also run through plain `sh`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use telepatch::executor::{CheckOpts, HostSpec, RunOpts, Stdout, Target, run, run_check};
use telepatch::facts::os::Os;
use telepatch::ops::kernel_args::{FILE, KernelArgsSpec, findings, probe, will_detail};
use telepatch::trailer::{KernelArgsResult, render_op, split_stream};
use telepatch::transport::local::LocalTransport;
use telepatch::{Host, Node, NodeId, OpSpec, Playbook, PlaybookFuture, TraceError, role};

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

fn spec_of(h: &Host<()>, id: NodeId) -> KernelArgsSpec {
    match &h.snapshot().nodes[id.0] {
        Node::Op(op) => match &op.spec {
            OpSpec::KernelArgs(s) => s.clone(),
            _ => panic!("not a kernel_args op"),
        },
        _ => panic!("not an op"),
    }
}

// --- trace ---

#[test]
fn another_family_is_a_trace_error() {
    for (id, fam) in [("fedora", "redhat"), ("arch", "arch"), ("alpine", "alpine")] {
        let h = host(id);
        h.kernel_args().set("reboot", "efi");
        let e = errors(&h);
        assert_eq!(e.len(), 1, "{id}: {e:?}");
        assert!(
            e[0].contains(&format!("kernel_args: no bootloader support for {fam} yet")),
            "{id}: {e:?}"
        );
    }
}

#[test]
fn the_debian_family_is_accepted() {
    for id in ["debian", "ubuntu", "pop\nID_LIKE=\"ubuntu debian\""] {
        let h = host(id);
        h.kernel_args().set("reboot", "efi").flag("quiet");
        assert!(errors(&h).is_empty(), "{id}: {:?}", errors(&h));
    }
}

#[test]
fn as_user_is_a_trace_error() {
    let h = host("ubuntu");
    h.as_user("bob").kernel_args().set("reboot", "efi");
    let e = errors(&h);
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(e[0].contains("root only"), "{e:?}");
}

#[test]
fn implausible_keys_and_values_are_trace_errors() {
    for (k, v) in [
        ("", "x"),
        ("a b", "x"),
        ("a=b", "x"),
        ("a;b", "x"),
        ("a\"b", "x"),
        ("k", ""),
        ("k", "a b"),
        ("k", "a\"b"),
        ("k", "a$b"),
        ("k", "a`b"),
        ("k", "a'b"),
        ("k", "a\\b"),
        ("k", "a\nb"),
    ] {
        let h = host("ubuntu");
        h.kernel_args().set(k, v);
        let e = errors(&h);
        assert_eq!(e.len(), 1, "{k:?}={v:?}: {e:?}");
        assert!(e[0].contains("kernel_args"), "{k:?}={v:?}: {e:?}");
    }
    for bad in ["", "a b", "a=b", "q$", "q'"] {
        let h = host("ubuntu");
        h.kernel_args().flag(bad);
        assert_eq!(errors(&h).len(), 1, "flag {bad:?}: {:?}", errors(&h));
    }
}

#[test]
fn plausible_arguments_pass() {
    let h = host("ubuntu");
    h.kernel_args()
        .set("reboot", "efi")
        .set("nvidia-drm.modeset", "1")
        .set("console", "ttyS0,115200n8")
        .set("root", "UUID=ab-12")
        .flag("quiet")
        .flag("nomodeset");
    assert!(errors(&h).is_empty(), "{:?}", errors(&h));
}

#[test]
fn a_second_op_on_one_host_is_a_trace_error() {
    let h = host("ubuntu");
    h.kernel_args().set("reboot", "efi");
    assert!(errors(&h).is_empty());
    h.kernel_args().flag("quiet");
    let e = errors(&h);
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(e[0].contains("kernel_args: one op owns"), "{e:?}");
}

#[test]
fn it_writes_the_drop_in_and_is_marked_by_construction() {
    let h = host("ubuntu");
    let id = h.kernel_args().set("reboot", "efi").id();
    let snap = h.snapshot();
    let Node::Op(op) = &snap.nodes[id.0] else {
        panic!()
    };
    assert_eq!(FILE, "/etc/default/grub.d/99-telepatch-kernel-args.cfg");
    assert!(op.writes.contains(&telepatch::Key::file(
        "/etc/default/grub.d/99-telepatch-kernel-args.cfg"
    )));
    assert!(op.needs_reboot, "marked by construction");
    assert!(op.spec.has_inverse());
    assert_eq!(op.spec.kind(), "kernel_args");
}

// --- the generated drop-in, run through sh ---

/// Source the drop-in in `shell` after `seed`, print the variable.
fn source_it(shell: &str, body: &str, seed: &str) -> String {
    let d = telepatch::testing::sandbox();
    let f = d.path().join("99.cfg");
    std::fs::write(&f, body).unwrap();
    let prog = format!(
        "{seed}\n. '{}'\nprintf '%s' \"$GRUB_CMDLINE_LINUX_DEFAULT\"\n",
        f.display()
    );
    let out = Command::new(shell)
        .arg("-c")
        .arg(&prog)
        .output()
        .unwrap_or_else(|e| panic!("{shell}: {e}"));
    assert!(
        out.status.success(),
        "{shell} failed on {seed:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn shells() -> Vec<&'static str> {
    let mut v = vec!["sh"];
    if Path::new("/usr/bin/dash").exists() || Path::new("/bin/dash").exists() {
        v.push("dash");
    }
    v
}

fn body_of(f: impl FnOnce(&telepatch::ops::kernel_args::KernelArgsHandle)) -> String {
    let h = host("ubuntu");
    let a = h.kernel_args();
    f(&a);
    assert!(errors(&h).is_empty(), "{:?}", errors(&h));
    spec_of(&h, a.id()).file_body()
}

#[test]
fn the_drop_in_replaces_a_set_key_and_appends() {
    let body = body_of(|a| {
        a.set("reboot", "efi");
    });
    for sh in shells() {
        for (seed, want) in [
            (
                "GRUB_CMDLINE_LINUX_DEFAULT=\"quiet splash\"",
                "quiet splash reboot=efi",
            ),
            (
                "GRUB_CMDLINE_LINUX_DEFAULT=\"quiet reboot=pci splash\"",
                "quiet splash reboot=efi",
            ),
            (
                "GRUB_CMDLINE_LINUX_DEFAULT=\"reboot=pci reboot=bios\"",
                "reboot=efi",
            ),
            ("GRUB_CMDLINE_LINUX_DEFAULT=\"\"", "reboot=efi"),
            ("GRUB_CMDLINE_LINUX_DEFAULT=", "reboot=efi"),
            ("unset GRUB_CMDLINE_LINUX_DEFAULT", "reboot=efi"),
            ("GRUB_CMDLINE_LINUX_DEFAULT=quiet", "quiet reboot=efi"),
            (
                "GRUB_CMDLINE_LINUX_DEFAULT='quiet  splash   reboot=pci'",
                "quiet splash reboot=efi",
            ),
            // A key that merely starts with the set key stays.
            (
                "GRUB_CMDLINE_LINUX_DEFAULT=\"rebootx=1 xreboot=2\"",
                "rebootx=1 xreboot=2 reboot=efi",
            ),
            // No pathname expansion of a token.
            ("GRUB_CMDLINE_LINUX_DEFAULT=\"a*b ?\"", "a*b ? reboot=efi"),
        ] {
            assert_eq!(source_it(sh, &body, seed), want, "{sh}: {seed}");
        }
    }
}

#[test]
fn flags_and_several_keys_keep_call_order_and_do_not_repeat() {
    let body = body_of(|a| {
        a.set("reboot", "efi")
            .flag("quiet")
            .set("console", "tty0")
            .set("console", "ttyS0");
    });
    for sh in shells() {
        assert_eq!(
            source_it(
                sh,
                &body,
                "GRUB_CMDLINE_LINUX_DEFAULT=\"splash quiet console=hvc0 reboot=pci\""
            ),
            "splash reboot=efi quiet console=tty0 console=ttyS0",
            "{sh}"
        );
        // Run twice: the second source changes nothing.
        let once = source_it(sh, &body, "GRUB_CMDLINE_LINUX_DEFAULT=\"a\"");
        let twice = source_it(sh, &body, &format!("GRUB_CMDLINE_LINUX_DEFAULT=\"{once}\""));
        assert_eq!(once, twice, "{sh}");
    }
}

#[test]
fn the_drop_in_is_posix_sh_and_leaves_no_variables_or_globbing_behind() {
    let body = body_of(|a| {
        a.set("reboot", "efi");
    });
    assert!(!body.contains("[["), "{body}");
    assert!(!body.contains("local "), "{body}");
    assert!(body.ends_with('\n'));
    for sh in shells() {
        let d = telepatch::testing::sandbox();
        let f = d.path().join("99.cfg");
        std::fs::write(&f, &body).unwrap();
        std::fs::write(d.path().join("x1"), "").unwrap();
        let prog = format!(
            "GRUB_CMDLINE_LINUX_DEFAULT=q\ncd '{}'\n. '{}'\nset | grep -c '^tp_ka_' || true\ncase $- in *f*) echo noglob;; *) echo glob;; esac\n",
            d.path().display(),
            f.display()
        );
        let out = Command::new(sh).arg("-c").arg(&prog).output().unwrap();
        let s = String::from_utf8(out.stdout).unwrap();
        assert_eq!(s, "0\nglob\n", "{sh}: {s}");
    }
}

// --- the op, under bash against a fake root ---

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
    "cp",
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
    "awk",
    "cmp",
    "head",
    "grep",
    "sort",
    "tail",
    "uniq",
    "wc",
    "basename",
    "printf",
];

fn which(t: &str) -> Option<PathBuf> {
    ["/usr/bin", "/bin"]
        .iter()
        .map(|d| Path::new(d).join(t))
        .find(|p| p.exists())
}

/// A fake root with a drop-in directory and a seeded `/proc/cmdline`, and a
/// `bin` dir of tool symlinks. With `stub`, an `update-grub` that logs.
fn fake(stub: bool, cmdline: Option<&str>) -> Fake {
    let sb = telepatch::testing::sandbox();
    let base = sb.path().to_path_buf();
    let root = base.join("grubroot");
    std::fs::create_dir_all(root.join("etc/default/grub.d")).unwrap();
    std::fs::create_dir_all(root.join("proc")).unwrap();
    if let Some(c) = cmdline {
        std::fs::write(root.join("proc/cmdline"), format!("{c}\n")).unwrap();
    }
    let bin = base.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for t in TOOLS {
        if let Some(p) = which(t) {
            let _ = std::os::unix::fs::symlink(p, bin.join(t));
        }
    }
    let log = base.join("grub.log");
    if stub {
        let body = format!("#!/bin/sh\necho \"update-grub\" >> '{}'\n", log.display());
        let p = bin.join("update-grub");
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    Fake { sb, root, bin, log }
}

impl Fake {
    fn dropin(&self) -> PathBuf {
        self.root
            .join("etc/default/grub.d/99-telepatch-kernel-args.cfg")
    }
    fn written(&self) -> Option<String> {
        std::fs::read_to_string(self.dropin()).ok()
    }
    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
    fn bash(&self, script: &str, set_root: bool) -> std::process::Output {
        let mut c = Command::new(self.bin.join("bash"));
        c.arg("-c")
            .arg(telepatch::trailer::with_helpers(script))
            .env_clear()
            .env("PATH", &self.bin)
            .env("TP_SANDBOX", self.sb.path())
            .env("TP_SANDBOX_REQUIRED", "1")
            .env_remove("__tp_run");
        if set_root {
            c.env("TP_GRUB_ROOT", &self.root);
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
fn apply(f: &Fake, h: &Host<()>, id: NodeId) -> (KernelArgsResult, String) {
    let out = f.bash(&op_script(h, id), true);
    let stream = String::from_utf8(out.stdout).unwrap();
    let mut v = split_stream(&stream, NONCE);
    assert_eq!(v.len(), 1, "stream: {stream:?}");
    (
        v.remove(0).1.typed::<KernelArgsResult>().unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn efi() -> (Host<()>, NodeId) {
    let h = host("ubuntu");
    let id = h.kernel_args().set("reboot", "efi").id();
    (h, id)
}

const BOOTED: &str = "BOOT_IMAGE=/boot/vmlinuz-6.8 root=UUID=0a ro quiet splash";

#[test]
fn a_change_writes_the_file_runs_update_grub_and_marks_a_reboot() {
    let f = fake(true, Some(BOOTED));
    let (h, id) = efi();
    let (r, err) = apply(&f, &h, id);
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert!(r.reboot, "reboot=efi is not in effect");
    assert!(r.file_created, "the file was absent");
    assert_eq!(f.written().unwrap(), spec_of(&h, id).file_body());
    assert_eq!(f.calls(), "update-grub\n");
    let mode = std::fs::metadata(f.dropin()).unwrap();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode.permissions()) & 0o777,
        0o644
    );
    // No temp file is left in the drop-in directory.
    let names: Vec<_> = std::fs::read_dir(f.root.join("etc/default/grub.d"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["99-telepatch-kernel-args.cfg"]);
}

#[test]
fn a_settled_host_is_untouched_and_marks_nothing() {
    let f = fake(true, Some(BOOTED));
    let (h, id) = efi();
    apply(&f, &h, id);
    std::fs::remove_file(&f.log).unwrap();
    let (r, err) = apply(&f, &h, id);
    assert_eq!((r.rc, r.changed, r.reboot), (0, false, false), "{err}");
    assert!(!r.file_created);
    assert_eq!(f.calls(), "", "update-grub is not run for no change");
}

#[test]
fn a_different_file_is_rewritten_and_the_old_one_is_kept() {
    let f = fake(true, Some(BOOTED));
    std::fs::write(f.dropin(), "GRUB_CMDLINE_LINUX_DEFAULT=old\n").unwrap();
    let (h, id) = efi();
    let (r, err) = apply(&f, &h, id);
    assert_eq!((r.rc, r.changed, r.file_created), (0, true, false), "{err}");
    assert_eq!(f.written().unwrap(), spec_of(&h, id).file_body());
}

#[test]
fn no_reboot_when_proc_cmdline_already_holds_the_tokens() {
    for (cmdline, reboot) in [
        // Exactly the state: reboot=efi is in effect.
        ("BOOT_IMAGE=/v root=UUID=0a ro quiet reboot=efi", false),
        ("reboot=efi", false),
        // Another value, none, or both values: a reboot is needed.
        ("ro quiet reboot=pci", true),
        ("ro quiet", true),
        ("ro reboot=efi reboot=pci", true),
        // A look-alike key does not count.
        ("ro xreboot=efi", true),
        ("ro rebootx=efi", true),
        ("ro reboot=efi2", true),
    ] {
        let f = fake(true, Some(cmdline));
        let (h, id) = efi();
        let (r, err) = apply(&f, &h, id);
        assert_eq!((r.rc, r.changed), (0, true), "{cmdline}: {err}");
        assert_eq!(r.reboot, reboot, "{cmdline}");
        assert_eq!(
            f.calls(),
            "update-grub\n",
            "{cmdline}: update-grub always runs"
        );
    }
}

#[test]
fn an_unreadable_proc_cmdline_means_a_reboot() {
    let f = fake(true, None);
    let (h, id) = efi();
    let (r, err) = apply(&f, &h, id);
    assert_eq!((r.rc, r.changed, r.reboot), (0, true, true), "{err}");
}

#[test]
fn flags_and_several_values_must_all_be_in_effect() {
    let h = host("ubuntu");
    let id = h
        .kernel_args()
        .set("reboot", "efi")
        .flag("quiet")
        .set("console", "tty0")
        .set("console", "ttyS0")
        .id();
    for (cmdline, reboot) in [
        ("ro quiet reboot=efi console=tty0 console=ttyS0", false),
        ("console=ttyS0 console=tty0 reboot=efi quiet ro", false),
        // A wanted token missing.
        ("ro quiet reboot=efi console=tty0", true),
        ("ro reboot=efi console=tty0 console=ttyS0", true),
        // Another value of a set key.
        (
            "ro quiet reboot=efi console=tty0 console=ttyS0 console=hvc0",
            true,
        ),
        // A flag is not a key: `quiet=1` is not `quiet`.
        ("ro quiet=1 reboot=efi console=tty0 console=ttyS0", true),
    ] {
        let f = fake(true, Some(cmdline));
        let (r, err) = apply(&f, &h, id);
        assert_eq!((r.rc, r.changed), (0, true), "{cmdline}: {err}");
        assert_eq!(r.reboot, reboot, "{cmdline}");
    }
}

#[test]
fn a_host_without_update_grub_fails_named_and_writes_nothing() {
    let f = fake(false, Some(BOOTED));
    let (h, id) = efi();
    let (r, err) = apply(&f, &h, id);
    assert_eq!((r.rc, r.changed), (1, false));
    assert!(
        err.contains("telepatch: kernel_args: update-grub not found"),
        "{err}"
    );
    assert_eq!(f.written(), None, "the file is not written");
}

#[test]
fn a_failing_update_grub_fails_the_op_and_puts_the_file_back() {
    // Left in place, the new file would read as settled on the next run, and
    // update-grub would never run again: grub.cfg would stay stale.
    let f = fake(true, Some(BOOTED));
    std::fs::write(f.bin.join("update-grub"), "#!/bin/sh\nexit 3\n").unwrap();
    let (h, id) = efi();
    let (r, _) = apply(&f, &h, id);
    assert_eq!(r.rc, 1);
    assert!(!r.changed, "the file is put back, so nothing changed");
    assert!(f.written().is_none(), "absent before, absent after");
    // A previous file is put back byte for byte.
    std::fs::create_dir_all(f.dropin().parent().unwrap()).unwrap();
    std::fs::write(f.dropin(), "# old\n").unwrap();
    let (r, _) = apply(&f, &h, id);
    assert_eq!(r.rc, 1);
    assert_eq!(f.written().as_deref(), Some("# old\n"));
    // update-grub works again: the next run writes and regenerates.
    std::fs::write(f.bin.join("update-grub"), "#!/bin/sh\nexit 0\n").unwrap();
    let (r, _) = apply(&f, &h, id);
    assert_eq!(r.rc, 0);
    assert!(r.changed);
    assert_ne!(f.written().as_deref(), Some("# old\n"));
}

#[test]
fn a_settled_host_needs_no_update_grub() {
    let f = fake(false, Some(BOOTED));
    let (h, id) = efi();
    std::fs::write(f.dropin(), spec_of(&h, id).file_body()).unwrap();
    let (r, err) = apply(&f, &h, id);
    assert_eq!((r.rc, r.changed), (0, false), "{err}");
}

#[test]
fn the_written_file_works_when_sourced() {
    let f = fake(true, Some(BOOTED));
    let (h, id) = efi();
    apply(&f, &h, id);
    let body = f.written().unwrap();
    assert_eq!(
        source_it(
            "sh",
            &body,
            "GRUB_CMDLINE_LINUX_DEFAULT=\"quiet splash reboot=pci\""
        ),
        "quiet splash reboot=efi"
    );
}

// --- the probe and the prepare line ---

fn probed(f: &Fake, spec: &KernelArgsSpec) -> Vec<String> {
    let out = f.bash(&probe(&[spec]), true);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    findings(&String::from_utf8(out.stdout).unwrap())
}

#[test]
fn the_probe_compares_the_files_content() {
    let f = fake(true, Some(BOOTED));
    let (h, id) = efi();
    let spec = spec_of(&h, id);
    assert_eq!(probed(&f, &spec), ["reboot=efi"], "absent");
    std::fs::write(f.dropin(), "something else\n").unwrap();
    assert_eq!(probed(&f, &spec), ["reboot=efi"], "different");
    std::fs::write(f.dropin(), spec.file_body()).unwrap();
    assert!(probed(&f, &spec).is_empty(), "equal");
}

#[test]
fn the_prepare_line_reads_as_specified() {
    assert_eq!(will_detail("reboot=efi"), "will set reboot=efi");
    let w = telepatch::report::WillCreate {
        window: 1,
        kind: "kernel_args".into(),
        name: String::new(),
        detail: Some(will_detail("reboot=efi quiet")),
    };
    assert_eq!(w.line(), "kernel_args: will set reboot=efi quiet");
}

// --- the sandbox ---

#[test]
fn a_root_outside_the_sandbox_is_refused_before_anything_is_touched() {
    let f = fake(true, Some(BOOTED));
    let (h, id) = efi();
    // No TP_GRUB_ROOT: the paths are the real /etc/default/grub.d and
    // /proc/cmdline.
    let out = f.bash(&op_script(&h, id), false);
    let stream = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    let mut v = split_stream(&stream, NONCE);
    let r = v.remove(0).1.typed::<KernelArgsResult>().unwrap();
    assert_eq!((r.rc, r.changed), (1, false), "{err}");
    assert!(
        err.contains(
            "telepatch: sandbox: refusing /etc/default/grub.d/99-telepatch-kernel-args.cfg"
        ),
        "{err}"
    );
    assert_eq!(f.calls(), "", "update-grub never ran");
    // The probe is refused the same way and prints nothing.
    let out = f.bash(&probe(&[&spec_of(&h, id)]), false);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
    assert!(String::from_utf8_lossy(&out.stderr).contains("sandbox: refusing"));
}

// --- the plan and the scripts ---

#[test]
fn the_plan_shows_the_op() {
    let h = host("ubuntu");
    h.kernel_args().set("reboot", "efi").flag("quiet");
    insta::assert_snapshot!(telepatch::plan::render_host("h", &h.os, &h.snapshot()));
}

#[test]
fn the_script_snapshot() {
    let h = host("ubuntu");
    let i = h.kernel_args().set("reboot", "efi").flag("quiet").id();
    let spec = spec_of(&h, i);
    insta::assert_snapshot!(
        "script",
        format!(
            "{}\n--- probe\n{}\n--- file\n{}",
            OpSpec::KernelArgs(spec.clone()).script(&h.os),
            probe(&[&spec]),
            spec.file_body()
        )
    );
}

// --- the engine: the reboot mark, end to end on this machine ---
//
// The host's os is read through the shell, so a `cat` that answers
// `/etc/os-release` with an Ubuntu one stands in for a Debian family host;
// the drop-in directory and `/proc/cmdline` are the fake root's.

struct E2e {
    d: tempfile::TempDir,
}

fn e2e(cmdline: &str) -> E2e {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("grubroot");
    std::fs::create_dir_all(root.join("etc/default/grub.d")).unwrap();
    std::fs::create_dir_all(root.join("proc")).unwrap();
    std::fs::write(root.join("proc/cmdline"), format!("{cmdline}\n")).unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let real_cat = which("cat").unwrap();
    std::fs::write(
        bin.join("cat"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = /etc/os-release ]; then printf 'ID=ubuntu\\nVERSION_ID=24.04\\n'; exit 0; fi\nexec {} \"$@\"\n",
            real_cat.display()
        ),
    )
    .unwrap();
    std::fs::write(
        bin.join("update-grub"),
        format!(
            "#!/bin/sh\necho update-grub >> '{}'\n",
            d.path().join("grub.log").display()
        ),
    )
    .unwrap();
    for t in ["cat", "update-grub"] {
        std::fs::set_permissions(
            bin.join(t),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
    }
    E2e { d }
}

#[role]
async fn args(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.kernel_args().set("reboot", "efi");
    Ok(())
}

fn args_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move { args(&h).await })
}

fn go(e: &E2e) -> (telepatch::report::Report, String) {
    let d = e.d.path();
    let path = format!(
        "{}:{}",
        d.join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let out = Rc::new(RefCell::new(String::new()));
    let report = run(
        &Playbook::new("kargs", args_pb),
        vec![HostSpec {
            groups: Vec::new(),
            name: "h1".into(),
            target: Target::Local(
                LocalTransport::new()
                    .uid(0)
                    .sandboxed_at(d)
                    .env("TP_GRUB_ROOT", d.join("grubroot").to_str().unwrap())
                    .env("PATH", &path),
            ),
            vars: d.to_path_buf(),
        }],
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
    );
    let text = out.borrow().clone();
    (report, text)
}

#[test]
fn a_change_marks_a_reboot_and_the_result_says_so() {
    let e = e2e("ro quiet reboot=pci");
    let (r, out) = go(&e);
    assert_eq!(r.exit_code(), 0, "{out}");
    assert!(out.contains("-> changed; needs reboot"), "{out}");
    let mark = std::fs::read_to_string(e.d.path().join("run/reboot-pending")).unwrap();
    assert!(mark.starts_with("kernel_args reboot=efi\t"), "{mark}");
    // The second run changes nothing and marks nothing more.
    std::fs::remove_file(e.d.path().join("run/reboot-pending")).unwrap();
    let (_, out) = go(&e);
    assert!(out.contains("-> ok"), "{out}");
    assert!(!e.d.path().join("run/reboot-pending").exists(), "{out}");
}

#[test]
fn an_effect_already_in_force_changes_the_file_but_marks_no_reboot() {
    let e = e2e("ro quiet reboot=efi");
    let (r, out) = go(&e);
    assert_eq!(r.exit_code(), 0, "{out}");
    assert!(
        out.contains("-> changed; already in effect; no reboot"),
        "{out}"
    );
    assert!(!out.contains("needs reboot"), "{out}");
    assert!(
        e.d.path()
            .join("grubroot/etc/default/grub.d/99-telepatch-kernel-args.cfg")
            .exists()
    );
    assert!(
        !e.d.path().join("run/reboot-pending").exists(),
        "no mark when the tokens are already in /proc/cmdline"
    );
    assert_eq!(
        std::fs::read_to_string(e.d.path().join("grub.log")).unwrap(),
        "update-grub\n"
    );
}

// --- `--check` at a barrier after kernel_args (T172) ---
//
// `kernel_args` role, then `h.reboot().if_pending()`, then a role with one
// file op. A check stops at the barrier only when the host is marked or the
// op before it is not known to change nothing; an op the check counts ok is
// known.

#[role]
async fn after(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.file(h.vars.join("after.conf").to_str().unwrap())
        .content("after\n");
    Ok(())
}

fn barrier_pb(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        args(&h).await?;
        h.reboot().if_pending(); // T172-BARRIER
        after(&h).await
    })
}

/// The line of the barrier in this file.
fn barrier_line() -> usize {
    include_str!("kernel_args.rs")
        .lines()
        .position(|l| l.contains("// T172-BARRIER") && l.contains("if_pending"))
        .unwrap()
        + 1
}

/// `go`'s twin through `run_check`: the same host, the barrier playbook.
fn go_check(e: &E2e) -> (telepatch::report::Report, String) {
    let d = e.d.path();
    let path = format!(
        "{}:{}",
        d.join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let out = Rc::new(RefCell::new(String::new()));
    let report = run_check(
        &Playbook::new("kargs", barrier_pb),
        vec![HostSpec {
            groups: Vec::new(),
            name: "h1".into(),
            target: Target::Local(
                LocalTransport::new()
                    .uid(0)
                    .sandboxed_at(d)
                    .env("TP_GRUB_ROOT", d.join("grubroot").to_str().unwrap())
                    .env("PATH", &path),
            ),
            vars: d.to_path_buf(),
        }],
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
        CheckOpts::default(),
    );
    let text = format!("{}{}", out.borrow(), report.render());
    (report, text)
}

/// The drop-in written by one real run with `reboot=efi` in effect, no
/// mark, and the file after the barrier already as wanted.
fn settled() -> E2e {
    let e = e2e("ro quiet reboot=efi");
    let (r, out) = go(&e);
    assert_eq!(r.exit_code(), 0, "{out}");
    let _ = std::fs::remove_file(e.d.path().join("run/reboot-pending"));
    std::fs::write(e.d.path().join("after.conf"), "after\n").unwrap();
    e
}

#[test]
fn a_check_goes_past_a_barrier_when_kernel_args_is_settled() {
    let e = settled();
    let (r, out) = go_check(&e);
    assert_eq!(r.exit_code(), 0, "{out}");
    assert!(!out.contains("may be pending"), "{out}");
    assert!(!out.contains("check stopped"), "{out}");
    let info = r.hosts[0].check.as_ref().unwrap();
    assert!(info.stopped.is_none(), "{out}");
    // The role after the barrier was traced and checked.
    assert_eq!(info.ops, 2, "{out}");
    assert_eq!(info.ok_ops, 2, "{out}");
    assert!(out.contains("== h1 [coverage] after: 1 ops"), "{out}");
}

#[test]
fn a_check_stops_at_the_barrier_and_names_what_may_mark() {
    let e = e2e("ro quiet reboot=pci");
    std::fs::write(e.d.path().join("after.conf"), "after\n").unwrap();
    let (r, out) = go_check(&e);
    assert_eq!(r.exit_code(), 2, "{out}");
    let site = format!("kernel_args.rs:{}", barrier_line());
    assert!(
        out.lines()
            .any(|l| l.contains("check stopped at ") && l.contains(&site)),
        "{site}\n{out}"
    );
    assert!(
        out.contains(
            "a reboot barrier may be pending (may mark: kernel_args reboot=efi) and a check never reboots: nothing after it was traced or checked"
        ),
        "{out}"
    );
    let info = r.hosts[0].check.as_ref().unwrap();
    let stop = info.stopped.as_ref().expect(&out);
    assert_eq!(stop.may_mark, vec!["kernel_args reboot=efi".to_string()]);
    assert!(stop.host_marked.is_empty(), "{out}");
    assert_eq!(info.ops, 1, "nothing after the barrier checked:\n{out}");
    assert!(!out.contains("[coverage] after"), "{out}");
}

#[test]
fn a_check_stops_at_the_barrier_when_the_host_is_already_marked() {
    let e = settled();
    std::fs::create_dir_all(e.d.path().join("run")).unwrap();
    std::fs::write(e.d.path().join("run/reboot-pending"), "file /x\tr\ts:1\n").unwrap();
    let (r, out) = go_check(&e);
    assert_eq!(r.exit_code(), 2, "{out}");
    assert!(
        out.contains(
            "a reboot barrier may be pending (marked on the host: file /x) and a check never reboots: nothing after it was traced or checked"
        ),
        "{out}"
    );
    assert!(!out.contains("may mark:"), "{out}");
    let info = r.hosts[0].check.as_ref().unwrap();
    let stop = info.stopped.as_ref().expect(&out);
    assert_eq!(stop.host_marked, vec!["file /x".to_string()]);
    assert!(stop.may_mark.is_empty(), "{out}");
    assert_eq!(info.ops, 1, "{out}");
}
