//! A Docker case gets its daemon from the Docker provider and from nowhere
//! else: with no file at the provider's path it fails with one line that
//! names the path, and no `docker` command is run. All Docker cases of a run
//! share one daemon: the provider is called at the run's first ask, and its
//! `down` comes when the run ends. Every flow runs through the runner in a
//! child process whose PATH starts with the stub directory, so the `docker`
//! the harness runs is a stub that logs its arguments, its `DOCKER_HOST` and
//! `DOCKER_CONTEXT`, and appends each call to one `order` file the providers
//! append to as well.

mod support;

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use support::{
    CHILD_DIR, ChildTest, ENDPOINT, WAIT_SECS, calls, docker_provider, docker_stub, stub,
    wait_until,
};
use telepatch_harness::{Case, CaseResult, Context, Providers, docker_definition_hash, run_with};

const LABEL: &str = "20261223t150946z";
const MACHINE: &str = r#"{"dest": "bot@192.0.2.10", "ssh_options": ["IdentitiesOnly=yes"]}"#;
const IMAGE: &str = "example/image:1";
/// The person's own variables, set on the child.
const THEIR_HOST: &str = "tcp://192.0.2.30:2375";
const THEIR_CONTEXT: &str = "example";

/// A machine provider at `<dir>/machine` that appends `machine <call>` to `order`.
fn machine_provider(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
echo "machine $1" >> "$d/order"
if [ "$1" = up ]; then printf '%s' '{MACHINE}'; fi"#
    );
    stub(dir, "machine", &body)
}

fn child_dir() -> Option<PathBuf> {
    std::env::var_os(CHILD_DIR).map(PathBuf::from)
}

/// The child's directory, for the cases it runs.
fn dir() -> PathBuf {
    child_dir().unwrap()
}

/// Starts a container and writes its name to `container` and this process's id
/// to `pid`.
fn start(cx: &mut Context) -> CaseResult {
    let c = cx.container(IMAGE)?;
    std::fs::write(dir().join("container"), c.name()).unwrap();
    std::fs::write(dir().join("pid"), std::process::id().to_string()).unwrap();
    Ok(())
}

/// Asks twice and gets one endpoint, starts a container, and runs a
/// `docker version` of its own with the endpoint put on it.
fn docker_one(cx: &mut Context) -> CaseResult {
    let first = cx.docker()?;
    let second = cx.docker()?;
    if first != second {
        return Err("the second ask got another Docker".into());
    }
    let e = first.endpoint().docker_host().to_string();
    std::fs::write(dir().join("endpoint"), e).unwrap();
    start(cx)?;
    let mut cmd = Command::new("docker");
    cmd.arg("version").stdin(Stdio::null());
    first.set_env(&mut cmd);
    if !cmd.status()?.success() {
        return Err("docker version failed".into());
    }
    Ok(())
}

fn docker_fails(cx: &mut Context) -> CaseResult {
    start(cx)?;
    Err("the case went wrong".into())
}

fn docker_panics(cx: &mut Context) -> CaseResult {
    start(cx)?;
    panic!("the case panicked")
}

fn docker_and_machine(cx: &mut Context) -> CaseResult {
    let m = cx.machine(1, None)?;
    let dk = cx.docker()?;
    if m.dest() != "bot@192.0.2.10" || dk.endpoint().docker_host().is_empty() {
        return Err("not both".into());
    }
    Ok(())
}

/// Holds a machine and Docker, writes `ready`, and waits to be signalled.
fn holds_both_and_waits(cx: &mut Context) -> CaseResult {
    cx.machine(1, None)?;
    cx.docker()?;
    std::fs::write(dir().join("ready"), "").unwrap();
    wait_until(120, || false);
    Err("no signal came".into())
}

fn no_docker(_: &mut Context) -> CaseResult {
    Ok(())
}

