//! The sshd container of the SSH cases, with the built runner started in a
//! directory of stubs: a stub Docker provider, and a stub `docker`,
//! `ssh-keygen` and `ssh` first on PATH. The container is asked of the case's
//! context with port 22 published, and the case dials what the container
//! says: the endpoint's connect address and the host port the harness
//! picked. The stub `ssh` refuses, so the case fails at its first shell and
//! nothing is run anywhere.

mod support;

use support::{PROVIDER_ENV, calls, docker_provider, docker_stub, run, ssh_stubs, start};

const CASE: &str = "docker_ssh_root_shell_auth_and_sudo_against_sshd";

#[test]
fn an_ssh_case_gets_its_sshd_with_port_22_published_and_dials_what_the_container_says() {
    let (_d, p) = start();
    docker_stub(&p);
    docker_provider(&p);
    ssh_stubs(&p);
    let r = run(&p, &[CASE]);
    assert_eq!(r.code, 1, "{}", r.out);
    // the stub ssh refuses: the reason is the body's own first assertion
    let fail = format!("FAIL {CASE}: panicked: Some(");
    assert!(r.out.lines().any(|l| l.starts_with(&fail)), "{}", r.out);

    // one docker run: the harness's name, the first port of the range on
    // the publish address, the key and the sshd arguments as variables, and
    // the setup script as the command
    let docker = calls(&p.join("docker"));
    let name = docker[0]
        .strip_prefix("[run][-d][--rm][--name][")
        .and_then(|s| s.split(']').next())
        .unwrap_or_else(|| panic!("{docker:?}"))
        .to_string();
    assert!(
        name.starts_with(&format!(
            "docker-ssh-root-shell-auth-and-sudo-against-sshd-{}-",
            r.label()
        )),
        "{name}"
    );
    assert_eq!(
        docker[0],
        format!(
            "[run][-d][--rm][--name][{name}][-p][127.0.0.1:42201:22][-e][TP_PUBKEY=ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIStandIn tp-live][-e][TP_SSHD_ARGS=][ubuntu:24.04][bash][-c][set -e"
        )
    );
    let runs = docker.iter().filter(|c| c.starts_with("[run]")).count();
    assert_eq!(runs, 1, "{docker:?}");
    // the script is the command's last word, and the wait read the logs
    let logs = format!("[logs][{name}]");
    let at = docker.iter().position(|c| *c == logs).unwrap();
    assert_eq!(docker[at - 1], "]", "{docker:?}");
    assert_eq!(
        docker[at - 2],
        "exec /usr/sbin/sshd -D -e $TP_SSHD_ARGS",
        "{docker:?}"
    );
    assert_eq!(docker.last(), Some(&format!("[rm][-f][{name}]")));
    assert_eq!(docker.len(), at + 2, "{docker:?}");
    // each of the three reached the provider's daemon
    assert_eq!(r.read_lines("docker.env"), vec![PROVIDER_ENV; 3]);

    // the case dialled the endpoint's connect address and the host port,
    // with the key that was made for it
    let ssh = calls(&p.join("ssh"));
    assert!(!ssh.is_empty(), "{}", r.out);
    for call in &ssh {
        assert!(
            call.contains("192.0.2.20") && call.contains("42201"),
            "{call}"
        );
        assert!(call.contains("id_tp]"), "{call}");
    }
    assert_eq!(
        r.read_lines("order"),
        [
            "check",
            "up",
            "docker run",
            "docker logs",
            "docker rm",
            "down"
        ]
    );
}
