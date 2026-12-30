//! The proof runner's three cases, each run as the built binary in a start
//! directory of stubs, as `just prove-machine`, `just prove-comparison` and
//! `just prove-docker` run it for real: a machine provider at
//! `tests/machine-provider`, a Docker provider at `tests/docker-provider`, and
//! first on PATH a stub `ssh`, `ansible-playbook` and `docker`. The site binary
//! is a stub that writes a recorded log (`TP_PROOF_SITE`), since a real engine
//! run through a stub `ssh` would act on this machine.
//!
//! The Docker case runs the real engine, in the runner's own process, through
//! the stub `docker`. The runner is started with a `DOCKER_HOST` and a
//! `DOCKER_CONTEXT` of its own, and neither reaches a `docker`: the engine's
//! `docker exec` gets the provider's endpoint from the transport. Its `docker
//! exec` is a bash on this machine with the test sandbox in its environment
//! (`TP_SANDBOX_REQUIRED=1`, so the shell refuses any real stage, cache or run
//! directory), an Ubuntu 24.04 os-release for `cat /etc/os-release`, and stub
//! `dpkg-query` and `apt-get` first on its PATH that keep the installed
//! packages in a file. Nothing is installed and nothing is written outside the
//! test's directories.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use support::{
    WAIT_SECS, ansible_stub, calls, capture_ssh, docker_provider, docker_stub, machine_provider,
    site_run_log, site_stub, stub, wait_until, write_exe, write_log,
};

#[allow(dead_code)]
#[path = "../examples/proof-site/playbook.rs"]
mod playbook;

/// The built proof runner.
const RUNNER: &str = env!("CARGO_BIN_EXE_harness-proof");
const IMAGE: &str = "ubuntu:24.04";
const PROVIDER_ENV: &str = "DOCKER_HOST=unix:///run/tp/docker.sock DOCKER_CONTEXT=unset";
/// What the engine's `docker exec` gets from the transport: the provider's
/// endpoint, and a context that names none.
const TRANSPORT_ENV: &str = "DOCKER_HOST=unix:///run/tp/docker.sock DOCKER_CONTEXT=";
/// The runner's own two variables: another daemon, which no `docker` may get.
const THEIR_HOST: &str = "tcp://192.0.2.30:2375";
const THEIR_CONTEXT: &str = "example";
const STATE: &str = "== packages ==\nbash amd64\nhello amd64\n== pip ==\n";
const VERSIONS: &str = "== packages ==\nbash amd64 5.2\nhello amd64 2.10\n";
/// The section of a capture that lists `/usr/local/bin` by name, and the
/// wrapper script the Ansible playbook leaves there.
const BIN: &str = "/usr/local/bin";
const WRAPPER: &str = "say-hello";

/// What a run of the proof runner left.
struct Ran {
    code: i32,
    out: String,
    dir: PathBuf,
    /// The runner's process id.
    pid: u32,
}

impl Ran {
    /// The run's label, from its first line, `run <label>: ...`.
    fn label(&self) -> String {
        let first = self.out.lines().next().unwrap_or_default();
        let rest = first
            .strip_prefix("run ")
            .unwrap_or_else(|| panic!("{}", self.out));
        rest.split(':').next().unwrap().to_string()
    }

    /// The runner's lines after its first.
    fn lines(&self) -> Vec<&str> {
        self.out.lines().skip(1).collect()
    }

    fn case_dir(&self, case: &str) -> PathBuf {
        self.dir
            .join("target/harness")
            .join(self.label())
            .join(case)
    }

