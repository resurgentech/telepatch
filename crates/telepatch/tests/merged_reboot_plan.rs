//! T163: a merged `pkg` op whose members are only partly `.needs_reboot()`
//! names the marked members in its plan line. The run-time marking is per
//! member and is pinned by the unit test
//! `reboot::tests::a_merged_op_marks_only_the_marked_members_that_changed`.

use std::rc::Rc;

use telepatch::facts::os::Os;
use telepatch::testing::FixtureHost;
use telepatch::{Host, Playbook, PlaybookFuture};

fn os() -> Os {
    Os::parse("ID=debian\nVERSION_ID=12\n").unwrap()
}

fn plan_of(run: fn(Host<()>) -> PlaybookFuture) -> String {
    let pb = Playbook::new("pb", run);
    telepatch::testing::plan(&pb, &FixtureHost::new("h1", os(), Rc::new(())))
}

fn partly(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        h.pkg(["tp-driver", "tp-dkms"]).needs_reboot();
        h.pkg(["tp-toolkit"]);
        Ok(())
    })
}

fn all_marked(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        h.pkg(["tp-a"]).needs_reboot();
        h.pkg(["tp-b"]).needs_reboot();
        Ok(())
    })
}

fn unmerged(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        h.pkg(["tp-a"]).needs_reboot();
        Ok(())
    })
}

#[test]
fn a_partly_marked_merged_pkg_op_names_its_marked_members() {
    let plan = plan_of(partly);
    assert!(plan.contains("merged from"), "{plan}");
    insta::assert_snapshot!(plan);
}

#[test]
fn an_all_marked_merged_op_and_an_unmerged_op_keep_the_plain_text() {
    let plan = plan_of(all_marked);
    assert!(plan.contains("merged from"), "{plan}");
    assert!(
        plan.contains(" needs_reboot\n") || plan.contains(" needs_reboot "),
        "{plan}"
    );
    assert!(!plan.contains("needs_reboot ["), "{plan}");
    let plan = plan_of(unmerged);
    assert!(!plan.contains("needs_reboot ["), "{plan}");
    assert!(plan.contains("needs_reboot"), "{plan}");
}
