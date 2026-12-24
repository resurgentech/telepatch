//! The proof runner: one machine test, one comparison and one Docker test,
//! run through the harness against the example site's playbook. It is a test
//! binary like any other: its `main` gives its cases to
//! [`telepatch_harness::main`]. `just prove-machine`, `just prove-comparison`
//! and `just prove-docker` build it and start it with one case's name. They
//! are proofs, not gates: each needs its provider in place. With no Docker
//! provider the `docker` case fails with one line that names the path.
//!
//! - `machine` runs the site twice on one machine. The first run exits 0, and
//!   the second changes nothing.
//! - `comparison` runs the Ansible playbook `proof/ansible/site.yml` (its text
//!   is compiled into this binary and written to `<case dir>/ansible/site.yml`)
//!   twice on one machine and the site twice on the next, and compares their
//!   captures. The verdict must be `same`.
//! - `docker` starts one `ubuntu:24.04` container and applies the playbook to
//!   it twice through the engine's Docker transport. The second apply changes
//!   nothing. The runner removes the container when the case ends.
//!
//! The site binary is the example `proof-site`, in `examples/` beside this
//! binary, or the file `TP_PROOF_SITE` names. A site binary has no flag that
//! targets a container, so the Docker case applies the playbook in this
//! process, through the transport the run's Docker gives
//! ([`Docker::transport`]), and reads the log the engine writes as a site
//! run's.

#[path = "../../examples/proof-site/playbook.rs"]
mod playbook;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use serde_json::json;
use telepatch::executor::{HostSpec, RunOpts, Stdout, Target, run};
use telepatch_harness::{
    Ansible, Case, CaseError, CaseResult, Comparison, Context, Docker, Site, SiteRun,
};
use tp::compare::Verdict;

/// Each machine's memory, in GiB.
const MEMORY_GIB: u32 = 1;
/// The public image the Docker case starts.
const IMAGE: &str = "ubuntu:24.04";
/// The playbook of the Ansible side: its file name in the case's `ansible`
/// directory, and its text, which is the tracked file's and is compiled in.
const ANSIBLE_PLAYBOOK: &str = "site.yml";
const ANSIBLE_PLAYBOOK_TEXT: &str = include_str!("../../proof/ansible/site.yml");
/// The variable that names another site binary.
const SITE_ENV: &str = "TP_PROOF_SITE";

fn main() -> ExitCode {
    telepatch_harness::main(&[
        Case::new("machine", machine),
        Case::new("comparison", comparison),
        Case::new("docker", docker),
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

/// Ansible on one machine, the site on the next, with no differences file: the
/// verdict must be `same`. The playbook is written to `<case dir>/ansible` and
/// Ansible starts there.
fn comparison(cx: &mut Context) -> CaseResult {
    let c = Comparison {
        ansible: Ansible::new(ansible_dir(cx)?, ANSIBLE_PLAYBOOK, json!({}))?,
        site: site()?,
        site_playbook: playbook::NAME.to_string(),
        site_args: Vec::new(),
        memory_gib: MEMORY_GIB,
        disk_gib: None,
        users: Vec::new(),
        differences: None,
        distro: None,
    };
    let compared = c.run(cx)?;
    // The comparison also passes `same_except_declared`, which needs a
    // differences file; with none given, the proof takes `same` only.
    if compared.report.verdict != Verdict::Same {
        return Err(format!(
            "the verdict is {}, not same",
            serde_json::to_string(&compared.report.verdict)?
        )
        .into());
    }
    cx.say("the captures are the same");
    Ok(())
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

/// The site binary: the file `TP_PROOF_SITE` names, or else the example
/// `proof-site` beside this binary.
fn site() -> Result<Site, CaseError> {
    let path = match std::env::var_os(SITE_ENV).filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            let exe = std::env::current_exe()
                .map_err(|e| format!("cannot find this binary's path: {e}"))?;
            exe.parent()
                .unwrap_or(Path::new("/"))
                .join("examples/proof-site")
        }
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
