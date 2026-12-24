//! Test support for the crate's unit tests (through `#[path]` in
//! `src/lib.rs`) and its integration tests (`mod support;`). It is not part
//! of the crate's API.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// Write an executable via a child `sh` so no write fd lives in this test
/// process (a sibling thread's fork could inherit it; exec then fails with
/// ETXTBSY).
pub fn write_exe(p: &Path, text: &str) {
    use std::io::Write;
    let mut c = std::process::Command::new("sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod 755 \"$1\"")
        .arg("sh")
        .arg(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    assert!(c.wait().unwrap().success());
}

/// A `#!/bin/sh` stub at `<dir>/<name>`. Each call appends one line to
/// `<dir>/<name>.calls`: every argument in brackets, in order. Then it runs
/// `body`, which sees the arguments as `"$@"`.
pub fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    let calls = dir.join(format!("{name}.calls"));
    let text = format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]' \"$a\"; done >> '{}'\nprintf '\\n' >> '{}'\n{body}\n",
        calls.display(),
        calls.display()
    );
    write_exe(&p, &text);
    p
}

/// The calls a [`stub`] logged, one string per call; none when it was never called.
pub fn calls(stub: &Path) -> Vec<String> {
    let mut f = stub.as_os_str().to_owned();
    f.push(".calls");
    match std::fs::read_to_string(PathBuf::from(f)) {
        Ok(s) => s.lines().map(str::to_string).collect(),
        Err(_) => Vec::new(),
    }
}

/// Waits for `cond` to hold, checking every 50 ms for up to `secs` seconds;
/// false when it never did.
pub fn wait_until(secs: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if cond() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A stub site binary at `<bin>/site`. It logs its arguments to
/// `<bin>/site.calls` and its stdin to `<bin>/site.stdin`, appends `site` to
/// `<bin>/order` (so a test with several stubs in one directory sees the order
/// of their calls), prints two lines on stdout around one on stderr (the
/// second names the provider variables), copies `<bin>/next<N>.jsonl` for its
/// Nth call, or else `<bin>/next.jsonl`, to the path after `--log` when it
/// exists, kills itself with SIGTERM when `<bin>/kill` exists, and exits with the
/// number in `<bin>/exit` (0 when there is none).
pub fn site_stub(bin: &Path) -> PathBuf {
    let d = bin.display();
    let body = format!(
        r#"d='{d}'
cat > "$d/site.stdin"
echo site >> "$d/order"
n=$(($(wc -l < "$d/site.calls")))
log=
prev=
for a in "$@"; do
    if [ "$prev" = "--log" ]; then log=$a; fi
    prev=$a
done
printf 'out one\n'
printf 'err one\n' >&2
printf 'out two machine=%s docker=%s\n' "$TP_MACHINE_PROVIDER" "$TP_DOCKER_PROVIDER"
src="$d/next.jsonl"
if [ -f "$d/next$n.jsonl" ]; then src="$d/next$n.jsonl"; fi
if [ -n "$log" ] && [ -f "$src" ]; then cat "$src" > "$log"; fi
if [ -f "$d/kill" ]; then kill -TERM $$; fi
if [ -f "$d/exit" ]; then exit "$(cat "$d/exit")"; fi
exit 0"#
    );
    stub(bin, "site", &body)
}

/// A stub `ansible-playbook` at `<dir>/ansible-playbook`. It logs its
/// arguments to `<dir>/ansible-playbook.calls`; for each call it appends
/// `ansible` to `<dir>/order`, its working directory to `<dir>/ansible.pwd`
/// and its `ANSIBLE_ROLES_PATH` (`unset` when there is none) to
/// `<dir>/ansible.roles`, and copies its stdin to `<dir>/ansible.stdin` and
/// the inventory after `--inventory` to `<dir>/ansible.inventory`. It prints
/// a play for the inventory's host on stdout and a warning on stderr. With
/// `<dir>/ansible.fail` it prints a fatal line and a recap and exits 2; with
/// `<dir>/ansible.norecap` it prints no recap; otherwise the recap's
/// `changed=` is the number in `<dir>/changed<N>` for its Nth call (0 when
/// there is none).
pub fn ansible_stub(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
cat > "$d/ansible.stdin"
echo ansible >> "$d/order"
n=$(($(wc -l < "$d/ansible-playbook.calls")))
pwd >> "$d/ansible.pwd"
printf '%s\n' "${{ANSIBLE_ROLES_PATH-unset}}" >> "$d/ansible.roles"
inv=
prev=
for a in "$@"; do
    if [ "$prev" = "--inventory" ]; then inv=$a; fi
    prev=$a
done
cat "$inv" > "$d/ansible.inventory"
host=$(sed -n '4s/^ *\(.*\):$/\1/p' "$inv")
printf '\nPLAY [all] *****\n\nTASK [Install the package] *****\n'
printf '[WARNING]: a warning on stderr\n' >&2
if [ -f "$d/ansible.fail" ]; then
    printf 'fatal: [%s]: FAILED! => {{"msg": "No package matching example is available"}}\n' "$host"
    printf '\nPLAY RECAP *****\n%s : ok=1    changed=0    unreachable=0    failed=1\n' "$host"
    exit 2
fi
printf 'ok: [%s]\n' "$host"
if [ -f "$d/ansible.norecap" ]; then exit 0; fi
c=0
if [ -f "$d/changed$n" ]; then c=$(cat "$d/changed$n"); fi
printf '\nPLAY RECAP *****\n%s                 : ok=2    changed=%s    unreachable=0    failed=0    skipped=0\n' "$host" "$c"
exit 0"#
    );
    stub(dir, "ansible-playbook", &body)
}