/// The runner's output in the child: each write goes to `<dir>/runner.out`
/// at once, so a stub can read what the run had printed when it was called.
/// With `<dir>/signal-after` holding a line, the child sends itself SIGTERM
/// when the runner has printed that line, and lets the runner go on only once
/// the harness has said it is stopping: a signal between two cases.
struct Out {
    file: File,
    dir: PathBuf,
    text: String,
    signalled: bool,
}

impl Out {
    fn new(dir: &Path) -> Out {
        Out {
            file: File::create(dir.join("runner.out")).unwrap(),
            dir: dir.to_path_buf(),
            text: String::new(),
            signalled: false,
        }
    }
}

impl Write for Out {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write_all(buf)?;
        self.text.push_str(&String::from_utf8_lossy(buf));
        if !self.signalled
            && let Ok(after) = std::fs::read_to_string(self.dir.join("signal-after"))
            && self.text.contains(&format!("{after}\n"))
        {
            self.signalled = true;
            let me = std::process::id().to_string();
            let st = Command::new("kill").args(["-TERM", "--", &me]).status()?;
            assert!(st.success(), "kill -TERM -- {me} failed");
            let said = self.dir.join("child.out");
            let stopping = wait_until(WAIT_SECS, || {
                std::fs::read_to_string(&said)
                    .unwrap_or_default()
                    .contains("stopping on SIGTERM")
            });
            assert!(stopping, "the harness never said it was stopping");
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
#[ignore = "a child process of the docker tests"]
fn child_runs_docker_cases() {
    let Some(d) = child_dir() else {
        return;
    };
    let cases = [
        Case::new("docker_one", docker_one),
        Case::new("docker_fails", docker_fails),
        Case::new("docker_panics", docker_panics),
        Case::new("docker_and_machine", docker_and_machine),
        Case::new("after_the_machine", start),
        Case::new("holds_both_and_waits", holds_both_and_waits),
        Case::new("no_docker", no_docker),
    ];
    let mut args = vec!["docker".to_string()];
    if let Ok(name) = std::fs::read_to_string(d.join("case")) {
        args.push(name);
    }
    let providers = Providers::resolve(&d, Some(d.join("machine").as_os_str()), None);
    let mut out = Out::new(&d);
    let code = run_with(&cases, &args, &d, &providers, LABEL, &mut out);
    std::fs::write(d.join("runner.code"), code.to_string()).unwrap();
}

fn read(d: &Path, f: &str) -> String {
    std::fs::read_to_string(d.join(f)).unwrap_or_default()
}

fn lines(d: &Path, f: &str) -> Vec<String> {
    read(d, f).lines().map(str::to_string).collect()
}

struct Ran {
    code: u8,
    out: String,
    d: PathBuf,
}

impl Ran {
    fn read(&self, f: &str) -> String {
        read(&self.d, f)
    }

    fn lines(&self, f: &str) -> Vec<String> {
        lines(&self.d, f)
    }

    /// The runner's lines after its first.
    fn out_lines(&self) -> Vec<&str> {
        self.out.lines().skip(1).collect()
    }

    fn case_dir(&self, case: &str) -> PathBuf {
        self.d.join("target/harness").join(LABEL).join(case)
    }

    /// The container's name, as the case read it.
    fn container(&self) -> String {
        self.read("container")
    }

    /// Why `case` failed: what follows `FAIL <case>: `, with the lines
    /// that continue it.
    fn why(&self, case: &str) -> String {
        let head = format!("FAIL {case}: ");
        let mut rest = self.out.lines().skip_while(|l| !l.starts_with(&head));
        let first = rest
            .next()
            .unwrap_or_else(|| panic!("no {head}in:\n{}", self.out));
        let mut why = first[head.len()..].to_string();
        for l in rest.take_while(|l| l.starts_with("  ")) {
            why.push('\n');
            why.push_str(l);
        }
        why
    }

    /// How many times `call` is in `order`.
    fn count(&self, call: &str) -> usize {
        self.lines("order").iter().filter(|o| *o == call).count()
    }
}

/// Starts a child that runs the cases whose names hold `case`, with the
/// stubs first on PATH and the person's two Docker variables set.
fn start_child(d: &Path, case: &str) -> ChildTest {
    std::fs::write(d.join("case"), case).unwrap();
    ChildTest::start(
        d,
        "child_runs_docker_cases",
        &[
            (CHILD_DIR, d.as_os_str()),
            ("DOCKER_HOST", THEIR_HOST.as_ref()),
            ("DOCKER_CONTEXT", THEIR_CONTEXT.as_ref()),
        ],
        Some(d),
    )
}

/// Runs the cases whose names hold `case` in a child, to the end of the run.
fn run_in_child(d: &Path, case: &str) -> Ran {
    let mut ch = start_child(d, case);
    let st = ch.wait("the child test to finish");
    let child = ch.output();
    assert!(
        st.success() && child.contains("1 passed"),
        "the child failed:\n{child}"
    );
    Ran {
        code: read(d, "runner.code").parse().unwrap(),
        out: read(d, "runner.out"),
        d: d.to_path_buf(),
    }
}

fn bed(with_provider: bool) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    docker_stub(d.path());
    machine_provider(d.path());
    if with_provider {
        docker_provider(d.path());
    }
    d
}

fn touch(d: &Path, name: &str) {
    std::fs::write(d.join(name), "").unwrap();
}

fn provider_path(d: &Path) -> PathBuf {
    d.join("tests/docker-provider")
}

/// The name of the run's daemon.
fn daemon() -> String {
    format!("{LABEL}-docker")
}

/// The directory of the run's daemon: its `--out`, and where its provider's
/// calls are logged.
fn daemon_dir(d: &Path) -> PathBuf {
    d.join("target/harness").join(LABEL).join("_docker")
}

/// The exact argv of the one `run` and of the removal of `name`.
fn run_and_rm(name: &str) -> Vec<String> {
    vec![
        format!("[run][-d][--rm][--name][{name}][{IMAGE}][sleep][infinity]"),
        format!("[rm][-f][{name}]"),
    ]
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

const PROVIDER_ENV: &str = "DOCKER_HOST=unix:///run/tp/docker.sock DOCKER_CONTEXT=unset";

#[test]
fn the_first_ask_gets_check_then_up_under_the_runs_name_and_directory_and_down_ends_the_run() {
    let d = bed(true);
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 0, "{}", r.out);
    let p = d.path();
    assert_eq!(
        r.out_lines(),
        vec!["start docker_one", "PASS docker_one", "1 passed, 0 failed"]
    );
    assert_eq!(
        r.lines("order"),
        strings(&[
            "check",
            "up",
            "docker run",
            "docker version",
            "docker rm",
            "down"
        ])
    );
    let name = daemon();
    let out = daemon_dir(p);
    assert_eq!(
        calls(&provider_path(p)),
        vec![
            "[check]".to_string(),
            format!("[up][--name][{name}][--out][{}]", out.display()),
            format!("[down][--name][{name}]"),
        ]
    );
    // what the provider wrote to stderr at each call is in the daemon's
    // directory, and nothing of it is in the case's
    assert_eq!(
        lines(&out, "provider.log"),
        strings(&[
            "the docker provider was called with check",
            "the docker provider was called with up",
            "the docker provider was called with down",
        ])
    );
    assert!(!r.case_dir("docker_one").join("provider.log").exists());
    // down was called after the case's result and before the last line
    assert_eq!(
        r.lines("runner.at-down")[1..],
        strings(&["start docker_one", "PASS docker_one"])
    );
    let container = r.container();
    assert_eq!(
        container,
        format!("docker-one-{LABEL}-{}-1", r.read("pid")),
        "the container's name"
    );
    let mut want = run_and_rm(&container);
    want.insert(1, "[version]".to_string());
    assert_eq!(calls(&p.join("docker")), want);
    assert_eq!(r.lines("docker.env"), vec![PROVIDER_ENV.to_string(); 3]);
    assert_eq!(r.read("endpoint"), "unix:///run/tp/docker.sock");
}

#[test]
fn without_a_provider_a_docker_case_fails_with_one_line_naming_the_path_and_no_docker_runs() {
    let d = bed(false);
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 1, "{}", r.out);
    let want = format!(
        "FAIL docker_one: no docker provider at {}",
        provider_path(d.path()).display()
    );
    assert_eq!(
        r.out_lines(),
        vec!["start docker_one", want.as_str(), "0 passed, 1 failed"],
        "{}",
        r.out
    );
    assert!(r.lines("order").is_empty());
    assert!(calls(&d.path().join("docker")).is_empty());
    assert!(r.lines("docker.env").is_empty());
}

