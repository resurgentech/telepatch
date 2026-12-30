//! The short role form and `#[playbook]`. `#[role]` takes a plain `fn`, no
//! result type and a bare `&Host`; `#[playbook]` writes the entry function
//! `Playbook::new` takes. The long form is still a role. Playbooks run
//! through the engine with the fake executor, so nothing here reaches a host.

// A playbook written as a plain `fn` that awaits nothing (`ops_only`) is
// not an async function its author wrote, so the lint that asks them to
// remove `async` stays quiet for it. `just lint` holds this file to that.
#![deny(clippy::unused_async)]

use std::rc::Rc;

use telepatch::engine::{Engine, EngineError};
use telepatch::facts::os::Family::{Arch, Debian};
use telepatch::facts::os::Os;
use telepatch::facts::query::Fact;
use telepatch::testing::{FakeExecutor, block_on, plan_for};
use telepatch::{
    Host, Node, OpNode, OpSpec, Playbook, PlaybookFuture, RunAs, TraceError, Value, playbook, role,
    sh,
};

// ---- the role of the page's section "The file", as written there ----

#[role]
fn tmux(h: &Host) {
    match h.os.family {
        Debian | Arch => h.pkg(["tmux", "tmuxp"]),
        _ => h.pkg(["tmux"]),
    }
}

#[playbook]
fn tmux_site(h: &Host<()>) {
    tmux(h).await;
}

// ---- roles written with a plain fn ----

/// Awaits a fact.
#[role]
fn reads_a_fact(h: &Host) {
    if h.exists("/etc/tp-short").await {
        sh!(h, "echo there");
    } else {
        sh!(h, "echo absent");
    }
}

/// Awaits another role.
#[role]
fn calls_a_role(h: &Host) {
    sh!(h, "echo before");
    tmux(h).await;
}

#[playbook]
fn awaits_site(h: &Host<()>) {
    reads_a_fact(h).await;
    calls_a_role(h).await;
}

// ---- no written return type ----

/// Ends in an `if` whose arms are file handles.
#[role]
fn ends_in_a_handle(h: &Host<bool>) {
    if *h.vars {
        h.file("/etc/tp-yes").content("yes\n")
    } else {
        h.file("/etc/tp-no").content("no\n")
    }
}

/// Ends in a `sh!` with no semicolon, and leaves early with `return;`.
#[role]
fn leaves_early(h: &Host<bool>) {
    if *h.vars {
        return;
    }
    sh!(h, "echo late")
}

/// Ends in an `if` with no `else`, which is nothing already.
#[role]
fn ends_in_nothing(h: &Host<bool>) {
    if *h.vars {
        sh!(h, "echo one");
    }
}

// ---- a written Result ----

fn wanted(word: &str) -> Result<(), TraceError> {
    if word.is_empty() {
        return Err(TraceError::new("no word"));
    }
    Ok(())
}

#[role]
fn fallible(h: &Host<String>) -> Result<(), TraceError> {
    wanted(&h.vars)?;
    let w = &h.vars;
    sh!(h, "echo {w}");
    Ok(())
}

/// The same role in the long form, with the entry function written by hand.
#[role]
async fn long_fallible(h: &Host<String>) -> Result<(), TraceError> {
    wanted(&h.vars)?;
    let w = &h.vars;
    sh!(h, "echo {w}");
    Ok(())
}

fn long_entry(h: Host<String>) -> PlaybookFuture {
    Box::pin(async move { long_fallible(&h).await })
}

// ---- a bare &Host is generic over the site's vars ----

/// A role's own vars, taken as an argument.
struct WordVars {
    word: String,
}

struct A {
    word: WordVars,
}

struct B;

#[role]
fn shared(h: &Host) {
    sh!(h, "echo shared");
}

#[role]
fn with_vars(h: &Host, vars: &WordVars) {
    let w = &vars.word;
    sh!(h, "echo {w}");
}

/// A role that has a type parameter of its own beside the bare host.
#[role]
fn shows<T: std::fmt::Display>(h: &Host, what: T) {
    let w = what.to_string();
    sh!(h, "echo {w}");
}

/// A file may already have a type named as the type parameter the long form
/// writes by hand; a short role beside it still means that type.
mod beside_a_type_named_v {
    use telepatch::{Host, role, sh};

