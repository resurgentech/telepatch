//! The libvirt example provider, `machine-provider.libvirt.example`, proven
//! against stub programs: `virsh`, `virt-install`, `curl`, `ssh` and
//! `ssh-keygen` first on PATH (`support::libvirt_stubs`), and the cache
//! directory in a temporary one. No VM is made and nothing is downloaded.
//! The stub `virsh` keeps what libvirt holds in files between calls, and
//! starts with VMs and volumes that are not the example's: every test checks
//! that they are left as they were.

mod support;

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use support::{CHILD_DIR, ChildTest, FOREIGN_VMS, FOREIGN_VOLS, calls, libvirt_stubs};
use telepatch_harness::{Cleanup, Machine, Providers};

/// What every VM and volume the example makes starts with.
const PREFIX: &str = "telepatch-test-";
const IMAGE: &str = "noble-server-cloudimg-amd64.img";
/// The image as a volume of the pool.
const IMAGE_VOL: &str = "telepatch-test-noble-server-cloudimg-amd64.img";
/// What the stub `curl` serves as the image.
const STAND_IN: &str = "a stand-in for the image\n";
const URL: &str = "https://cloud-images.ubuntu.com/noble/current";
const STUBS: [&str; 7] = [
    "virsh",
    "virt-install",
    "curl",
    "ssh",
    "ssh-keygen",
    "uname",
    "xorrisofs",
];

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("machine-provider.libvirt.example")
}

/// A test's directory: the stubs and what their libvirt holds in `bin/`,
/// `cache/` for `XDG_CACHE_HOME`, and `out/` for a call's `--out`.
struct Lab {
    dir: PathBuf,
    _tmp: Option<tempfile::TempDir>,
}

impl Lab {
    fn new() -> Lab {
        let tmp = tempfile::tempdir().unwrap();
        let lab = Lab {
            dir: tmp.path().to_path_buf(),
            _tmp: Some(tmp),
        };
        libvirt_stubs(&lab.bin());
        lab
    }

    /// The directory a parent test made, in its child.
    fn at(dir: PathBuf) -> Lab {
        Lab { dir, _tmp: None }
    }

    fn bin(&self) -> PathBuf {
        self.dir.join("bin")
    }

    fn xdg(&self) -> PathBuf {
        self.dir.join("cache")
    }

    /// The example's own directory under the cache directory.
    fn cache(&self) -> PathBuf {
        self.xdg().join("telepatch-machine-provider")
    }

    fn out(&self) -> String {
        self.dir.join("out").display().to_string()
    }

    fn calls(&self, tool: &str) -> Vec<String> {
        calls(&self.bin().join(tool))
    }

    /// The stubs that were called at all.
    fn called(&self) -> Vec<&'static str> {
        STUBS
            .into_iter()
            .filter(|t| !self.calls(t).is_empty())
            .collect()
    }

    fn set(&self, file: &str, text: &str) {
        std::fs::write(self.bin().join(file), text).unwrap();
    }

    /// The VMs the stub libvirt holds, each with its state, sorted.
    fn vms(&self) -> Vec<(String, String)> {
        let dir = self.bin().join("vms");
        names(&dir)
            .into_iter()
            .map(|n| {
                let state = std::fs::read_to_string(dir.join(&n)).unwrap();
                (n, state.trim().to_string())
            })
            .collect()
    }

    /// The volumes of the stub libvirt's pool, sorted.
    fn vols(&self) -> Vec<String> {
        names(&self.bin().join("vols"))
    }

    /// Panics unless the stub libvirt holds the VMs and volumes it started
    /// with, each as it was, and `extra_vols` beside them.
    fn assert_only_foreign_and(&self, extra_vols: &[&str]) {
        assert_eq!(self.vms(), foreign_vms());
        assert_eq!(
            self.vols(),
            sorted(&[&FOREIGN_VOLS[..], extra_vols].concat())
        );
        for vol in FOREIGN_VOLS {
            assert_eq!(
                std::fs::read_to_string(self.bin().join("vols").join(vol)).unwrap(),
                "not the example's\n",
                "{vol}"
            );
        }
    }

    /// Runs the example with `args` and a PATH of the stubs, then this
    /// process's own.
    fn run(&self, args: &[&str]) -> Output {
        let mut paths = vec![self.bin()];
        if let Some(p) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&p));
        }
        self.run_on(std::env::join_paths(paths).unwrap(), args)
    }

    /// Runs the example with `args` and `path` as its whole PATH.
    fn run_on(&self, path: OsString, args: &[&str]) -> Output {
        Command::new(example())
            .args(args)
            .env("PATH", path)
            .env("XDG_CACHE_HOME", self.xdg())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// A PATH of one directory, `<dir>/<name>`: links to the stubs, and to
    /// the real `sha256sum`, `awk` and `cat` that `check` and the stubs
    /// call, all but `without`.
    fn path_without(&self, name: &str, without: &[&str]) -> OsString {
        let dir = self.dir.join(name);
        std::fs::create_dir(&dir).unwrap();
        for tool in STUBS {
            if !without.contains(&tool) {
                std::os::unix::fs::symlink(self.bin().join(tool), dir.join(tool)).unwrap();
            }
        }
        for tool in ["sha256sum", "awk", "cat"] {
            if !without.contains(&tool) {
                std::os::unix::fs::symlink(real(tool), dir.join(tool)).unwrap();
            }
        }
        dir.into_os_string()
    }
}

