//! A Docker case gets its daemon from the Docker provider, or from local
//! Docker when there is no file at the provider's path. Every flow runs
//! through the runner in a child process whose PATH starts with the stub
//! directory, so the `docker` the harness runs is a stub that logs its
//! arguments, its `DOCKER_HOST` and `DOCKER_CONTEXT`, and appends each call to
//! one `order` file the providers append to as well.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use support::{CHILD_DIR, ChildTest, calls, docker_provider, docker_stub, stub};
use telepatch_harness::{Case, CaseResult, Context, Providers, run_with};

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
    let e = first.endpoint().map(|e| e.docker_host().to_string());
    std::fs::write(dir().join("endpoint"), format!("{e:?}")).unwrap();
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
    if m.dest() != "bot@192.0.2.10" || dk.endpoint().is_none() {
        return Err("not both".into());
    }
    Ok(())
}

fn no_docker(_: &mut Context) -> CaseResult {
    Ok(())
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
        Case::new("no_docker", no_docker),
    ];
    let mut args = vec!["docker".to_string()];
    if let Ok(name) = std::fs::read_to_string(d.join("case")) {
        args.push(name);
    }
    let providers = Providers::resolve(&d, Some(d.join("machine").as_os_str()), None);
    let mut out = Vec::new();
    let code = run_with(&cases, &args, &d, &providers, LABEL, &mut out);
    std::fs::write(d.join("runner.out"), out).unwrap();
    std::fs::write(d.join("runner.code"), code.to_string()).unwrap();
}

struct Ran {
    code: u8,
    out: String,
    d: PathBuf,
}

impl Ran {
    fn read(&self, f: &str) -> String {
        std::fs::read_to_string(self.d.join(f)).unwrap_or_default()
    }

