//! The proof runner: one machine test, one comparison, one Docker test and
//! one start of the case-file runner, run through the harness against the
//! example site's playbook. It is a test binary like any other: its `main`
//! gives its cases to [`telepatch_harness::main`]. `just prove-machine`,
//! `just prove-comparison`, `just prove-docker` and `just
//! prove-compare-cases` build it and start it with one case's name. They are
//! proofs, not gates: each needs its provider in place. With no Docker
//! provider the `docker` case fails with one line that names the path.
//!
//! - `machine` runs the site twice on one machine. The first run exits 0, and
//!   the second changes nothing.
//! - `comparison` runs the Ansible playbook `proof/ansible/site.yml` (its text
//!   is compiled into this binary and written to `<case dir>/ansible/site.yml`)
//!   twice on one machine and the site twice on the next, and asks whether
//!   their captures match. The Ansible playbook also leaves one wrapper script
//!   in `/usr/local/bin` that the site leaves out, and `proof/differences.json`
//!   (compiled in too, and written to `<case dir>/differences.json`) holds that
//!   one difference with its reason. The case passes only when the answer with
//!   the file is `same_except_declared` with exactly what the file holds, and
//!   the answer on the same captures with no file is `not_same` and names
//!   exactly the file's lines. It prints both answers.
//! - `docker` starts one `ubuntu:24.04` container and applies the playbook to
//!   it twice through the engine's Docker transport. The second apply changes
//!   nothing. The runner removes the container when the case ends.
//! - `compare-cases` lays out, in its own directory, what a site keeps for
//!   the case-file runner, and starts that runner, `harness-compare`, on it:
//!   a git repository of one commit made from the proof's Ansible tree (the
//!   one role `proof/ansible/roles/hello`, which has the two tasks of the
//!   playbook, and the inventory directory `proof/ansible/inventories`), a
//!   one-line pre-seed, the differences file, and a case file of one case,
//!   `hello`, with that role, a play name, the pre-seed and the differences
//!   file. `harness-compare` is started in the same directory this runner
//!   was, with the same providers, so its case brings up its own two
//!   machines, one at a time. What it prints is passed on, indented. The
//!   case passes only when `harness-compare` exits 0 and said that the
//!   answer is the same except the one written-down difference, with its
//!   reason.
//!
//! The site binary is the example `proof-site`, in `examples/` beside this
//! binary, or the file `TP_PROOF_SITE` names. The case-file runner is
//! `harness-compare` beside this binary, or the file `TP_PROOF_COMPARE`
//! names. A site binary has no flag that
//! targets a container, so the Docker case applies the playbook in this
//! process, through the transport the run's Docker gives
//! ([`Docker::transport`]), and reads the log the engine writes as a site
//! run's.

#[path = "../../examples/proof-site/playbook.rs"]
mod playbook;

use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::rc::Rc;

use serde_json::json;
use telepatch::executor::{HostSpec, RunOpts, Stdout, Target, run};
use telepatch_harness::comparison::indent;
use telepatch_harness::{
    Ansible, Case, CaseError, CaseResult, Comparison, Context, Docker, Site, SiteRun,
};
use tp::compare::{AppliedDifference, Verdict, parse_differences};
use tp::matching::{MatchReport, MatchRequest, NotWrittenDown, answer};

