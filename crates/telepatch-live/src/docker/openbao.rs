//! Live: the OpenBao backend reads a KV version 2 and a version 1 mount of
//! `bao server -dev` in a plain debian:13 container on the run's daemon. The
//! container comes from the case's context with port 8200 published on a host
//! port the harness picks from the endpoint's range, and the case talks to
//! the endpoint's connect address on that port. `bao` is copied in from this
//! machine with `docker cp` and started there with `docker exec -d`. No
//! capability is added. The runner removes the container when the case ends.
//! Needs `bao` on PATH on the machine the runner is on, and with none the
//! case fails with one line before anything is started. Run with `just
//! test-live openbao_`.
//!
//! The backend and the `bao` command both read `BAO_*` from their process's
//! environment, and a case leaves the runner's environment as it found it.
//! So each part that needs the dev server runs in a child of the runner with
//! `BAO_ADDR` and `BAO_TOKEN` on that command, and with every `BAO_*` and
//! `VAULT_*` the runner inherited removed from it ([`Server::on`]). The four
//! `bao` commands are such children. The read through the backend is one
//! more: the runner started again with [`READ_ARG`], which reads the two
//! fields, prints whether each is the value the case put there, and ends
//! before the harness ([`read_if_asked`]). The token is made fresh for each
//! run and is printed nowhere.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use telepatch::{SecretBackend, SecretError, SecretRef, SecretValue};
use telepatch_harness::{Case, ContainerRequest, Context, Docker};
use telepatch_openbao::backend;

const V2: &str = "v2-marker";
const V1: &str = "v1-marker";

/// The one argument that makes the runner the reading child.
pub const READ_ARG: &str = "--read-openbao";
/// The running program itself, whatever path it was started by and whatever
/// is at that path now.
const THIS_PROGRAM: &str = "/proc/self/exe";
/// The case's one line when the machine has no `bao`.
const NO_BAO: &str =
    "no bao on PATH: the case copies it into its container and runs it on this machine";

/// A child's exit status, stderr and stdout, for an assert message: the
/// next `docker cp exited exit status: 1` names its cause.
fn why(out: &std::process::Output) -> String {
    format!(
        "{}\nstderr: {}\nstdout: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim_end(),
        String::from_utf8_lossy(&out.stdout).trim_end()
    )
}

/// The dev server as a child of the runner reaches it.
struct Server {
    url: String,
    token: String,
}

impl Server {
    /// Puts the dev server on `cmd`, with what the runner inherited kept
    /// off it ([`dev_server_env`]). The runner's own environment is read,
    /// not changed.
    fn on<'c>(&self, cmd: &'c mut Command) -> &'c mut Command {
        let inherited = std::env::vars_os().map(|(name, _)| name);
        dev_server_env(cmd, inherited, &self.url, &self.token)
    }
}

/// Sets `BAO_ADDR` and `BAO_TOKEN` on `cmd`, and removes from it every name
/// of `inherited` that starts with `BAO_` or `VAULT_`: the child gets the dev
/// server and no setting of another one.
fn dev_server_env<'c>(
    cmd: &'c mut Command,
    inherited: impl IntoIterator<Item = OsString>,
    url: &str,
    token: &str,
) -> &'c mut Command {
    for name in inherited {
        let text = name.to_string_lossy();
        if text.starts_with("BAO_") || text.starts_with("VAULT_") {
            cmd.env_remove(&name);
        }
    }
    cmd.env("BAO_ADDR", url).env("BAO_TOKEN", token)
}