/// The file names in `dir`, sorted; none when it is not there.
fn names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn sorted(names: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    names.sort();
    names
}

fn foreign_vms() -> Vec<(String, String)> {
    let mut vms: Vec<(String, String)> = FOREIGN_VMS
        .iter()
        .zip(["running", "running", "shut off"])
        .map(|(n, s)| (n.to_string(), s.to_string()))
        .collect();
    vms.sort();
    vms
}

/// Where `tool` is on this process's PATH.
fn real(tool: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|p| p.join(tool))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("no {tool} on PATH"))
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// The one line a refused or failed call wrote: it failed, printed nothing
/// on stdout and exactly one line on stderr, the example's own.
fn the_one_line(o: &Output) -> String {
    let e = stderr(o);
    assert!(!o.status.success(), "it did not fail: {o:?}");
    assert!(o.stdout.is_empty(), "{o:?}");
    assert_eq!(e.lines().count(), 1, "not one line: {e:?}");
    assert!(e.starts_with("machine-provider: "), "{e:?}");
    e.trim_end().to_string()
}

/// A logged `virsh` call with these words after the connection.
fn virsh(words: &[&str]) -> String {
    let words: String = words.iter().map(|w| format!("[{w}]")).collect();
    format!("[--quiet][--connect][qemu:///system]{words}")
}

/// A logged call's arguments.
fn args(call: &str) -> Vec<&str> {
    match call.strip_prefix('[').and_then(|c| c.strip_suffix(']')) {
        Some(inner) => inner.split("][").collect(),
        None => Vec::new(),
    }
}

/// The VM and volume names a logged `virsh` call names. Every call the
/// example makes has one of these shapes: on the system connection, with the
/// network and the pool `default` and nothing else of libvirt's by name. A
/// call of another shape panics, so a new call has to be added here, with
/// where its names are.
fn virsh_names(call: &str) -> Vec<String> {
    let a = args(call);
    assert!(a.len() > 3, "{call}");
    assert_eq!(a[..3], ["--quiet", "--connect", "qemu:///system"], "{call}");
    let names: Vec<&str> = match &a[3..] {
        ["uri"]
        | ["list", "--name"]
        | ["list", "--all", "--name"]
        | ["net-list"]
        | ["pool-list"]
        | ["vol-list", "default"] => vec![],
        ["destroy", vm] | ["undefine", vm, "--nvram"] | ["domifaddr", vm] => vec![*vm],
        ["vol-create-as", "default", vol, _, "--format", "qcow2"] => vec![*vol],
        [
            "vol-create-as",
            "default",
            vol,
            _,
            "--format",
            "qcow2",
            "--backing-vol",
            backing,
            "--backing-vol-format",
            "qcow2",
        ] => vec![*vol, *backing],
        ["vol-upload", "--pool", "default", vol, _] | ["vol-delete", "--pool", "default", vol] => {
            vec![*vol]
        }
        other => panic!("a virsh call this test does not know: {other:?}"),
    };
    names.into_iter().map(str::to_string).collect()
}

/// The VM and volume names a logged `virt-install` call names: none for
/// `--version`, else the `--name` and the volume of its one `--disk`. It
/// must be on the system connection and the network `default`.
fn virt_install_names(call: &str) -> Vec<String> {
    let a = args(call);
    if a == ["--version"] {
        return Vec::new();
    }
    let after = |flag: &str| -> Vec<&str> {
        a.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1])
            .collect()
    };
    assert_eq!(after("--connect"), ["qemu:///system"], "{call}");
    assert_eq!(
        after("--network"),
        ["network=default,model=virtio"],
        "{call}"
    );
    let (name, disk) = (after("--name"), after("--disk"));
    assert_eq!((name.len(), disk.len()), (1, 1), "{call}");
    let vol = disk[0]
        .strip_prefix("vol=default/")
        .and_then(|d| d.strip_suffix(",bus=virtio"))
        .unwrap_or_else(|| panic!("a --disk that is not a volume of the pool default: {call}"));
    vec![name[0].to_string(), vol.to_string()]
}