/// Each machine's memory, in GiB.
const MEMORY_GIB: u32 = 1;
/// The public image the Docker case starts.
const IMAGE: &str = "ubuntu:24.04";
/// The playbook of the Ansible side: its file name in the case's `ansible`
/// directory, and its text, which is the tracked file's and is compiled in.
const ANSIBLE_PLAYBOOK: &str = "site.yml";
const ANSIBLE_PLAYBOOK_TEXT: &str = include_str!("../../proof/ansible/site.yml");
/// The written-down differences of the comparison: the file's name in the
/// case's directory, and its text, which is the tracked file's and is
/// compiled in.
const DIFFERENCES: &str = "differences.json";
const DIFFERENCES_TEXT: &str = include_str!("../../proof/differences.json");
/// The variable that names another site binary.
const SITE_ENV: &str = "TP_PROOF_SITE";
/// The Ansible tree of the case-file proof: the tasks of its one role and the
/// group vars of its inventory directory, each by its path in the repository
/// the proof makes, with the tracked file's text, compiled in.
const ROLE: &str = "hello";
const ROLE_TASKS: &str = "roles/hello/tasks/main.yml";
const ROLE_TASKS_TEXT: &str = include_str!("../../proof/ansible/roles/hello/tasks/main.yml");
const INVENTORY_DIR: &str = "inventories";
const GROUP_VARS: &str = "inventories/group_vars/all.yml";
const GROUP_VARS_TEXT: &str = include_str!("../../proof/ansible/inventories/group_vars/all.yml");
/// The name of the play the harness writes for the role.
const PLAY: &str = "Install one package and leave one wrapper script";
/// The pre-seed of the case-file proof: its file name in the case's
/// directory, and its one line. The directory is the one the role's wrapper
/// script goes in, which an Ubuntu 24.04 machine has, so the line changes
/// nothing there; what it prints is kept as each machine's pre-seed log.
const PRE_SEED: &str = "pre-seed.sh";
const PRE_SEED_TEXT: &str =
    "install -d -m 0755 /usr/local/bin && echo 'the pre-seed ran: /usr/local/bin is there'\n";
/// The case file the proof writes, and the name of its one case, which is
/// also the start of the name of that case's machines.
const CASE_FILE: &str = "cases.json";
const FILE_CASE: &str = "hello";
/// The case-file runner's file name beside this binary, and the variable
/// that names another.
const COMPARE: &str = "harness-compare";
const COMPARE_ENV: &str = "TP_PROOF_COMPARE";

fn main() -> ExitCode {
    telepatch_harness::main(&[
        Case::new("machine", machine),
        Case::new("comparison", comparison),
        Case::new("docker", docker),
        Case::new("compare-cases", compare_cases),
    ])
}

/// The site twice on one machine: the first run exits 0, the second changes
/// nothing.
fn machine(cx: &mut Context) -> CaseResult {
    let site = site()?;
    let m = cx.machine(MEMORY_GIB, None)?;
    let first = site.run(cx, playbook::NAME, &m, &[])?;
    exited_0("the first site run", &first)?;
    cx.say(&format!("the first site run changed {}", first.changed()));
    let second = site.run(cx, playbook::NAME, &m, &[])?;
    changed_nothing("the second site run", &second)?;
    cx.say("the second site run changed nothing");
    Ok(())
}