fn openbao_v1_and_v2_from_a_dev_server(cx: &mut Context, bao_program: &Path) {
    let token = fresh_token();
    let docker = cx.docker().unwrap_or_else(|e| panic!("{e}"));
    let started = cx
        .container_with(&ContainerRequest::new("debian:13").publish(8200))
        .unwrap_or_else(|e| panic!("{e}"));
    let name = started.name();

    let cp = docker
        .command()
        .arg("cp")
        .arg(bao_program)
        .arg(format!("{name}:/bao"))
        .output()
        .expect("docker cp");
    assert!(cp.status.success(), "docker cp exited {}", why(&cp));

    let start = docker
        .command()
        .args([
            "exec",
            "-d",
            name,
            "/bao",
            "server",
            "-dev",
            "-dev-listen-address=0.0.0.0:8200",
            "-dev-root-token-id",
            &token,
        ])
        .output()
        .expect("docker exec");
    assert!(
        start.status.success(),
        "docker exec exited {} (no capability added)",
        why(&start)
    );
    if !running(&docker, name) {
        panic!("bao dev server is not running; not adding a capability");
    }

    let dial = started.dial(8200).expect("port 8200 is published");
    let server = Server {
        url: format!("http://{dial}"),
        token,
    };
    // Where the port is forwarded a connect succeeds before the server
    // listens; the retrying `bao` below is what waits for the server itself.
    wait_port(SocketAddr::V4(dial));

    let bao = |args: &[&str]| run_bao(bao_program, &server, args);
    bao(&["secrets", "enable", "-path=scratch-v2", "kv"]);
    bao(&["secrets", "enable", "-path=scratch-v1", "-version=1", "kv"]);
    bao(&["kv", "put", "scratch-v2/app", &format!("field={V2}")]);
    bao(&["kv", "put", "scratch-v1/app", &format!("field={V1}")]);

    let [v2, v1] = read_in_a_child(&server);
    assert!(v2, "v2 field");
    assert!(v1, "v1 field");
}

/// The two fields through the backend, which reads `BAO_*` from this
/// process: whether each is the value the case put there. The values stay
/// in this process.
fn read() -> [bool; 2] {
    let got = backend().resolve(&[
        sref("scratch-v2/app", "field"),
        sref("scratch-v1/app", "field"),
    ]);
    [is_value(&got[0], V2), is_value(&got[1], V1)]
}

/// What the reading child prints for `got`: one line for each field.
fn answer(got: [bool; 2]) -> String {
    format!("v2 field: {}\nv1 field: {}\n", got[0], got[1])
}

/// [`answer`] read back; none when `text` is not one.
fn parse_answer(text: &str) -> Option<[bool; 2]> {
    let mut lines = text.lines();
    let v2 = lines.next()?.strip_prefix("v2 field: ")?.parse().ok()?;
    let v1 = lines.next()?.strip_prefix("v1 field: ")?.parse().ok()?;
    lines.next().is_none().then_some([v2, v1])
}

/// When this process was started with [`READ_ARG`] and nothing else, it is
/// the reading child of the case: it reads ([`read`]), prints its answer and
/// ends here, with 0 once the answer is written, so it never reaches the
/// harness and runs no case. Any other process returns at once.
pub fn read_if_asked() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args != [OsStr::new(READ_ARG)] {
        return;
    }
    let mut out = std::io::stdout();
    let written = out
        .write_all(answer(read()).as_bytes())
        .and_then(|()| out.flush());
    std::process::exit(if written.is_ok() { 0 } else { 1 });
}

/// Starts the runner again as the reading child, with the dev server on
/// that command ([`Server::on`]), and returns its answer. A child that
/// fails or prints anything else fails the case with what it left.
fn read_in_a_child(server: &Server) -> [bool; 2] {
    let mut cmd = Command::new(THIS_PROGRAM);
    cmd.arg(READ_ARG);
    server.on(&mut cmd);
    let out = cmd.output().expect("starting the runner again");
    let got = parse_answer(&String::from_utf8_lossy(&out.stdout));
    match got {
        Some(got) if out.status.success() => got,
        _ => panic!("the read in a child of the runner exited {}", why(&out)),
    }
}

fn sref(path: &str, field: &str) -> SecretRef {
    SecretRef {
        scheme: "bao".into(),
        path: path.into(),
        field: field.into(),
        var: "live.field".into(),
        role: "live".into(),
    }
}

fn is_value(got: &Result<SecretValue, SecretError>, want: &str) -> bool {
    matches!(got, Ok(v) if v == &SecretValue::new(want))
}

