//! The proof runner's four cases, each run as the built binary in a start
//! directory of stubs, as `just prove-machine`, `just prove-comparison`,
//! `just prove-docker` and `just prove-compare-cases` run it for real: a
//! machine provider at
//! `tests/machine-provider`, a Docker provider at `tests/docker-provider`, and
//! first on PATH a stub `ssh`, `ansible-playbook` and `docker`. The site binary
//! is a stub that writes a recorded log (`TP_PROOF_SITE`), since a real engine
//! run through a stub `ssh` would act on this machine.
//!
//! The fourth case starts the built case-file runner, `harness-compare`,
//! which is beside the proof runner here as it is where a recipe builds
//! both. That runner's own case then goes through the same stubs, with an
//! `ssh` that also answers the pre-seed.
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
    seeding_ssh, site_run_log, site_stub, stub, wait_until, write_exe, write_log,
};

#[allow(dead_code)]
#[path = "../examples/proof-site/playbook.rs"]
mod playbook;

/// The built proof runner.
const RUNNER: &str = env!("CARGO_BIN_EXE_harness-proof");
/// The built case-file runner, which cargo puts beside the proof runner.
const COMPARE: &str = env!("CARGO_BIN_EXE_harness-compare");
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
    run_with(dir, args, &[])
}

/// [`run`] with `vars` set too.
fn run_with(dir: &Path, args: &[&str], vars: &[(&str, &Path)]) -> Ran {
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
        .env_remove("TP_PROOF_COMPARE")
        .envs(vars.iter().copied())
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
fn list_names_the_four_cases() {
    let (_d, p) = start();
    let r = run(&p, &["--list"]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.out, "machine\ncomparison\ndocker\ncompare-cases\n");
    // a recipe's name picks its own case and no other
    for (name, picked) in [
        ("machine", "machine\n"),
        ("comparison", "comparison\n"),
        ("docker", "docker\n"),
        ("compare-cases", "compare-cases\n"),
    ] {
        let r = run(&p, &["--list", name]);
        assert_eq!((r.code, r.out.as_str()), (0, picked));
    }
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

/// The proof runner's case that starts the case-file runner, and the one case
/// of the case file it writes.
const CASES_CASE: &str = "compare-cases";
const FILE_CASE: &str = "hello";

/// The stubs of the case-file case: the comparison case's, with an `ssh` that
/// answers a pre-seed too.
fn compare_cases_bed(p: &Path, ansible_state: &str, site_state: &str) {
    comparison_bed(p, ansible_state, site_state);
    seeding_ssh(p, &p.join("tests/machine-provider"));
}

/// The calls of a whole comparison whose case has a pre-seed, in order.
const WHOLE_SEEDED: &[&str] = &[
    "check",
    "up",
    "pre-seed",
    "ansible",
    "ansible",
    "ssh state",
    "ssh versions",
    "down",
    "up",
    "pre-seed",
    "site",
    "site",
    "ssh state",
    "ssh versions",
    "down",
];

/// A file of the proof's tracked Ansible tree.
fn tracked_ansible(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("proof/ansible")
        .join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// What `git` prints for `args` in `repo`, with no configuration but the
/// repository's own.
fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end()
        .to_string()
}

#[test]
fn the_compare_cases_case_lays_out_a_repository_and_a_case_file_and_starts_harness_compare_on_them()
{
    let (_d, p) = start();
    // Ansible's machine holds the wrapper and the site's does not
    compare_cases_bed(&p, &state(&[WRAPPER]), &state(&[]));
    let r = run(&p, &[CASES_CASE]);
    assert_eq!(r.code, 0, "{}", r.out);
    let case = r.case_dir(CASES_CASE);
    // what it laid out is under the start directory, and the case file names
    // it from there, as a site's does
    let rel = format!("target/harness/{}/{CASES_CASE}", r.label());
    assert_eq!(case, p.join(&rel));

    // the repository: one commit of a fixed identity, the proof's tracked
    // role and inventory directory, and nothing else
    let repo = case.join("ansible");
    assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%an <%ae>, %cn <%ce>"]),
        "The proof runner <proof@example.invalid>, The proof runner <proof@example.invalid>"
    );
    assert_eq!(git(&repo, &["status", "--porcelain=v1"]), "");
    let role = "roles/hello/tasks/main.yml";
    let group_vars = "inventories/group_vars/all.yml";
    assert_eq!(git(&repo, &["ls-files"]), format!("{group_vars}\n{role}"));
    for file in [role, group_vars] {
        assert_eq!(
            std::fs::read_to_string(repo.join(file)).unwrap(),
            tracked_ansible(file),
            "{file}"
        );
    }
    let commit = git(&repo, &["rev-parse", "HEAD"]);
    // the pre-seed is one line, and the differences file is the tracked one
    let pre_seed = std::fs::read_to_string(case.join("pre-seed.sh")).unwrap();
    assert_eq!(pre_seed.matches('\n').count(), 1, "{pre_seed:?}");
    assert!(
        pre_seed.ends_with('\n') && pre_seed.len() > 1,
        "{pre_seed:?}"
    );
    assert_eq!(
        std::fs::read(case.join("differences.json")).unwrap(),
        std::fs::read(tracked_differences()).unwrap()
    );
    // the case file: one case, with the role, a play name, the pre-seed and
    // the differences file
    let text = std::fs::read_to_string(case.join("cases.json")).unwrap();
    let file: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
    assert_eq!(
        file,
        serde_json::json!({
            "ansible_commit": commit,
            "cases": [{
                "name": FILE_CASE,
                "playbook": playbook::NAME,
                "ansible": {
                    "roles": ["hello"],
                    "play": "Install one package and leave one wrapper script"
                },
                "inventory_dir": "inventories",
                "pre_seed": format!("{rel}/pre-seed.sh"),
                "differences": format!("{rel}/differences.json")
            }]
        }),
        "{text}"
    );

    // harness-compare, the one beside the proof runner, was started on them,
    // and what it printed was passed on, indented
    let lines = r.lines();
    assert_eq!(lines[0], format!("start {CASES_CASE}"), "{}", r.out);
    let (started, with) = lines[1]
        .split_once(' ')
        .unwrap_or_else(|| panic!("{}", r.out));
    assert_eq!(
        Path::new(started).canonicalize().unwrap(),
        Path::new(COMPARE).canonicalize().unwrap(),
        "{}",
        r.out
    );
    assert_eq!(
        with,
        format!(
            "--cases {rel}/cases.json --site {} --ansible {rel}/ansible",
            p.join("site").display()
        )
    );
    // its run has a label and a case directory of its own
    let inner = lines[2]
        .strip_prefix("  run ")
        .and_then(|l| l.split(':').next())
        .unwrap_or_else(|| panic!("{}", r.out))
        .to_string();
    let inner_case = p.join("target/harness").join(&inner).join(FILE_CASE);
    assert_eq!(
        lines[2],
        format!(
            "  run {inner}: 1 case, files under {}",
            p.join("target/harness").join(&inner).display()
        )
    );
    let why = format!("      {}", written_down_why());
    assert_eq!(
        lines[3..],
        [
            "  start hello",
            "  the second Ansible run changed 0",
            "  the second site run changed 0",
            "    Same, except 1 difference already written down.",
            why.as_str(),
            "        ansible     /usr/local/bin: say-hello",
            "",
            "    Nothing else differs.",
            "",
            "    Versions (never change the verdict): identical.",
            "  PASS hello",
            "  1 passed, 0 failed",
            "PASS compare-cases",
            "1 passed, 0 failed",
        ],
        "{}",
        r.out
    );

    // the calls are a whole comparison's, with the pre-seed on both machines,
    // each machine of the file's case, 1 GiB, one at a time
    assert_eq!(r.read_lines("order"), strings(WHOLE_SEEDED));
    let name = format!("{FILE_CASE}-{inner}");
    let up = format!(
        "[up][--name][{name}][--memory-gib][1][--out][{}]",
        inner_case.display()
    );
    let down = format!("[down][--name][{name}]");
    assert_eq!(
        calls(&p.join("tests/machine-provider")),
        vec!["[check]".to_string(), up.clone(), down.clone(), up, down]
    );
    for n in 1..=2 {
        assert_eq!(
            std::fs::read_to_string(p.join(format!("pre-seed.got{n}"))).unwrap(),
            pre_seed,
            "what machine {n} was sent"
        );
    }
    for side in ["ansible", "telepatch"] {
        assert!(
            inner_case.join(format!("{side}.pre-seed.log")).is_file(),
            "{side}"
        );
    }
    // Ansible ran in the export of the repository's commit, with the playbook
    // the harness wrote for the role and the inventory beside the group vars
    let export = inner_case.join("ansible-src");
    let inventory = export.join("inventories/harness-inventory.yml");
    let ansible = format!(
        "[--inventory][{}][harness-playbook.yml][--extra-vars][{{}}]",
        inventory.display()
    );
    assert_eq!(
        calls(&p.join("ansible-playbook")),
        vec![ansible.clone(), ansible]
    );
    for pwd in r.read_lines("ansible.pwd") {
        assert_eq!(
            Path::new(&pwd).canonicalize().unwrap(),
            export.canonicalize().unwrap()
        );
    }
    assert_eq!(
        std::fs::read_to_string(export.join(role)).unwrap(),
        tracked_ansible(role)
    );
    assert!(export.join(group_vars).is_file());
    let written = std::fs::read_to_string(export.join("harness-playbook.yml")).unwrap();
    assert!(
        written.contains("- name: \"Install one package and leave one wrapper script\"\n")
            && written.ends_with("  roles:\n    - \"hello\"\n"),
        "{written}"
    );
    assert_eq!(
        calls(&p.join("site")),
        vec![site_call(&inner_case, 1), site_call(&inner_case, 2)]
    );
}

#[test]
fn a_wrapper_on_both_machines_fails_the_compare_cases_case_with_harness_compares_exit() {
    let (_d, p) = start();
    compare_cases_bed(&p, &state(&[WRAPPER]), &state(&[WRAPPER]));
    let r = run(&p, &[CASES_CASE]);
    assert_eq!(r.code, 1, "{}", r.out);
    // the file's case failed in harness-compare's run, with the answer
    assert!(
        r.out
            .contains("\n    A written-down difference did not happen.\n"),
        "{}",
        r.out
    );
    assert!(r.out.contains("\n  0 passed, 1 failed\n"), "{}", r.out);
    let fail = r
        .lines()
        .into_iter()
        .find(|l| l.starts_with("FAIL "))
        .unwrap_or_else(|| panic!("{}", r.out));
    let (started, ended) = fail
        .strip_prefix("FAIL compare-cases: ")
        .and_then(|l| l.split_once(' '))
        .unwrap_or_else(|| panic!("{}", r.out));
    assert_eq!(
        Path::new(started).canonicalize().unwrap(),
        Path::new(COMPARE).canonicalize().unwrap()
    );
    assert_eq!(ended, "ended with exit status: 1; what it printed is above");
    assert_eq!(r.read_lines("order"), strings(WHOLE_SEEDED));
    assert!(r.out.ends_with("0 passed, 1 failed\n"), "{}", r.out);
}

/// A stand-in for the case-file runner at `<dir>/compare-stub`: it logs its
/// arguments to `<dir>/compare-stub.calls` and the machine provider it was
/// given to `<dir>/compare-stub.provider`, prints a run of one case that
/// passed with the answer `answer` (lines, already indented), and exits 0.
fn compare_stub(dir: &Path, answer: &str) -> PathBuf {
    let path = dir.join("compare-stub");
    let d = dir.display();
    telepatch::testing::write_exe(
        &path,
        &format!(
            r#"#!/bin/sh
d='{d}'
for a in "$@"; do printf '[%s]' "$a"; done >> "$d/compare-stub.calls"
printf '\n' >> "$d/compare-stub.calls"
printf '%s\n' "$TP_MACHINE_PROVIDER" > "$d/compare-stub.provider"
cat <<'EOF'
run 20261223t150946z: 1 case, files under /nowhere
start hello
the second Ansible run changed 0
the second site run changed 0
{answer}
PASS hello
1 passed, 0 failed
EOF
exit 0
"#
        ),
    );
    path
}

#[test]
fn a_harness_compare_that_passes_with_another_answer_fails_the_compare_cases_case() {
    let why = written_down_why();
    for answer in [
        // the plain answer: no difference was found
        "  Same.".to_string(),
        // the sentence with another count, and with another reason
        format!("  Same, except 2 differences already written down.\n    {why}"),
        "  Same, except 1 difference already written down.\n    another reason".to_string(),
    ] {
        let (_d, p) = start();
        site_stub(&p);
        let stub = compare_stub(&p, &answer);
        let r = run_with(&p, &[CASES_CASE], &[("TP_PROOF_COMPARE", stub.as_path())]);
        assert_eq!(r.code, 1, "{answer}: {}", r.out);
        let case = r.case_dir(CASES_CASE);
        let rel = format!("target/harness/{}/{CASES_CASE}", r.label());
        // the stand-in was started on what the case laid out, with the run's
        // provider, and what it printed was passed on
        assert_eq!(
            calls(&stub),
            vec![format!(
                "[--cases][{rel}/cases.json][--site][{}][--ansible][{rel}/ansible]",
                p.join("site").display()
            )]
        );
        assert_eq!(
            r.read_lines("compare-stub.provider"),
            vec![p.join("tests/machine-provider").display().to_string()]
        );
        assert!(case.join("cases.json").is_file());
        assert!(r.out.contains("\n  PASS hello\n"), "{}", r.out);
        let want = format!(
            "FAIL compare-cases: {} exited 0 and did not say that the answer is the same except what {} holds: the line \"Same, except 1 difference already written down.\" and, under it, each reason of the file",
            stub.display(),
            case.join("differences.json").display()
        );
        assert!(r.lines().contains(&want.as_str()), "{answer}: {}", r.out);
        assert!(r.out.ends_with("0 passed, 1 failed\n"), "{}", r.out);
    }
    // the same stand-in with the answer of the proof passes
    let (_d, p) = start();
    site_stub(&p);
    let answer = format!("  Same, except 1 difference already written down.\n    {why}");
    let stub = compare_stub(&p, &answer);
    let r = run_with(&p, &[CASES_CASE], &[("TP_PROOF_COMPARE", stub.as_path())]);
    assert_eq!(r.code, 0, "{}", r.out);
}

#[test]
fn with_no_case_file_runner_the_compare_cases_case_fails_naming_the_path_and_lays_nothing_out() {
    let (_d, p) = start();
    site_stub(&p);
    let missing = p.join("no-such-harness-compare");
    let r = run_with(
        &p,
        &[CASES_CASE],
        &[("TP_PROOF_COMPARE", missing.as_path())],
    );
    assert_eq!(r.code, 1, "{}", r.out);
    let want = format!(
        "FAIL compare-cases: no case-file runner at {}: build it with cargo build -p telepatch-harness --bin harness-compare, or name one in TP_PROOF_COMPARE",
        missing.display()
    );
    assert!(r.lines().contains(&want.as_str()), "{}", r.out);
    let left: Vec<_> = std::fs::read_dir(r.case_dir(CASES_CASE))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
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

/// Neither runner names a path of the machine that built it. The proof
/// runner's four tracked files, the Ansible playbook, the differences file,
/// and the role and the group vars of the case-file proof, are compiled in as
/// text, each from a path relative to the source file, and its cases write
/// them to their own directories (the tests of the passing cases hold each to
/// its tracked file, byte for byte, in a start directory that holds no
/// checkout). The case-file runner compiles in no file.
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
            "../../proof/differences.json",
            "../../proof/ansible/roles/hello/tasks/main.yml",
            "../../proof/ansible/inventories/group_vars/all.yml"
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

#[test]
fn the_role_of_the_case_file_proof_has_the_two_tasks_of_the_ansible_playbook() {
    // the playbook's tasks, as a role's file has them: not indented
    let playbook = tracked_ansible("site.yml");
    let (_, tasks) = playbook
        .split_once("\n  tasks:\n")
        .unwrap_or_else(|| panic!("{playbook}"));
    let tasks: Vec<&str> = tasks
        .lines()
        .map(|l| l.strip_prefix("    ").unwrap_or_else(|| panic!("{l:?}")))
        .collect();
    let role = tracked_ansible("roles/hello/tasks/main.yml");
    let in_role: Vec<&str> = role.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(in_role, tasks, "{role}");
    assert_eq!(role.matches("ansible.builtin.").count(), 2, "{role}");
    // the inventory directory holds group vars, which is what makes it one
    // that git keeps and that Ansible reads beside the inventory
    let group_vars = tracked_ansible("inventories/group_vars/all.yml");
    assert!(
        group_vars
            .lines()
            .any(|l| !l.starts_with('#') && l.contains(": ")),
        "{group_vars}"
    );
}
