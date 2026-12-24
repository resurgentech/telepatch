//! The docker transport's `docker exec` gets its environment two ways. With
//! no variable given, the `docker` it starts inherits this process's
//! environment. A variable given with `DockerTransport::env` is added to that
//! `docker` alone, in place of an inherited one of the same name, so a caller
//! that was handed a daemon names it without setting anything in its own
//! process. A stub `docker` records what it was given and then runs a local
//! bash, so no daemon is involved. No test here sets a variable in this
//! process.

use std::path::Path;

use telepatch::trace::Principal;
use telepatch::transport::Transport;
use telepatch::transport::docker::DockerTransport;

/// A stub `docker` at `<dir>/docker`. It writes its `DOCKER_HOST` (or
/// `<unset>`), its `PATH` and its arguments to `<dir>/seen`, one line each,
/// then becomes a bash.
fn stub_docker(dir: &Path) -> String {
    let stub = dir.join("docker");
    telepatch::testing::write_exe(
        &stub,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"${{DOCKER_HOST-<unset>}}\" \"$PATH\" \"$*\" > '{}'\nexec bash\n",
            dir.join("seen").display()
        ),
    );
    stub.to_str().unwrap().to_string()
}

/// Opens one shell on host `h` through `t`, closes it, and returns the three
/// lines the stub wrote.
async fn open_and_close(t: DockerTransport, dir: &Path) -> Vec<String> {
    let mut s = t.container("h", "c1").open("h", &Principal::Root, 1).await;
    assert!(s.limit.is_none(), "{:?}", s.limit);
    s.got.remove(0).close().await;
    std::fs::read_to_string(dir.join("seen"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// This process's own `DOCKER_HOST` as the stub prints it, and its `PATH`.
fn own() -> (String, String) {
    (
        std::env::var("DOCKER_HOST").unwrap_or_else(|_| "<unset>".to_string()),
        std::env::var("PATH").unwrap(),
    )
}

#[tokio::test]
async fn with_no_variable_given_the_docker_exec_inherits_the_processs_environment() {
    let d = tempfile::tempdir().unwrap();
    let t = DockerTransport::new().docker(&stub_docker(d.path()));
    let seen = open_and_close(t, d.path()).await;
    let (host, path) = own();
    assert_eq!(seen, vec![host, path, "exec -i c1 bash".to_string()]);
}

#[tokio::test]
async fn a_variable_given_to_the_transport_reaches_its_docker_exec_and_the_rest_is_inherited() {
    let d = tempfile::tempdir().unwrap();
    let given = "unix:///run/example/docker.sock";
    let (host, path) = own();
    assert_ne!(host, given);
    let t = DockerTransport::new()
        .docker(&stub_docker(d.path()))
        .env("DOCKER_HOST", given);
    let seen = open_and_close(t, d.path()).await;
    assert_eq!(
        seen,
        vec![given.to_string(), path, "exec -i c1 bash".to_string()]
    );
    // the variable went to the docker the transport started, not to this process
    assert_eq!(own().0, host);
}