    fn read_lines(&self, f: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(f))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// Starts the built proof runner with `args` in `dir`, with `dir` first on PATH,
/// the stub site at `<dir>/site` and a `DOCKER_HOST` and `DOCKER_CONTEXT` of its
/// own, and waits for it.
fn run(dir: &Path, args: &[&str]) -> Ran {
    let out = dir.join("runner.out");
    let f = std::fs::File::create(&out).unwrap();
    let mut paths = vec![dir.to_path_buf()];
    if let Some(p) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&p));
    }
    let mut child = Command::new(RUNNER)
        .args(args)
        .current_dir(dir)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("TP_PROOF_SITE", dir.join("site"))
        .env_remove("TP_MACHINE_PROVIDER")
        .env_remove("TP_DOCKER_PROVIDER")
        .env("DOCKER_HOST", THEIR_HOST)
        .env("DOCKER_CONTEXT", THEIR_CONTEXT)
        .stdin(Stdio::null())
        .stdout(f.try_clone().unwrap())
        .stderr(f)
        .spawn()
        .unwrap();
    let mut status = None;
    let done = wait_until(WAIT_SECS, || {
        status = child.try_wait().unwrap();
        status.is_some()
    });
    let text = || std::fs::read_to_string(&out).unwrap_or_default();
    if !done {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "the proof runner ran over {WAIT_SECS} s; it printed:\n{}",
            text()
        );
    }
    Ran {
        code: status.unwrap().code().unwrap_or(-1),
        out: text(),
        dir: dir.to_path_buf(),
        pid: child.id(),
    }
}

/// A temporary start directory, and its path as the runner sees it.
fn start() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().canonicalize().unwrap();
    (d, p)
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// The machine provider and the stub site, whose two runs change 1 then
/// `second`.
fn machine_bed(p: &Path, second: usize) {
    machine_provider(&p.join("tests/machine-provider"), &p.join("order"));
    site_stub(p);
    write_log(&p.join("next1.jsonl"), &site_run_log(0, 1));
    write_log(&p.join("next2.jsonl"), &site_run_log(0, second));
}

/// The site's argv for its nth run in `case`.
fn site_call(case: &Path, n: usize) -> String {
    format!(
        "[run][{}][--host][bot@192.0.2.10][--ssh-option][IdentitiesOnly=yes][--log][{}]",
        playbook::NAME,
        case.join(format!("run{n}.jsonl")).display()
    )
}

#[test]
fn list_names_the_three_cases() {
    let (_d, p) = start();
    let r = run(&p, &["--list"]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.out, "machine\ncomparison\ndocker\n");
}

#[test]
fn the_machine_case_runs_the_site_twice_and_the_second_run_changes_nothing() {
    let (_d, p) = start();
    machine_bed(&p, 0);
    let r = run(&p, &["machine"]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        r.lines(),
        vec![
            "start machine",
            "the first site run changed 1",
            "the second site run changed nothing",
            "PASS machine",
            "1 passed, 0 failed",
        ]
    );
    assert_eq!(
        r.read_lines("order"),
        strings(&["check", "up", "site", "site", "down"])
    );
    let case = r.case_dir("machine");
    let name = format!("machine-{}", r.label());
    assert_eq!(
        calls(&p.join("tests/machine-provider")),
        vec![
            "[check]".to_string(),
            format!(
                "[up][--name][{name}][--memory-gib][1][--out][{}]",
                case.display()
            ),
            format!("[down][--name][{name}]"),
        ]
    );
    assert_eq!(
        calls(&p.join("site")),
        vec![site_call(&case, 1), site_call(&case, 2)]
    );
}

#[test]
fn a_second_site_run_that_changes_something_fails_the_machine_case() {
    let (_d, p) = start();
    machine_bed(&p, 2);
    let r = run(&p, &["machine"]);
    assert_eq!(r.code, 1, "{}", r.out);
    let log = r.case_dir("machine").join("run2.jsonl");
    let want = format!(
        "FAIL machine: the second site run changed 2, wanted nothing; its log is {}",
        log.display()
    );
    assert!(r.lines().contains(&want.as_str()), "{}", r.out);
    assert_eq!(
        r.read_lines("order").last().map(String::as_str),
        Some("down")
    );
}

#[test]
fn with_no_machine_provider_the_machine_case_fails_naming_the_path() {
    let (_d, p) = start();
    site_stub(&p);
    let r = run(&p, &["machine"]);
    assert_eq!(r.code, 1, "{}", r.out);
    let want = format!(
        "FAIL machine: no machine provider at {}",
        p.join("tests/machine-provider").display()
    );
    assert!(r.lines().contains(&want.as_str()), "{}", r.out);
    assert!(calls(&p.join("site")).is_empty());
}