    pub struct V(pub &'static str);

    #[role]
    pub fn names_v(h: &Host, v: &V) {
        let w = v.0;
        sh!(h, "echo {w}");
    }
}
use beside_a_type_named_v::names_v;

#[playbook]
fn site_a(h: &Host<A>) {
    shared(h).await;
    with_vars(h, &h.vars.word).await;
    shows(h, 7).await;
    names_v(h, &beside_a_type_named_v::V("v")).await;
}

#[playbook]
fn site_b(h: &Host<B>) {
    // The one type parameter is the site's vars, as it is written by hand
    // in the long form.
    shared::<B>(h).await;
}

// ---- the four kinds of playbook ----

#[playbook]
fn plain_nothing(h: &Host<String>) {
    if h.vars.is_empty() {
        return;
    }
    shared(h).await;
    sh!(h, "echo plain-nothing")
}

/// Awaits nothing, under a plain `fn`.
#[playbook]
fn ops_only(h: &Host<String>) {
    sh!(h, "echo ops-only")
}

#[playbook]
fn plain_result(h: &Host<String>) -> Result<(), TraceError> {
    fallible(h).await?;
    sh!(h, "echo plain-result");
    Ok(())
}

#[playbook]
async fn async_nothing(h: &Host<String>) {
    shared(h).await;
    sh!(h, "echo async-nothing");
}

/// Kept on the entry function, as are the attributes.
#[playbook]
#[allow(clippy::needless_return)]
pub async fn async_result(h: &Host<String>) -> Result<(), TraceError> {
    fallible(h).await?;
    sh!(h, "echo async-result");
    return Ok(());
}

// ---- helpers ----

fn word(op: &OpNode) -> String {
    match &op.spec {
        OpSpec::Pkg(p) => format!("pkg {}", p.names.join(" ")),
        OpSpec::Shell(s) => format!("sh {}", s.cmd),
        OpSpec::File(_) => {
            let keys: Vec<String> = op.writes.iter().map(|k| k.to_string()).collect();
            format!("file {}", keys.join(" "))
        }
        _ => "op".into(),
    }
}

/// The trace, one word per node.
fn marks<V>(h: &Host<V>) -> Vec<String> {
    h.snapshot()
        .nodes
        .iter()
        .map(|n| match n {
            Node::RoleBegin(s) => format!("begin {s}"),
            Node::RoleEnd(s) => format!("end {s}"),
            Node::Op(op) => word(op),
            Node::FactRead { .. } => "read".into(),
            _ => "other".into(),
        })
        .collect()
}

fn host<V>(distro: &str, vars: V) -> Host<V> {
    Host::new(distro, Os::fixture(distro).unwrap(), Rc::new(vars))
}

/// What the engine made of a playbook on one host.
struct Ran {
    result: Result<(), EngineError>,
    /// The trace, as [`marks`].
    marks: Vec<String>,
    /// Each op the executor received, with the role it was traced under.
    applied: Vec<(String, String)>,
}

fn run_with<V>(distro: &str, pb: &Playbook<V>, vars: V, fake: FakeExecutor) -> Ran {
    let h = host(distro, vars);
    let mut engine = Engine::new(fake);
    let result = block_on(engine.run_host(pb, h.clone()));
    let applied = engine
        .executor
        .windows
        .iter()
        .flat_map(|(_, w)| w.ops.iter())
        .map(|op| {
            let roles: Vec<&str> = op.members.iter().map(|m| m.role.as_str()).collect();
            (roles.join(" + "), word(&op.node))
        })
        .collect();
    Ran {
        result,
        marks: marks(&h),
        applied,
    }
}

fn run<V>(distro: &str, pb: &Playbook<V>, vars: V) -> Ran {
    run_with(distro, pb, vars, FakeExecutor::new())
}

fn pairs(want: &[(&str, &str)]) -> Vec<(String, String)> {
    want.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

// ---- the tests ----

#[test]
fn the_pages_role_planned_for_ubuntu2404_is_one_package_op_under_the_role_tmux() {
    let pb = Playbook::new("tmux", tmux_site);
    let ran = run("ubuntu2404", &pb, ());
    ran.result.unwrap();
    assert_eq!(ran.marks, ["begin tmux", "pkg tmux tmuxp", "end tmux"]);
    assert_eq!(ran.applied, pairs(&[("tmux", "pkg tmux tmuxp")]));
    let plan = plan_for("ubuntu2404", &pb, ());
    assert!(plan.contains("tmux") && plan.contains("tmuxp"), "{plan}");
    // The other arm, on a family the first arm does not name.
    let ran = run("rockylinux9", &pb, ());
    assert_eq!(ran.applied, pairs(&[("tmux", "pkg tmux")]));
}

#[test]
fn a_role_written_with_fn_awaits_a_fact() {
    let pb = Playbook::new("awaits", awaits_site);
    let ran = run("ubuntu2404", &pb, ());
    ran.result.unwrap();
    assert_eq!(
        ran.marks[..4],
        [
            "begin reads_a_fact",
            "read",
            "sh echo absent",
            "end reads_a_fact"
        ]
    );
    let there = FakeExecutor::new().answer(
        RunAs::root_shell(),
        Fact::exists("/etc/tp-short"),
        Value::Exists(true),
    );
    let ran = run_with("ubuntu2404", &pb, (), there);
    ran.result.unwrap();
    assert_eq!(
        ran.marks[..4],
        [
            "begin reads_a_fact",
            "read",
            "sh echo there",
            "end reads_a_fact"
        ]
    );
}

#[test]
fn a_role_written_with_fn_awaits_another_role() {
    let ran = run("ubuntu2404", &Playbook::new("awaits", awaits_site), ());
    ran.result.unwrap();
    assert_eq!(
        ran.marks[4..],
        [
            "begin calls_a_role",
            "sh echo before",
            "begin tmux",
            "pkg tmux tmuxp",
            "end tmux",
            "end calls_a_role"
        ]
    );
    assert!(
        ran.applied.contains(&(
            "calls_a_role > tmux".to_string(),
            "pkg tmux tmuxp".to_string()
        )),
        "{:?}",
        ran.applied
    );
}

#[test]
fn a_role_with_no_return_type_may_end_in_an_expression_of_any_type() {
    let h = host("debian12", true);
    let () = block_on(ends_in_a_handle(&h));
    assert_eq!(
        marks(&h),
        [
            "begin ends_in_a_handle",
            "file file:/etc/tp-yes",
            "end ends_in_a_handle"
        ]
    );
    let h = host("debian12", false);
    let () = block_on(ends_in_a_handle(&h));
    assert_eq!(
        marks(&h),
        [
            "begin ends_in_a_handle",
            "file file:/etc/tp-no",
            "end ends_in_a_handle"
        ]
    );
    let h = host("debian12", true);
    let () = block_on(ends_in_nothing(&h));
    assert_eq!(
        marks(&h),
        [
            "begin ends_in_nothing",
            "sh echo one",
            "end ends_in_nothing"
        ]
    );
}

#[test]
fn return_leaves_a_role_with_no_return_type_early_and_still_ends_it() {
    let h = host("debian12", true);
    let () = block_on(leaves_early(&h));
    assert_eq!(marks(&h), ["begin leaves_early", "end leaves_early"]);
    let h = host("debian12", false);
    let () = block_on(leaves_early(&h));
    assert_eq!(
        marks(&h),
        ["begin leaves_early", "sh echo late", "end leaves_early"]
    );
}

#[test]
fn a_result_and_a_question_mark_work_under_fn_as_under_async_fn() {
    let h = host("debian12", "w".to_string());
    block_on(fallible(&h)).unwrap();
    block_on(long_fallible(&h)).unwrap();
    assert_eq!(
        marks(&h),
        [
            "begin fallible",
            "sh echo 'w'",
            "end fallible",
            "begin long_fallible",
            "sh echo 'w'",
            "end long_fallible"
        ]
    );
    let h = host("debian12", String::new());
    let short = block_on(fallible(&h)).unwrap_err();
    let long = block_on(long_fallible(&h)).unwrap_err();
    assert_eq!(short.message, "no word");
    assert_eq!(short.to_string(), long.to_string());
    assert_eq!(
        marks(&h),
        [
            "begin fallible",
            "end fallible",
            "begin long_fallible",
            "end long_fallible"
        ]
    );
}

#[test]
fn a_bare_host_role_is_called_from_two_playbooks_whose_vars_differ_and_is_registered_once() {
    let a = A {
        word: WordVars { word: "a".into() },
    };
    let ran = run("ubuntu2404", &Playbook::new("site_a", site_a), a);
    ran.result.unwrap();
    assert_eq!(
        ran.applied,
        pairs(&[
            ("shared", "sh echo shared"),
            ("with_vars", "sh echo 'a'"),
            ("shows", "sh echo '7'"),
            ("names_v", "sh echo 'v'"),
        ])
    );
    let ran = run("ubuntu2404", &Playbook::new("site_b", site_b), B);
    ran.result.unwrap();
    assert_eq!(ran.applied, pairs(&[("shared", "sh echo shared")]));
    let listed = |name: &str| {
        telepatch::role::ROLES
            .iter()
            .filter(|r| r.name == name)
            .count()
    };
    for name in [
        "shared",
        "tmux",
        "with_vars",
        "shows",
        "names_v",
        "fallible",
    ] {
        assert_eq!(listed(name), 1, "{name}");
        assert_eq!(
            telepatch::roles().iter().filter(|r| **r == name).count(),
            1,
            "{name}"
        );
    }
    assert_eq!(__tp_role_name_shared, "shared");
    assert_eq!(telepatch::role::check_unique_roles(), Ok(()));
}

#[test]
fn a_short_role_takes_its_vars_as_an_argument() {
    let h = host("debian12", ());
    let vars = WordVars {
        word: "mine".into(),
    };
    let () = block_on(with_vars(&h, &vars));
    assert_eq!(
        marks(&h),
        ["begin with_vars", "sh echo 'mine'", "end with_vars"]
    );
}

#[test]
fn only_skips_a_short_roles_body_and_still_records_its_begin_and_end() {
    let h = host("ubuntu2404", String::new()).with_only(["shared"]);
    block_on(async {
        tmux(&h).await;
        shared(&h).await;
        // Skipped, so its body never asks for the word it would refuse.
        fallible(&h).await.unwrap();
    });
    assert_eq!(
        marks(&h),
        [
            "begin tmux",
            "end tmux",
            "begin shared",
            "sh echo shared",
            "end shared",
            "begin fallible",
            "end fallible"
        ]
    );
    assert_eq!(h.not_selected_roles(), ["tmux", "fallible"]);
    let h = host("ubuntu2404", ()).with_only(["tmux"]);
    block_on(async {
        tmux(&h).await;
        shared(&h).await;
    });
    assert_eq!(
        marks(&h),
        [
            "begin tmux",
            "pkg tmux tmuxp",
            "end tmux",
            "begin shared",
            "end shared"
        ]
    );
}

#[test]
fn each_kind_of_playbook_runs_through_the_engine() {
    let w = || "w".to_string();
    let ran = run(
        "debian12",
        &Playbook::new("plain_nothing", plain_nothing),
        w(),
    );
    ran.result.unwrap();
    assert_eq!(
        ran.applied,
        pairs(&[("shared", "sh echo shared"), ("", "sh echo plain-nothing")])
    );
    let ran = run(
        "debian12",
        &Playbook::new("plain_result", plain_result),
        w(),
    );
    ran.result.unwrap();
    assert_eq!(
        ran.applied,
        pairs(&[("fallible", "sh echo 'w'"), ("", "sh echo plain-result")])
    );
    let ran = run(
        "debian12",
        &Playbook::new("async_nothing", async_nothing),
        w(),
    );
    ran.result.unwrap();
    assert_eq!(
        ran.applied,
        pairs(&[("shared", "sh echo shared"), ("", "sh echo async-nothing")])
    );
    let ran = run(
        "debian12",
        &Playbook::new("async_result", async_result),
        w(),
    );
    ran.result.unwrap();
    assert_eq!(
        ran.applied,
        pairs(&[("fallible", "sh echo 'w'"), ("", "sh echo async-result")])
    );
    let ran = run("debian12", &Playbook::new("ops_only", ops_only), w());
    ran.result.unwrap();
    assert_eq!(ran.applied, pairs(&[("", "sh echo ops-only")]));
    // `return;` leaves a playbook that returns nothing, and the run is fine.
    let ran = run(
        "debian12",
        &Playbook::new("plain_nothing", plain_nothing),
        String::new(),
    );
    ran.result.unwrap();
    assert!(ran.applied.is_empty(), "{:?}", ran.applied);
}

#[test]
fn an_error_a_playbook_returns_with_a_question_mark_reaches_the_engine_as_it_does_today() {
    let today = match run(
        "debian12",
        &Playbook::new("long", long_entry),
        String::new(),
    )
    .result
    {
        Err(EngineError::Playbook(e)) => e,
        other => panic!("the hand-written entry: expected a playbook error, got {other:?}"),
    };
    assert_eq!(today.message, "no word");
    let plain: Playbook<String> = Playbook::new("plain_result", plain_result);
    let asynk: Playbook<String> = Playbook::new("async_result", async_result);
    for pb in [&plain, &asynk] {
        let ran = run("debian12", pb, String::new());
        match ran.result {
            Err(EngineError::Playbook(e)) => {
                assert_eq!(e.message, "no word", "{}", pb.name);
                assert_eq!(e.to_string(), today.to_string(), "{}", pb.name);
            }
            other => panic!("{}: expected a playbook error, got {other:?}", pb.name),
        }
        assert!(ran.applied.is_empty(), "{}: {:?}", pb.name, ran.applied);
        assert_eq!(ran.marks, ["begin fallible", "end fallible"], "{}", pb.name);
    }
}