/// Ansible on one machine, the site on the next, with the differences file.
/// The playbook is written to `<case dir>/ansible`, where Ansible starts, and
/// the file to `<case dir>/differences.json`. The answer with the file must be
/// `same_except_declared` with exactly what the file holds, and the answer on
/// the same captures with no file must be `not_same` and name exactly the
/// file's lines. Both answers are printed.
fn comparison(cx: &mut Context) -> CaseResult {
    let file = cx.dir().join(DIFFERENCES);
    std::fs::write(&file, DIFFERENCES_TEXT)
        .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    let written_down = parse_differences(DIFFERENCES_TEXT).map_err(|problems| {
        format!(
            "{} is refused:\n{}",
            file.display(),
            indent(&problems.join("\n"))
        )
    })?;
    let c = Comparison {
        ansible: Ansible::new(ansible_dir(cx)?, ANSIBLE_PLAYBOOK, json!({}))?,
        site: site()?,
        site_playbook: playbook::NAME.to_string(),
        site_args: Vec::new(),
        memory_gib: MEMORY_GIB,
        disk_gib: None,
        users: Vec::new(),
        pre_seed: None,
        differences: Some(file.clone()),
        distro: None,
    };
    // A comparison that does not pass has failed the case here, with the
    // answer as its reason.
    let with = c.run(cx)?.report;
    say_answer(cx, &format!("the answer with {}:", file.display()), &with);
    // Every entry of the file happened, with every line of it, and nothing
    // else is in the answer.
    let every_entry: Vec<AppliedDifference> = written_down
        .iter()
        .enumerate()
        .map(|(i, d)| AppliedDifference {
            entry: i + 1,
            why: d.why.clone(),
            adds: d.adds.clone(),
            lacks: d.lacks.clone(),
        })
        .collect();
    if with.verdict != Verdict::SameExceptDeclared || with.written_down != every_entry {
        return Err(format!(
            "the answer with {} must be same_except_declared with exactly what the file holds; it is the one above",
            file.display()
        )
        .into());
    }

    // The same captures with no file: the answer must not pass, and the lines
    // nobody wrote down must be the file's own, no more and no fewer.
    let dir = cx.dir().to_path_buf();
    let without = answer(&MatchRequest {
        dir: dir.clone(),
        differences: None,
        distro: None,
    })
    .map_err(|e| {
        format!(
            "cannot compare the captures in {}:\n{}",
            dir.display(),
            indent(&e.to_string())
        )
    })?;
    say_answer(
        cx,
        "the answer on the same captures with no differences file:",
        &without,
    );
    let every_line = NotWrittenDown {
        adds: written_down.iter().flat_map(|d| d.adds.clone()).collect(),
        lacks: written_down.iter().flat_map(|d| d.lacks.clone()).collect(),
    };
    if without.verdict != Verdict::NotSame || without.not_written_down != every_line {
        return Err(format!(
            "the answer with no differences file must be not_same and name exactly the lines of {}; it is the one above",
            file.display()
        )
        .into());
    }
    Ok(())
}

/// Prints `heading` and under it the answer's text face, indented.
fn say_answer(cx: &mut Context, heading: &str, report: &MatchReport) {
    cx.say(heading);
    cx.say(&indent(&report.to_text()));
}

/// One container, the playbook applied to it twice through the engine's Docker
/// transport: the first apply exits 0, the second changes nothing.
fn docker(cx: &mut Context) -> CaseResult {
    let container = cx.container(IMAGE)?;
    let d = cx.docker()?;
    let first = apply(cx, &d, container.name(), 1)?;
    exited_0("the first apply", &first)?;
    cx.say(&format!("the first apply changed {}", first.changed()));
    let second = apply(cx, &d, container.name(), 2)?;
    changed_nothing("the second apply", &second)?;
    cx.say("the second apply changed nothing");
    Ok(())
}

