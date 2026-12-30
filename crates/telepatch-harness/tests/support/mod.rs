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

/// The `ssh` of a comparison with a pre-seed, at `<dir>/ssh` in place of
/// [`capture_ssh`]'s. It answers the two capture calls as that one does: the
/// versions call by its argument, and the state call by what it is sent, the
/// capture script, which this keeps a copy of as `<dir>/capture-script`. Any
/// other script it is sent is the pre-seed, whose remote command,
/// `sudo -n sh -s --`, is also that of a state capture that names no user.
/// For a pre-seed it appends `pre-seed` to `<dir>/order`, keeps its stdin as
/// `<dir>/pre-seed.got<N>` on the Nth machine the stub provider brought up,
/// prints one line on stdout and one on stderr, and exits 3 when
/// `<dir>/pre-seed.fails<N>` is there.
pub fn seeding_ssh(dir: &Path, provider: &Path) -> PathBuf {
    std::fs::write(dir.join("capture-script"), tp::capture::IMAGE_STATE_SH).unwrap();
    let d = dir.display();
    let p = provider.display();
    let body = format!(
        r#"d='{d}'
k=$(grep -c '^\[up\]' '{p}.calls')
last=
for a in "$@"; do last=$a; done
sent="$d/ssh.sent.$$"
cat > "$sent"
case $last in
*--versions*) rm -f "$sent"; echo "ssh versions" >> "$d/order"; cat "$d/versions" ;;
*)
    if cmp -s "$sent" "$d/capture-script"; then
        rm -f "$sent"
        echo "ssh state" >> "$d/order"
        cat "$d/state$k"
    else
        mv "$sent" "$d/pre-seed.got$k"
        echo "pre-seed" >> "$d/order"
        printf 'seeded out\n'
        printf 'seeded err\n' >&2
        if [ -f "$d/pre-seed.fails$k" ]; then exit 3; fi
    fi ;;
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
/// `<dir>/docker-<call>-fails` it exits 125 after writing that file to stderr,
/// or two lines of its own when the file is empty. With `<dir>/docker-exec`,
/// `docker exec ...` becomes that program, on the same stdin and stdout. A
/// `run` that publishes a host port listed, one to a line, in
/// `<dir>/docker-ports-allocated` or `<dir>/docker-ports-in-use` fails as
/// Docker does for a port that is taken, with `port is already allocated` or
/// `address already in use`, and exits 125.
pub fn docker_stub(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
echo "docker $1" >> "$d/order"
printf 'DOCKER_HOST=%s DOCKER_CONTEXT=%s\n' "${{DOCKER_HOST-unset}}" "${{DOCKER_CONTEXT-unset}}" >> "$d/docker.env"
if [ -f "$d/docker-$1-fails" ]; then
    if [ -s "$d/docker-$1-fails" ]; then
        cat "$d/docker-$1-fails" >&2
    else
        printf 'docker said one\ndocker said two\n' >&2
    fi
    exit 125
fi
if [ "$1" = exec ] && [ -f "$d/docker-exec" ]; then exec "$d/docker-exec"; fi
if [ "$1" = run ]; then
    prev=
    for a in "$@"; do
        if [ "$prev" = -p ]; then
            at=${{a%:*}}
            if grep -qx "${{at##*:}}" "$d/docker-ports-allocated" 2>/dev/null; then
                echo "docker: Error response from daemon: driver failed programming external connectivity on endpoint example (0123456789ab): Bind for $at failed: port is already allocated." >&2
                exit 125
            fi
            if grep -qx "${{at##*:}}" "$d/docker-ports-in-use" 2>/dev/null; then
                echo "docker: Error response from daemon: failed to bind host port for $at:172.17.0.2:${{a##*:}}/tcp: address already in use" >&2
                exit 125
            fi
        fi
        prev=$a
    done
    echo 0123456789ab
fi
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

/// The VMs the stub `virsh` of [`libvirt_stubs`] lists that the libvirt example
/// did not make. One has the name a test gives `--name`, without the
/// example's prefix.
pub const FOREIGN_VMS: [&str; 3] = ["case-a", "web-1", "scratch"];

/// The volumes that stub lists in the pool `default` that are not the
/// example's: one named as a test's `--name`, one as the image's file.
pub const FOREIGN_VOLS: [&str; 2] = ["case-a", "noble-server-cloudimg-amd64.img"];

/// Stub `virsh`, `virt-install`, `curl`, `ssh`, `ssh-keygen`, `uname` and
/// `xorrisofs` in `<dir>`, for the libvirt example provider. Each logs its
/// calls to `<dir>/<name>.calls`, and each prints a line on stdout where the
/// real one does. What libvirt holds is kept in files between calls: a VM is
/// `<dir>/vms/<name>` (`running` or `shut off`), its address is
/// `<dir>/addrs/<name>`, and a volume of the pool `default` is
/// `<dir>/vols/<name>`. It starts with [`FOREIGN_VMS`] and [`FOREIGN_VOLS`].
///
/// - `virsh` takes only calls on `--quiet --connect qemu:///system`, and
///   fails a command it does not know. `uri` fails with
///   `<dir>/virsh-refuses`. `net-list` and `pool-list` list what is active:
///   one of another name, and `default` when `<dir>/net-default` and
///   `<dir>/pool-default` say `active`, as they do at first. The
///   other commands read and change the files as libvirt would: a volume
///   made twice, a removal of what is not there, a `destroy` of a VM that is
///   not running and an `undefine` of one that is running all fail.
/// - `virt-install --version` prints `<dir>/virt-install.version` (`4.1.0`).
///   Any other call makes the VM after `--name` running, with the next
///   address from 192.0.2.11, when its `--disk` volume is there, and copies
///   the `user-data` file to `<dir>/user-data.<name>`.
/// - `curl` writes, to the path after `-o`, a small stand-in for the image
///   or a `SHA256SUMS` that lists it among other files. With
///   `<dir>/wrong-sum` the list gives the image another file's hash. Any
///   other URL fails.
/// - `ssh-keygen` writes the key after `-f` and its `.pub`, and fails when
///   the key is there, where the real one would ask.
/// - `ssh` exits 0. A `cloud-init` command is run as the VM's shell would run
///   it, with a `timeout` that prints a status line on stdout and the lines a
///   killed `cloud-init status` leaves on stderr, and exits with the number in
///   `<dir>/cloud-init-exit` when there is one: what the caller sees of it is
///   what the command's own redirections let through.
///   With `<dir>/ssh-not-yet` its next call fails, once; with
///   `<dir>/no-address-yet` the next `virsh domifaddr` prints no address,
///   once.
/// - `uname` prints `<dir>/machine` (`x86_64`).
pub fn libvirt_stubs(dir: &Path) {
    for sub in ["vms", "vols", "addrs"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    for (vm, state) in FOREIGN_VMS.iter().zip(["running", "running", "shut off"]) {
        std::fs::write(dir.join("vms").join(vm), format!("{state}\n")).unwrap();
    }
    for vol in FOREIGN_VOLS {
        std::fs::write(dir.join("vols").join(vol), "not the example's\n").unwrap();
    }
    for (file, text) in [
        ("net-default", "active"),
        ("pool-default", "active"),
        ("virt-install.version", "4.1.0"),
        ("machine", "x86_64"),
        ("next-addr", "11"),
    ] {
        std::fs::write(dir.join(file), format!("{text}\n")).unwrap();
    }
    let d = format!("d='{}'\n", dir.display());
    stub(dir, "virsh", &format!("{d}{LIBVIRT_VIRSH}"));
    stub(dir, "virt-install", &format!("{d}{LIBVIRT_VIRT_INSTALL}"));
    stub(dir, "curl", &format!("{d}{LIBVIRT_CURL}"));
    stub(dir, "ssh-keygen", LIBVIRT_SSH_KEYGEN);
    stub(dir, "ssh", &format!("{d}{LIBVIRT_SSH}"));
    stub(dir, "uname", &format!("{d}cat \"$d/machine\""));
    stub(dir, "xorrisofs", "exit 0");
}

const LIBVIRT_VIRSH: &str = r#"case "$1 $2 $3" in
"--quiet --connect qemu:///system") shift 3 ;;
*) echo "stub virsh: a call that is not --quiet --connect qemu:///system: $*" >&2; exit 1 ;;
esac
cmd=$1
shift
say() { echo "error: $*" >&2; exit 1; }
state() { if [ -f "$d/vms/$1" ]; then cat "$d/vms/$1"; else echo none; fi; }
case $cmd in
uri)
    if [ -f "$d/virsh-refuses" ]; then say "authentication unavailable: no polkit agent available"; fi
    echo qemu:///system ;;
