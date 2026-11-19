//! Two unguarded ops on one subject that set one attribute to different
//! values are a trace error naming both call sites and both roles. Equal
//! values, different attributes, line edits and guarded ops are not.

use std::cell::RefCell;

use telepatch::engine::{Engine, EngineError};
use telepatch::testing::{FakeExecutor, block_on};
use telepatch::{Host, Playbook, PlaybookFuture, TraceError};

thread_local! {
    static LINES: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

/// Run an op expression and remember its source line.
macro_rules! at {
    ($e:expr) => {{
        LINES.with(|l| l.borrow_mut().push(line!()));
        $e
    }};
}

type Run = fn(Host<()>) -> PlaybookFuture;

/// `Ok(())` when the trace is clean, else the error text and the lines the
/// `at!` ops were on.
fn outcome(run: Run) -> Result<(), (String, Vec<u32>)> {
    LINES.with(|l| l.borrow_mut().clear());
    let host = super::common::ubuntu();
    let h = Host::new("web1", host.os.clone(), host.vars.clone());
    let mut engine = Engine::new(FakeExecutor::new());
    let r = block_on(engine.run_host(&Playbook::new("t", run), h));
    match r {
        Ok(()) => Ok(()),
        Err(EngineError::Playbook(e)) => Err((e.to_string(), LINES.with(|l| l.borrow().clone()))),
        other => panic!("expected ok or a playbook error, got {other:?}"),
    }
}

fn conflicts(run: Run, what: &str) {
    let (msg, lines) = outcome(run).expect_err("a conflict is a trace error");
    assert!(msg.contains("conflicting"), "{msg}");
    assert!(msg.contains(what), "no {what:?} in: {msg}");
    assert_eq!(lines.len(), 2, "{lines:?}");
    for l in lines {
        assert!(
            msg.contains(&format!("conflict.rs:{l}")),
            "no site line {l} in: {msg}"
        );
    }
    assert!(
        msg.contains("one") && msg.contains("two"),
        "roles in: {msg}"
    );
}

fn clean(run: Run) {
    if let Err((m, _)) = outcome(run) {
        panic!("expected no error: {m}");
    }
}

fn two(
    h: &Host<()>,
    a: impl FnOnce(&Host<()>),
    b: impl FnOnce(&Host<()>),
) -> Result<(), TraceError> {
    {
        let _r = h.role_enter("one");
        a(h);
    }
    {
        let _r = h.role_enter("two");
        b(h);
    }
    Ok(())
}

macro_rules! case {
    ($name:ident, $what:expr, $a:expr, $b:expr) => {
        #[test]
        fn $name() {
            fn run(h: Host<()>) -> PlaybookFuture {
                Box::pin(async move {
                    two(
                        &h,
                        |h| {
                            $a(h);
                        },
                        |h| {
                            $b(h);
                        },
                    )
                })
            }
            conflicts(run, $what);
        }
    };
}

macro_rules! ok_case {
    ($name:ident, $a:expr, $b:expr) => {
        #[test]
        fn $name() {
            fn run(h: Host<()>) -> PlaybookFuture {
                Box::pin(async move {
                    two(
                        &h,
                        |h| {
                            $a(h);
                        },
                        |h| {
                            $b(h);
                        },
                    )
                })
            }
            clean(run);
        }
    };
}

case!(
    file_content_differs,
    "content",
    |h: &Host<()>| at!(h.file("/etc/x").content("a")),
    |h: &Host<()>| at!(h.file("/etc/x").content("b"))
);
case!(
    file_present_vs_absent,
    "state",
    |h: &Host<()>| at!(h.file("/etc/x").content("a")),
    |h: &Host<()>| at!(h.file("/etc/x").absent())
);
case!(
    file_mode_differs,
    "mode",
    |h: &Host<()>| at!(h.file("/etc/x").content("a").mode(0o644)),
    |h: &Host<()>| at!(h.file("/etc/x").mode(0o600))
);
case!(
    file_owner_differs,
    "owner",
    |h: &Host<()>| at!(h.file("/etc/x").content("a").owner("alice")),
    |h: &Host<()>| at!(h.file("/etc/x").owner("bob:staff"))
);
case!(
    file_group_differs,
    "group",
    |h: &Host<()>| at!(h.file("/etc/x").content("a").owner("alice:wheel")),
    |h: &Host<()>| at!(h.file("/etc/x").owner(":staff"))
);
case!(
    unit_content_differs,
    "content",
    |h: &Host<()>| at!(h.unit("foo").content("[Service]\nA=1\n")),
    |h: &Host<()>| at!(h.unit("foo.service").content("[Service]\nA=2\n"))
);
case!(
    unit_present_vs_absent,
    "state",
    |h: &Host<()>| at!(h.unit("foo").content("a")),
    |h: &Host<()>| at!(h.unit("foo").absent())
);
case!(
    unit_drop_in_content_differs,
    "content",
    |h: &Host<()>| at!(h.unit("foo").drop_in("o.conf", "[Service]\nA=1\n")),
    |h: &Host<()>| at!(h.unit("foo.service").drop_in("o", "[Service]\nA=2\n"))
);
case!(
    unit_mode_differs,
    "mode",
    |h: &Host<()>| at!(h.unit("foo").content("a").mode(0o644)),
    |h: &Host<()>| at!(h.unit("foo").content("a").mode(0o600))
);
case!(
    svc_enabled_vs_disabled,
    "boot",
    |h: &Host<()>| at!(h.svc("docker").enabled()),
    |h: &Host<()>| at!(h.svc("docker.service").disabled())
);
case!(
    svc_enabled_vs_masked,
    "boot",
    |h: &Host<()>| at!(h.svc("docker").enabled()),
    |h: &Host<()>| at!(h.svc("docker").masked())
);
case!(
    svc_started_vs_stopped,
    "run",
    |h: &Host<()>| at!(h.svc("docker").started()),
    |h: &Host<()>| at!(h.svc("docker.service").stopped())
);
case!(
    pkg_installed_vs_absent,
    "state",
    |h: &Host<()>| at!(h.pkg(["git"])),
    |h: &Host<()>| at!(h.pkg(["git"]).absent())
);

ok_case!(
    equal_file_twice,
    |h: &Host<()>| at!(h.file("/etc/x").content("a").mode(0o644)),
    |h: &Host<()>| at!(h.file("/etc/x").content("a").mode(0o644))
);
ok_case!(
    different_attributes_compose,
    |h: &Host<()>| at!(h.file("/etc/x").content("a")),
    |h: &Host<()>| at!(h.file("/etc/x").mode(0o600).owner("bob"))
);
ok_case!(
    line_edits_compose,
    |h: &Host<()>| at!(h.file("/etc/x").line("a=1")),
    |h: &Host<()>| at!(h.file("/etc/x").line("b=2"))
);
ok_case!(
    equal_svc_twice,
    |h: &Host<()>| at!(h.svc("docker").enabled().started()),
    |h: &Host<()>| at!(h.svc("docker.service").enabled().started())
);
ok_case!(
    svc_boot_and_run_are_different_attributes,
    |h: &Host<()>| at!(h.svc("docker").enabled()),
    |h: &Host<()>| at!(h.svc("docker").stopped())
);
ok_case!(
    equal_pkg_twice,
    |h: &Host<()>| at!(h.pkg(["git"])),
    |h: &Host<()>| at!(h.pkg(["git"]))
);
ok_case!(
    different_pkg_sources_are_different_subjects,
    |h: &Host<()>| at!(h.pkg(["git"]).absent()),
    |h: &Host<()>| at!(h.pkg(["git"]).pip())
);
ok_case!(
    different_paths,
    |h: &Host<()>| at!(h.file("/etc/x").content("a")),
    |h: &Host<()>| at!(h.file("/etc/y").content("b"))
);

fn guarded_run(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        let probe = h.raw("true");
        h.file("/etc/g").content("a").when(probe.changed());
        h.file("/etc/g").absent();
        Ok(())
    })
}

#[test]
fn a_guarded_op_is_not_checked() {
    clean(guarded_run);
}

fn twice_run(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        for body in ["one", "two"] {
            let _r = h.role_enter("motd");
            at!(h.file("/etc/motd").content(body));
        }
        Ok(())
    })
}

#[test]
fn a_role_called_twice_with_different_vars_errs() {
    let (msg, lines) = outcome(twice_run).expect_err("conflict");
    assert!(msg.contains("conflicting content"), "{msg}");
    assert!(msg.contains("motd"), "{msg}");
    assert_eq!(lines.len(), 2);
}

fn twice_same_run(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        for _ in 0..2 {
            let _r = h.role_enter("motd");
            h.file("/etc/motd").content("same");
        }
        Ok(())
    })
}

#[test]
fn a_role_called_twice_with_the_same_vars_is_legal() {
    clean(twice_same_run);
}