/// The case-file runner on a case file of one case, with everything it names
/// laid out in this case's directory: the Ansible repository `ansible`, the
/// pre-seed, the differences file and the case file. `harness-compare` is
/// started where this runner was, with this run's providers; what it prints
/// is passed on, indented. It must exit 0 and must have said that the answer
/// is the same except the file's one difference, with its reason.
fn compare_cases(cx: &mut Context) -> CaseResult {
    let site = site()?;
    let compare = compare_binary()?;
    let written_down = parse_differences(DIFFERENCES_TEXT).map_err(|problems| {
        format!(
            "{DIFFERENCES} is refused:\n{}",
            indent(&problems.join("\n"))
        )
    })?;
    let dir = cx.dir().to_path_buf();
    let repo = dir.join("ansible");
    let commit = ansible_repo(&repo)?;
    let (pre_seed, differences) = (dir.join(PRE_SEED), dir.join(DIFFERENCES));
    write(&pre_seed, PRE_SEED_TEXT)?;
    write(&differences, DIFFERENCES_TEXT)?;
    // The paths are written as a site writes them: from the directory the
    // runner is started in.
    let start =
        std::env::current_dir().map_err(|e| format!("cannot read the working directory: {e}"))?;
    let from_start = |p: &Path| p.strip_prefix(&start).unwrap_or(p).display().to_string();
    let case_file = dir.join(CASE_FILE);
    let cases = json!({
        "ansible_commit": commit,
        "cases": [{
            "name": FILE_CASE,
            "playbook": playbook::NAME,
            "ansible": {"roles": [ROLE], "play": PLAY},
            "inventory_dir": INVENTORY_DIR,
            "pre_seed": from_start(&pre_seed),
            "differences": from_start(&differences),
        }]
    });
    let text = serde_json::to_string_pretty(&cases)
        .map_err(|e| format!("cannot write the case file as JSON: {e}"))?;
    write(&case_file, &format!("{text}\n"))?;

    let args = [
        "--cases".to_string(),
        from_start(&case_file),
        "--site".to_string(),
        site.binary().display().to_string(),
        "--ansible".to_string(),
        from_start(&repo),
    ];
    cx.say(&format!("{} {}", compare.display(), args.join(" ")));
    let mut cmd = Command::new(&compare);
    cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped());
    cx.providers().set_env(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", compare.display()))?;
    // the parent's copy of the pipe's other end closes here
    drop(cmd);
    let mut printed = Vec::new();
    let lines = BufReader::new(child.stdout.take().expect("its stdout is piped")).lines();
    for line in lines.map_while(Result::ok) {
        cx.say(&indent(&line));
        printed.push(line);
    }
    let status = child
        .wait()
        .map_err(|e| format!("waiting for {}: {e}", compare.display()))?;
    if !status.success() {
        return Err(format!(
            "{} ended with {status}; what it printed is above",
            compare.display()
        )
        .into());
    }
    // A run that passed with another answer is not the proof: the one
    // difference must have been found, and taken as written down.
    let sentence = format!(
        "  Same, except {} difference{} already written down.",
        written_down.len(),
        if written_down.len() == 1 { "" } else { "s" }
    );
    let said = printed.contains(&sentence)
        && written_down
            .iter()
            .all(|d| printed.contains(&format!("    {}", d.why)));
    if !said {
        return Err(format!(
            "{} exited 0 and did not say that the answer is the same except what {} holds: the line {:?} and, under it, each reason of the file",
            compare.display(),
            differences.display(),
            sentence.trim_start()
        )
        .into());
    }
    Ok(())
}

/// The file beside this binary that is called `name`.
fn beside(name: &str) -> Result<PathBuf, CaseError> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot find this binary's path: {e}"))?;
    Ok(exe.parent().unwrap_or(Path::new("/")).join(name))
}

/// The case-file runner: the file `TP_PROOF_COMPARE` names, or else
/// `harness-compare` beside this binary.
fn compare_binary() -> Result<PathBuf, CaseError> {
    let path = match std::env::var_os(COMPARE_ENV).filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => beside(COMPARE)?,
    };
    if !path.is_file() {
        return Err(format!(
            "no case-file runner at {}: build it with cargo build -p telepatch-harness --bin {COMPARE}, or name one in {COMPARE_ENV}",
            path.display()
        )
        .into());
    }
    Ok(path)
}

/// Writes `text` to `path`, making the directory it is in.
fn write(path: &Path, text: &str) -> CaseResult {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

/// A git repository at `repo` made from the proof's Ansible tree, the one
/// role and the inventory directory, in one commit; the commit's hash.
fn ansible_repo(repo: &Path) -> Result<String, CaseError> {
    // One that a run of the same label left is made again, not added to.
    match std::fs::remove_dir_all(repo) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("cannot remove {}: {e}", repo.display()).into());
        }
        _ => {}
    }
    for (file, text) in [(ROLE_TASKS, ROLE_TASKS_TEXT), (GROUP_VARS, GROUP_VARS_TEXT)] {
        write(&repo.join(file), text)?;
    }
    git(repo, &["init", "--quiet"])?;
    git(repo, &["add", "--all"])?;
    let message = "The Ansible tree of the proof";
    git(repo, &["commit", "--quiet", "--message", message])?;
    git(repo, &["rev-parse", "HEAD"])
}