#[test]
fn with_no_docker_provider_the_docker_case_fails_naming_the_path_and_runs_no_docker() {
    let (_d, p) = start();
    docker_stub(&p);
    let r = run(&p, &["docker"]);
    assert_eq!(r.code, 1, "{}", r.out);
    let want = format!(
        "FAIL docker: no docker provider at {}",
        p.join("tests/docker-provider").display()
    );
    assert!(r.lines().contains(&want.as_str()), "{}", r.out);
    assert!(calls(&p.join("docker")).is_empty());
}

/// A state capture: [`STATE`], then the section that lists `/usr/local/bin`
/// with `names` in it.
fn state(names: &[&str]) -> String {
    let mut s = format!("{STATE}== {BIN} ==\n");
    for n in names {
        s.push_str(n);
        s.push('\n');
    }
    s
}

/// The stubs of the comparison case: the machine the Ansible runs are on is
/// captured as `ansible_state`, the site's as `site_state`.
fn comparison_bed(p: &Path, ansible_state: &str, site_state: &str) {
    let provider = p.join("tests/machine-provider");
    machine_provider(&provider, &p.join("order"));
    capture_ssh(p, &provider);
    ansible_stub(p);
    site_stub(p);
    std::fs::write(p.join("changed1"), "2").unwrap();
    write_log(&p.join("next1.jsonl"), &site_run_log(0, 1));
    write_log(&p.join("next2.jsonl"), &site_run_log(0, 0));
    std::fs::write(p.join("state1"), ansible_state).unwrap();
    std::fs::write(p.join("state2"), site_state).unwrap();
    std::fs::write(p.join("versions"), VERSIONS).unwrap();
}

/// The tracked differences file of the proof.
fn tracked_differences() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("proof/differences.json")
}

/// The reason of the tracked file's one entry.
fn written_down_why() -> String {
    let text = std::fs::read_to_string(tracked_differences()).unwrap();
    let entries = tp::compare::parse_differences(&text).unwrap();
    assert_eq!(entries.len(), 1, "{text}");
    entries[0].why.clone()
}

/// The calls of a whole comparison, in order.
const WHOLE: &[&str] = &[
    "check",
    "up",
    "ansible",
    "ansible",
    "ssh state",
    "ssh versions",
    "down",
    "up",
    "site",
    "site",
    "ssh state",
    "ssh versions",
    "down",
];

/// The start of the comparison case's FAIL line: the comparison of the
/// captures in the case's directory does not pass, and the answer follows.
fn does_not_pass(r: &Ran) -> String {
    format!(
        "FAIL comparison: the comparison of the captures in {} does not pass:\n",
        r.case_dir("comparison").display()
    )
}