/// Writes `events` to `path` as a run log, one line each.
pub fn write_log(path: &Path, events: &[telepatch::event::Event]) {
    let text: String = events.iter().map(|e| format!("{}\n", e.line())).collect();
    std::fs::write(path, text).unwrap();
}

/// Generous bound, in seconds, on every wait for a child process.
pub const WAIT_SECS: u64 = 60;

/// The variable that tells a child test its directory.
pub const CHILD_DIR: &str = "TP_HARNESS_TEST_CHILD_DIR";

/// This test binary started again to run one test, `--exact <test> --ignored
/// --nocapture`, in a process group of its own, with `vars` set and, when
/// `path_first` is given, a PATH that starts with it. Its stdout and stderr
/// go to `<dir>/child.out`. The child is killed when this is dropped.
pub struct ChildTest {
    child: std::process::Child,
    out: PathBuf,
}

impl ChildTest {
    pub fn start(
        dir: &Path,
        test: &str,
        vars: &[(&str, &std::ffi::OsStr)],
        path_first: Option<&Path>,
    ) -> ChildTest {
        use std::os::unix::process::CommandExt;
        let out = dir.join("child.out");
        let f = std::fs::File::create(&out).unwrap();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            test,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(f.try_clone().unwrap())
        .stderr(f)
        .process_group(0);
        for (k, v) in vars {
            cmd.env(k, v);
        }
        if let Some(first) = path_first {
            let mut paths = vec![first.to_path_buf()];
            if let Some(p) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&p));
            }
            cmd.env("PATH", std::env::join_paths(paths).unwrap());
        }
        ChildTest {
            child: cmd.spawn().unwrap(),
            out,
        }
    }

    /// What the child printed so far.
    pub fn output(&self) -> String {
        std::fs::read_to_string(&self.out).unwrap_or_default()
    }

    /// Waits for `path` to exist; panics naming `what`, with the child's output.
    pub fn wait_for_file(&mut self, path: &Path, what: &str) {
        let ok = wait_until(WAIT_SECS, || path.exists());
        if !ok {
            panic!(
                "waited {WAIT_SECS} s for {what} ({} to appear); the child printed:\n{}",
                path.display(),
                self.output()
            );
        }
    }

    /// Waits for the child's output to contain `text`; panics naming `what`.
    pub fn wait_for_output(&mut self, text: &str, what: &str) {
        let ok = wait_until(WAIT_SECS, || self.output().contains(text));
        if !ok {
            panic!(
                "waited {WAIT_SECS} s for {what} ({text:?} in its output); the child printed:\n{}",
                self.output()
            );
        }
    }

    /// Sends `sig` (a name, such as `TERM`) to the child alone, with kill(1).
    pub fn signal(&self, sig: &str) {
        kill(sig, &self.child.id().to_string());
    }

    /// Sends `sig` to the child's whole process group, as a terminal's ctrl-C
    /// reaches every process of its foreground group.
    pub fn signal_group(&self, sig: &str) {
        kill(sig, &format!("-{}", self.child.id()));
    }

    /// Waits for the child to exit; panics naming `what` when it does not.
    pub fn wait(&mut self, what: &str) -> std::process::ExitStatus {
        let mut status = None;
        let ok = wait_until(WAIT_SECS, || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        });
        if !ok {
            panic!(
                "waited {WAIT_SECS} s for {what}; the child printed:\n{}",
                self.output()
            );
        }
        status.unwrap()
    }
}

impl Drop for ChildTest {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn kill(sig: &str, target: &str) {
    let st = std::process::Command::new("kill")
        .args([&format!("-{sig}"), "--", target])
        .status()
        .unwrap();
    assert!(st.success(), "kill -{sig} -- {target} failed");
}

/// The machine every stub machine provider answers `up` with.
pub const MACHINE: &str = r#"{"dest": "bot@192.0.2.10", "ssh_options": ["IdentitiesOnly=yes"]}"#;

/// A stub machine provider at `at`: logs its calls to `<at>.calls`, appends
/// the call to `order`, and answers `up` with [`MACHINE`].
pub fn machine_provider(at: &Path, order: &Path) -> PathBuf {
    let o = order.display();
    let body = format!(
        r#"echo "$1" >> '{o}'
case "$1" in
up) printf '%s' '{MACHINE}' ;;
esac"#
    );
    let dir = at.parent().unwrap();
    std::fs::create_dir_all(dir).unwrap();
    stub(dir, at.file_name().unwrap().to_str().unwrap(), &body)
}