/// Panics unless every VM or volume any `virsh` or `virt-install` call so
/// far named starts with the prefix, so that none is one the example did
/// not make. The names found.
fn assert_every_name_is_prefixed(lab: &Lab) -> Vec<String> {
    let mut found = Vec::new();
    for call in lab.calls("virsh") {
        found.extend(virsh_names(&call));
    }
    for call in lab.calls("virt-install") {
        found.extend(virt_install_names(&call));
    }
    for name in &found {
        assert!(name.starts_with(PREFIX), "{name} has no prefix");
        assert!(!FOREIGN_VMS.contains(&name.as_str()), "{name}");
        assert!(!FOREIGN_VOLS.contains(&name.as_str()), "{name}");
    }
    found
}

fn child_dir() -> Option<PathBuf> {
    std::env::var_os(CHILD_DIR).map(PathBuf::from)
}

/// Run by `two_tests_get_a_fresh_vm_each_and_one_download` as a child
/// process whose PATH starts with the stubs and whose `XDG_CACHE_HOME` is
/// the test's: the provider's calls inherit both.
#[test]
#[ignore = "a child process of two_tests_get_a_fresh_vm_each_and_one_download"]
fn child_two_vms() {
    let Some(d) = child_dir() else {
        return;
    };
    let lab = Lab::at(d);
    let cache = lab.cache().display().to_string();
    let providers = Providers::resolve(&lab.dir, Some(example().as_os_str()), None);
    let mp = providers.machine();
    let out = lab.dir.join("out");

    // check passes, and writes nothing
    mp.check(&out).unwrap();
    assert_eq!(
        std::fs::read_to_string(out.join("provider.log")).unwrap(),
        ""
    );
    assert_eq!(
        lab.calls("virsh"),
        vec![virsh(&["uri"]), virsh(&["net-list"]), virsh(&["pool-list"]),]
    );
    assert_eq!(lab.calls("virt-install"), vec!["[--version]"]);

    // two machines, both answers accepted
    let c = Cleanup::new();
    let a = c.machine_up(&mp, "case-a", 2, None, &out).unwrap();
    let b = c.machine_up(&mp, "case-b", 3, Some(20), &out).unwrap();
    let options = vec![
        format!("IdentityFile={cache}/id_ed25519"),
        "IdentitiesOnly=yes".to_string(),
        "StrictHostKeyChecking=no".to_string(),
        "UserKnownHostsFile=/dev/null".to_string(),
    ];
    assert_eq!(a.dest(), "ubuntu@192.0.2.11");
    assert_eq!(a.ssh_options(), options);
    assert_eq!(b.dest(), "ubuntu@192.0.2.12");
    assert_eq!(b.ssh_options(), options);

    // one download for the two, checked against the list, and one key
    assert_eq!(
        lab.calls("curl"),
        vec![
            format!("[-fsSL][-o][{cache}/SHA256SUMS][{URL}/SHA256SUMS]"),
            format!("[-fsSL][-o][{cache}/{IMAGE}][{URL}/{IMAGE}]"),
        ]
    );
    assert_eq!(
        lab.calls("ssh-keygen"),
        vec![format!(
            "[-q][-t][ed25519][-N][][-C][telepatch-test-key][-f][{cache}/id_ed25519]"
        )]
    );
    assert_eq!(
        names(&lab.cache()),
        sorted(&[
            "SHA256SUMS",
            IMAGE,
            "id_ed25519",
            "id_ed25519.pub",
            "user-data"
        ])
    );

    // each VM by its name, memory and disk
    let vm = |name: &str, mib: u32| {
        format!(
            "[--connect][qemu:///system][--name][{name}][--memory][{mib}][--vcpus][2][--import]\
             [--disk][vol=default/{name},bus=virtio][--network][network=default,model=virtio]\
             [--os-variant][generic][--graphics][none][--noautoconsole]\
             [--cloud-init][user-data={cache}/user-data]"
        )
    };
    assert_eq!(
        lab.calls("virt-install")[1..],
        [
            vm("telepatch-test-case-a", 2048),
            vm("telepatch-test-case-b", 3072)
        ]
    );
    let disk = |name: &str, size: &str| {
        virsh(&[
            "vol-create-as",
            "default",
            name,
            size,
            "--format",
            "qcow2",
            "--backing-vol",
            IMAGE_VOL,
            "--backing-vol-format",
            "qcow2",
        ])
    };
    let image_file = format!("{cache}/{IMAGE}");
    assert_eq!(
        lab.calls("virsh")[3..],
        [
            // up case-a: the image goes into the pool, once
            virsh(&["list", "--all", "--name"]),
            virsh(&["vol-list", "default"]),
            virsh(&[
                "vol-create-as",
                "default",
                IMAGE_VOL,
                &STAND_IN.len().to_string(),
                "--format",
                "qcow2"
            ]),
            virsh(&["vol-upload", "--pool", "default", IMAGE_VOL, &image_file]),
            disk("telepatch-test-case-a", "10GiB"),
            virsh(&["domifaddr", "telepatch-test-case-a"]),
            // up case-b
            virsh(&["list", "--all", "--name"]),
            virsh(&["vol-list", "default"]),
            disk("telepatch-test-case-b", "20GiB"),
            virsh(&["domifaddr", "telepatch-test-case-b"]),
        ]
    );

    // cloud-init gives the login the key and refreshes the package lists
    for name in ["telepatch-test-case-a", "telepatch-test-case-b"] {
        assert_eq!(
            std::fs::read_to_string(lab.bin().join(format!("user-data.{name}"))).unwrap(),
            "#cloud-config\nssh_authorized_keys:\n  - ssh-ed25519 \
             AAAAC3NzaC1lZDI1NTE5AAAAIStandIn telepatch-test-key\npackage_update: true\n"
        );
    }

    // it waited for ssh and for cloud-init on each, asking nothing
    let ssh = lab.calls("ssh");
    assert_eq!(ssh.len(), 4, "{ssh:?}");
    for (i, addr) in ["192.0.2.11", "192.0.2.12"].into_iter().enumerate() {
        let to = format!(
            "[-i][{cache}/id_ed25519][-o][IdentitiesOnly=yes][-o][StrictHostKeyChecking=no]\
             [-o][UserKnownHostsFile=/dev/null][-o][BatchMode=yes][-o][ConnectTimeout=5]\
             [ubuntu@{addr}]"
        );
        assert_eq!(ssh[2 * i], format!("{to}[true]"));
        assert_eq!(
            ssh[2 * i + 1],
            format!("{to}[timeout 10 cloud-init status --wait >/dev/null 2>&1]")
        );
    }

    // both are running beside the VMs and volumes that were there
    let mut vms = foreign_vms();
    vms.push(("telepatch-test-case-a".to_string(), "running".to_string()));
    vms.push(("telepatch-test-case-b".to_string(), "running".to_string()));
    vms.sort();
    assert_eq!(lab.vms(), vms);
    assert_eq!(
        std::fs::read_to_string(lab.bin().join("vols").join(IMAGE_VOL)).unwrap(),
        STAND_IN
    );
    let before_down = lab.calls("virsh").len();

    // down removes each VM with its disk, and nothing else: not the image
    c.release("case-a").unwrap();
    c.release("case-b").unwrap();
    assert!(c.recorded().is_empty());
    let down = |name: &str| {
        vec![
            virsh(&["uri"]),
            virsh(&["list", "--name"]),
            virsh(&["destroy", name]),
            virsh(&["list", "--all", "--name"]),
            virsh(&["undefine", name, "--nvram"]),
            virsh(&["vol-list", "default"]),
            virsh(&["vol-delete", "--pool", "default", name]),
        ]
    };
    assert_eq!(
        lab.calls("virsh")[before_down..],
        [down("telepatch-test-case-a"), down("telepatch-test-case-b")].concat()
    );
    lab.assert_only_foreign_and(&[IMAGE_VOL]);
    assert!(lab.cache().join(IMAGE).is_file());

    // no call named a VM or a volume that is not the example's
    let mut named = assert_every_name_is_prefixed(&lab);
    named.sort();
    named.dedup();
    assert_eq!(
        named,
        sorted(&["telepatch-test-case-a", "telepatch-test-case-b", IMAGE_VOL])
    );

    // what the tools printed went to provider.log, not into the answers
    assert!(lab.calls("xorrisofs").is_empty());
    let log = std::fs::read_to_string(out.join("provider.log")).unwrap();
    for said in [
        "Starting install...",
        "Vol telepatch-test-case-a created",
        "Domain 'telepatch-test-case-b' destroyed",
    ] {
        assert!(log.contains(said), "{said:?} is not in:\n{log}");
    }
    // but not what cloud-init printed on the VM while the wait asked
    for noise in ["status: running", "Traceback", "/dev/console"] {
        assert!(!log.contains(noise), "{noise:?} is in:\n{log}");
    }
}

