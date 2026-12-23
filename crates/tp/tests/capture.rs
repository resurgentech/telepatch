//! `tp capture`: the script it carries, the ssh it runs and the files it
//! writes. A stub `ssh` first on the PATH of the `tp` process records its
//! arguments and stdin and prints a capture; no host is contacted and the
//! real ssh is never run. The script's single-file sections are checked on a
//! fake root, as the harness self-test does (`scripts/harness/test-vm-oracle.sh`).

use std::path::{Path, PathBuf};
use std::process::Stdio;

use assert_cmd::Command;
use tp::capture::{
    CaptureError, CaptureReport, CaptureRequest, IMAGE_STATE_SH, Side, capture, ssh_argv,
};

/// The state the stub prints.
const STATE: &str = "== packages ==\nbash amd64\n== pip ==\n";
/// The versions the stub prints.
const VERSIONS: &str = "== packages ==\nbash amd64 5.2\n== pip versions ==\n";

/// The stub: call N writes its arguments, one per line, to `args.N` and its
/// stdin to `stdin.N` in $STUB_DIR, then acts on $STUB_MODE: `ok` prints
/// the state or the versions, `fail` exits 255, `fail-versions` fails the
/// versions call only, `junk` prints a line that is not a capture.
const STUB: &str = r#"#!/bin/sh
d=$STUB_DIR
n=0
while [ -e "$d/args.$n" ]; do n=$((n + 1)); done
for a in "$@"; do printf '%s\n' "$a"; done >"$d/args.$n"
cat >"$d/stdin.$n"
last=
for a in "$@"; do last=$a; done
case $last in *--versions*) v=1 ;; *) v=0 ;; esac
case $STUB_MODE in
    fail) echo "ssh: connect to host: Connection refused" >&2; exit 255 ;;
    fail-versions) if [ $v = 1 ]; then echo "versions went wrong" >&2; exit 1; fi ;;
    junk) echo "sudo: a password is required"; exit 0 ;;
esac
if [ $v = 1 ]; then printf '== packages ==\nbash amd64 5.2\n== pip versions ==\n'
else printf '== packages ==\nbash amd64\n== pip ==\n'; fi
"#;

struct Stub {
    _tmp: tempfile::TempDir,
    bin: PathBuf,
    calls: PathBuf,
    out: PathBuf,
}

fn stub() -> Stub {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    let calls = tmp.path().join("calls");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&calls).unwrap();
    let ssh = bin.join("ssh");
    write_exe(&ssh, STUB);
    let out = tmp.path().join("captures").join("one");
    Stub {
        _tmp: tmp,
        bin,
        calls,
        out,
    }
}

/// Writes the program `text` to `p` with mode 755 through a child `sh`, so
/// this process never holds the file open for writing. A file that is open
/// for writing anywhere cannot be run, and a sibling test thread that starts
/// a child while it is open hands the child a copy that blocks the run.
fn write_exe(p: &Path, text: &str) {
    use std::io::Write;
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod 755 \"$1\"")
        .arg("sh")
        .arg(p)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("write_exe: {}: starting sh: {e}", p.display()));
    let sent = child
        .stdin
        .take()
        .expect("write_exe: stdin is piped")
        .write_all(text.as_bytes());
    let status = child.wait().unwrap();
    assert!(
        status.success() && sent.is_ok(),
        "write_exe: {}: the child sh failed ({status}; writing the text: {sent:?})",
        p.display()
    );
}

impl Stub {
    /// `tp capture <args> --out <out>` with the stub first on PATH.
    fn run(&self, mode: &str, args: &[&str]) -> std::process::Output {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::cargo_bin("tp")
            .unwrap()
            .arg("capture")
            .args(args)
            .arg("--out")
            .arg(&self.out)
            .env("PATH", path)
            .env("STUB_DIR", &self.calls)
            .env("STUB_MODE", mode)
            .output()
            .unwrap()
    }

    /// The argv of each ssh call, in order.
    fn calls(&self) -> Vec<Vec<String>> {
        (0..)
            .map(|n| self.calls.join(format!("args.{n}")))
            .take_while(|p| p.exists())
            .map(|p| {
                std::fs::read_to_string(p)
                    .unwrap()
                    .lines()
                    .map(str::to_string)
                    .collect()
            })
            .collect()
    }

    fn stdin(&self, n: usize) -> Vec<u8> {
        std::fs::read(self.calls.join(format!("stdin.{n}"))).unwrap()
    }

