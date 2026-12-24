//! The OpenBao case of the built runner, started in a directory of stubs: a
//! stub Docker provider, and a stub `docker` and a stub `bao` first on PATH.
//! This test serves a stand-in for the dev server on 127.0.0.1, and the
//! provider's endpoint names it: the range is that one port, so the host port
//! the harness picks for the container's 8200 is where the case dials. The
//! read through the backend is the real one, in a child of the runner, and
//! it reaches the stand-in. No daemon and no `bao server` is started.
//!
//! The runner is started with `BAO_*` and `VAULT_*` variables of its own.
//! Two of them name a CA that is not there, which fails every read of a
//! process that has either.

mod support;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use support::{PROVIDER_ENV, Ran, calls, docker_stub, run, run_env, start, stub};

const CASE: &str = "docker_openbao_v1_and_v2_from_a_dev_server";
/// What the case puts in the two mounts.
const V2: &str = "v2-marker";
const V1: &str = "v1-marker";
/// The runner's own variables: another server, and a CA that is not there
/// under each prefix. None may reach a child that needs the dev server.
const THEIRS: [(&str, &str); 7] = [
    ("BAO_ADDR", "http://192.0.2.30:8200"),
    ("BAO_TOKEN", "theirs"),
    ("BAO_NAMESPACE", "theirs"),
    ("BAO_CAPATH", "/nonexistent/ca"),
    ("VAULT_ADDR", "http://192.0.2.30:8200"),
    ("VAULT_TOKEN", "theirs"),
    ("VAULT_CACERT", "/nonexistent/ca.pem"),
];

/// One request the stand-in got: its path and its `X-Vault-Token`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hit {
    path: String,
    token: Option<String>,
}

/// The stand-in for the dev server.
struct DevServer {
    port: u16,
    hits: Arc<Mutex<Vec<Hit>>>,
}

impl DevServer {
    fn hits(&self) -> Vec<Hit> {
        self.hits.lock().unwrap().clone()
    }
}

/// What a dev server answers once the case's four `bao` commands have run:
/// a KV version 2 mount at `scratch-v2` and a version 1 mount at
/// `scratch-v1`, each with `app`, whose `field` is [`V2`] and `v1`.
fn answer(path: &str, v1: &str) -> (u16, String) {
    let body = match path {
        "/v1/auth/token/lookup-self" => r#"{"data":{"expire_time":null}}"#.to_string(),
        "/v1/sys/internal/ui/mounts/scratch-v2/app" => {
            r#"{"data":{"path":"scratch-v2/","options":{"version":"2"}}}"#.to_string()
        }
        "/v1/sys/internal/ui/mounts/scratch-v1/app" => {
            r#"{"data":{"path":"scratch-v1/","options":{"version":"1"}}}"#.to_string()
        }
        "/v1/scratch-v2/data/app" => {
            format!(r#"{{"data":{{"data":{{"field":"{V2}"}},"metadata":{{}}}}}}"#)
        }
        "/v1/scratch-v1/app" => format!(r#"{{"data":{{"field":"{v1}"}}}}"#),
        _ => return (404, "{}".to_string()),
    };
    (200, body)
}

/// Serves [`answer`] on a port of 127.0.0.1 until the test process ends. A
/// connection that sends nothing, as the case's wait for the port does, is
/// no hit.
fn serve(v1: &'static str) -> DevServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&hits);
    thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut sock) = incoming else { break };
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                match sock.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            if buf.is_empty() {
                continue;
            }
            let head = String::from_utf8_lossy(&buf);
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            let token = head.lines().find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("x-vault-token")
                    .then(|| v.trim().to_string())
            });
            let (code, body) = answer(&path, v1);
            recorded.lock().unwrap().push(Hit { path, token });
            let reason = if code == 200 { "OK" } else { "Not Found" };
            let resp = format!(
                "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes());
        }
    });
    DevServer { port, hits }
}

/// The stub Docker provider at `<dir>/tests/docker-provider`. Its endpoint
/// publishes and connects on 127.0.0.1 and its range is `port` alone. Each
/// call appends its name to `order` and writes the environment it was given
/// to `env.<call>`.
fn provider(dir: &Path, port: u16) -> PathBuf {
    let d = dir.display();
    let endpoint = format!(
        r#"{{"docker_host": "unix:///run/tp/docker.sock", "publish_addr": "127.0.0.1", "connect_addr": "127.0.0.1", "ports": {{"first": {port}, "last": {port}}}}}"#
    );
    let body = format!(
        r#"echo "$1" >> '{d}/order'
env | sort > '{d}/env.'"$1"
case "$1" in
up) printf '%s' '{endpoint}' ;;
esac"#
    );
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    stub(&dir.join("tests"), "docker-provider", &body)
}