#[test]
fn two_tests_get_a_fresh_vm_each_and_one_download() {
    let lab = Lab::new();
    let xdg = lab.xdg();
    let mut ch = ChildTest::start(
        &lab.dir,
        "child_two_vms",
        &[
            (CHILD_DIR, lab.dir.as_os_str()),
            ("XDG_CACHE_HOME", xdg.as_os_str()),
        ],
        Some(&lab.bin()),
    );
    let st = ch.wait("the child test to finish");
    let out = ch.output();
    assert!(st.success(), "child_two_vms failed in the child:\n{out}");
    assert!(
        out.contains("1 passed"),
        "child_two_vms did not run:\n{out}"
    );
}

#[test]
fn up_prints_the_answer_and_nothing_else_on_stdout() {
    let lab = Lab::new();
    let out = lab.out();
    let o = lab.run(&["up", "--name", "case-a", "--memory-gib", "1", "--out", &out]);
    assert!(o.status.success(), "{o:?}");
    let m: Machine = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(m.dest(), "ubuntu@192.0.2.11");
    assert!(stderr(&o).contains("Starting install..."), "{o:?}");
    // nothing is written outside the cache directory and libvirt
    assert_eq!(names(&lab.dir), sorted(&["bin", "cache"]));
    assert_every_name_is_prefixed(&lab);
}