#[test]
fn a_dangling_link_at_the_path_fails_the_case_without_running_docker() {
    let d = bed(false);
    std::fs::create_dir_all(d.path().join("tests")).unwrap();
    std::os::unix::fs::symlink(d.path().join("gone"), provider_path(d.path())).unwrap();
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.out.contains("FAIL docker_one: "), "{}", r.out);
    assert!(r.lines("order").is_empty());
    assert!(calls(&d.path().join("docker")).is_empty());
}

#[test]
fn four_docker_cases_share_one_daemon_with_check_up_and_down_once_each() {
    let d = bed(true);
    let r = run_in_child(d.path(), "docker_");
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        r.out_lines(),
        vec![
            "start docker_one",
            "PASS docker_one",
            "start docker_fails",
            "FAIL docker_fails: the case went wrong",
            "start docker_panics",
            "FAIL docker_panics: panicked: the case panicked",
            "start docker_and_machine",
            "PASS docker_and_machine",
            "2 passed, 2 failed",
        ]
    );
    // the provider is called at the first ask and not again: the case that
    // failed and the one that panicked left the daemon up for the next, and
    // down comes once, after the last case
    assert_eq!(
        r.lines("order"),
        strings(&[
            "check",
            "up",
            "docker run",
            "docker version",
            "docker rm",
            "docker run",
            "docker rm",
            "docker run",
            "docker rm",
            "machine check",
            "machine up",
            "machine down",
            "down",
        ])
    );
    assert_eq!(
        calls(&provider_path(d.path())).len(),
        3,
        "{:?}",
        calls(&provider_path(d.path()))
    );
    // every docker command of every case went to the one daemon
    assert_eq!(r.lines("docker.env"), vec![PROVIDER_ENV.to_string(); 7]);
    assert_eq!(
        r.lines("runner.at-down").last().map(String::as_str),
        Some("PASS docker_and_machine")
    );
}