#[test]
fn the_comparison_case_passes_with_its_differences_file_and_says_both_answers() {
    let (_d, p) = start();
    // Ansible's machine holds the wrapper and the site's does not
    comparison_bed(&p, &state(&[WRAPPER]), &state(&[]));
    let r = run(&p, &["comparison"]);
    assert_eq!(r.code, 0, "{}", r.out);
    let case = r.case_dir("comparison");
    let file = case.join("differences.json");
    let with = format!("the answer with {}:", file.display());
    let why = format!("    {}", written_down_why());
    assert_eq!(
        r.lines(),
        vec![
            "start comparison",
            "the second Ansible run changed 0",
            "the second site run changed 0",
            with.as_str(),
            "  Same, except 1 difference already written down.",
            why.as_str(),
            "      ansible     /usr/local/bin: say-hello",
            "",
            "  Nothing else differs.",
            "",
            "  Versions (never change the verdict): identical.",
            "the answer on the same captures with no differences file:",
            "  Not the same. This difference is not written down.",
            "    ansible     /usr/local/bin: say-hello",
            "",
            "  If that is still what you want, write it down with the other agreed differences.",
            "",
            "  Versions (never change the verdict): identical.",
            "PASS comparison",
            "1 passed, 0 failed",
        ]
    );
    assert_eq!(r.read_lines("order"), strings(WHOLE));
    // the differences file is the tracked one, byte for byte, written by the
    // runner to the case's own directory: this start directory holds no
    // checkout
    assert_eq!(
        std::fs::read(&file).unwrap(),
        std::fs::read(tracked_differences()).unwrap()
    );
    let inventory = case.join("inventory.yml");
    let ansible = format!(
        "[--inventory][{}][site.yml][--extra-vars][{{}}]",
        inventory.display()
    );
    assert_eq!(
        calls(&p.join("ansible-playbook")),
        vec![ansible.clone(), ansible]
    );
    // Ansible starts in the case's own directory, where the runner wrote the
    // playbook: the tracked file's text, byte for byte.
    let dir = case.join("ansible").canonicalize().unwrap();
    let pwds = r.read_lines("ansible.pwd");
    assert_eq!(pwds.len(), 2, "{pwds:?}");
    for pwd in pwds {
        assert_eq!(Path::new(&pwd).canonicalize().unwrap(), dir);
    }
    let tracked = Path::new(env!("CARGO_MANIFEST_DIR")).join("proof/ansible/site.yml");
    assert_eq!(
        std::fs::read(dir.join("site.yml")).unwrap(),
        std::fs::read(tracked).unwrap()
    );
    assert_eq!(
        calls(&p.join("site")),
        vec![site_call(&case, 1), site_call(&case, 2)]
    );
}

#[test]
fn a_wrapper_on_both_machines_fails_the_comparison_case_with_did_not_happen() {
    let (_d, p) = start();
    comparison_bed(&p, &state(&[WRAPPER]), &state(&[WRAPPER]));
    let r = run(&p, &["comparison"]);
    assert_eq!(r.code, 1, "{}", r.out);
    let want = format!(
        "{}  A written-down difference did not happen.\n    {}\n      ansible     /usr/local/bin: say-hello   both machines have it\n\n  Take it out of the differences file, or find out why it stopped.\n",
        does_not_pass(&r),
        written_down_why()
    );
    assert!(r.out.contains(&want), "{}", r.out);
    // the two machines are the same: no line says they are not
    assert!(!r.out.to_lowercase().contains("not the same"), "{}", r.out);
    assert!(!r.out.contains("the answer "), "{}", r.out);
    assert_eq!(r.read_lines("order"), strings(WHOLE));
    assert!(r.out.ends_with("0 passed, 1 failed\n"), "{}", r.out);
}

#[test]
fn one_more_line_on_the_sites_machine_fails_the_comparison_case_with_not_the_same_and_the_line() {
    let (_d, p) = start();
    comparison_bed(&p, &state(&[WRAPPER]), &state(&["another-tool"]));
    let r = run(&p, &["comparison"]);
    assert_eq!(r.code, 1, "{}", r.out);
    let want = format!(
        "{}  Not the same. This difference is not written down.\n    telepatch   /usr/local/bin: another-tool\n\n  If that is still what you want, write it down with the other agreed differences.\n\n  1 difference already written down was taken out first.\n",
        does_not_pass(&r)
    );
    assert!(r.out.contains(&want), "{}", r.out);
    assert!(!r.out.contains("did not happen"), "{}", r.out);
    assert!(!r.out.contains("the answer "), "{}", r.out);
    assert_eq!(r.read_lines("order"), strings(WHOLE));
    assert!(r.out.ends_with("0 passed, 1 failed\n"), "{}", r.out);
}

