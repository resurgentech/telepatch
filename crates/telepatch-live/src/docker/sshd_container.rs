//! An sshd container for the SSH cases: `ubuntu:24.04` running sshd on the
//! run's daemon, started through the case's context with port 22 published
//! on a host port the harness picks from the endpoint's range, and a
//! throwaway key generated into a temporary directory here. User `tp` has
//! NOPASSWD sudo, user `nosudo` has none; both accept the key. The runner
//! removes the container when the case ends. Needs `ssh-keygen` here and the
//! network for apt in the container.
//!
//! [`ssh_processes`] sees every transport of this process. The runner runs
//! one case at a time, so a case counts only its own.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use telepatch::transport::ssh::SshTransport;
use telepatch_harness::{ContainerRequest, Context, Docker};

const SETUP: &str = r#"set -e
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq openssh-server sudo >/dev/null
mkdir -p /run/sshd
for u in tp nosudo; do
  useradd -m -s /bin/bash "$u"
  usermod -p '*' "$u"
  install -d -m 700 -o "$u" -g "$u" "/home/$u/.ssh"
  printf '%s\n' "$TP_PUBKEY" > "/home/$u/.ssh/authorized_keys"
  chown "$u:$u" "/home/$u/.ssh/authorized_keys"
  chmod 600 "/home/$u/.ssh/authorized_keys"
done
useradd -m -s /bin/bash alice
useradd -m -s /usr/sbin/nologin carol
echo 'tp ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/tp
chmod 440 /etc/sudoers.d/tp
exec /usr/sbin/sshd -D -e $TP_SSHD_ARGS
"#;

/// A new ed25519 key with no passphrase at `path`, and its `.pub`.
pub fn keygen(path: &Path) {
    let st = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "tp-live", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .status()
        .expect("running ssh-keygen");
    assert!(st.success(), "ssh-keygen failed");
}

pub struct Sshd {
    pub name: String,
    /// The address this machine dials: the endpoint's `connect_addr`.
    pub host: String,
    /// The host port the container's port 22 is published on.
    pub port: u16,
    pub key: PathBuf,
    pub wrong_key: PathBuf,
    docker: Docker,
    _keys: tempfile::TempDir,
}

impl Sshd {
    /// Start the container and wait until sshd listens. Panics on failure.
    pub fn start(cx: &mut Context) -> Sshd {
        Sshd::start_with(cx, "")
    }

    /// Like [`Sshd::start`], with extra sshd arguments (`-o MaxSessions=1`).
    pub fn start_with(cx: &mut Context, sshd_args: &str) -> Sshd {
        Sshd::start_inner(cx, sshd_args, None)
    }

    /// Like [`Sshd::start`], accepting the same key as `other` (copied into
    /// this one's own temp dir), so one `--ssh-key` reaches both.
    pub fn start_sharing_key(cx: &mut Context, other: &Sshd) -> Sshd {
        Sshd::start_inner(cx, "", Some(other))
    }

    fn start_inner(cx: &mut Context, sshd_args: &str, share: Option<&Sshd>) -> Sshd {
        let keys = tempfile::tempdir().unwrap();
        let key = keys.path().join("id_tp");
        let wrong_key = keys.path().join("id_wrong");
        match share {
            Some(o) => {
                std::fs::copy(&o.key, &key).unwrap();
                std::fs::copy(o.key.with_extension("pub"), key.with_extension("pub")).unwrap();
            }
            None => keygen(&key),
        }
        keygen(&wrong_key);
        let pubkey = std::fs::read_to_string(key.with_extension("pub")).unwrap();
        let request = ContainerRequest::new("ubuntu:24.04")
            .publish(22)
            .env("TP_PUBKEY", pubkey.trim())
            .env("TP_SSHD_ARGS", sshd_args)
            .command("bash", ["-c", SETUP]);
        let docker = cx.docker().unwrap_or_else(|e| panic!("{e}"));
        let started = cx
            .container_with(&request)
            .unwrap_or_else(|e| panic!("{e}"));
        let dial = started.dial(22).expect("port 22 is published");
        let d = Sshd {
            name: started.name().to_string(),
            host: dial.ip().to_string(),
            port: dial.port(),
            key,
            wrong_key,
            docker,
            _keys: keys,
        };
        let end = Instant::now() + Duration::from_secs(600);
        loop {
            let logs = d
                .docker()
                .args(["logs", &d.name])
                .stdin(Stdio::null())
                .output()
                .expect("docker logs");
            let text = String::from_utf8_lossy(&logs.stderr).into_owned()
                + &String::from_utf8_lossy(&logs.stdout);
            if text.contains("Server listening") {
                break;
            }
            assert!(
                logs.status.success() && Instant::now() < end,
                "sshd did not come up:\n{text}"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        d
    }

    pub fn dest(&self, user: &str) -> String {
        format!("ssh://{user}@{}:{}", self.host, self.port)
    }

    /// A `docker` command of the case's own on the run's daemon
    /// ([`Docker::command`]), with no argument yet.
    pub fn docker(&self) -> Command {
        self.docker.command()
    }

    /// `sh -c script` in the container as root (`docker exec`); its stdout.
    pub fn exec(&self, script: &str) -> String {
        let out = self
            .docker()
            .args(["exec", &self.name, "sh", "-c", script])
            .stdin(Stdio::null())
            .output()
            .expect("docker exec");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

/// A transport that trusts the throwaway host key and uses `key` only.
pub fn transport(key: &Path) -> SshTransport {
    SshTransport::new()
        .identity(key)
        .option("StrictHostKeyChecking=no")
        .option("UserKnownHostsFile=/dev/null")
        .option("ConnectTimeout=10")
}

/// Processes whose command line names this process's control directories.
pub fn ssh_processes() -> Vec<String> {
    let mark = format!("ControlPath=/tmp/tp-{}-", std::process::id());
    let mut out = vec![];
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else {
            continue;
        };
        let cmd = String::from_utf8_lossy(&cmd).replace('\0', " ");
        if cmd.contains(&mark) {
            out.push(format!("{}: {cmd}", e.file_name().to_string_lossy()));
        }
    }
    out
}

/// Run `cmd` as a raw op on `sh`; return (rc, output).
pub async fn run_raw_op(sh: &mut telepatch::pool::Shell, cmd: &str) -> (i32, String) {
    let os = super::fixture("ubuntu2404");
    let h = telepatch::Host::new("t", os.clone(), std::rc::Rc::new(()));
    h.raw(cmd);
    let telepatch::Node::Op(op) = &h.snapshot().nodes[0] else {
        unreachable!()
    };
    sh.send_op(op, 0, &os).await.unwrap();
    let r = sh.wait(0).await.unwrap();
    (
        r.trailer
            .typed::<telepatch::trailer::ShellResult>()
            .unwrap()
            .rc,
        String::from_utf8(r.output).unwrap(),
    )
}

pub async fn none_left() {
    for _ in 0..100 {
        if ssh_processes().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("ssh processes left: {:#?}", ssh_processes());
}
