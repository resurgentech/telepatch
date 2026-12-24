//! Live: the SSH transport against the sshd container
//! (`sshd_container`): a root shell through sudo and `os` read through it,
//! a wrong key, a user without sudo, more masters when sshd allows one
//! session each, a user shell, and a port nothing listens on. Needs `ssh`
//! and `ssh-keygen` here and the network for apt in the container. Run with
//! `just test-live ssh_`.

use telepatch::trace::Principal;
use telepatch::transport::{Limit, Transport, read_os};
use telepatch_harness::{Case, Context};

use super::sshd_container::{Sshd, keygen, none_left, run_raw_op, ssh_processes, transport};
use super::{block_on, case, fixture};

async fn ssh_root_shell_auth_and_sudo_against_sshd(cx: &mut Context<'_>) {
    let d = Sshd::start(cx);

    // tp: root shell, `os` equals the ubuntu2404 fixture.
    let t = transport(&d.key);
    let dest = d.dest("tp");
    let mut s = t.open(&dest, &Principal::Root, 1).await;
    assert!(s.limit.is_none(), "{:?}: {:?}", s.limit, t.message(&dest));
    let mut sh = s.got.remove(0);
    assert_eq!(sh.user(), "root");
    let os = read_os(&mut sh).await.unwrap();
    assert_eq!(os, fixture("ubuntu2404"));
    println!("tp: root shell, os = {os:?}");
    assert!(
        !ssh_processes().is_empty(),
        "master and channel are running"
    );
    t.close().await;
    none_left().await;
    drop(sh);

    // Wrong key: AuthFailed.
    let t = transport(&d.wrong_key);
    let s = t.open(&dest, &Principal::Root, 1).await;
    assert!(s.got.is_empty());
    assert_eq!(s.limit, Some(Limit::AuthFailed), "{:?}", t.message(&dest));
    println!("wrong key: {:?}: {:?}", s.limit, t.message(&dest));

    // nosudo: SudoRefused, with sudo's own words kept.
    let t2 = transport(&d.key);
    let nd = d.dest("nosudo");
    let s = t2.open(&nd, &Principal::Root, 1).await;
    assert!(s.got.is_empty());
    assert_eq!(s.limit, Some(Limit::SudoRefused), "{:?}", t2.message(&nd));
    let msg = t2.message(&nd).unwrap();
    assert!(msg.contains("sudo"), "{msg}");
    println!("nosudo: {:?}: {msg:?}", s.limit);

    drop(t);
    drop(t2);
    none_left().await;
}

async fn ssh_max_sessions_opens_masters_and_user_shells(cx: &mut Context<'_>) {
    let d = Sshd::start_with(cx, "-o MaxSessions=1");
    let t = transport(&d.key);
    let dest = d.dest("tp");

    // MaxSessions 1: three channels need three masters.
    let mut s = t.open(&dest, &Principal::Root, 3).await;
    assert_eq!(s.got.len(), 3, "{:?}: {:?}", s.limit, t.message(&dest));
    assert!(s.limit.is_none());
    let masters = || {
        ssh_processes()
            .iter()
            .filter(|p| p.contains("ControlMaster=yes"))
            .count()
    };
    assert_eq!(masters(), 3, "{:#?}", ssh_processes());
    println!("MaxSessions 1: want 3, got 3, masters {}", masters());
    for sh in s.got.iter_mut() {
        assert_eq!(sh.user(), "root");
        let (rc, out) = run_raw_op(sh, "id -un").await;
        assert_eq!((rc, out.as_str()), (0, "root\n"));
    }

    // alice: a User shell on a fourth connection (the three are full).
    let mut u = t.open(&dest, &Principal::User("alice".into()), 1).await;
    assert_eq!(u.got.len(), 1, "{:?}: {:?}", u.limit, t.message(&dest));
    let mut sh = u.got.remove(0);
    assert_eq!(sh.user(), "alice");
    let (rc, out) = run_raw_op(&mut sh, "id -un").await;
    assert_eq!((rc, out.as_str()), (0, "alice\n"));
    let (rc, out) = run_raw_op(&mut sh, "printf '%s\\n' \"$HOME\"").await;
    assert_eq!((rc, out.as_str()), (0, "/home/alice\n"));
    println!(
        "alice: id -un = alice, HOME = /home/alice, masters {}",
        masters()
    );

    // Unknown user and a user whose login shell refuses: SudoRefused.
    for who in ["nosuch", "carol"] {
        let r = t.open(&dest, &Principal::User(who.into()), 1).await;
        assert!(r.got.is_empty(), "{who}");
        assert_eq!(
            r.limit,
            Some(Limit::SudoRefused),
            "{who}: {:?}",
            t.message(&dest)
        );
        println!("{who}: {:?}: {:?}", r.limit, t.message(&dest));
    }

    t.close().await;
    drop(s);
    drop(sh);
    none_left().await;
}

async fn ssh_closed_port_is_connect_refused() {
    // Bind a port, then free it: nothing listens there.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("id");
    keygen(&key);
    let t = transport(&key);
    let dest = format!("ssh://tp@127.0.0.1:{port}");
    let s = t.open(&dest, &Principal::Root, 1).await;
    assert!(s.got.is_empty());
    assert_eq!(
        s.limit,
        Some(Limit::ConnectRefused),
        "{:?}",
        t.message(&dest)
    );
    println!("closed port: {:?}: {:?}", s.limit, t.message(&dest));
}

/// The cases of this file, in the order they run. The last starts no
/// container, so it asks for no daemon.
pub fn cases() -> Vec<Case> {
    vec![
        case("ssh_root_shell_auth_and_sudo_against_sshd", |cx| {
            block_on(ssh_root_shell_auth_and_sudo_against_sshd(cx))
        }),
        case("ssh_max_sessions_opens_masters_and_user_shells", |cx| {
            block_on(ssh_max_sessions_opens_masters_and_user_shells(cx))
        }),
        Case::new("docker_ssh_closed_port_is_connect_refused", |_cx| {
            block_on(ssh_closed_port_is_connect_refused());
            Ok(())
        }),
    ]
}