fn fresh_token() -> String {
    let mut bytes = [0u8; 16];
    let mut f = std::fs::File::open("/dev/urandom").unwrap();
    f.read_exact(&mut bytes).unwrap();
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Whether `bao server` is a process of the container `name`, as `docker
/// top` lists them. The container runs `sleep infinity` whatever became of
/// the server, so its own state does not say. What `docker top` prints holds
/// the token and is printed nowhere.
fn running(docker: &Docker, name: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let out = docker
            .command()
            .args(["top", name])
            .output()
            .expect("docker top");
        assert!(
            out.status.success(),
            "docker top exited {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim_end()
        );
        let processes = String::from_utf8_lossy(&out.stdout);
        if processes.lines().any(|l| l.contains("/bao server")) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

fn wait_port(addr: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("dev server did not accept connections");
}

fn run_bao(program: &Path, server: &Server, args: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut cmd = Command::new(program);
        cmd.args(args);
        server.on(&mut cmd);
        let out = cmd.output().expect("bao");
        if out.status.success() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("bao exited {}", why(&out));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// The first program named `bao` in the directories of `path`, a `PATH`, as
/// the file it is: a link is followed, because `docker cp` copies a link as
/// a link. None when `path` is not set or no directory of it has one.
fn find_bao(path: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .map(|dir| dir.join("bao"))
        .find(|p| is_program(p))
        .map(|p| p.canonicalize().unwrap_or(p))
}

/// A file that someone may execute.
fn is_program(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The case of this file. It looks for `bao` before it asks for the run's
/// Docker, so a machine with no `bao` brings no daemon up to say so.
pub fn cases() -> Vec<Case> {
    vec![Case::new(
        "docker_openbao_v1_and_v2_from_a_dev_server",
        |cx| {
            let bao_program = find_bao(std::env::var_os("PATH").as_deref()).ok_or(NO_BAO)?;
            cx.docker()?;
            openbao_v1_and_v2_from_a_dev_server(cx, &bao_program);
            Ok(())
        },
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envs(cmd: &Command) -> Vec<(String, Option<String>)> {
        let mut v: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_child_gets_the_dev_server_and_no_bao_or_vault_variable_the_runner_inherited() {
        let inherited = [
            "PATH",
            "BAO_ADDR",
            "BAO_NAMESPACE",
            "BAOBAB",
            "VAULT_TOKEN",
            "VAULT_CACERT",
            "HOME",
            "MY_VAULT_ADDR",
        ]
        .map(OsString::from);
        let mut cmd = Command::new("bao");
        dev_server_env(&mut cmd, inherited, "http://192.0.2.20:42201", "0123abcd");
        let set = |k: &str, v: &str| (k.to_string(), Some(v.to_string()));
        let removed = |k: &str| (k.to_string(), None);
        assert_eq!(
            envs(&cmd),
            vec![
                set("BAO_ADDR", "http://192.0.2.20:42201"),
                removed("BAO_NAMESPACE"),
                set("BAO_TOKEN", "0123abcd"),
                removed("VAULT_CACERT"),
                removed("VAULT_TOKEN"),
            ]
        );
    }

    #[test]
    fn the_reading_childs_answer_is_read_back_and_anything_else_is_none() {
        for got in [[true, true], [true, false], [false, true], [false, false]] {
            assert_eq!(parse_answer(&answer(got)), Some(got), "{got:?}");
        }
        assert_eq!(answer([true, false]), "v2 field: true\nv1 field: false\n");
        for other in [
            "",
            "v2 field: true\n",
            "v1 field: true\nv2 field: true\n",
            "v2 field: yes\nv1 field: true\n",
            "v2 field: true\nv1 field: true\nmore\n",
        ] {
            assert_eq!(parse_answer(other), None, "{other:?}");
        }
    }

    #[test]
    fn bao_is_the_first_program_of_that_name_on_the_path_and_a_link_is_followed() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let dir = |name: &str| {
            let p = root.join(name);
            std::fs::create_dir(&p).unwrap();
            p
        };
        let (none, plain, linked, real, last) = (
            dir("none"),
            dir("plain"),
            dir("linked"),
            dir("real"),
            dir("last"),
        );
        // a file that is no program, and a directory of the name
        std::fs::write(plain.join("bao"), "not a program").unwrap();
        std::fs::create_dir(none.join("bao")).unwrap();
        telepatch::testing::write_exe(&real.join("bao-1.2"), "#!/bin/sh\n");
        std::os::unix::fs::symlink(real.join("bao-1.2"), linked.join("bao")).unwrap();
        telepatch::testing::write_exe(&last.join("bao"), "#!/bin/sh\n");

        let path = |dirs: &[&PathBuf]| std::env::join_paths(dirs.iter().copied()).unwrap();
        assert_eq!(
            find_bao(Some(&path(&[&none, &plain, &linked, &last]))),
            Some(real.join("bao-1.2"))
        );
        assert_eq!(
            find_bao(Some(&path(&[&plain, &last, &linked]))),
            Some(last.join("bao"))
        );
        assert_eq!(find_bao(Some(&path(&[&none, &plain]))), None);
        assert_eq!(find_bao(Some(OsStr::new(""))), None);
        assert_eq!(find_bao(None), None);
    }
}