/// `git` (from PATH) in `repo`; its stdout. The identity and the dates of a
/// commit are fixed here, and no configuration but the repository's own is
/// read, so the same tree makes the same commit on any machine.
fn git(repo: &Path, args: &[&str]) -> Result<String, CaseError> {
    const WHO: &str = "The proof runner";
    const MAIL: &str = "proof@example.invalid";
    const WHEN: &str = "2026-01-01T00:00:00Z";
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    for (var, value) in [
        ("GIT_AUTHOR_NAME", WHO),
        ("GIT_AUTHOR_EMAIL", MAIL),
        ("GIT_AUTHOR_DATE", WHEN),
        ("GIT_COMMITTER_NAME", WHO),
        ("GIT_COMMITTER_EMAIL", MAIL),
        ("GIT_COMMITTER_DATE", WHEN),
    ] {
        cmd.env(var, value);
    }
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(var);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("cannot start git (from PATH) for {}: {e}", repo.display()))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.lines().rfind(|l| !l.trim().is_empty());
        return Err(format!(
            "git {} in {} ended with {}: {}",
            args.join(" "),
            repo.display(),
            out.status,
            said.unwrap_or("it said nothing").trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The site binary: the file `TP_PROOF_SITE` names, or else the example
/// `proof-site` beside this binary.
fn site() -> Result<Site, CaseError> {
    let path = match std::env::var_os(SITE_ENV).filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => beside("examples/proof-site")?,
    };
    if !path.is_file() {
        return Err(format!(
            "no site binary at {}: build it with cargo build -p telepatch-harness --example proof-site, or name one in {SITE_ENV}",
            path.display()
        )
        .into());
    }
    Ok(Site::new(path))
}

/// The Ansible side's directory, `<case dir>/ansible`, with the playbook in it.
fn ansible_dir(cx: &Context) -> Result<PathBuf, CaseError> {
    let dir = cx.dir().join("ansible");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let file = dir.join(ANSIBLE_PLAYBOOK);
    std::fs::write(&file, ANSIBLE_PLAYBOOK_TEXT)
        .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    Ok(dir)
}

/// The nth apply of the playbook to `container`, in this process: the engine
/// runs with the transport of the run's Docker, so its `docker exec` reaches
/// the run's daemon. The log is `apply<n>.jsonl` in the case's directory, and
/// what the engine printed, with its report, is `apply<n>.out`.
fn apply(cx: &Context, docker: &Docker, container: &str, n: u32) -> Result<SiteRun, CaseError> {
    let log = cx.dir().join(format!("apply{n}.jsonl"));
    let out = cx.dir().join(format!("apply{n}.out"));
    let host = HostSpec {
        name: container.to_string(),
        target: Target::Docker(docker.transport()),
        groups: Vec::new(),
        vars: playbook::Vars::default(),
    };
    let printed = Rc::new(RefCell::new(String::new()));
    let opts = RunOpts {
        log: Some(log.clone()),
        stdout: Stdout::Capture(printed.clone()),
        ..RunOpts::default()
    };
    let report = run(&playbook::playbook(), vec![host], opts);
    let exit = report.exit_code();
    let text = format!("{}\n{}\n", printed.borrow(), report.render());
    std::fs::write(&out, text).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    if !log.is_file() {
        return Err(format!(
            "the apply to {container} exited {exit} and wrote no log {}; what it printed is in {}",
            log.display(),
            out.display()
        )
        .into());
    }
    Ok(SiteRun::read(log, out, exit)?)
}

/// `what` exited 0.
fn exited_0(what: &str, r: &SiteRun) -> CaseResult {
    if r.exit() == 0 {
        return Ok(());
    }
    Err(format!(
        "{what} exited {}; what it printed is in {} and its log is {}",
        r.exit(),
        r.out().display(),
        r.log().display()
    )
    .into())
}

/// `what` exited 0 and its closing object says nothing changed.
fn changed_nothing(what: &str, r: &SiteRun) -> CaseResult {
    exited_0(what, r)?;
    if r.changed() == 0 {
        return Ok(());
    }
    Err(format!(
        "{what} changed {}, wanted nothing; its log is {}",
        r.changed(),
        r.log().display()
    )
    .into())
}