/// The first `name` on this test's PATH.
fn on_path(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// The stub `docker`, the Docker provider, and what `docker exec` becomes: a
/// bash on this machine in the sandbox `sb`, with the package stubs and the
/// os-release answer first on its PATH. The stubs keep the installed packages
/// in `<dir>/installed`, and each read of the os-release adds a line to
/// `<dir>/os-release.reads`. Each `docker exec` adds the id of the process
/// that started it to `<dir>/exec.parents`.
fn docker_bed(p: &Path, sb: &telepatch::testing::Sandbox) {
    docker_stub(p);
    docker_provider(p);
    let bin = p.join("container-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let (_, ubuntu) = telepatch::facts::os::FIXTURES
        .iter()
        .find(|(n, _)| *n == "ubuntu2404")
        .unwrap();
    let os = p.join("os-release");
    std::fs::write(&os, ubuntu).unwrap();
    let cat = on_path("cat");
    write_exe(
        &bin.join("cat"),
        &format!(
            "#!/bin/sh\nif [ \"$#\" -eq 1 ] && [ \"$1\" = /etc/os-release ]; then echo read >> '{o}.reads'; exec '{c}' '{o}'; fi\nexec '{c}' \"$@\"\n",
            c = cat.display(),
            o = os.display()
        ),
    );
    let installed = p.join("installed");
    let i = installed.display();
    stub(
        &bin,
        "dpkg-query",
        &format!(
            r#"name=
for a in "$@"; do case $a in -*) ;; *) name=$a ;; esac; done
if [ -z "$name" ]; then
    if [ -f '{i}' ]; then while read -r n; do printf 'installed \n'; done < '{i}'; fi
    exit 0
fi
if [ -f '{i}' ] && grep -qx -- "$name" '{i}'; then printf installed; exit 0; fi
exit 1"#
        ),
    );
    stub(
        &bin,
        "apt-get",
        &format!(
            r#"seen=
for a in "$@"; do
    if [ -n "$seen" ]; then printf '%s\n' "$a" >> '{i}'; fi
    if [ "$a" = install ]; then seen=1; fi
done
exit 0"#
        ),
    );
    let exports: String = sb
        .env()
        .iter()
        .map(|(k, v)| format!("export {k}='{v}'\n"))
        .collect();
    write_exe(
        &p.join("docker-exec"),
        &format!(
            "#!/bin/sh\necho $PPID >> '{}'\nexport TP_SANDBOX_REQUIRED=1\n{exports}PATH='{}':$PATH\nexport PATH\nexec bash\n",
            p.join("exec.parents").display(),
            bin.display()
        ),
    );
}

#[test]
fn the_docker_case_applies_the_playbook_twice_through_docker_exec_and_removes_the_container() {
    let (_d, p) = start();
    let sb = telepatch::testing::sandbox();
    docker_bed(&p, &sb);
    let r = run(&p, &["docker"]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        r.lines(),
        vec![
            "start docker",
            "the first apply changed 1",
            "the second apply changed nothing",
            "PASS docker",
            "1 passed, 0 failed",
        ]
    );
    assert_eq!(
        r.read_lines("order"),
        strings(&[
            "check",
            "up",
            "docker run",
            "docker exec",
            "docker exec",
            "docker rm",
            "down",
        ])
    );
    // the daemon is the run's, not the case's: its name, and its directory
    let daemon = format!("{}-docker", r.label());
    let daemon_dir = p.join("target/harness").join(r.label()).join("_docker");
    assert_eq!(
        calls(&p.join("tests/docker-provider")),
        vec![
            "[check]".to_string(),
            format!("[up][--name][{daemon}][--out][{}]", daemon_dir.display()),
            format!("[down][--name][{daemon}]"),
        ]
    );
    assert!(daemon_dir.join("provider.log").is_file());
    assert!(!r.case_dir("docker").join("provider.log").exists());
    // its down came after the case's result and before the run's last line
    assert_eq!(
        r.read_lines("runner.at-down").last().map(String::as_str),
        Some("PASS docker")
    );
    let docker = calls(&p.join("docker"));
    let name = docker[0]
        .strip_prefix("[run][-d][--rm][--name][")
        .and_then(|s| s.split(']').next())
        .unwrap_or_else(|| panic!("{docker:?}"))
        .to_string();
    assert!(
        name.starts_with(&format!("docker-{}-", r.label())),
        "{name}"
    );
    let exec = format!("[exec][-i][{name}][bash]");
    assert_eq!(
        docker,
        vec![
            format!("[run][-d][--rm][--name][{name}][{IMAGE}][sleep][infinity]"),
            exec.clone(),
            exec,
            format!("[rm][-f][{name}]"),
        ]
    );
    // every docker got the provider's endpoint, the engine's two from the
    // transport: the runner's own DOCKER_HOST and DOCKER_CONTEXT reached none
    assert_eq!(
        r.read_lines("docker.env"),
        strings(&[PROVIDER_ENV, TRANSPORT_ENV, TRANSPORT_ENV, PROVIDER_ENV])
    );
    // the engine ran in the runner's own process: the runner started each
    // docker exec itself
    assert_eq!(
        r.read_lines("exec.parents"),
        vec![r.pid.to_string(); 2],
        "the runner is process {}",
        r.pid
    );
    let installs: Vec<String> = calls(&p.join("container-bin/apt-get"))
        .into_iter()
        .filter(|c| c.contains("[install]"))
        .collect();
    assert_eq!(installs.len(), 1, "{installs:?}");
    assert!(
        installs[0].ends_with(&format!("[install][{}]", playbook::PACKAGE)),
        "{installs:?}"
    );
    assert_eq!(
        r.read_lines("installed"),
        vec![playbook::PACKAGE.to_string()]
    );
    // each apply read the Ubuntu 24.04 os-release, not this machine's
    assert!(r.read_lines("os-release.reads").len() >= 2, "{}", r.out);
    let case = r.case_dir("docker");
    for f in ["apply1.jsonl", "apply1.out", "apply2.jsonl", "apply2.out"] {
        assert!(case.join(f).is_file(), "{f} is not in {}", case.display());
    }
}