/// The stub `bao` at `<dir>/bao`: logs its arguments to `bao.calls` and
/// every `BAO_*` and `VAULT_*` variable it was given, on one line, to
/// `bao.env`, and succeeds.
fn bao_stub(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"env | grep -E '^(BAO|VAULT)_' | sort | tr '\n' ' ' >> '{d}/bao.env'
echo >> '{d}/bao.env'
exit 0"#
    );
    stub(dir, "bao", &body)
}

/// A start directory with the three stubs, the stand-in it names, and the
/// run of the case in it with [`THEIRS`] on the runner.
fn run_case(v1: &'static str) -> (tempfile::TempDir, DevServer, Ran) {
    let (d, p) = start();
    let server = serve(v1);
    docker_stub(&p);
    provider(&p, server.port);
    bao_stub(&p);
    let r = run_env(&p, &[CASE], &THEIRS);
    (d, server, r)
}

/// The name the harness gave the case's container, from its `docker run`.
fn container(docker: &[String]) -> String {
    docker[0]
        .strip_prefix("[run][-d][--rm][--name][")
        .and_then(|s| s.split(']').next())
        .unwrap_or_else(|| panic!("{docker:?}"))
        .to_string()
}

#[test]
fn the_case_passes_and_each_child_that_needs_the_dev_server_gets_it_and_no_inherited_variable() {
    let (_d, server, r) = run_case(V1);
    let p = &r.dir;
    let port = server.port;
    assert_eq!(r.code, 0, "{}", r.out);
    let lines: Vec<&str> = r.out.lines().skip(1).collect();
    assert_eq!(
        lines,
        vec![
            format!("start {CASE}"),
            format!("PASS {CASE}"),
            "1 passed, 0 failed".to_string(),
        ],
        "{}",
        r.out
    );

    // the container is the context's, plain, with 8200 published on the
    // port the harness picked; bao is copied in and started in it; then the
    // case asked whether the server is up, and the runner removed it
    let docker = calls(&p.join("docker"));
    let name = container(&docker);
    assert!(
        name.starts_with(&format!(
            "docker-openbao-v1-and-v2-from-a-dev-server-{}-",
            r.label()
        )),
        "{name}"
    );
    let token = docker[2]
        .rsplit_once("[-dev-root-token-id][")
        .and_then(|(_, t)| t.strip_suffix(']'))
        .unwrap_or_else(|| panic!("{docker:?}"))
        .to_string();
    assert!(
        token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()),
        "the token is 32 hex digits made at run time"
    );
    assert_eq!(
        docker,
        vec![
            format!(
                "[run][-d][--rm][--name][{name}][-p][127.0.0.1:{port}:8200][debian:13][sleep][infinity]"
            ),
            format!("[cp][{}][{name}:/bao]", p.join("bao").display()),
            format!(
                "[exec][-d][{name}][/bao][server][-dev][-dev-listen-address=0.0.0.0:8200][-dev-root-token-id][{token}]"
            ),
            format!("[top][{name}]"),
            format!("[rm][-f][{name}]"),
        ]
    );
    assert_eq!(r.read_lines("docker.env"), vec![PROVIDER_ENV; 5]);

    // the four bao commands of the test, each with the dev server on it
    // and nothing else that starts with BAO_ or VAULT_
    assert_eq!(
        calls(&p.join("bao")),
        vec![
            "[secrets][enable][-path=scratch-v2][kv]".to_string(),
            "[secrets][enable][-path=scratch-v1][-version=1][kv]".to_string(),
            format!("[kv][put][scratch-v2/app][field={V2}]"),
            format!("[kv][put][scratch-v1/app][field={V1}]"),
        ]
    );
    let given: Vec<String> = r
        .read_lines("bao.env")
        .iter()
        .map(|l| l.trim_end().to_string())
        .collect();
    assert_eq!(
        given,
        vec![format!("BAO_ADDR=http://127.0.0.1:{port} BAO_TOKEN={token}"); 4]
    );

    // the read came to the dev server, with its token, from a process that
    // had neither CA variable of the runner: one read for each path
    let hit = |path: &str| Hit {
        path: path.to_string(),
        token: Some(token.clone()),
    };
    assert_eq!(
        server.hits(),
        vec![
            hit("/v1/auth/token/lookup-self"),
            hit("/v1/sys/internal/ui/mounts/scratch-v2/app"),
            hit("/v1/scratch-v2/data/app"),
            hit("/v1/sys/internal/ui/mounts/scratch-v1/app"),
            hit("/v1/scratch-v1/app"),
        ]
    );

    // the runner's environment after the case is what it was before: the
    // provider's down got what its up got, the runner's own variables
    // included and none of the case's
    let before = r.read_lines("env.up");
    let after = r.read_lines("env.down");
    assert_eq!(r.read_lines("env.check"), before);
    assert_eq!(after, before);
    let mut want: Vec<String> = THEIRS.iter().map(|(k, v)| format!("{k}={v}")).collect();
    want.sort();
    let kept: Vec<String> = after
        .iter()
        .filter(|l| l.starts_with("BAO_") || l.starts_with("VAULT_"))
        .cloned()
        .collect();
    assert_eq!(kept, want);
    assert_eq!(
        r.read_lines("order"),
        [
            "check",
            "up",
            "docker run",
            "docker cp",
            "docker exec",
            "docker top",
            "docker rm",
            "down"
        ]
    );
}