#[test]
fn a_wrong_checksum_removes_the_download_and_makes_no_vm() {
    let lab = Lab::new();
    lab.set("wrong-sum", "");
    let out = lab.out();
    let up = ["up", "--name", "case-a", "--memory-gib", "2", "--out", &out];
    let o = lab.run(&up);
    assert!(!o.status.success(), "{o:?}");
    assert!(o.stdout.is_empty(), "{o:?}");
    let e = stderr(&o);
    let last = e.lines().last().unwrap_or_default();
    assert!(last.contains(IMAGE) && last.contains("SHA256SUMS"), "{e}");
    assert_eq!(lab.calls("curl").len(), 2);
    assert_eq!(
        names(&lab.cache()),
        sorted(&["id_ed25519", "id_ed25519.pub"])
    );
    assert!(lab.calls("virt-install").is_empty());
    assert_eq!(
        lab.calls("virsh"),
        vec![
            virsh(&["list", "--all", "--name"]),
            virsh(&["vol-list", "default"])
        ]
    );
    lab.assert_only_foreign_and(&[]);

    // with a list that matches, the next up downloads again and makes the VM
    std::fs::remove_file(lab.bin().join("wrong-sum")).unwrap();
    let o = lab.run(&up);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(lab.calls("curl").len(), 4);
    assert_eq!(lab.calls("virt-install").len(), 1);
    assert_every_name_is_prefixed(&lab);
}

#[test]
fn up_refuses_a_name_libvirt_already_has() {
    let lab = Lab::new();
    lab.set("vms/telepatch-test-case-a", "shut off\n");
    let out = lab.out();
    let o = lab.run(&["up", "--name", "case-a", "--memory-gib", "2", "--out", &out]);
    let line = the_one_line(&o);
    assert!(line.contains("telepatch-test-case-a exists"), "{line}");
    assert_eq!(lab.called(), vec!["virsh"]);
    assert_eq!(
        lab.calls("virsh"),
        vec![virsh(&["list", "--all", "--name"])]
    );
    assert!(
        lab.vms()
            .contains(&("telepatch-test-case-a".to_string(), "shut off".to_string()))
    );
    assert!(!lab.xdg().exists());
}