net-list)
    echo " isolated   active   no    yes"
    if [ "$(cat "$d/net-default")" = active ]; then echo " default    active   yes   yes"; fi ;;
pool-list)
    echo " isos       active   no"
    if [ "$(cat "$d/pool-default")" = active ]; then echo " default    active   yes"; fi ;;
list)
    for f in "$d"/vms/*; do
        [ -f "$f" ] || continue
        case "$*" in *--all*) ;; *) [ "$(cat "$f")" = running ] || continue ;; esac
        echo "${f##*/}"
    done
    echo ;;
vol-list)
    for f in "$d"/vols/*; do
        [ -f "$f" ] || continue
        printf ' %-48s /var/lib/libvirt/images/%s\n' "${f##*/}" "${f##*/}"
    done
    echo ;;
vol-create-as)
    [ ! -e "$d/vols/$2" ] || say "storage vol '$2' exists already"
    if [ "${6-}" = --backing-vol ]; then [ -f "$d/vols/$7" ] || say "no storage vol '$7' to back '$2'"; fi
    echo "capacity $3" > "$d/vols/$2"
    echo "Vol $2 created" ;;
vol-upload)
    [ -f "$d/vols/$3" ] || say "failed to get vol '$3'"
    cat "$4" > "$d/vols/$3" || exit 1 ;;