    fn lines(&self, f: &str) -> Vec<String> {
        self.read(f).lines().map(str::to_string).collect()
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
}

/// Runs the cases whose names hold `case` in a child, with the stubs first
/// on PATH and the person's two Docker variables set.
fn run_in_child(d: &Path, case: &str) -> Ran {
    std::fs::write(d.join("case"), case).unwrap();
    let mut ch = ChildTest::start(
        d,
        "child_runs_docker_cases",
        &[
            (CHILD_DIR, d.as_os_str()),
            ("DOCKER_HOST", THEIR_HOST.as_ref()),
            ("DOCKER_CONTEXT", THEIR_CONTEXT.as_ref()),
        ],
        Some(d),
    );
    let st = ch.wait("the child test to finish");
    let child = ch.output();
    assert!(
        st.success() && child.contains("1 passed"),
        "the child failed:\n{child}"
    );
    let read = |n: &str| std::fs::read_to_string(d.join(n)).unwrap_or_default();
    Ran {
        code: read("runner.code").parse().unwrap(),
        out: read("runner.out"),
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

fn provider_path(d: &Path) -> PathBuf {
    d.join("tests/docker-provider")
}

fn provider_line(d: &Path) -> String {
    format!("docker: the provider at {}", provider_path(d).display())
}

fn local_line(d: &Path) -> String {
    format!(
        "docker: local, as the docker command reaches it (no provider at {})",
        provider_path(d).display()
    )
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
fn with_a_provider_every_docker_command_carries_its_endpoint_and_down_comes_last() {
    let d = bed(true);
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 0, "{}", r.out);
    let p = d.path();
    assert_eq!(
        r.out_lines(),
        vec![
            "start docker_one",
            provider_line(p).as_str(),
            "PASS docker_one",
            "1 passed, 0 failed",
        ]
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
    let name = format!("docker-one-{LABEL}-docker");
    assert_eq!(
        calls(&provider_path(p)),
        vec![
            "[check]".to_string(),
            format!(
                "[up][--name][{name}][--out][{}]",
                r.case_dir("docker_one").display()
            ),
            format!("[down][--name][{name}]"),
        ]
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
    assert_eq!(r.read("endpoint"), r#"Some("unix:///run/tp/docker.sock")"#);
}

#[test]
fn without_a_provider_it_is_local_docker_as_the_persons_docker_reaches_it() {
    let d = bed(false);
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 0, "{}", r.out);
    let p = d.path();
    assert_eq!(
        r.out_lines(),
        vec![
            "start docker_one",
            local_line(p).as_str(),
            "PASS docker_one",
            "1 passed, 0 failed",
        ]
    );
    assert_eq!(
        r.lines("order"),
        strings(&["docker run", "docker version", "docker rm"])
    );
    let mut want = run_and_rm(&r.container());
    want.insert(1, "[version]".to_string());
    assert_eq!(calls(&p.join("docker")), want);
    let theirs = format!("DOCKER_HOST={THEIR_HOST} DOCKER_CONTEXT={THEIR_CONTEXT}");
    assert_eq!(r.lines("docker.env"), vec![theirs; 3]);
    assert_eq!(r.read("endpoint"), "None");
}

#[test]
fn the_line_is_said_once_in_a_run_and_check_runs_once() {
    let d = bed(true);
    // docker_one, docker_fails, docker_panics and docker_and_machine
    let r = run_in_child(d.path(), "docker_");
    let line = provider_line(d.path());
    assert_eq!(r.out.lines().filter(|l| *l == line).count(), 1, "{}", r.out);
    let order = r.lines("order");
    let count = |c: &str| order.iter().filter(|o| *o == c).count();
    assert_eq!(count("check"), 1, "{order:?}");
    assert_eq!(count("up"), 4, "{order:?}");
    assert_eq!(count("down"), 4, "{order:?}");
}

#[test]
fn a_run_with_no_docker_case_says_nothing_about_docker() {
    let d = bed(true);
    let r = run_in_child(d.path(), "no_docker");
    assert_eq!(r.code, 0, "{}", r.out);
    assert!(!r.out.contains("docker:"), "{}", r.out);
    assert!(r.lines("order").is_empty());
}

#[test]
fn a_provider_that_fails_at_check_fails_the_case_and_local_docker_is_not_tried() {
    let d = bed(true);
    std::fs::write(d.path().join("check-fails"), "").unwrap();
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 1, "{}", r.out);
    let lines = r.out_lines();
    assert_eq!(lines[1], provider_line(d.path()));
    let fail = format!(
        "FAIL docker_one: docker provider {}: check failed (exit status: 3)",
        provider_path(d.path()).display()
    );
    assert!(lines[2].starts_with(&fail), "{}", r.out);
    assert!(r.out.contains("no docker host is awake"), "{}", r.out);
    assert_eq!(r.lines("order"), strings(&["check"]));
    assert!(calls(&d.path().join("docker")).is_empty());
}

#[test]
fn a_provider_that_fails_at_up_fails_the_case_and_local_docker_is_not_tried() {
    let d = bed(true);
    std::fs::write(d.path().join("up-fails"), "").unwrap();
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 1, "{}", r.out);
    let fail = format!(
        "FAIL docker_one: docker provider {}: up --name docker-one-{LABEL}-docker",
        provider_path(d.path()).display()
    );
    assert!(r.out.contains(&fail), "{}", r.out);
    assert!(r.out.contains("no room for docker-one-"), "{}", r.out);
    // a failed up still gets its down
    assert_eq!(r.lines("order"), strings(&["check", "up", "down"]));
    assert!(calls(&d.path().join("docker")).is_empty());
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
    let d = bed(false);
    let r = run_in_child(d.path(), "docker_panics");
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(
        r.out
            .contains("FAIL docker_panics: panicked: the case panicked"),
        "{}",
        r.out
    );
    assert_eq!(calls(&d.path().join("docker")), run_and_rm(&r.container()));
}

#[test]
fn a_failed_run_fails_the_case_with_the_end_of_its_stderr() {
    let d = bed(true);
    std::fs::write(d.path().join("docker-run-fails"), "").unwrap();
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
    let d = bed(false);
    std::fs::write(d.path().join("docker-rm-fails"), "").unwrap();
    let r = run_in_child(d.path(), "docker_one");
    assert_eq!(r.code, 1, "{}", r.out);
    let want = format!(
        "FAIL docker_one: container {} was not removed: docker rm -f {} failed",
        r.container(),
        r.container()
    );
    assert!(r.out.contains(&want), "{}", r.out);
    assert!(r.out.contains("docker said two"), "{}", r.out);
}

#[test]
fn a_case_can_hold_a_machine_and_a_docker_endpoint_under_two_names() {
    let d = bed(true);
    let r = run_in_child(d.path(), "docker_and_machine");
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        r.lines("order"),
        strings(&[
            "machine check",
            "machine up",
            "check",
            "up",
            "machine down",
            "down"
        ])
    );
    let name = format!("docker-and-machine-{LABEL}");
    let case = r.case_dir("docker_and_machine");
    assert_eq!(
        calls(&d.path().join("machine"))[1],
        format!(
            "[up][--name][{name}][--memory-gib][1][--out][{}]",
            case.display()
        )
    );
    assert_eq!(
        calls(&provider_path(d.path()))[1],
        format!("[up][--name][{name}-docker][--out][{}]", case.display())
    );
}