#[test]
fn a_run_with_no_docker_case_does_not_call_the_docker_provider() {
    let d = bed(true);
    let r = run_in_child(d.path(), "no_docker");
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        r.out_lines(),
        vec!["start no_docker", "PASS no_docker", "1 passed, 0 failed"]
    );
    assert!(r.lines("order").is_empty());
    assert!(calls(&provider_path(d.path())).is_empty());
    assert!(!daemon_dir(d.path()).exists());
}

#[test]
fn a_failed_check_fails_every_case_that_asks_with_one_reason_and_the_provider_is_called_once() {
    let d = bed(true);
    touch(d.path(), "check-fails");
    let r = run_in_child(d.path(), "docker_");
    assert_eq!(r.code, 1, "{}", r.out);
    let first = r.why("docker_one");
    let fail = format!(
        "docker provider {}: check failed (exit status: 3)",
        provider_path(d.path()).display()
    );
    assert!(first.starts_with(&fail), "{}", r.out);
    assert!(first.contains("no docker host is awake"), "{}", r.out);
    for case in ["docker_fails", "docker_panics", "docker_and_machine"] {
        assert_eq!(r.why(case), first, "{case}:\n{}", r.out);
    }
    assert!(r.out.ends_with("0 passed, 4 failed\n"), "{}", r.out);
    // one check, no up, and so no down
    assert_eq!(
        r.lines("order"),
        strings(&["check", "machine check", "machine up", "machine down"])
    );
    assert!(calls(&d.path().join("docker")).is_empty());
}