#[test]
fn the_apply_in_a_container_flag_is_gone_and_is_an_unknown_argument() {
    let (_d, p) = start();
    docker_stub(&p);
    let log = p.join("apply.jsonl");
    let r = run(
        &p,
        &["--apply-in-container", "example", log.to_str().unwrap()],
    );
    assert_eq!(r.code, 2, "{}", r.out);
    assert!(
        r.out
            .starts_with("unknown argument \"--apply-in-container\"\nusage: "),
        "{}",
        r.out
    );
    assert!(calls(&p.join("docker")).is_empty());
    assert!(!log.exists());
}

/// The example site as `cargo test` builds it: the examples of the package are
/// in `target/<profile>/examples/`, and this test binary is
/// `target/<profile>/deps/proof-<hash>`.
fn built_example() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let profile = exe.parent().and_then(Path::parent).unwrap();
    profile.join("examples").join("proof-site")
}

#[test]
fn the_example_site_plans_one_package_op_for_ubuntu_2404() {
    let site = built_example();
    assert!(
        site.is_file(),
        "no example site at {}: cargo test builds it, and so does cargo build -p telepatch-harness --example proof-site",
        site.display()
    );
    // What `proof-site plan proof --distro ubuntu2404 <more>..` prints.
    let plan = |more: &[&str]| {
        let o = Command::new(&site)
            .args(["plan", playbook::NAME, "--distro", "ubuntu2404"])
            .args(more)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(
            o.status.success(),
            "{text}{}",
            String::from_utf8_lossy(&o.stderr)
        );
        text
    };
    let pkg = playbook::PACKAGE;

    // The plan's sentences: the system, the one op and the count.
    let text = plan(&[]);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert_eq!(lines[0], "ubuntu 24.04", "{text}");
    let words: Vec<&str> = lines[1].split("   ").collect();
    assert!(lines[1].starts_with("  "), "{text}");
    assert_eq!(words.len(), 3, "role, subject and verb: {text}");
    assert_eq!(words[1], format!("pkg {pkg}"), "{text}");
    assert_eq!(words[2], "install", "{text}");
    assert_eq!(lines[2], "", "{text}");
    assert_eq!(lines[3], "1 package install. No host contacted.", "{text}");
    assert!(text.ends_with('\n'), "{text}");
    assert!(!text.contains("warning:"), "{text}");

    // The working view, `--shell`: the window's one op, its keys and its
    // script.
    let text = plan(&["--shell"]);
    assert!(
        text.starts_with("host ubuntu2404 (os: Debian/Ubuntu 24.04)\n"),
        "{text}"
    );
    let ops: Vec<&str> = text.lines().filter(|l| l.starts_with("  #")).collect();
    assert_eq!(ops.len(), 1, "{text}");
    assert!(
        ops[0].contains(" pkg as shell:root ") && ops[0].contains(&format!("writes [pkg:{pkg}]")),
        "{text}"
    );
    assert!(text.contains(&format!("tp_want=('{pkg}')")), "{text}");
    assert!(!text.contains("warning:"), "{text}");
}