#[test]
fn a_bad_name_is_refused_at_up_and_at_down_before_any_tool_is_called() {
    let lab = Lab::new();
    let out = lab.out();
    let out = out.as_str();
    // the stubs are the whole PATH: a tool that is not one of them would
    // fail to start and add a line
    let only_stubs = lab.bin().into_os_string();
    let bad = [
        "Case-a",
        "-a",
        "case_a",
        "case a",
        "",
        "case-a/..",
        "case-a;id",
        "c\u{e4}se",
        "a\nb",
        "*",
    ];
    for name in bad {
        for call in [
            vec!["up", "--name", name, "--memory-gib", "1", "--out", out],
            vec!["down", "--name", name],
        ] {
            let line = the_one_line(&lab.run_on(only_stubs.clone(), &call));
            assert!(line.contains("--name"), "{call:?}: {line}");
        }
    }
    // and so is no name at all
    for call in [vec!["up", "--memory-gib", "1", "--out", out], vec!["down"]] {
        let line = the_one_line(&lab.run_on(only_stubs.clone(), &call));
        assert!(line.contains("--name"), "{call:?}: {line}");
    }
    assert_eq!(lab.called(), Vec::<&str>::new());
    assert!(!lab.xdg().exists());
}

#[test]
fn a_call_or_a_flag_it_does_not_know_is_refused_before_any_tool_is_called() {
    let lab = Lab::new();
    let out = lab.out();
    let out = out.as_str();
    let only_stubs = lab.bin().into_os_string();
    for (call, names) in [
        (vec![], "unknown call"),
        (vec!["bogus"], "bogus"),
        (vec!["destroy", "--name", "case-a"], "destroy"),
        (
            vec![
                "up",
                "--name",
                "case-b",
                "--memory-gib",
                "1",
                "--force",
                "yes",
                "--out",
                out,
            ],
            "--force",
        ),
        (vec!["down", "--name", "case-b", "--all", "yes"], "--all"),
        (vec!["down", "--name"], "--name"),
        (vec!["check", "--verbose", "yes"], "--verbose"),
    ] {
        let line = the_one_line(&lab.run_on(only_stubs.clone(), &call));
        assert!(line.contains(names), "{call:?}: {line}");
    }
    assert_eq!(lab.called(), Vec::<&str>::new());
    assert!(!lab.xdg().exists());
}

#[test]
fn down_with_no_vm_of_the_name_exits_0_and_removes_nothing() {
    let lab = Lab::new();
    // a VM and a volume named case-a are there, without the prefix
    let o = lab.run(&["down", "--name", "case-a"]);
    assert!(o.status.success(), "{o:?}");
    assert!(o.stdout.is_empty(), "{o:?}");
    assert_eq!(
        lab.calls("virsh"),
        vec![
            virsh(&["uri"]),
            virsh(&["list", "--name"]),
            virsh(&["list", "--all", "--name"]),
            virsh(&["vol-list", "default"]),
        ]
    );
    assert_eq!(lab.called(), vec!["virsh"]);
    lab.assert_only_foreign_and(&[]);
}

#[test]
fn down_removes_what_an_up_that_failed_half_way_left() {
    // a disk and no VM
    let lab = Lab::new();
    lab.set("vols/telepatch-test-case-a", "capacity 10GiB\n");
    lab.set(&format!("vols/{IMAGE_VOL}"), STAND_IN);
    let o = lab.run(&["down", "--name", "case-a"]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        lab.calls("virsh")[3..],
        [
            virsh(&["vol-list", "default"]),
            virsh(&["vol-delete", "--pool", "default", "telepatch-test-case-a"]),
        ]
    );
    lab.assert_only_foreign_and(&[IMAGE_VOL]);

    // a VM that is defined and not running, with its disk
    let lab = Lab::new();
    lab.set("vms/telepatch-test-case-a", "shut off\n");
    lab.set("vols/telepatch-test-case-a", "capacity 10GiB\n");
    let o = lab.run(&["down", "--name", "case-a"]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        lab.calls("virsh"),
        vec![
            virsh(&["uri"]),
            virsh(&["list", "--name"]),
            virsh(&["list", "--all", "--name"]),
            virsh(&["undefine", "telepatch-test-case-a", "--nvram"]),
            virsh(&["vol-list", "default"]),
            virsh(&["vol-delete", "--pool", "default", "telepatch-test-case-a"]),
        ]
    );
    lab.assert_only_foreign_and(&[]);
    assert_every_name_is_prefixed(&lab);
}

#[test]
fn down_fails_when_libvirt_cannot_be_reached() {
    let lab = Lab::new();
    lab.set("vms/telepatch-test-case-a", "running\n");
    lab.set("virsh-refuses", "");
    let o = lab.run(&["down", "--name", "case-a"]);
    assert!(!o.status.success(), "{o:?}");
    assert_eq!(lab.calls("virsh"), vec![virsh(&["uri"])]);
}