/// The `ssh` a capture runs, at `<dir>/ssh`: it reads the script, and prints
/// `<dir>/versions` for the versions call and `<dir>/state<N>` for the state
/// call on the Nth machine the stub provider at `provider` brought up,
/// appending `ssh versions` or `ssh state` to `<dir>/order`.
pub fn capture_ssh(dir: &Path, provider: &Path) -> PathBuf {
    let d = dir.display();
    let p = provider.display();
    let body = format!(
        r#"d='{d}'
cat > /dev/null
k=$(grep -c '^\[up\]' '{p}.calls')
last=
for a in "$@"; do last=$a; done
case $last in
*--versions*) echo "ssh versions" >> "$d/order"; cat "$d/versions" ;;
*) echo "ssh state" >> "$d/order"; cat "$d/state$k" ;;
esac"#
    );
    stub(dir, "ssh", &body)
}

/// A site run's log: one host, `changed` ops changed, exit `exit`.
pub fn site_run_log(exit: i32, changed: usize) -> Vec<telepatch::event::Event> {
    use telepatch::event::{Event, HostState, RunHost};
    let host = "bot@192.0.2.10".to_string();
    vec![
        Event::HostOpen { host: host.clone() },
        Event::Run {
            exit,
            hosts: vec![RunHost {
                name: host,
                status: if changed > 0 {
                    HostState::Changed
                } else {
                    HostState::Ok
                },
                ok: 3,
                changed,
                failed: 0,
                not_run: 0,
                detail: String::new(),
            }],
        },
    ]
}

/// The endpoint the stub Docker provider answers `up` with.
pub const ENDPOINT: &str = r#"{"docker_host": "unix:///run/tp/docker.sock", "publish_addr": "127.0.0.1", "connect_addr": "192.0.2.20", "ports": {"first": 42201, "last": 42208}}"#;

/// The stub `docker` at `<dir>/docker`: logs its arguments to `docker.calls`,
/// its two variables to `docker.env` and `docker <call>` to `order`. With
/// `<dir>/docker-<call>-fails` it writes two lines to stderr and exits 125.
/// With `<dir>/docker-exec`, `docker exec ...` becomes that program, on the
/// same stdin and stdout.
pub fn docker_stub(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
echo "docker $1" >> "$d/order"
printf 'DOCKER_HOST=%s DOCKER_CONTEXT=%s\n' "${{DOCKER_HOST-unset}}" "${{DOCKER_CONTEXT-unset}}" >> "$d/docker.env"
if [ -f "$d/docker-$1-fails" ]; then
    printf 'docker said one\ndocker said two\n' >&2
    exit 125
fi
if [ "$1" = exec ] && [ -f "$d/docker-exec" ]; then exec "$d/docker-exec"; fi
if [ "$1" = run ]; then echo 0123456789ab; fi
exit 0"#
    );
    stub(dir, "docker", &body)
}

/// The Docker provider at `<dir>/tests/docker-provider`, the default path:
/// appends its call to `order`, writes one line that names the call to
/// stderr, fails `check` with `<dir>/check-fails`, `up` with `<dir>/up-fails`
/// and `down` with `<dir>/down-fails`, and answers `up` with [`ENDPOINT`].
/// With `<dir>/up-waits`, `up` writes `<dir>/up-started` and waits for
/// `<dir>/up-go` before it answers, then writes `<dir>/up-finished`; `down`
/// does the same with `down-waits`, `down-started`, `down-go` and
/// `down-finished`. `down` first copies `<dir>/runner.out`, when there is
/// one, to `<dir>/runner.at-down`: what the run had printed when it was called.
pub fn docker_provider(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
echo "$1" >> "$d/order"
echo "the docker provider was called with $1" >&2
wait_for() {{
    : > "$d/$1-started"
    i=0
    while [ ! -f "$d/$1-go" ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done
    : > "$d/$1-finished"
}}
case "$1" in
check) if [ -f "$d/check-fails" ]; then echo "no docker host is awake" >&2; exit 3; fi ;;
up) if [ -f "$d/up-waits" ]; then wait_for up; fi
    if [ -f "$d/up-fails" ]; then echo "no room for $3" >&2; exit 4; fi
    printf '%s' '{ENDPOINT}' ;;
down) if [ -f "$d/runner.out" ]; then cat "$d/runner.out" > "$d/runner.at-down"; fi
    if [ -f "$d/down-waits" ]; then wait_for down; fi
    if [ -f "$d/down-fails" ]; then echo "cannot stop the daemon of $3" >&2; exit 5; fi ;;
esac"#
    );
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    stub(&dir.join("tests"), "docker-provider", &body)
}