/// The runner names no path of the machine that built it. Its two tracked
/// files, the Ansible playbook and the differences file, are compiled in as
/// text, each from a path relative to the source file, and the comparison
/// case writes both to its own directory (the test of the passing case holds
/// each to its tracked file, byte for byte, in a start directory that holds no
/// checkout).
#[test]
fn no_path_of_the_build_machine_is_compiled_into_the_runner() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bin");
    let word = ["CARGO", "MANIFEST", "DIR"].join("_");
    let include = ["include", "_str!(\""].concat();
    let mut included = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&word), "{} names {word}", path.display());
        assert!(
            !text.contains("env!("),
            "{} reads a variable of the build",
            path.display()
        );
        for after in text.split(&include).skip(1) {
            included.push(after.split('"').next().unwrap().to_string());
        }
    }
    assert_eq!(
        included,
        strings(&[
            "../../proof/ansible/site.yml",
            "../../proof/differences.json"
        ])
    );
}

/// The file name of the wrapper script the Ansible playbook leaves, and the
/// directory it is in, from the playbook's `dest:` line.
fn wrapper_dest(playbook: &str) -> (String, String) {
    let dests: Vec<&str> = playbook
        .lines()
        .filter_map(|l| l.trim().strip_prefix("dest: "))
        .collect();
    assert_eq!(dests.len(), 1, "{playbook}");
    let (dir, name) = dests[0].rsplit_once('/').unwrap();
    (dir.to_string(), name.to_string())
}

#[test]
fn the_ansible_playbook_installs_the_same_package_with_apt_and_leaves_one_wrapper_script() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("proof/ansible/site.yml");
    let text = std::fs::read_to_string(&path).unwrap();
    let task = format!(
        "      ansible.builtin.apt:\n        name: {}\n        state: present\n",
        playbook::PACKAGE
    );
    assert!(text.contains(&task), "{text}");
    // the one other task leaves the wrapper: a root-owned executable file
    // whose content is in the playbook, so a second run changes nothing
    let copy =
        format!("      ansible.builtin.copy:\n        dest: {BIN}/{WRAPPER}\n        content: |\n");
    assert!(text.contains(&copy), "{text}");
    assert!(text.contains("        mode: \"0755\"\n"), "{text}");
    assert_eq!(text.matches("ansible.builtin.").count(), 2, "{text}");
    assert_eq!(wrapper_dest(&text), (BIN.to_string(), WRAPPER.to_string()));
}

#[test]
fn the_differences_file_holds_the_wrapper_as_one_lacks_line_with_its_reason() {
    let text = std::fs::read_to_string(tracked_differences()).unwrap();
    let entries = tp::compare::parse_differences(&text).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(entries.len(), 1, "{text}");
    let e = &entries[0];
    assert!(e.adds.is_empty() && e.distros.is_none(), "{text}");
    assert_eq!(e.lacks.len(), 1, "{text}");
    // the line is the one the playbook's task leaves in the capture
    let playbook = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("proof/ansible/site.yml"),
    )
    .unwrap();
    let (dir, name) = wrapper_dest(&playbook);
    assert_eq!(
        (e.lacks[0].section.clone(), e.lacks[0].line.clone()),
        (dir, name)
    );
    assert!(e.why.contains(WRAPPER) && e.why.ends_with('.'), "{}", e.why);
    // and the port leaves it out
    let port = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/proof-site/playbook.rs"),
    )
    .unwrap();
    assert!(!port.contains(WRAPPER) && !port.contains(BIN), "{port}");
}
