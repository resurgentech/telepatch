//! Live: the `group` primitive on ubuntu:24.04 and rockylinux/rockylinux:10
//! through the executor over `docker exec`. Run 1 creates a plain and a
//! system group (and leaves `root`, which exists, alone); run 2 changes
//! nothing. Run with `just test-live group_`.

use std::process::Stdio;

use telepatch::executor::{HostSpec, RunOpts, Stdout, Target, run};
use telepatch::report::{HostStatus, Report};
use telepatch::{Host, Playbook, PlaybookFuture};
use telepatch_harness::{Case, Context};

use super::{Container, case};

fn pb_run(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        h.group("tpgroup");
        h.group("tpsys").system();
        h.group("root");
        Ok(())
    })
}

fn go(ctr: &Container) -> Report {
    let pb = Playbook::new("group", pb_run);
    run(
        &pb,
        vec![HostSpec {
            groups: Vec::new(),
            name: "c".into(),
            target: Target::Docker(ctr.transport().container("c", &ctr.name)),
            vars: (),
        }],
        RunOpts {
            stdout: Stdout::Inherit,
            ..Default::default()
        },
    )
}

/// `getent group n` in the container: the gid, or `None` when absent.
fn gid(ctr: &Container, name: &str) -> Option<u32> {
    let o = ctr
        .docker()
        .args(["exec", &ctr.name, "getent", "group", name])
        .stdin(Stdio::null())
        .output()
        .expect("docker exec");
    if !o.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&o.stdout).into_owned();
    Some(line.trim().split(':').nth(2).unwrap().parse().unwrap())
}

fn twice(cx: &mut Context, image: &str) {
    let ctr = Container::start(cx, image);
    assert_eq!(gid(&ctr, "tpgroup"), None);
    assert_eq!(gid(&ctr, "tpsys"), None);
    let root_gid = gid(&ctr, "root").expect("root group");

    let r1 = go(&ctr);
    println!("{}", r1.render());
    assert_eq!(r1.exit_code(), 0, "run 1:\n{}", r1.render());
    assert_eq!(r1.hosts[0].status, HostStatus::Changed);
    assert!(r1.render().contains("group tpgroup: will create"));
    assert!(!r1.render().contains("group root: will create"));
    let plain = gid(&ctr, "tpgroup").expect("tpgroup created");
    let sys = gid(&ctr, "tpsys").expect("tpsys created");
    assert!(plain >= 1000, "plain group gid {plain}");
    assert!(sys < 1000, "system group gid {sys}");
    assert_eq!(gid(&ctr, "root"), Some(root_gid));

    let r2 = go(&ctr);
    println!("{}", r2.render());
    assert_eq!(r2.exit_code(), 0, "run 2:\n{}", r2.render());
    assert_eq!(r2.hosts[0].status, HostStatus::Ok);
    assert!(r2.hosts[0].ops.iter().any(|o| o.desc == "group tpgroup"));
    assert!(r2.hosts[0].will_create.is_empty());
    for o in &r2.hosts[0].ops {
        assert!(!o.changed, "run 2 changed {}: {}", o.id, o.desc);
    }
    assert_eq!(gid(&ctr, "tpgroup"), Some(plain));
    assert_eq!(gid(&ctr, "tpsys"), Some(sys));
}

fn group_ubuntu_twice_unchanged(cx: &mut Context) {
    twice(cx, "ubuntu:24.04");
}

fn group_rocky_twice_unchanged(cx: &mut Context) {
    twice(cx, "rockylinux/rockylinux:10");
}

/// The cases of this file, in the order they run.
pub fn cases() -> Vec<Case> {
    vec![
        case("group_ubuntu_twice_unchanged", group_ubuntu_twice_unchanged),
        case("group_rocky_twice_unchanged", group_rocky_twice_unchanged),
    ]
}