/// A Docker provider at the default path whose `check` prints `printed` and
/// exits 0: it appends its call to `order` and answers `up` with the stub
/// endpoint.
fn provider_printing_at_check(d: &Path, printed: &str) -> PathBuf {
    std::fs::write(d.join("check-prints"), printed).unwrap();
    let dir = d.display();
    let body = format!(
        r#"d='{dir}'
echo "$1" >> "$d/order"
case "$1" in
check) cat "$d/check-prints" ;;
up) printf '%s' '{ENDPOINT}' ;;
esac"#
    );
    std::fs::create_dir_all(d.join("tests")).unwrap();
    stub(&d.join("tests"), "docker-provider", &body)
}

/// A hash that is no definition's.
const OTHER_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn a_check_that_prints_nothing_or_the_harnesss_hash_lets_the_run_go_on() {
    let hash = docker_definition_hash();
    assert_eq!(hash.len(), 64, "{hash:?}");
    for printed in [String::new(), format!("{hash}\n")] {
        let d = bed(false);
        provider_printing_at_check(d.path(), &printed);
        let r = run_in_child(d.path(), "docker_one");
        assert_eq!(r.code, 0, "{printed:?}: {}", r.out);
        assert_eq!(
            r.lines("order"),
            strings(&[
                "check",
                "up",
                "docker run",
                "docker version",
                "docker rm",
                "down"
            ]),
            "{printed:?}"
        );
    }
}

#[test]
fn a_check_that_prints_another_hash_fails_every_case_that_asks_and_up_is_not_called() {
    let d = bed(false);
    let p = provider_printing_at_check(d.path(), &format!("{OTHER_HASH}\n"));
    let r = run_in_child(d.path(), "docker_");
    assert_eq!(r.code, 1, "{}", r.out);
    let first = r.why("docker_one");
    assert_eq!(
        first,
        format!(
            "docker provider {}: check printed the definition hash {OTHER_HASH}, and the harness's is {}: the provider was built for another definition",
            p.display(),
            docker_definition_hash()
        ),
        "{}",
        r.out
    );
    for case in ["docker_fails", "docker_panics", "docker_and_machine"] {
        assert_eq!(r.why(case), first, "{case}:\n{}", r.out);
    }
    assert!(r.out.ends_with("0 passed, 4 failed\n"), "{}", r.out);
    // one check, no up, and so no down
    assert_eq!(
        r.lines("order"),
        strings(&["check", "machine check", "machine up", "machine down"])
    );
    assert_eq!(calls(&p), strings(&["[check]"]));
    assert!(calls(&d.path().join("docker")).is_empty());
}

