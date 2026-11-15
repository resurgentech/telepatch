//! The `distro_repos` primitive: `h.distro_repos().source_packages()` turns
//! on `deb-src` in the distro's own deb822 file. The script runs with
//! `/etc/` redirected into a temp dir, against the recorded files of the
//! distros' base images (`tests/fixtures/apt-sources`).

use std::path::Path;
use std::process::Command;
use std::rc::Rc;

use telepatch::facts::os::Os;
use telepatch::ops::distro_repos::{DistroReposSpec, findings, probe};
use telepatch::ops::pkg::apt_update_needed;
use telepatch::trailer::{RepoResult, render_op, split_stream};
use telepatch::{Host, Node, NodeId, OpNode};

const NONCE: &str = "t0n";

fn os(id: &str, ver: &str) -> Os {
    Os::parse(&format!("ID={id}\nVERSION_ID={ver}\n")).unwrap()
}

fn host(os: Os) -> Host<()> {
    Host::new("t", os, Rc::new(()))
}

fn fixture(name: &str) -> String {
    let p = format!(
        "{}/tests/fixtures/apt-sources/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

fn ops(h: &Host<()>) -> Vec<OpNode> {
    h.snapshot()
        .nodes
        .into_iter()
        .filter_map(|n| if let Node::Op(o) = n { Some(o) } else { None })
        .collect()
}

fn spec_of(h: &Host<()>, id: NodeId) -> DistroReposSpec {
    match &h.snapshot().nodes[id.0] {
        Node::Op(op) => match &op.spec {
            telepatch::OpSpec::DistroRepos(r) => r.clone(),
            _ => panic!("not a distro_repos op"),
        },
        _ => panic!("not an op"),
    }
}

fn errors(h: &Host<()>) -> Vec<String> {
    h.snapshot().errors.iter().map(|e| e.to_string()).collect()
}

const UBUNTU: &str = "etc/apt/sources.list.d/ubuntu.sources";
const DEBIAN: &str = "etc/apt/sources.list.d/debian.sources";

fn put(d: &Path, rel: &str, body: &[u8]) {
    let p = d.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn read(d: &Path, rel: &str) -> Vec<u8> {
    std::fs::read(d.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn redirect(script: &str, d: &Path) -> String {
    script.replace("/etc/", &format!("{}/etc/", d.display()))
}

fn bash(script: &str, d: &Path) -> std::process::Output {
    Command::new("/usr/bin/env")
        .arg("bash")
        .arg("-c")
        .arg(redirect(&telepatch::trailer::with_helpers(script), d))
        .current_dir(d)
        .env_remove("__tp_run")
        .output()
        .unwrap()
}

/// (result, stderr)
fn run(h: &Host<()>, id: NodeId, d: &Path) -> (RepoResult, String) {
    let script = match &h.snapshot().nodes[id.0] {
        Node::Op(op) => render_op(op, id.0, NONCE, &h.os),
        _ => panic!("not an op"),
    };
    let out = bash(&script, d);
    let stream = String::from_utf8(out.stdout).unwrap();
    let mut v = split_stream(&stream, NONCE);
    assert_eq!(v.len(), 1, "stream: {stream:?}");
    (
        v.remove(0).1.typed::<RepoResult>().unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn probed(spec: &DistroReposSpec, d: &Path) -> Vec<String> {
    let out = bash(&probe(&[spec]), d);
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// `body` with `Types: deb` as `Types: deb deb-src`: the expected result
/// for the recorded files.
fn enabled(body: &str) -> String {
    body.replace("\nTypes: deb\n", "\nTypes: deb deb-src\n")
        .replacen("Types: deb\n", "Types: deb deb-src\n", 1)
}

fn ubuntu_op(ver: &str) -> (Host<()>, NodeId) {
    let h = host(os("ubuntu", ver));
    let id = h.distro_repos().source_packages().id();
    (h, id)
}

// --- rendering against the recorded files ---

#[test]
fn recorded_files_gain_deb_src_and_nothing_else() {
    for (name, rel, id, ver) in [
        ("ubuntu-24.04.sources", UBUNTU, "ubuntu", "24.04"),
        ("ubuntu-26.04.sources", UBUNTU, "ubuntu", "26.04"),
        ("debian-12.sources", DEBIAN, "debian", "12"),
        ("debian-13.sources", DEBIAN, "debian", "13"),
    ] {
        let d = tempfile::tempdir().unwrap();
        let before = fixture(name);
        put(d.path(), rel, before.as_bytes());
        let h = host(os(id, ver));
        let op = h.distro_repos().source_packages().id();
        let found = findings(&probed(&spec_of(&h, op), d.path()).join("\n"));
        assert_eq!(found.len(), 1, "{name}: unsettled");
        assert!(found[0].ends_with(&format!("/{rel}")), "{name}: {found:?}");
        let (r, err) = run(&h, op, d.path());
        assert_eq!((r.rc, r.changed), (0, true), "{name}: {err}");
        let after = String::from_utf8(read(d.path(), rel)).unwrap();
        assert_eq!(after, enabled(&before), "{name}");
        assert_eq!(after.matches("Types: deb deb-src\n").count(), 2, "{name}");
        // Every other line is the original, byte for byte.
        let was: Vec<&str> = before.lines().filter(|l| *l != "Types: deb").collect();
        let now: Vec<&str> = after
            .lines()
            .filter(|l| *l != "Types: deb deb-src")
            .collect();
        assert_eq!(was, now, "{name}");
        // Settled: no change, no finding.
        let (r, _) = run(&h, op, d.path());
        assert_eq!((r.rc, r.changed), (0, false), "{name}: rerun");
        assert!(probed(&spec_of(&h, op), d.path()).is_empty(), "{name}");
    }
}

#[test]
fn the_debian_snapshot_comment_survives() {
    let d = tempfile::tempdir().unwrap();
    put(d.path(), DEBIAN, fixture("debian-12.sources").as_bytes());
    let h = host(os("debian", "12"));
    let id = h.distro_repos().source_packages().id();
    run(&h, id, d.path());
    let after = String::from_utf8(read(d.path(), DEBIAN)).unwrap();
    assert!(
        after.contains("Types: deb deb-src\n# http://snapshot.debian.org/archive/debian/"),
        "{after}"
    );
}

#[test]
fn already_enabled_is_settled() {
    for types in ["Types: deb deb-src", "Types: deb-src", "Types: deb-src deb"] {
        let d = tempfile::tempdir().unwrap();
        let body = format!("{types}\nURIs: http://x\nSuites: a\n");
        put(d.path(), UBUNTU, body.as_bytes());
        let (h, id) = ubuntu_op("24.04");
        assert!(probed(&spec_of(&h, id), d.path()).is_empty(), "{types}");
        let (r, err) = run(&h, id, d.path());
        assert_eq!((r.rc, r.changed), (0, false), "{types}: {err}");
        assert_eq!(read(d.path(), UBUNTU), body.as_bytes());
        assert_eq!(r.backup, "");
    }
}

#[test]
fn mixed_stanzas_only_the_lacking_ones_change() {
    let d = tempfile::tempdir().unwrap();
    let before = "# top\nTypes: deb\nURIs: http://a\n\n# mid\nTypes: deb deb-src\nURIs: http://b\n\nTypes: deb-src\nURIs: http://c\n\nTypes: deb\nSuites: x\nURIs: http://d\n## Types: deb\n";
    put(d.path(), UBUNTU, before.as_bytes());
    let (h, id) = ubuntu_op("24.04");
    let (r, err) = run(&h, id, d.path());
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert_eq!(
        String::from_utf8(read(d.path(), UBUNTU)).unwrap(),
        "# top\nTypes: deb deb-src\nURIs: http://a\n\n# mid\nTypes: deb deb-src\nURIs: http://b\n\nTypes: deb-src\nURIs: http://c\n\nTypes: deb deb-src\nSuites: x\nURIs: http://d\n## Types: deb\n"
    );
}

#[test]
fn no_trailing_newline_crlf_and_trailing_blanks_are_kept() {
    let d = tempfile::tempdir().unwrap();
    // Last line is a Types line with no newline.
    put(d.path(), UBUNTU, b"URIs: u\nTypes: deb");
    let (h, id) = ubuntu_op("24.04");
    run(&h, id, d.path());
    assert_eq!(read(d.path(), UBUNTU), b"URIs: u\nTypes: deb deb-src");

    // CRLF: the carriage return stays at the end of the line.
    put(d.path(), UBUNTU, b"Types: deb\r\nURIs: u\r\n");
    run(&h, id, d.path());
    assert_eq!(read(d.path(), UBUNTU), b"Types: deb deb-src\r\nURIs: u\r\n");
    let (r, _) = run(&h, id, d.path());
    assert!(!r.changed, "CRLF settled");

    // Trailing blanks on the changed line are replaced, not doubled.
    put(d.path(), UBUNTU, b"Types: deb  \nURIs: u\n");
    run(&h, id, d.path());
    assert_eq!(read(d.path(), UBUNTU), b"Types: deb deb-src\nURIs: u\n");
}

#[test]
fn the_mode_is_kept_and_no_temp_file_is_left() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    put(d.path(), UBUNTU, fixture("ubuntu-24.04.sources").as_bytes());
    std::fs::set_permissions(
        d.path().join(UBUNTU),
        std::fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    let (h, id) = ubuntu_op("24.04");
    run(&h, id, d.path());
    let m = std::fs::metadata(d.path().join(UBUNTU))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(m, 0o640);
    let names: Vec<_> = std::fs::read_dir(d.path().join("etc/apt/sources.list.d"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, ["ubuntu.sources"]);
}

#[test]
fn only_the_distros_own_file_is_read_or_changed() {
    let d = tempfile::tempdir().unwrap();
    put(d.path(), UBUNTU, fixture("ubuntu-24.04.sources").as_bytes());
    let third = b"Types: deb\nURIs: https://download.docker.com/linux/ubuntu\nSuites: noble\n";
    put(d.path(), "etc/apt/sources.list.d/docker.sources", third);
    put(d.path(), DEBIAN, b"Types: deb\n");
    let (h, id) = ubuntu_op("24.04");
    run(&h, id, d.path());
    assert_eq!(
        read(d.path(), "etc/apt/sources.list.d/docker.sources"),
        third
    );
    assert_eq!(read(d.path(), DEBIAN), b"Types: deb\n");
}

// --- the missing file ---

#[test]
fn a_host_without_the_file_fails_with_the_layout_message() {
    for (id, ver, file) in [("ubuntu", "24.04", UBUNTU), ("debian", "12", DEBIAN)] {
        let d = tempfile::tempdir().unwrap();
        // The one-line layout is there, and a third-party file.
        put(d.path(), "etc/apt/sources.list", b"deb http://x a main\n");
        let h = host(os(id, ver));
        let op = h.distro_repos().source_packages().id();
        let (r, err) = run(&h, op, d.path());
        assert_eq!((r.rc, r.changed), (1, false));
        let want = format!(
            "telepatch: distro_repos: no {}/{file} (one-line sources.list layout is not supported)\n",
            d.path().display()
        );
        assert_eq!(err, want);
        assert!(probed(&spec_of(&h, op), d.path()).is_empty());
    }
}

#[test]
fn the_message_names_the_real_path() {
    let (h, id) = ubuntu_op("24.04");
    let script = match &h.snapshot().nodes[id.0] {
        Node::Op(op) => op.spec.script(&h.os),
        _ => panic!(),
    };
    assert!(script.contains("/etc/apt/sources.list.d/ubuntu.sources"));
    assert!(script.contains("(one-line sources.list layout is not supported)"));
}

// --- inverse capture ---

#[test]
fn a_changed_file_is_backed_up_first() {
    let d = tempfile::tempdir().unwrap();
    let before = fixture("ubuntu-24.04.sources");
    put(d.path(), UBUNTU, before.as_bytes());
    let (h, id) = ubuntu_op("24.04");
    let script = match &h.snapshot().nodes[id.0] {
        Node::Op(op) => render_op(op, 7, NONCE, &h.os),
        _ => panic!(),
    };
    let out = Command::new("/usr/bin/env")
        .arg("bash")
        .arg("-c")
        .arg(redirect(
            &telepatch::trailer::with_helpers(&script),
            d.path(),
        ))
        .current_dir(d.path())
        .env_remove("TP_FS_ROOTS")
        .env("TP_SANDBOX", d.path())
        .env("TP_FETCH_STAGE", d.path().join("stage"))
        .env("__tp_run", "r1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let stream = String::from_utf8(out.stdout).unwrap();
    let r = split_stream(&stream, NONCE)
        .remove(0)
        .1
        .typed::<RepoResult>()
        .unwrap();
    assert_eq!((r.rc, r.changed), (0, true), "{err}");
    assert!(!r.file_created && !r.key_created);
    assert!(r.backup.contains("/stage/r1/undo/"), "{}", r.backup);
    assert_eq!(
        std::fs::read_to_string(Path::new(&r.backup).join("old")).unwrap(),
        before
    );
    assert_eq!(
        String::from_utf8(read(d.path(), UBUNTU)).unwrap(),
        enabled(&before)
    );
}

// --- the builder ---

#[test]
fn the_path_is_per_distro() {
    let (h, id) = ubuntu_op("24.04");
    assert_eq!(
        spec_of(&h, id).path(),
        Some("/etc/apt/sources.list.d/ubuntu.sources")
    );
    let h = host(os("debian", "13"));
    let id = h.distro_repos().source_packages().id();
    assert_eq!(
        spec_of(&h, id).path(),
        Some("/etc/apt/sources.list.d/debian.sources")
    );
    assert!(errors(&h).is_empty());
}

#[test]
fn a_red_hat_host_is_a_trace_error_naming_the_family() {
    let h = host(os("fedora", "41"));
    h.distro_repos().source_packages();
    let e = errors(&h);
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(
        e[0].contains("distro_repos") && e[0].contains("Debian-family") && e[0].contains("RedHat"),
        "{}",
        e[0]
    );
}

#[test]
fn other_debian_family_distros_are_a_trace_error_naming_the_distro() {
    for (id, name) in [("pop", "PopOs"), ("linuxmint", "linuxmint")] {
        let h = host(
            Os::parse(&format!(
                "ID={id}\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=24.04\n"
            ))
            .unwrap(),
        );
        h.distro_repos().source_packages();
        let e = errors(&h);
        assert_eq!(e.len(), 1, "{id}: {e:?}");
        assert!(
            e[0].contains("distro_repos") && e[0].contains(name),
            "{}",
            e[0]
        );
    }
}

#[test]
fn as_user_is_a_trace_error() {
    let h = host(os("ubuntu", "24.04"));
    h.as_user("bob").distro_repos().source_packages();
    let e = errors(&h);
    assert_eq!(e.len(), 1, "{e:?}");
    assert!(
        e[0].contains("root only") && e[0].contains("bob"),
        "{}",
        e[0]
    );
}

// --- the next apt op refreshes the lists ---

#[test]
fn the_next_apt_op_runs_apt_get_update() {
    let h = host(os("ubuntu", "24.04"));
    h.pkg(["a"]);
    h.distro_repos().source_packages();
    h.pkg(["b"]);
    h.pkg(["c"]);
    assert_eq!(apt_update_needed(&ops(&h)), [false, false, true, false]);
}

// --- the plan line ---

#[test]
fn the_prepare_line_reads_as_specified() {
    let w = telepatch::report::WillCreate {
        window: 1,
        kind: "distro_repos".into(),
        name: String::new(),
        detail: Some(
            "will enable source packages in /etc/apt/sources.list.d/ubuntu.sources".into(),
        ),
    };
    assert_eq!(
        w.line(),
        "distro_repos: will enable source packages in /etc/apt/sources.list.d/ubuntu.sources"
    );
}

#[test]
fn the_plan_shows_the_op() {
    let h = host(os("ubuntu", "24.04"));
    h.distro_repos().source_packages();
    h.pkg(["dpkg-dev"]);
    insta::assert_snapshot!(telepatch::plan::render_host("h", &h.os, &h.snapshot()));
}

#[test]
fn the_script_snapshot() {
    let (h, id) = ubuntu_op("24.04");
    let spec = spec_of(&h, id);
    insta::assert_snapshot!(format!(
        "{}\n--- probe\n{}",
        telepatch::OpSpec::DistroRepos(spec.clone()).script(&h.os),
        probe(&[&spec])
    ));
}
