//! Docker cases of the built runner, started in a directory of stubs: a stub
//! Docker provider at `tests/docker-provider` and a stub `docker` first on
//! PATH. The runner is started with a `DOCKER_HOST` and a `DOCKER_CONTEXT` of
//! its own, and neither reaches a `docker`. No daemon is reached: the stub's
//! container has one group and starts no shell, so a case goes as far as its
//! first engine run and fails there.

mod support;

use support::{PROVIDER_ENV, TRANSPORT_ENV, calls, docker_provider, docker_stub, run, start};

#[test]
fn with_no_docker_provider_a_docker_case_run_by_name_fails_naming_the_path_and_runs_no_docker() {
    for case in [
        "docker_group_ubuntu_twice_unchanged",
        "docker_os_matches_fixture_for_every_upstream_image",
    ] {
        let (_d, p) = start();
        docker_stub(&p);
        let r = run(&p, &[case]);
        assert_eq!(r.code, 1, "{}", r.out);
        let lines: Vec<&str> = r.out.lines().skip(1).collect();
        assert_eq!(
            lines,
            vec![
                format!("start {case}"),
                format!(
                    "FAIL {case}: no docker provider at {}",
                    p.join("tests/docker-provider").display()
                ),
                "0 passed, 1 failed".to_string(),
            ],
            "{}",
            r.out
        );
        assert!(calls(&p.join("docker")).is_empty(), "{}", r.out);
    }
}

#[test]
fn a_cases_container_is_its_contexts_and_every_docker_it_runs_reaches_the_runs_daemon() {
    let (_d, p) = start();
    docker_stub(&p);
    docker_provider(&p);
    let case = "docker_group_ubuntu_twice_unchanged";
    let r = run(&p, &[case]);
    assert_eq!(r.code, 1, "{}", r.out);
    // the stub's container starts no shell, so the first engine run fails:
    // the reason is the moved body's own assertion
    let fail = format!("FAIL {case}: panicked: assertion `left == right` failed: run 1:");
    assert!(r.out.lines().any(|l| l.starts_with(&fail)), "{}", r.out);
    assert_eq!(
        r.out.lines().last(),
        Some("0 passed, 1 failed"),
        "{}",
        r.out
    );

    // the provider was asked once, and the daemon is the run's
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

    // the container is the context's: the harness named it and started it
    // plain, and removed it when the case ended
    let docker = calls(&p.join("docker"));
    let name = docker[0]
        .strip_prefix("[run][-d][--rm][--name][")
        .and_then(|s| s.split(']').next())
        .unwrap_or_else(|| panic!("{docker:?}"))
        .to_string();
    assert!(
        name.starts_with(&format!(
            "docker-group-ubuntu-twice-unchanged-{}-",
            r.label()
        )),
        "{name}"
    );
    let shell = format!("[exec][-i][{name}][bash]");
    let shells = docker.iter().filter(|c| **c == shell).count();
    assert!(shells >= 1, "{docker:?}");
    let mut want = vec![
        format!("[run][-d][--rm][--name][{name}][ubuntu:24.04][sleep][infinity]"),
        format!("[exec][{name}][getent][group][tpgroup]"),
        format!("[exec][{name}][getent][group][tpsys]"),
        format!("[exec][{name}][getent][group][root]"),
    ];
    want.extend(std::iter::repeat_n(shell, shells));
    want.push(format!("[rm][-f][{name}]"));
    assert_eq!(docker, want);

    // every docker got the provider's endpoint: the case's own from
    // Docker::command(), the engine's from Docker::transport(). The runner's
    // own DOCKER_HOST and DOCKER_CONTEXT reached none.
    let mut env = vec![PROVIDER_ENV; 4];
    env.extend(std::iter::repeat_n(TRANSPORT_ENV, shells));
    env.push(PROVIDER_ENV);
    assert_eq!(r.read_lines("docker.env"), env);
    let mut order = vec![
        "check",
        "up",
        "docker run",
        "docker exec",
        "docker exec",
        "docker exec",
    ];
    order.extend(std::iter::repeat_n("docker exec", shells));
    order.extend(["docker rm", "down"]);
    assert_eq!(r.read_lines("order"), order);
}