#[test]
fn a_check_that_prints_anything_else_is_refused_for_every_case_that_asks_and_up_is_not_called() {
    let d = bed(false);
    let p = provider_printing_at_check(d.path(), "ready\n");
    let r = run_in_child(d.path(), "docker_");
    assert_eq!(r.code, 1, "{}", r.out);
    let first = r.why("docker_one");
    assert!(
        first.starts_with(&format!(
            "docker provider {}: the answer to check is refused: ",
            p.display()
        )),
        "{}",
        r.out
    );
    assert!(first.ends_with(r#"; it printed "ready\n""#), "{}", r.out);
    for case in ["docker_fails", "docker_panics", "docker_and_machine"] {
        assert_eq!(r.why(case), first, "{case}:\n{}", r.out);
    }
    assert!(r.out.ends_with("0 passed, 4 failed\n"), "{}", r.out);
    assert_eq!(
        r.lines("order"),
        strings(&["check", "machine check", "machine up", "machine down"])
    );
    assert_eq!(calls(&p), strings(&["[check]"]));
    assert!(calls(&d.path().join("docker")).is_empty());
}

#[test]
fn a_failed_up_fails_every_case_that_asks_with_one_reason_and_its_name_gets_one_down() {
    let d = bed(true);
    touch(d.path(), "up-fails");
    let r = run_in_child(d.path(), "docker_");
    assert_eq!(r.code, 1, "{}", r.out);
    let first = r.why("docker_one");
    let fail = format!(
        "docker provider {}: up --name {} --out {} failed (exit status: 4)",
        provider_path(d.path()).display(),
        daemon(),
        daemon_dir(d.path()).display()
    );
    assert!(first.starts_with(&fail), "{}", r.out);
    assert!(
        first.contains(&format!("no room for {}", daemon())),
        "{}",
        r.out
    );
    for case in ["docker_fails", "docker_panics", "docker_and_machine"] {
        assert_eq!(r.why(case), first, "{case}:\n{}", r.out);
    }
    assert!(r.out.ends_with("0 passed, 4 failed\n"), "{}", r.out);
    // one check and one up; the name whose up was started gets its one down
    // when the run ends
    assert_eq!(
        r.lines("order"),
        strings(&[
            "check",
            "up",
            "machine check",
            "machine up",
            "machine down",
            "down"
        ])
    );
    assert_eq!(
        calls(&provider_path(d.path())).last(),
        Some(&format!("[down][--name][{}]", daemon()))
    );
    assert!(calls(&d.path().join("docker")).is_empty());
}

#[test]
fn a_failed_down_of_the_daemon_is_printed_and_the_run_exits_1_though_every_case_passed() {
    let d = bed(true);
    touch(d.path(), "down-fails");
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 1, "{}", r.out);
    let lines = r.out_lines();
    assert_eq!(
        lines[..2],
        ["start docker_one", "PASS docker_one"],
        "{}",
        r.out
    );
    let want = format!(
        "docker endpoint {name} was not taken down: docker provider {}: down --name {name} failed (exit status: 5)",
        provider_path(d.path()).display(),
        name = daemon()
    );
    assert!(lines[2].starts_with(&want), "{}", r.out);
    assert!(
        r.out
            .contains(&format!("cannot stop the daemon of {}", daemon())),
        "{}",
        r.out
    );
    assert_eq!(lines.last(), Some(&"1 passed, 0 failed"), "{}", r.out);
    // the down that failed is not tried again
    assert_eq!(r.count("down"), 1, "{:?}", r.lines("order"));
}

#[test]
fn the_container_is_removed_when_the_case_fails() {
    let d = bed(true);
    let r = run_in_child(d.path(), "docker_fails");
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(
        r.out.contains("FAIL docker_fails: the case went wrong"),
        "{}",
        r.out
    );
    assert_eq!(calls(&d.path().join("docker")), run_and_rm(&r.container()));
    assert_eq!(
        r.lines("order"),
        strings(&["check", "up", "docker run", "docker rm", "down"])
    );
}

#[test]
fn the_container_is_removed_when_the_case_panics() {
    let d = bed(true);
    let r = run_in_child(d.path(), "docker_panics");
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(
        r.out
            .contains("FAIL docker_panics: panicked: the case panicked"),
        "{}",
        r.out
    );
    assert_eq!(calls(&d.path().join("docker")), run_and_rm(&r.container()));
    assert_eq!(
        r.lines("order"),
        strings(&["check", "up", "docker run", "docker rm", "down"])
    );
}

#[test]
fn a_failed_run_fails_the_case_with_the_end_of_its_stderr() {
    let d = bed(true);
    touch(d.path(), "docker-run-fails");
    let r = run_in_child(d.path(), "docker_fails");
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(
        r.out.contains(&format!(
            "FAIL docker_fails: docker run -d --rm --name docker-fails-{LABEL}-"
        )),
        "{}",
        r.out
    );
    assert!(
        r.out.contains("docker said one") && r.out.contains("docker said two"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("the case went wrong"), "{}", r.out);
    // the name was given to run, so it is removed too
    assert_eq!(
        r.lines("order"),
        strings(&["check", "up", "docker run", "docker rm", "down"])
    );
}

#[test]
fn a_failed_removal_fails_the_case_naming_the_container() {
    let d = bed(true);
    touch(d.path(), "docker-rm-fails");
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 1, "{}", r.out);
    let want = format!(
        "FAIL docker_one: container {} was not removed: docker rm -f {} failed",
        r.container(),
        r.container()
    );
    assert!(r.out.contains(&want), "{}", r.out);
    assert!(r.out.contains("docker said two"), "{}", r.out);
    assert_eq!(
        r.lines("order"),
        strings(&[
            "check",
            "up",
            "docker run",
            "docker version",
            "docker rm",
            "down"
        ])
    );
}

#[test]
fn a_cases_machine_goes_down_when_the_case_ends_and_docker_when_the_run_ends() {
    let d = bed(true);
    // docker_and_machine, then after_the_machine, which starts a container
    let r = run_in_child(d.path(), "machine");
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        r.out_lines(),
        vec![
            "start docker_and_machine",
            "PASS docker_and_machine",
            "start after_the_machine",
            "PASS after_the_machine",
            "2 passed, 0 failed",
        ]
    );
    assert_eq!(
        r.lines("order"),
        strings(&[
            "machine check",
            "machine up",
            "check",
            "up",
            "machine down",
            "docker run",
            "docker rm",
            "down",
        ])
    );
    let name = format!("docker-and-machine-{LABEL}");
    assert_eq!(
        calls(&d.path().join("machine"))[1],
        format!(
            "[up][--name][{name}][--memory-gib][1][--out][{}]",
            r.case_dir("docker_and_machine").display()
        )
    );
    assert_eq!(
        calls(&provider_path(d.path()))[1],
        format!(
            "[up][--name][{}][--out][{}]",
            daemon(),
            daemon_dir(d.path()).display()
        )
    );
}