    /// The names in the capture directory; empty when it does not exist.
    fn written(&self) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(&self.out) else {
            return Vec::new();
        };
        let mut v: Vec<String> = rd
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn stderr(o: &std::process::Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

// ---- the script ----

#[test]
fn the_embedded_script_is_the_harness_copy_byte_for_byte() {
    // Goes when the copy under scripts/harness/ goes.
    let harness = include_bytes!("../../../scripts/harness/image-state.sh");
    assert_eq!(IMAGE_STATE_SH.as_bytes(), &harness[..]);
}

// ---- the ssh it runs and the files it writes ----

#[test]
fn a_capture_runs_ssh_twice_and_writes_the_two_files() {
    let s = stub();
    let o = s.run(
        "ok",
        &[
            "--host",
            "admin@target.example",
            "--ssh-option",
            "StrictHostKeyChecking=no",
            "--ssh-option",
            "ProxyCommand=nc -x proxy.example:1080 %h %p",
            "--users",
            "alice,bob",
            "--side",
            "telepatch",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let calls = s.calls();
    let head = [
        "-T",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "ProxyCommand=nc -x proxy.example:1080 %h %p",
        "admin@target.example",
    ];
    let with = |cmd: &str| {
        let mut v = strings(&head);
        v.push(cmd.to_string());
        v
    };
    assert_eq!(
        calls,
        vec![
            with("sudo -n sh -s -- --users alice,bob"),
            with("sudo -n sh -s -- --versions"),
        ]
    );
    assert_eq!(s.stdin(0), IMAGE_STATE_SH.as_bytes());
    assert_eq!(s.stdin(1), IMAGE_STATE_SH.as_bytes());
    assert_eq!(
        s.written(),
        strings(&["telepatch.state", "telepatch.versions"])
    );
    assert_eq!(
        std::fs::read_to_string(s.out.join("telepatch.state")).unwrap(),
        STATE
    );
    assert_eq!(
        std::fs::read_to_string(s.out.join("telepatch.versions")).unwrap(),
        VERSIONS
    );
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("telepatch.state (3 lines)"), "{stdout}");
    assert!(stdout.contains("telepatch.versions (3 lines)"), "{stdout}");
}

#[test]
fn without_users_the_state_capture_has_no_arguments() {
    let s = stub();
    let o = s.run("ok", &["--host", "target.example", "--side", "ansible"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        s.calls(),
        vec![
            strings(&["-T", "target.example", "sudo -n sh -s --"]),
            strings(&["-T", "target.example", "sudo -n sh -s -- --versions"]),
        ]
    );
    assert_eq!(s.written(), strings(&["ansible.state", "ansible.versions"]));
}

#[test]
fn a_failed_ssh_exits_1_and_writes_nothing() {
    let s = stub();
    let o = s.run("fail", &["--host", "target.example", "--side", "ansible"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("Connection refused"), "{}", stderr(&o));
    assert_eq!(s.calls().len(), 1);
    assert_eq!(s.written(), Vec::<String>::new());
}

#[test]
fn a_failed_versions_capture_writes_no_state_either() {
    let s = stub();
    let o = s.run(
        "fail-versions",
        &["--host", "target.example", "--side", "ansible"],
    );
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert_eq!(s.calls().len(), 2);
    assert_eq!(s.written(), Vec::<String>::new());
}

#[test]
fn a_failed_capture_leaves_an_earlier_capture_as_it_was() {
    let s = stub();
    std::fs::create_dir_all(&s.out).unwrap();
    std::fs::write(s.out.join("ansible.state"), "earlier\n").unwrap();
    let o = s.run("junk", &["--host", "target.example", "--side", "ansible"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert_eq!(s.written(), strings(&["ansible.state"]));
    assert_eq!(
        std::fs::read_to_string(s.out.join("ansible.state")).unwrap(),
        "earlier\n"
    );
}

#[test]
fn output_without_a_packages_line_exits_1_and_writes_nothing() {
    let s = stub();
    let o = s.run("junk", &["--host", "target.example", "--side", "telepatch"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("== packages =="), "{}", stderr(&o));
    assert_eq!(s.written(), Vec::<String>::new());
}

#[test]
fn an_ssh_option_that_is_not_key_value_exits_2_before_ssh() {
    for bad in ["StrictHostKeyChecking no", "=no", "Strict-Host=no"] {
        let s = stub();
        let o = s.run(
            "ok",
            &[
                "--host",
                "target.example",
                "--ssh-option",
                bad,
                "--side",
                "ansible",
            ],
        );
        assert_eq!(o.status.code(), Some(2), "{bad}: {}", stderr(&o));
        assert!(stderr(&o).contains("Key=Value"), "{bad}: {}", stderr(&o));
        assert!(s.calls().is_empty(), "{bad}");
        assert_eq!(s.written(), Vec::<String>::new(), "{bad}");
    }
}

#[test]
fn a_user_name_that_is_not_a_plain_word_exits_2_before_ssh() {
    for bad in ["al ice", "a;b", "$(x)", "-x", "a,,b"] {
        let s = stub();
        let o = s.run(
            "ok",
            &[
                "--host",
                "target.example",
                "--users",
                bad,
                "--side",
                "ansible",
            ],
        );
        assert_eq!(o.status.code(), Some(2), "{bad}: {}", stderr(&o));
        assert!(s.calls().is_empty(), "{bad}");
    }
}

#[test]
fn a_destination_that_is_an_option_exits_2_before_ssh() {
    let s = stub();
    let o = s.run("ok", &["--host=-oProxyCommand=x", "--side", "ansible"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(s.calls().is_empty());
}

#[test]
fn a_side_that_is_neither_exits_2() {
    let s = stub();
    let o = s.run("ok", &["--host", "target.example", "--side", "other"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(s.calls().is_empty());
}

// ---- the library ----

fn request(out: &Path) -> CaptureRequest {
    CaptureRequest {
        host: "target.example".to_string(),
        ssh_options: vec!["Port=2222".to_string()],
        users: vec!["alice".to_string()],
        side: Side::Ansible,
        out: out.to_path_buf(),
    }
}

#[test]
fn the_argv_is_minus_t_the_options_the_destination_and_the_command() {
    let r = request(Path::new("out"));
    assert_eq!(
        ssh_argv(&r, &strings(&["--versions"])),
        strings(&[
            "-T",
            "-o",
            "Port=2222",
            "target.example",
            "sudo -n sh -s -- --versions"
        ])
    );
}

#[test]
fn a_refused_request_is_a_usage_error_of_exit_2() {
    let mut r = request(Path::new("out"));
    r.ssh_options = vec!["Port".to_string()];
    let e = capture(&r).unwrap_err();
    assert!(matches!(e, CaptureError::Usage(_)), "{e:?}");
    assert_eq!(e.exit_code(), 2);
}

#[test]
fn request_and_report_convert_to_and_from_json() {
    let r = request(Path::new("out"));
    let json = serde_json::to_string(&r).unwrap();
    assert_eq!(serde_json::from_str::<CaptureRequest>(&json).unwrap(), r);
    let j = r#"{"host":"h","side":"telepatch","out":"o"}"#;
    let parsed: CaptureRequest = serde_json::from_str(j).unwrap();
    assert_eq!(parsed.side, Side::Telepatch);
    assert!(parsed.ssh_options.is_empty() && parsed.users.is_empty());
    let report = CaptureReport {
        side: Side::Ansible,
        state: PathBuf::from("o/ansible.state"),
        state_lines: 3,
        versions: PathBuf::from("o/ansible.versions"),
        versions_lines: 2,
    };
    assert_eq!(
        serde_json::from_str::<CaptureReport>(&report.to_json()).unwrap(),
        report
    );
}

// ---- the script's single-file sections on a fake root ----

/// The embedded script run as on a target, `sh -s -- --only` with the script
/// on stdin, the root and the sshd set for that child only.
fn only(root: &Path, sshd: &Path) -> String {
    use std::io::Write as _;
    let mut child = std::process::Command::new("sh")
        .args(["-s", "--", "--only"])
        .env("IMAGE_STATE_ROOT", root)
        .env("SSHD", sshd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(IMAGE_STATE_SH.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let mut s = String::from_utf8(out.stdout).unwrap();
    s.push_str(&String::from_utf8(out.stderr).unwrap());
    s
}

fn sha256(p: &Path) -> String {
    let out = std::process::Command::new("sha256sum")
        .arg(p)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

const SECTIONS: [&str; 7] = [
    "timezone",
    "sshd",
    "sudoers",
    "units",
    "grub",
    "groups",
    "profile.d",
];

#[test]
fn the_script_prints_its_seven_sections_in_order_each_sorted() {
    let t = tempfile::tempdir().unwrap();
    let fr = t.path().join("fake-root");
    let etc = fr.join("etc");
    for d in [
        "etc/systemd/system/b.service.d",
        "etc/systemd/system/a.service.d",
        "etc/profile.d",
        "boot/grub",
    ] {
        std::fs::create_dir_all(fr.join(d)).unwrap();
    }
    std::os::unix::fs::symlink(
        "/usr/share/zoneinfo/America/Los_Angeles",
        etc.join("localtime"),
    )
    .unwrap();
    let sshd = t.path().join("sshd-stub");
    write_exe(
        &sshd,
        "#!/bin/sh\nprintf '%s\\n' 'port 22' 'permitrootlogin yes' 'passwordauthentication no' 'pubkeyauthentication yes'\n",
    );
    std::fs::write(
        etc.join("sudoers"),
        "Defaults\tenv_reset\nDefaults\tsecure_path=\"/usr/local/sbin:/usr/bin\"\n@includedir /etc/sudoers.d\nroot ALL=(ALL) ALL\n",
    )
    .unwrap();
    let u2 = etc.join("systemd/system/b.service.d/override.conf");
    let u1 = etc.join("systemd/system/a.service.d/x.conf");
    std::fs::write(&u2, "[Service]\nExecStart=\n").unwrap();
    std::fs::write(&u1, "[Unit]\n").unwrap();
    std::fs::write(
        fr.join("boot/grub/grub.cfg"),
        "menuentry \"Ubuntu\" {\n\tlinux\t/boot/vmlinuz-6.8.0 root=UUID=1234 ro quiet reboot=efi console=tty1\n}\nmenuentry \"Recovery\" {\n\tlinux\t/boot/vmlinuz-6.8.0 root=UUID=1234 ro recovery nomodeset\n}\n# linux is not a line\n",
    )
    .unwrap();
    std::fs::write(
        etc.join("group"),
        "root:x:0:\nkvm:x:36:zed,bot\nlibvirt:x:100:\n",
    )
    .unwrap();
    let cuda = etc.join("profile.d/cuda.sh");
    std::fs::write(&cuda, "export CUDA_HOME=/x\n").unwrap();

    let got = only(&fr, &sshd);
    let want = [
        "== timezone ==".to_string(),
        "/usr/share/zoneinfo/America/Los_Angeles".to_string(),
        "== sshd ==".to_string(),
        "passwordauthentication no".to_string(),
        "permitrootlogin yes".to_string(),
        "== sudoers ==".to_string(),
        "@includedir /etc/sudoers.d".to_string(),
        "Defaults\tsecure_path=\"/usr/local/sbin:/usr/bin\"".to_string(),
        "== units ==".to_string(),
        format!("/etc/systemd/system/a.service.d/x.conf {}", sha256(&u1)),
        format!(
            "/etc/systemd/system/b.service.d/override.conf {}",
            sha256(&u2)
        ),
        "== grub ==".to_string(),
        "arg console=tty1".to_string(),
        "arg nomodeset".to_string(),
        "arg quiet".to_string(),
        "arg reboot=efi".to_string(),
        "arg recovery".to_string(),
        "arg ro".to_string(),
        "== groups ==".to_string(),
        "docker (no group)".to_string(),
        "kvm: bot zed".to_string(),
        "libvirt: ".to_string(),
        "== profile.d ==".to_string(),
        format!("cuda.sh {}", sha256(&cuda)),
    ]
    .map(|l| l + "\n")
    .concat();
    assert_eq!(got, want);

    // The headers are the seven, in order, and each body is in C order.
    let headers: Vec<&str> = got.lines().filter(|l| l.starts_with("== ")).collect();
    let wanted: Vec<String> = SECTIONS.iter().map(|s| format!("== {s} ==")).collect();
    assert_eq!(headers, wanted);
    let mut body: Vec<&str> = Vec::new();
    for line in got.lines().chain(["== end =="]) {
        if line.starts_with("== ") {
            let mut sorted = body.clone();
            sorted.sort_unstable();
            assert_eq!(body, sorted, "a section before {line:?} is not in C order");
            body.clear();
        } else {
            body.push(line);
        }
    }
}

#[test]
fn on_an_empty_root_every_section_has_a_header_and_a_stated_body() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("empty-root");
    std::fs::create_dir_all(&root).unwrap();
    let got = only(&root, &t.path().join("no-such-sshd"));
    let want = "== timezone ==\n(none)\n== sshd ==\n(none)\n== sudoers ==\n(none)\n== units ==\n(none)\n\
                == grub ==\n(none)\n== groups ==\ndocker (no group)\nkvm (no group)\nlibvirt (no group)\n\
                == profile.d ==\n(none)\n";
    assert_eq!(got, want);
}