#[test]
fn check_passes_and_prints_nothing_when_all_it_assumes_is_there() {
    let lab = Lab::new();
    let o = lab.run_on(lab.path_without("all", &[]), &["check"]);
    assert!(o.status.success(), "{o:?}");
    assert!(o.stdout.is_empty() && o.stderr.is_empty(), "{o:?}");
    // any one of the three programs that make the seed image will do
    let path = lab.path_without("mkisofs", &["xorrisofs"]);
    std::os::unix::fs::symlink(
        lab.bin().join("xorrisofs"),
        Path::new(&path).join("mkisofs"),
    )
    .unwrap();
    let o = lab.run_on(path, &["check"]);
    assert!(o.status.success(), "{o:?}");
    assert!(o.stdout.is_empty() && o.stderr.is_empty(), "{o:?}");
    // and a later virt-install than 3.0
    for version in ["3.0.0", "5.1.0", "10.0.0"] {
        lab.set("virt-install.version", &format!("{version}\n"));
        let o = lab.run(&["check"]);
        assert!(o.status.success(), "{version}: {o:?}");
    }
    assert!(!lab.xdg().exists());
}

#[test]
fn check_names_a_tool_that_is_missing() {
    let lab = Lab::new();
    for tool in [
        "virsh",
        "curl",
        "sha256sum",
        "ssh",
        "ssh-keygen",
        "virt-install",
    ] {
        let o = lab.run_on(lab.path_without(tool, &[tool]), &["check"]);
        assert_eq!(
            the_one_line(&o),
            format!("machine-provider: {tool} is not on PATH")
        );
    }
    let o = lab.run_on(lab.path_without("no-iso", &["xorrisofs"]), &["check"]);
    let line = the_one_line(&o);
    for tool in ["xorrisofs", "genisoimage", "mkisofs"] {
        assert!(line.contains(tool), "{line}");
    }
}

#[test]
fn check_names_a_virt_install_older_than_3_0() {
    let lab = Lab::new();
    for version in ["2.2.1", "1.5.1", "0.600.4"] {
        lab.set("virt-install.version", &format!("{version}\n"));
        let line = the_one_line(&lab.run(&["check"]));
        assert!(
            line.contains(&format!("virt-install {version}")) && line.contains("3.0"),
            "{line}"
        );
    }
}

#[test]
fn check_names_the_first_thing_that_is_missing() {
    for (file, text, names) in [
        ("machine", "aarch64\n", "x86_64"),
        ("virsh-refuses", "", "qemu:///system"),
        ("net-default", "inactive\n", "network default"),
        ("pool-default", "inactive\n", "storage pool default"),
    ] {
        let lab = Lab::new();
        lab.set(file, text);
        let line = the_one_line(&lab.run(&["check"]));
        assert!(line.contains(names), "{file}: {line}");
    }
    // the first: an old virt-install comes before a network that is down
    let lab = Lab::new();
    lab.set("virt-install.version", "2.2.1\n");
    lab.set("net-default", "inactive\n");
    let line = the_one_line(&lab.run(&["check"]));
    assert!(
        line.contains("virt-install") && !line.contains("network"),
        "{line}"
    );
    assert!(lab.calls("virsh").is_empty());
}

#[test]
fn the_example_is_a_short_sh_file_that_can_be_run_and_uses_no_sudo() {
    let ex = example();
    let mode = std::fs::metadata(&ex).unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "{mode:o}");
    let text = std::fs::read_to_string(&ex).unwrap();
    assert!(text.starts_with("#!/bin/sh\n"));
    let lines = text.lines().count();
    assert!(lines <= 125, "{lines} lines: it is meant to be read");
    for (i, line) in text.lines().enumerate() {
        let code = line.split(" # ").next().unwrap_or_default();
        if !line.trim_start().starts_with('#') {
            assert!(!code.contains("sudo"), "line {}: {line}", i + 1);
        }
    }
}

#[test]
fn up_tries_again_for_the_address_and_for_ssh_and_takes_a_first_boot_that_ended_with_warnings() {
    let lab = Lab::new();
    // no address at the first ask, no ssh at the first try, and cloud-init's
    // exit for "done, with warnings"
    lab.set("no-address-yet", "");
    lab.set("ssh-not-yet", "");
    lab.set("cloud-init-exit", "2\n");
    let out = lab.out();
    let o = lab.run(&["up", "--name", "case-b", "--memory-gib", "1", "--out", &out]);
    assert!(o.status.success(), "{o:?}");
    let m: Machine = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(m.dest(), "ubuntu@192.0.2.11");
    let asked = lab
        .calls("virsh")
        .iter()
        .filter(|c| c.contains("[domifaddr]"))
        .count();
    assert_eq!(asked, 2);
    let ssh = lab.calls("ssh");
    assert_eq!(ssh.len(), 3, "{ssh:?}");
    assert!(
        ssh[0].ends_with("[true]") && ssh[1].ends_with("[true]"),
        "{ssh:?}"
    );
    assert!(
        ssh[2].ends_with("[timeout 10 cloud-init status --wait >/dev/null 2>&1]"),
        "{ssh:?}"
    );
}