/// Starts the case that holds a machine and Docker, signals the child once
/// both are up, and checks that each got its one `down` and the exit code.
fn signal_while_a_case_holds_both(sig: &str, group: bool, code: i32) {
    let d = bed(true);
    let mut ch = start_child(d.path(), "holds_both");
    ch.wait_for_file(&d.path().join("ready"), "the case to hold both");
    if group {
        ch.signal_group(sig);
    } else {
        ch.signal(sig);
    }
    let st = ch.wait("the runner to exit after the signal");
    let out = ch.output();
    assert_eq!(st.code(), Some(code), "{out}");
    assert!(out.contains(&format!("stopping on SIG{sig}")), "{out}");
    // one down each: the case's machine, then the run's daemon
    assert_eq!(
        lines(d.path(), "order"),
        strings(&[
            "machine check",
            "machine up",
            "check",
            "up",
            "machine down",
            "down"
        ]),
        "{out}"
    );
    assert_eq!(
        calls(&provider_path(d.path())).last(),
        Some(&format!("[down][--name][{}]", daemon())),
        "{out}"
    );
    let ran = read(d.path(), "runner.out");
    assert!(ran.ends_with("start holds_both_and_waits\n"), "{ran}");
}

#[test]
fn sigterm_during_a_case_takes_the_daemon_down_with_the_machine_and_exits_143() {
    signal_while_a_case_holds_both("TERM", false, 143);
}

#[test]
fn sigint_to_the_whole_group_takes_the_daemon_down_with_the_machine_and_exits_130() {
    signal_while_a_case_holds_both("INT", true, 130);
}

