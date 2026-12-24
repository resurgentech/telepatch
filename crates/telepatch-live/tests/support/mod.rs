//! Support for the tests that start the built runner: a start directory of
//! stubs, with a stub `docker` first on PATH and a stub Docker provider at
//! `tests/docker-provider`. No test reaches a daemon.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The built runner.
pub const RUNNER: &str = env!("CARGO_BIN_EXE_live");
/// Bound, in seconds, on one run of the runner against stubs.
const WAIT_SECS: u64 = 60;
/// The runner's own two variables: another daemon, which no `docker` may get.
const THEIR_HOST: &str = "tcp://192.0.2.30:2375";
const THEIR_CONTEXT: &str = "example";
/// The endpoint the stub Docker provider answers `up` with.
pub const ENDPOINT: &str = r#"{"docker_host": "unix:///run/tp/docker.sock", "publish_addr": "127.0.0.1", "connect_addr": "192.0.2.20", "ports": {"first": 42201, "last": 42208}}"#;
/// What a `docker` of the harness or of a case gets: the provider's
/// endpoint, and no context.
pub const PROVIDER_ENV: &str = "DOCKER_HOST=unix:///run/tp/docker.sock DOCKER_CONTEXT=unset";
/// What the engine's `docker exec` gets from the transport: the provider's
/// endpoint, and a context that names none.
pub const TRANSPORT_ENV: &str = "DOCKER_HOST=unix:///run/tp/docker.sock DOCKER_CONTEXT=";

/// What a run of the runner left.
pub struct Ran {
    pub code: i32,
    /// Its stdout and stderr, in the order they were written.
    pub out: String,
    /// The directory it was started in.
    pub dir: PathBuf,
}

impl Ran {
    /// The run's label, from its first line, `run <label>: ...`.
    pub fn label(&self) -> String {
        let first = self.out.lines().next().unwrap_or_default();
        let rest = first
            .strip_prefix("run ")
            .unwrap_or_else(|| panic!("{}", self.out));
        rest.split(':').next().unwrap().to_string()
    }

    /// The lines of `<dir>/<file>`; none when it is not there.
    pub fn read_lines(&self, file: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(file))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// The root of the repo, from this crate's directory.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The text of the tracked file `file`, a path from the root of the repo.
pub fn tracked(file: &str) -> String {
    let path = repo().join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The lines of the justfile's recipe `name`, without their indent: every
/// indented line after the recipe's own, up to the first that is not.
pub fn recipe(name: &str) -> Vec<String> {
    let justfile = tracked("justfile");
    let mut lines = justfile.lines().skip_while(|l| {
        !(l.ends_with(':')
            && (l.strip_suffix(':') == Some(name) || l.starts_with(&format!("{name} "))))
    });
    assert!(lines.next().is_some(), "the justfile has no recipe {name}");
    lines
        .map_while(|l| l.strip_prefix("    "))
        .map(str::to_string)
        .collect()
}

/// A temporary start directory, and its path as the runner sees it.
pub fn start() -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().canonicalize().unwrap();
    (d, p)
}

/// Starts the built runner with `args` in `dir`, with `dir` first on PATH,
/// neither provider variable, no `TP_OS_FIXTURES` and a `DOCKER_HOST` and
/// `DOCKER_CONTEXT` of its own, and waits for it.
pub fn run(dir: &Path, args: &[&str]) -> Ran {
    run_env(dir, args, &[])
}

/// [`run`] with each of `env` set on the runner as well. One of them may
/// be `PATH`, which then replaces the one `run` makes.
pub fn run_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Ran {
    let out = dir.join("runner.out");
    let f = std::fs::File::create(&out).unwrap();
    let mut paths = vec![dir.to_path_buf()];
    if let Some(p) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&p));
    }
    let mut child = Command::new(RUNNER)
        .args(args)
        .current_dir(dir)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env_remove("TP_MACHINE_PROVIDER")
        .env_remove("TP_DOCKER_PROVIDER")
        .env_remove("TP_OS_FIXTURES")
        .env("DOCKER_HOST", THEIR_HOST)
        .env("DOCKER_CONTEXT", THEIR_CONTEXT)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(f.try_clone().unwrap())
        .stderr(f)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(WAIT_SECS);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "the runner ran over {WAIT_SECS} s; it printed:\n{}",
                std::fs::read_to_string(&out).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ran {
        code: status.code().unwrap_or(-1),
        out: std::fs::read_to_string(&out).unwrap_or_default(),
        dir: dir.to_path_buf(),
    }
}

