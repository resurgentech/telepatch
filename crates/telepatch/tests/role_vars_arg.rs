//! A role takes its vars as an argument: `r<V>(h: &Host<V>, vars: &RVars)`
//! is generic over the site's vars type, so a library role is called from
//! playbooks whose `V` differ, with `&h.vars.<section>`. Plans are traced
//! through `cli plan --shell` under `testing::sandbox()`.

use serde::Deserialize;
use telepatch::cli::run_with_args;
use telepatch::transport::local::LocalTransport;
use telepatch::transport::ssh::SshTransport;
use telepatch::{Host, Node, Playbook, PlaybookFuture, TraceError, role, sh};

/// The role's own vars.
struct RVars {
    word: String,
}

#[role]
async fn r<V>(h: &Host<V>, vars: &RVars) -> Result<(), TraceError> {
    let w = &vars.word;
    sh!(h, "echo r-{w}");
    Ok(())
}

#[role]
async fn other(h: &Host<A>) -> Result<(), TraceError> {
    sh!(h, "echo other-body");
    Ok(())
}

#[derive(Deserialize, Default, Clone)]
struct A {
    r: AR,
}
#[derive(Deserialize, Default, Clone)]
struct AR {
    word: String,
}

#[derive(Deserialize, Default, Clone)]
struct B {
    unrelated: String,
}

fn host<V>(v: V, only: &[&str]) -> Host<V> {
    Host::new(
        "t",
        telepatch::facts::os::Os::parse("ID=debian\nVERSION_ID=12\n").unwrap(),
        std::rc::Rc::new(v),
    )
    .with_only(only.iter().copied())
}

fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    let mut f = Box::pin(f);
    match f
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(v) => v,
        std::task::Poll::Pending => panic!("pending"),
    }
}

fn marks<V>(h: &Host<V>) -> Vec<String> {
    h.snapshot()
        .nodes
        .iter()
        .map(|n| match n {
            Node::RoleBegin(s) => format!("begin {s}"),
            Node::RoleEnd(s) => format!("end {s}"),
            Node::Op(_) => "op".into(),
            _ => "other".into(),
        })
        .collect()
}

fn rv(word: &str) -> RVars {
    RVars { word: word.into() }
}

fn pa(h: Host<A>) -> PlaybookFuture {
    Box::pin(async move {
        let v = rv(&h.vars.r.word);
        r(&h, &v).await?;
        other(&h).await
    })
}

fn pb(h: Host<B>) -> PlaybookFuture {
    Box::pin(async move {
        let v = rv(&h.vars.unrelated);
        r(&h, &v).await
    })
}

fn pc(h: Host<A>) -> PlaybookFuture {
    Box::pin(async move {
        r(&h, &rv("one")).await?;
        r(&h, &rv("two")).await
    })
}

fn plan(
    pb: Playbook<impl Clone + Default + for<'d> Deserialize<'d> + 'static>,
    extra: &[&str],
) -> (String, i32) {
    let sb = telepatch::testing::sandbox();
    let name = pb.name.to_string();
    let mut a = vec![
        "pb".to_string(),
        "plan".into(),
        name,
        "--distro".into(),
        "ubuntu2404".into(),
        // the working view: its role headings and script lines are read here
        "--shell".into(),
    ];
    a.extend(extra.iter().map(|s| s.to_string()));
    run_with_args(
        &a,
        &[pb],
        || LocalTransport::new().uid(0).sandboxed(&sb),
        SshTransport::new,
    )
}

#[test]
fn generic_role_with_vars_arg_two_playbooks_with_different_v() {
    let (a, code) = plan(Playbook::new("pa", pa), &[]);
    assert_eq!(code, 0, "{a}");
    assert!(a.contains("role r") && a.contains("echo r-"), "{a}");
    assert!(a.contains("echo other-body"), "{a}");
    let (b, code) = plan(Playbook::new("pb", pb), &[]);
    assert_eq!(code, 0, "{b}");
    assert!(b.contains("role r") && b.contains("echo r-"), "{b}");
    assert!(!b.contains("other-body"), "{b}");
}

#[test]
fn generic_role_called_twice_is_two_blocks_with_both_bodies() {
    // The rendered plan folds one role name into one heading; the trace
    // keeps two begin/end pairs.
    let (out, code) = plan(Playbook::new("pc", pc), &[]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("echo r-'one'") && out.contains("echo r-'two'"),
        "{out}"
    );
    let h = host(5u8, &[]);
    block_on(async {
        r(&h, &rv("one")).await.unwrap();
        r(&h, &rv("two")).await.unwrap();
    });
    assert_eq!(
        marks(&h),
        ["begin r", "op", "end r", "begin r", "op", "end r"]
    );
}

#[test]
fn only_selects_the_generic_role_and_skips_others() {
    let h = host(A::default(), &["r"]);
    block_on(async {
        r(&h, &rv("x")).await.unwrap();
        other(&h).await.unwrap();
    });
    assert_eq!(
        marks(&h),
        ["begin r", "op", "end r", "begin other", "end other"]
    );
    assert_eq!(h.not_selected_roles(), ["other"]);
    let h = host(A::default(), &["other"]);
    block_on(async {
        r(&h, &rv("x")).await.unwrap();
        other(&h).await.unwrap();
    });
    assert_eq!(
        marks(&h),
        ["begin r", "end r", "begin other", "op", "end other"]
    );
}

#[test]
fn a_skipped_generic_role_returns_ok() {
    let h = host(5u8, &["something_else"]);
    let v = rv("x");
    assert!(block_on(r(&h, &v)).is_ok());
    assert_eq!(h.not_selected_roles(), ["r"]);
    assert_eq!(marks(&h), ["begin r", "end r"]);
}