#[test]
fn up_refuses_a_memory_or_a_disk_it_cannot_use_before_any_tool_is_called() {
    let lab = Lab::new();
    let out = lab.out();
    let out = out.as_str();
    let only_stubs = lab.bin().into_os_string();
    for (call, names) in [
        (vec!["up", "--name", "case-b", "--out", out], "--memory-gib"),
        (
            vec![
                "up",
                "--name",
                "case-b",
                "--memory-gib",
                "two",
                "--out",
                out,
            ],
            "--memory-gib",
        ),
        (
            vec!["up", "--name", "case-b", "--memory-gib", "0", "--out", out],
            "--memory-gib",
        ),
        // the image does not fit a disk under 4 GiB
        (
            vec![
                "up",
                "--name",
                "case-b",
                "--memory-gib",
                "1",
                "--disk-gib",
                "3",
                "--out",
                out,
            ],
            "--disk-gib",
        ),
        (
            vec![
                "up",
                "--name",
                "case-b",
                "--memory-gib",
                "1",
                "--disk-gib",
                "big",
                "--out",
                out,
            ],
            "--disk-gib",
        ),
    ] {
        let line = the_one_line(&lab.run_on(only_stubs.clone(), &call));
        assert!(line.contains(names), "{call:?}: {line}");
    }
    assert_eq!(lab.called(), Vec::<&str>::new());
    assert!(!lab.xdg().exists());
}

#[test]
fn the_readme_and_the_note_tell_a_newcomer_about_the_libvirt_example() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
    for want in [
        "cp crates/telepatch-harness/machine-provider.libvirt.example tests/machine-provider",
        "`qemu:///system`",
        "under 1 GB",
        "each `up` is a fresh VM",
        "`boot-scratch`",
        "`virt-manager/boot`",
    ] {
        assert!(readme.contains(want), "the README lacks {want:?}");
    }
    let note = std::fs::read_to_string(root.join("docs/execution-model.html")).unwrap();
    let from = note.find(r#"id="harness""#).unwrap();
    let harness = &note[from..];
    let harness = &harness[..harness.find("</section>").unwrap()];
    for want in [
        "crates/telepatch-harness/machine-provider.example",
        "crates/telepatch-harness/docker-provider.example",
        "crates/telepatch-harness/machine-provider.libvirt.example",
        "<code>telepatch-test-&lt;name&gt;</code>",
        "https://cloud-images.ubuntu.com/noble/current/",
        "<code>qemu:///system</code>",
        "<code>boot-scratch</code>",
        "<code>virt-manager/boot</code>",
        "writes only in the cache directory and through libvirt",
        "is dropped",
    ] {
        assert!(harness.contains(want), "the note lacks {want:?}");
    }
    assert!(!harness.contains("Everything it makes in libvirt"));
    assert!(!readme.contains("Everything it makes in"));
    let example = std::fs::read_to_string(example()).unwrap();
    for want in ["boot-scratch", "virt-manager/boot"] {
        assert!(example.contains(want), "the example lacks {want:?}");
    }
    assert!(!example.contains("Everything it makes in libvirt"));
    let justfile = std::fs::read_to_string(root.join("justfile")).unwrap();
    assert!(justfile.contains("machine-provider.libvirt.example"));
}

#[test]
fn the_wait_for_first_boot_prints_nothing_of_its_own() {
    let lab = Lab::new();
    let out = lab.out();
    let o = lab.run(&["up", "--name", "case-b", "--memory-gib", "1", "--out", &out]);
    assert!(o.status.success(), "{o:?}");
    let m: Machine = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(m.dest(), "ubuntu@192.0.2.11");
    // the stub VM's cloud-init printed a status line and a traceback: neither
    // is in what the provider wrote
    let e = stderr(&o);
    for noise in [
        "status: running",
        "Traceback",
        "Received signal 15",
        "/dev/console",
    ] {
        assert!(!e.contains(noise), "{noise:?} in:\n{e}");
    }
    // what its other tools print still goes to stderr
    assert!(e.contains("Starting install"), "{e}");
}