#[test]
fn a_field_that_comes_back_as_another_value_fails_the_case_with_the_tests_own_words() {
    let (_d, server, r) = run_case("another");
    assert_eq!(r.code, 1, "{}", r.out);
    let fail = format!("FAIL {CASE}: panicked: v1 field");
    assert!(r.out.lines().any(|l| l == fail), "{}", r.out);
    assert_eq!(
        r.out.lines().last(),
        Some("0 passed, 1 failed"),
        "{}",
        r.out
    );
    // both were read, and the container is removed all the same
    assert_eq!(server.hits().len(), 5, "{:?}", server.hits());
    let docker = calls(&r.dir.join("docker"));
    assert_eq!(
        docker.last(),
        Some(&format!("[rm][-f][{}]", container(&docker)))
    );
}

#[test]
fn with_no_bao_on_the_machine_the_case_fails_with_one_line_and_starts_nothing() {
    let (_d, p) = start();
    docker_stub(&p);
    provider(&p, 42201);
    // the start directory is all of PATH, and it holds no bao
    let path = p.display().to_string();
    let r = run_env(&p, &[CASE], &[("PATH", &path)]);
    assert_eq!(r.code, 1, "{}", r.out);
    let lines: Vec<&str> = r.out.lines().skip(1).collect();
    assert_eq!(
        lines,
        vec![
            format!("start {CASE}"),
            format!(
                "FAIL {CASE}: no bao on PATH: the case copies it into its container and runs it on this machine"
            ),
            "0 passed, 1 failed".to_string(),
        ],
        "{}",
        r.out
    );
    assert!(calls(&p.join("tests/docker-provider")).is_empty());
    assert!(calls(&p.join("docker")).is_empty());
}

#[test]
fn with_bao_and_no_docker_provider_the_case_fails_naming_the_path_and_runs_neither() {
    let (_d, p) = start();
    docker_stub(&p);
    bao_stub(&p);
    let r = run(&p, &[CASE]);
    assert_eq!(r.code, 1, "{}", r.out);
    let lines: Vec<&str> = r.out.lines().skip(1).collect();
    assert_eq!(
        lines,
        vec![
            format!("start {CASE}"),
            format!(
                "FAIL {CASE}: no docker provider at {}",
                p.join("tests/docker-provider").display()
            ),
            "0 passed, 1 failed".to_string(),
        ],
        "{}",
        r.out
    );
    assert!(calls(&p.join("docker")).is_empty());
    assert!(calls(&p.join("bao")).is_empty());
}

#[test]
fn the_reading_child_answers_for_both_fields_and_is_no_run_of_the_harness() {
    // with no address the backend reads nothing: both fields are not there
    let (_d, p) = start();
    docker_stub(&p);
    let no_server = [
        ("BAO_ADDR", ""),
        ("VAULT_ADDR", ""),
        ("BAO_TOKEN", ""),
        ("VAULT_TOKEN", ""),
    ];
    let r = run_env(&p, &["--read-openbao"], &no_server);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.out, "v2 field: false\nv1 field: false\n");
    assert!(calls(&p.join("docker")).is_empty());
    assert!(!p.join("target").exists(), "the child made files");

    // with anything after it, it is an argument the runner does not know
    let r = run_env(&p, &["--read-openbao", "docker_"], &no_server);
    assert_eq!(r.code, 2, "{}", r.out);
    assert!(
        r.out.starts_with("unknown argument \"--read-openbao\"\n"),
        "{}",
        r.out
    );
}