#[test]
fn a_signal_while_the_daemons_up_is_running_stops_the_up_and_calls_down_once() {
    let d = bed(true);
    touch(d.path(), "up-waits");
    let mut ch = start_child(d.path(), "docker_one");
    ch.wait_for_file(&d.path().join("up-started"), "the provider's up to start");
    ch.signal("TERM");
    let st = ch.wait("the runner to exit after SIGTERM during up");
    let out = ch.output();
    assert_eq!(st.code(), Some(143), "{out}");
    // the up was stopped, not waited for
    assert!(!d.path().join("up-finished").exists(), "{out}");
    assert_eq!(
        lines(d.path(), "order"),
        strings(&["check", "up", "down"]),
        "{out}"
    );
    assert_eq!(
        calls(&provider_path(d.path())).last(),
        Some(&format!("[down][--name][{}]", daemon())),
        "{out}"
    );
    assert!(calls(&d.path().join("docker")).is_empty(), "{out}");
}

#[test]
fn a_signal_between_two_cases_calls_the_daemons_down_once_and_starts_no_other_case() {
    let d = bed(true);
    std::fs::write(d.path().join("signal-after"), "PASS docker_one").unwrap();
    let mut ch = start_child(d.path(), "docker_");
    let st = ch.wait("the runner to exit after SIGTERM between two cases");
    let out = ch.output();
    assert_eq!(st.code(), Some(143), "{out}");
    let ran = read(d.path(), "runner.out");
    assert!(ran.ends_with("PASS docker_one\n"), "{ran}\n{out}");
    assert_eq!(
        lines(d.path(), "order"),
        strings(&[
            "check",
            "up",
            "docker run",
            "docker version",
            "docker rm",
            "down"
        ]),
        "{out}"
    );
}

#[test]
fn a_signal_while_the_daemons_down_is_running_lets_it_finish_and_does_not_call_it_again() {
    let d = bed(true);
    touch(d.path(), "down-waits");
    let mut ch = start_child(d.path(), "docker_one");
    ch.wait_for_file(
        &d.path().join("down-started"),
        "the provider's down to start",
    );
    ch.signal("TERM");
    ch.wait_for_output("stopping on SIGTERM", "the child to see the SIGTERM");
    touch(d.path(), "down-go");
    let st = ch.wait("the runner to exit once the down ended");
    let out = ch.output();
    assert_eq!(st.code(), Some(143), "{out}");
    assert!(d.path().join("down-finished").exists(), "{out}");
    assert!(!out.contains("was not taken down"), "{out}");
    assert_eq!(
        lines(d.path(), "order"),
        strings(&[
            "check",
            "up",
            "docker run",
            "docker version",
            "docker rm",
            "down"
        ]),
        "{out}"
    );
    // the run was stopping: it printed no last line
    let ran = read(d.path(), "runner.out");
    assert!(ran.ends_with("PASS docker_one\n"), "{ran}\n{out}");
}

#[test]
fn the_note_names_the_runs_daemon_and_its_directory() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/execution-model.html");
    let note = std::fs::read_to_string(&path).unwrap();
    let from = note.find(r#"id="harness""#).unwrap();
    let harness = &note[from..];
    let harness = &harness[..harness.find("</section>").unwrap()];
    for want in [
        "up --name &lt;label&gt;-docker --out &lt;start&gt;/target/harness/&lt;label&gt;/_docker",
        "down --name &lt;label&gt;-docker",
        "docker endpoint &lt;name&gt; was not taken down: &lt;why&gt;",
    ] {
        assert!(harness.contains(want), "the note lacks {want:?}");
    }
    for gone in [
        "&lt;case&gt;-&lt;label&gt;-docker",
        "the case's directory as <code>--out</code>",
    ] {
        assert!(!harness.contains(gone), "the note still says {gone:?}");
    }
}
