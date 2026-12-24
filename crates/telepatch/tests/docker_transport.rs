//! The docker transport's two answers that need no daemon: a user principal
//! is not supported yet, and a container that is not there is a limit, not a
//! panic.

use telepatch::trace::Principal;
use telepatch::transport::Transport;
use telepatch::transport::docker::DockerTransport;

#[tokio::test]
async fn user_principal_is_not_supported_yet() {
    let s = DockerTransport::new()
        .open("x", &Principal::User("bob".into()), 1)
        .await;
    assert!(s.got.is_empty());
    assert!(
        matches!(s.limit, Some(telepatch::transport::Limit::Other(m)) if m.contains("not supported"))
    );
}

#[tokio::test]
async fn missing_container_is_a_limit_not_a_panic() {
    // A stub docker that answers as the daemon does for a missing container,
    // so this test never reaches a daemon.
    let d = tempfile::tempdir().unwrap();
    let stub = d.path().join("docker");
    telepatch::testing::write_exe(
        &stub,
        "#!/bin/sh\necho 'Error response from daemon: No such container: tp-test-no-such-container' >&2\nexit 1\n",
    );
    let s = DockerTransport::new()
        .docker(stub.to_str().unwrap())
        .open("tp-test-no-such-container", &Principal::Root, 1)
        .await;
    assert!(s.got.is_empty());
    assert!(
        matches!(&s.limit, Some(telepatch::transport::Limit::Other(m)) if m.contains("No such container")),
        "{:?}",
        s.limit
    );
}