/// A `#!/bin/sh` stub at `<dir>/<name>`. Each call appends one line to
/// `<dir>/<name>.calls`: every argument in brackets, in order. Then it runs
/// `body`, which sees the arguments as `"$@"`.
pub fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    let calls = dir.join(format!("{name}.calls"));
    let text = format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]' \"$a\"; done >> '{c}'\nprintf '\\n' >> '{c}'\n{body}\n",
        c = calls.display()
    );
    telepatch::testing::write_exe(&p, &text);
    p
}

/// The calls a [`stub`] logged, one string for each call; none when it was
/// never called.
pub fn calls(stub: &Path) -> Vec<String> {
    let mut f = stub.as_os_str().to_owned();
    f.push(".calls");
    std::fs::read_to_string(PathBuf::from(f))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The stub `docker` at `<dir>/docker`: logs its arguments to
/// `docker.calls`, its two variables to `docker.env` and `docker <call>` to
/// `order`. `run` prints a container id, `logs` what an sshd that is up
/// has written, and `top` the processes of a container in which a
/// `bao server` is up. `exec -i`, the engine's shell, fails as a daemon that
/// cannot start one, and `exec -d` starts what it is given. Any other `exec`
/// answers as a container that has the group `root` and no other: `getent
/// group root` prints its line, and anything else exits 2.
pub fn docker_stub(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
echo "docker $1" >> "$d/order"
printf 'DOCKER_HOST=%s DOCKER_CONTEXT=%s\n' "${{DOCKER_HOST-unset}}" "${{DOCKER_CONTEXT-unset}}" >> "$d/docker.env"
case "$1" in
run) echo 0123456789ab ;;
logs) echo "Server listening on 0.0.0.0 port 22." >&2 ;;
top)
    echo 'UID PID PPID C STIME TTY TIME CMD'
    echo 'root 4001 3990 0 00:00 ? 00:00:00 sleep infinity'
    echo 'root 4017 3990 0 00:00 ? 00:00:00 /bao server -dev -dev-listen-address=0.0.0.0:8200' ;;
exec)
    if [ "$2" = -i ]; then echo "Error response from daemon: the stub starts no shell" >&2; exit 126; fi
    if [ "$2" = -d ]; then exit 0; fi
    if [ "$3 $4 $5" = "getent group root" ]; then echo 'root:x:0:'; exit 0; fi
    exit 2 ;;
esac
exit 0"#
    );
    stub(dir, "docker", &body)
}

/// The stub Docker provider at `<dir>/tests/docker-provider`, the default
/// path: logs its arguments to `tests/docker-provider.calls`, appends its
/// call to `order`, and answers `up` with [`ENDPOINT`].
pub fn docker_provider(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"echo "$1" >> '{d}/order'
case "$1" in
up) printf '%s' '{ENDPOINT}' ;;
esac"#
    );
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    stub(&dir.join("tests"), "docker-provider", &body)
}

/// Stub `ssh-keygen` and `ssh` in `<dir>`. `ssh-keygen` writes a stand-in
/// key at the path after `-f`, and its `.pub`. `ssh` logs its arguments to
/// `ssh.calls` and fails as a client that was refused, so no case gets a
/// shell and nothing is run anywhere.
pub fn ssh_stubs(dir: &Path) {
    stub(
        dir,
        "ssh-keygen",
        r#"f=
prev=
for a in "$@"; do
    if [ "$prev" = -f ]; then f=$a; fi
    prev=$a
done
echo "a stand-in for a private key" > "$f"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIStandIn tp-live" > "$f.pub""#,
    );
    stub(
        dir,
        "ssh",
        r#"echo "ssh: connect to host 192.0.2.20 port 42201: Connection refused" >&2
exit 255"#,
    );
}