vol-delete)
    [ -f "$d/vols/$3" ] || say "failed to get vol '$3'"
    rm "$d/vols/$3"
    echo "Vol $3 deleted" ;;
destroy)
    [ "$(state "$1")" = running ] || say "domain '$1' is not running"
    echo "shut off" > "$d/vms/$1"
    echo "Domain '$1' destroyed" ;;
undefine)
    [ "$(state "$1")" = "shut off" ] || say "domain '$1' is not there, or is still running"
    rm "$d/vms/$1"
    echo "Domain '$1' has been undefined" ;;
domifaddr)
    [ "$(state "$1")" = running ] || say "domain '$1' is not running"
    if [ -f "$d/no-address-yet" ]; then rm "$d/no-address-yet"; exit 0; fi
    printf ' vnet0      52:54:00:00:00:01    ipv4         %s/24\n' "$(cat "$d/addrs/$1")" ;;
*) say "stub virsh: unknown command: $cmd" ;;
esac"#;

const LIBVIRT_VIRT_INSTALL: &str = r#"if [ "$1" = --version ]; then cat "$d/virt-install.version"; exit 0; fi
name= disk= userdata= prev=
for a in "$@"; do
    case $prev in
    --name) name=$a ;;
    --disk) disk=$a ;;
    --cloud-init) userdata=${a#user-data=} ;;
    esac
    prev=$a
done
vol=${disk#vol=default/}
vol=${vol%%,*}
if [ -z "$name" ] || [ -e "$d/vms/$name" ]; then echo "ERROR    Guest name '$name' is already in use." >&2; exit 1; fi
if [ ! -f "$d/vols/$vol" ]; then echo "ERROR    no volume '$vol' in the pool default" >&2; exit 1; fi
cat "$userdata" > "$d/user-data.$name" || exit 1
n=$(cat "$d/next-addr")
echo $((n + 1)) > "$d/next-addr"
echo "192.0.2.$n" > "$d/addrs/$name"
echo running > "$d/vms/$name"
printf '\nStarting install...\nDomain is still running. Installation may be in progress.\n'"#;

const LIBVIRT_CURL: &str = r#"out= url= prev=
for a in "$@"; do
    if [ "$prev" = -o ]; then out=$a; fi
    prev=$a
    url=$a
done
image='a stand-in for the image'
case $url in
https://cloud-images.ubuntu.com/noble/current/SHA256SUMS)
    sum=$(printf '%s\n' "$image" | sha256sum)
    sum=${sum%% *}
    other=$(printf 'another file\n' | sha256sum)
    other=${other%% *}
    if [ -f "$d/wrong-sum" ]; then
        printf '%s *noble-server-cloudimg-amd64.img\n%s *noble-server-cloudimg-arm64.img\n' "$other" "$sum" > "$out"
    else
        printf '%s *noble-server-cloudimg-amd64-root.tar.xz\n%s *noble-server-cloudimg-amd64.img\n%s *noble-server-cloudimg-arm64.img\n' "$other" "$sum" "$other" > "$out"
    fi ;;
https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img) printf '%s\n' "$image" > "$out" ;;
*) echo "curl: (22) The requested URL returned error: 404 ($url)" >&2; exit 22 ;;
esac"#;

const LIBVIRT_SSH: &str = r#"if [ -f "$d/ssh-not-yet" ]; then
    rm "$d/ssh-not-yet"
    echo "ssh: connect to host 192.0.2.11 port 22: Connection refused" >&2
    exit 255
fi
case "$*" in
*cloud-init*)
    for a in "$@"; do remote=$a; done
    timeout() {
        echo "status: running"
        printf 'Traceback (most recent call last):\nReceived signal 15 resulting in exit\nFailed to write to /dev/console\n' >&2
        if [ -f "$d/cloud-init-exit" ]; then return "$(cat "$d/cloud-init-exit")"; fi
    }
    eval "$remote"
    exit $? ;;
esac"#;

const LIBVIRT_SSH_KEYGEN: &str = r#"f= prev=
for a in "$@"; do
    if [ "$prev" = -f ]; then f=$a; fi
    prev=$a
done
if [ -e "$f" ]; then echo "stub ssh-keygen: $f is there, and the real one would ask" >&2; exit 1; fi
echo "a stand-in for a private key" > "$f"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIStandIn telepatch-test-key" > "$f.pub"
echo "Your identification has been saved in $f""#;
