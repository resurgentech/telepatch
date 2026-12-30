//! The Ansible side of a comparison: one machine's inventory, `ansible-playbook`
//! started in the Ansible directory, and the changed count from its recap.
//!
//! [`Ansible::run`] writes `<case dir>/inventory.yml` for the case's machine,
//! then starts `ansible-playbook --inventory <that file> <playbook> --extra-vars
//! <json>` from PATH in the Ansible directory, with `ANSIBLE_ROLES_PATH`
//! set to its `roles` directory, stdin from `/dev/null`, and stdout and stderr
//! together in `<case dir>/ansible<N>.log`. `N` is the first number from 1 whose
//! log is not there yet. Nothing is written in the Ansible directory. A run
//! that exits non-zero is an error; a run that exits 0 gives the `changed=` of
//! the machine's line in the `PLAY RECAP`.
//!
//! The Ansible directory is one a person gives ([`Ansible::new`]), or the
//! export of one commit of a checkout ([`Ansible::at_commit`]).
//! [`Ansible::prepare`] makes the export, `<case dir>/ansible-src`, with
//! `git archive` piped to `tar`: the checkout is read and nothing in it is
//! changed, and the export is that commit whatever the checkout's work tree
//! holds. A commit the checkout does not have is refused, and nothing is
//! fetched. The playbook is a file of the export, or one the harness writes
//! there from a list of roles, `harness-playbook.yml`. A run then starts in
//! the export, and its inventory is written inside it, as
//! `harness-inventory.yml` in the directory the case names, so that Ansible
//! reads the group vars beside it.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek};
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::provider::Machine;
use crate::runner::Context;

/// How many of the log's `fatal` and `FAILED` lines an error carries: the last.
const FAILED_LINES: usize = 10;

/// The export of a commit, in a case's directory.
const EXPORT_DIR: &str = "ansible-src";

/// Where an export is made, in a case's directory, before it has that name.
const EXPORT_NEW: &str = "ansible-src.new";

/// The playbook written into an export from a list of roles.
const WRITTEN_PLAYBOOK: &str = "harness-playbook.yml";

/// The inventory's name in the directory of an export that the case names.
const EXPORT_INVENTORY: &str = "harness-inventory.yml";

const COMMIT_RULE: &str = "a commit is not empty, holds no whitespace and does not start with -";
const PLAY_RULE: &str = "a play name is not empty and holds no control character";
const ROLE_RULE: &str =
    "a role name is letters, digits, _, - and ., and starts with a letter, a digit or _";
const PATH_RULE: &str = "it is a path inside the export, not from / and with no . or .. in it";

/// The inventory of one machine: the host is `host`, reached at the machine's
/// destination split into `ansible_host` and `ansible_user`, as root through
/// become, with the machine's ssh options as `ansible_ssh_common_args` when it
/// has any (their double quotes escaped for the YAML string).
pub fn inventory(host: &str, machine: &Machine) -> String {
    let (user, address) = machine
        .dest()
        .split_once('@')
        .expect("a machine's destination is user@host");
    let mut s = format!(
        "# Written by the test harness: the inventory of one machine, for one run.\n\
         all:\n  hosts:\n    {host}:\n      ansible_host: {address}\n      ansible_user: {user}\n      \
         ansible_become: true\n      ansible_python_interpreter: /usr/bin/python3\n"
    );
    let args = machine.ansible_ssh_args();
    if !args.is_empty() {
        s.push_str(&format!(
            "      ansible_ssh_common_args: \"{}\"\n",
            args.replace('"', "\\\"")
        ));
    }
    s
}

/// The `changed=` of `host`'s line in the last `PLAY RECAP` of the log at `log`.
pub fn recap_changed(log: &Path, host: &str) -> Result<usize, AnsibleError> {
    let text = std::fs::read(log).map_err(|error| AnsibleError::Read {
        log: log.to_path_buf(),
        error,
    })?;
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().collect();
    let Some(start) = lines.iter().rposition(|l| l.starts_with("PLAY RECAP")) else {
        return Err(AnsibleError::NoRecap {
            log: log.to_path_buf(),
        });
    };
    let line = lines[start + 1..]
        .iter()
        .find(|l| {
            let mut words = l.split_whitespace();
            words.next() == Some(host) && words.next() == Some(":")
        })
        .ok_or_else(|| AnsibleError::NoHost {
            log: log.to_path_buf(),
            host: host.to_string(),
        })?;
    line.split_whitespace()
        .find_map(|w| w.strip_prefix("changed=")?.parse().ok())
        .ok_or_else(|| AnsibleError::NoChanged {
            log: log.to_path_buf(),
            host: host.to_string(),
            line: line.trim().to_string(),
        })
}

/// What the Ansible side made from a commit runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Playbook {
    /// A playbook of the commit, by its path in the export.
    File(String),
    /// A playbook the harness writes into the export: one play named `play`,
    /// on all hosts, as root, with `roles` in order.
    Roles { play: String, roles: Vec<String> },
}

/// The playbook written for a list of roles: one play, all hosts, as root.
/// The play's name is a double-quoted YAML string, so a quote or a colon in
/// it is text; each role is quoted too, so none is read as a number or a
/// boolean.
fn role_playbook(play: &str, roles: &[String]) -> String {
    let mut s = format!(
        "---\n# Written by the test harness: the playbook of one case, for one run.\n\
         - name: {}\n  hosts: all\n  become: true\n  roles:\n",
        serde_json::Value::from(play)
    );
    for role in roles {
        s.push_str(&format!("    - \"{role}\"\n"));
    }
    s
}

/// Whether a role name can be written in a playbook as it is.
fn role_ok(role: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    role.starts_with(word) && role.chars().all(|c| word(c) || c == '-' || c == '.')
}

/// Whether `path` stays inside the directory it is joined to.
fn inside(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn refused(what: &'static str, value: &str, rule: &'static str) -> AnsibleError {
    AnsibleError::Refused {
        what,
        value: value.to_string(),
        rule,
    }
}

/// A playbook in an Ansible directory, with the extra vars it is given. The
/// directory is one a person gave, or the export of a commit of a checkout.
#[derive(Debug, Clone)]
pub struct Ansible {
    dir: PathBuf,
    playbook: String,
    extra_vars: serde_json::Value,
    /// The commit of `dir` to export, when `dir` is a checkout.
    commit: Option<Commit>,
}

/// What [`Ansible::at_commit`] was given beyond the checkout and the playbook.
#[derive(Debug, Clone)]
struct Commit {
    /// The commit, as it was given.
    commit: String,
    /// The directory of the export that the inventory is written in.
    inventory_dir: String,
    /// The playbook to write into the export, when the case gave roles.
    written: Option<String>,
}

impl Ansible {
    /// `playbook` is taken from `dir`, where `ansible-playbook` starts. The extra
    /// vars are a JSON object; any other value is refused. Nothing is written
    /// in `dir`: the inventory goes in the case's directory.
    pub fn new(
        dir: impl Into<PathBuf>,
        playbook: impl Into<String>,
        extra_vars: serde_json::Value,
    ) -> Result<Ansible, AnsibleError> {
        let playbook = playbook.into();
        if !extra_vars.is_object() {
            return Err(AnsibleError::ExtraVars {
                playbook,
                text: extra_vars.to_string(),
            });
        }
        Ok(Ansible {
            dir: dir.into(),
            playbook,
            extra_vars,
            commit: None,
        })
    }

    /// The Ansible side from `commit` of the git checkout at `checkout`.
    /// [`Ansible::prepare`] exports the commit into the case's directory, and
    /// `ansible-playbook` starts in the export; the checkout is only read.
    ///
    /// `commit` is anything the checkout resolves to one commit: a hash, a
    /// tag, a branch. With [`Playbook::File`] the playbook is that file of
    /// the export. With [`Playbook::Roles`] it is `harness-playbook.yml`,
    /// which the harness writes at the top of the export: one play of that
    /// name, on all hosts, with `become: true`, and the roles in order. The
    /// inventory is written inside the export too, as `harness-inventory.yml`
    /// in `inventory_dir`, so the group vars beside it are read.
    ///
    /// Nothing is looked up here. What cannot be used is refused: a commit
    /// that is empty, holds whitespace or starts with `-`; a play name that
    /// is empty or holds a control character; a play with no role; a role
    /// name that is not letters, digits, `_`, `-` and `.`; a playbook path or
    /// an inventory directory that is empty, absolute or holds `.` or `..`;
    /// and extra vars that are not a JSON object.
    pub fn at_commit(
        checkout: impl Into<PathBuf>,
        commit: impl Into<String>,
        playbook: Playbook,
        inventory_dir: impl Into<String>,
        extra_vars: serde_json::Value,
    ) -> Result<Ansible, AnsibleError> {
        let (commit, inventory_dir) = (commit.into(), inventory_dir.into());
        if commit.is_empty() || commit.starts_with('-') || commit.contains(char::is_whitespace) {
            return Err(refused("commit", &commit, COMMIT_RULE));
        }
        let (playbook, written) = match playbook {
            Playbook::File(path) => {
                if !inside(&path) {
                    return Err(refused("playbook path", &path, PATH_RULE));
                }
                (path, None)
            }
            Playbook::Roles { play, roles } => {
                if play.is_empty() || play.contains(char::is_control) {
                    return Err(refused("play name", &play, PLAY_RULE));
                }
                if roles.is_empty() {
                    return Err(AnsibleError::NoRoles { play });
                }
                if let Some(role) = roles.iter().find(|r| !role_ok(r)) {
                    return Err(refused("role name", role, ROLE_RULE));
                }
                let text = role_playbook(&play, &roles);
                (WRITTEN_PLAYBOOK.to_string(), Some(text))
            }
        };
        if !inside(&inventory_dir) {
            return Err(refused("inventory directory", &inventory_dir, PATH_RULE));
        }
        let mut ansible = Ansible::new(checkout, playbook, extra_vars)?;
        ansible.commit = Some(Commit {
            commit,
            inventory_dir,
            written,
        });
        Ok(ansible)
    }

    /// The directory [`Ansible::new`] was given, or the checkout
    /// [`Ansible::at_commit`] was given.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The playbook `ansible-playbook` is given, from where it starts:
    /// the path that was given, or `harness-playbook.yml` for a list of roles.
    pub fn playbook(&self) -> &str {
        &self.playbook
    }

    /// Makes what the runs need that can be made before a machine is up. For
    /// a directory a person gave there is nothing to make, and nothing is
    /// looked at. For a commit this is the export, `<case_dir>/ansible-src`:
    ///
    /// - `git rev-parse` in the checkout resolves the commit; one the
    ///   checkout does not have is refused, and nothing is fetched.
    /// - `git archive` of that commit is piped to `tar`, which unpacks it.
    ///   Both only read the checkout: its work tree, index and head stay as
    ///   they are, and what the work tree holds is not in the export. As
    ///   with any `git archive`, a path the commit marks `export-ignore` is
    ///   left out and a submodule is an empty directory.
    /// - The playbook of a list of roles is written into it.
    /// - The playbook must then be a file of it, and the inventory's
    ///   directory a directory of it.
    ///
    /// The export is made beside its place and moved there when all of that
    /// held, so `ansible-src` is whole or not there; one that is refused
    /// leaves nothing in `case_dir`. An export already there is replaced.
    pub fn prepare(&self, case_dir: &Path) -> Result<(), AnsibleError> {
        let Some(c) = &self.commit else {
            return Ok(());
        };
        if !self.dir.is_dir() {
            return Err(AnsibleError::NoDir {
                dir: self.dir.clone(),
            });
        }
        let hash = self.resolve(c)?;
        let new = case_dir.join(EXPORT_NEW);
        remove(&new)?;
        if let Err(e) = self.export(c, &hash, &new) {
            let _ = std::fs::remove_dir_all(&new);
            return Err(e);
        }
        let export = case_dir.join(EXPORT_DIR);
        remove(&export)?;
        std::fs::rename(&new, &export).map_err(|error| AnsibleError::ExportFile {
            what: "move into place",
            path: new,
            error,
        })
    }

    /// Looks for the commit, and makes nothing: what [`Ansible::prepare`]
    /// looks for before it exports. For a directory a person gave there is
    /// nothing to look for. For a commit, the checkout must be a directory
    /// and a git checkout, and `git rev-parse` in it must resolve the commit;
    /// one the checkout does not have is refused, and nothing is fetched. A
    /// caller with several cases of one checkout and commit can so refuse a
    /// missing one before any case starts.
    pub fn check_commit(&self) -> Result<(), AnsibleError> {
        let Some(c) = &self.commit else {
            return Ok(());
        };
        if !self.dir.is_dir() {
            return Err(AnsibleError::NoDir {
                dir: self.dir.clone(),
            });
        }
        self.resolve(c).map(drop)
    }

    /// `git` in the checkout, with no stdin. The checkout is the one that
    /// was named, whatever repository the environment points at.
    fn git(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&self.dir).stdin(Stdio::null());
        for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            cmd.env_remove(var);
        }
        cmd
    }

    /// The full hash of the commit, as the checkout resolves it.
    fn resolve(&self, c: &Commit) -> Result<String, AnsibleError> {
        let start = |error| AnsibleError::Git {
            dir: self.dir.clone(),
            error,
        };
        let out = self
            .git()
            .args(["rev-parse", "--git-dir"])
            .output()
            .map_err(start)?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            let said = said.lines().rfind(|l| !l.trim().is_empty());
            return Err(AnsibleError::NotACheckout {
                dir: self.dir.clone(),
                said: said.unwrap_or("nothing").trim().to_string(),
            });
        }
        let out = self
            .git()
            .args(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{}^{{commit}}", c.commit))
            .output()
            .map_err(start)?;
        let hash = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() || hash.is_empty() {
            return Err(AnsibleError::NoCommit {
                checkout: self.dir.clone(),
                commit: c.commit.clone(),
            });
        }
        Ok(hash)
    }

    /// Makes the export of the commit `hash` in the new directory `into`:
    /// the commit's files, then the written playbook, and the two things a
    /// run needs must be there.
    fn export(&self, c: &Commit, hash: &str, into: &Path) -> Result<(), AnsibleError> {
        std::fs::create_dir_all(into).map_err(|error| AnsibleError::ExportFile {
            what: "create",
            path: into.to_path_buf(),
            error,
        })?;
        self.archive(c, hash, into)?;
        if let Some(text) = &c.written {
            let file = into.join(WRITTEN_PLAYBOOK);
            std::fs::write(&file, text).map_err(|error| AnsibleError::ExportFile {
                what: "write",
                path: file,
                error,
            })?;
        }
        if !into.join(&self.playbook).is_file() {
            return Err(AnsibleError::NoPlaybook {
                checkout: self.dir.clone(),
                commit: c.commit.clone(),
                playbook: self.playbook.clone(),
            });
        }
        if !into.join(&c.inventory_dir).is_dir() {
            return Err(AnsibleError::NoInventoryDir {
                checkout: self.dir.clone(),
                commit: c.commit.clone(),
                dir: c.inventory_dir.clone(),
            });
        }
        Ok(())
    }

    /// `git archive --format=tar <hash>` in the checkout, piped to
    /// `tar -x -f - -C <into>`. What the two wrote to stderr goes to one
    /// unnamed file, and a failure carries its last lines.
    fn archive(&self, c: &Commit, hash: &str, into: &Path) -> Result<(), AnsibleError> {
        let failed = |lines: Vec<String>| AnsibleError::Export {
            checkout: self.dir.clone(),
            commit: c.commit.clone(),
            into: into.to_path_buf(),
            lines,
        };
        let no_stderr = |e: io::Error| failed(vec![format!("no file for their stderr: {e}")]);
        let mut said = tempfile::tempfile().map_err(no_stderr)?;
        let mut git = self.git();
        git.args(["archive", "--format=tar", hash])
            .stdout(Stdio::piped())
            .stderr(said.try_clone().map_err(no_stderr)?);
        let mut git = git.spawn().map_err(|error| AnsibleError::Git {
            dir: self.dir.clone(),
            error,
        })?;
        let pipe = git.stdout.take().expect("git's stdout is piped");
        // The command holds this side of the pipe until it is dropped, at the
        // end of the block: a git whose tar is gone is then not left writing.
        let untar = {
            let mut tar = Command::new("tar");
            tar.args(["-x", "-f", "-", "-C"])
                .arg(into)
                .stdin(Stdio::from(pipe))
                .stdout(Stdio::null());
            match said.try_clone() {
                Ok(err) => tar.stderr(err).status(),
                Err(e) => Err(e),
            }
        };
        let archived = git.wait();
        let mut lines = Vec::new();
        for (what, ended) in [("git archive", archived), ("tar -x (from PATH)", untar)] {
            match ended {
                Ok(status) if status.success() => {}
                Ok(status) => lines.push(format!("{what}: {status}")),
                Err(e) => lines.push(format!("{what}: {e}")),
            }
        }
        if lines.is_empty() {
            return Ok(());
        }
        let mut text = Vec::new();
        if said.rewind().is_ok() {
            let _ = said.read_to_end(&mut text);
        }
        let text = String::from_utf8_lossy(&text);
        let text: Vec<&str> = text.lines().collect();
        lines.extend(
            text[text.len().saturating_sub(FAILED_LINES)..]
                .iter()
                .map(|l| l.to_string()),
        );
        Err(failed(lines))
    }

    /// Runs the playbook on the case's machine from a case: [`Ansible::run_in`]
    /// with the case's directory and the machine's name.
    pub fn run(&self, cx: &Context<'_>, machine: &Machine) -> Result<AnsibleRun, AnsibleError> {
        self.run_in(cx.dir(), &cx.machine_name(), machine)
    }

    /// Runs the playbook on `machine`, named `host` in the inventory, its files
    /// in `case_dir`. In a directory a person gave, the inventory is
    /// `<case_dir>/inventory.yml`. From a commit, `ansible-playbook` starts in
    /// the export, `<case_dir>/ansible-src`, and the inventory is written
    /// inside it; an export that is not there yet is made first, as
    /// [`Ansible::prepare`] makes it, and one that is there is used as it is,
    /// so a second run finds what the first one left.
    pub fn run_in(
        &self,
        case_dir: &Path,
        host: &str,
        machine: &Machine,
    ) -> Result<AnsibleRun, AnsibleError> {
        let (dir, inventory) = match &self.commit {
            None => (self.dir.clone(), case_dir.join("inventory.yml")),
            Some(c) => {
                let export = case_dir.join(EXPORT_DIR);
                if !export.is_dir() {
                    self.prepare(case_dir)?;
                }
                let inventory = export.join(&c.inventory_dir).join(EXPORT_INVENTORY);
                (export, inventory)
            }
        };
        let inventory = absolute(&inventory);
        std::fs::write(&inventory, self::inventory(host, machine)).map_err(|error| {
            AnsibleError::Inventory {
                path: inventory.clone(),
                error,
            }
        })?;
        let (log, file) = claim(case_dir)?;
        let err = file.try_clone().map_err(|error| AnsibleError::Log {
            path: log.clone(),
            error,
        })?;
        let mut cmd = Command::new("ansible-playbook");
        cmd.arg("--inventory")
            .arg(&inventory)
            .arg(&self.playbook)
            .arg("--extra-vars")
            .arg(self.extra_vars.to_string())
            .current_dir(&dir)
            .env("ANSIBLE_ROLES_PATH", absolute(&dir).join("roles"))
            .stdin(Stdio::null())
            .stdout(file)
            .stderr(err);
        let mut child = cmd
            .spawn()
            .map_err(|error| AnsibleError::Start { dir, error })?;
        // the parent's copies of the log close here
        drop(cmd);
        let status = child.wait().map_err(|error| AnsibleError::Wait {
            log: log.clone(),
            error,
        })?;
        let Some(code) = status.code() else {
            return Err(AnsibleError::Signal {
                signal: status.signal().unwrap_or(0),
                log,
            });
        };
        if code != 0 {
            return Err(AnsibleError::Exit {
                playbook: self.playbook.clone(),
                code,
                lines: failed_lines(&log),
                log,
            });
        }
        let changed = recap_changed(&log, host)?;
        Ok(AnsibleRun { log, changed })
    }
}

/// `p` from the working directory when it is relative, since
/// `ansible-playbook` starts in another one.
fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Removes the directory `dir` of a case's directory, when it is there.
fn remove(dir: &Path) -> Result<(), AnsibleError> {
    match std::fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(AnsibleError::ExportFile {
            what: "remove",
            path: dir.to_path_buf(),
            error,
        }),
        _ => Ok(()),
    }
}

/// The first `ansible<N>.log` of `dir` that is not there, made new.
fn claim(dir: &Path) -> Result<(PathBuf, File), AnsibleError> {
    for n in 1.. {
        let log = dir.join(format!("ansible{n}.log"));
        match OpenOptions::new().write(true).create_new(true).open(&log) {
            Ok(f) => return Ok((log, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(AnsibleError::Log { path: log, error }),
        }
    }
    unreachable!("a log number is always free")
}

/// The last lines of the log that start with `fatal` or hold `FAILED`.
fn failed_lines(log: &Path) -> Vec<String> {
    let text = std::fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let hits: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("fatal") || l.contains("FAILED"))
        .collect();
    hits[hits.len().saturating_sub(FAILED_LINES)..]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

/// The result of an `ansible-playbook` run that exited 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnsibleRun {
    log: PathBuf,
    changed: usize,
}

impl AnsibleRun {
    /// `ansible<N>.log`: what it printed on stdout and stderr.
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// The `changed=` of the machine's line in the recap.
    pub fn changed(&self) -> usize {
        self.changed
    }
}

/// Why the Ansible side failed. Each displays as a sentence for a person,
/// naming the file to read.
#[derive(Debug)]
pub enum AnsibleError {
    /// The extra vars are not a JSON object.
    ExtraVars { playbook: String, text: String },
    /// A commit, a play name, a role name or a path that cannot be used.
    Refused {
        what: &'static str,
        value: String,
        rule: &'static str,
    },
    /// The play was given no role.
    NoRoles { play: String },
    /// The checkout is not a directory.
    NoDir { dir: PathBuf },
    /// `git` could not be started for the checkout.
    Git { dir: PathBuf, error: io::Error },
    /// The directory is not a git checkout: the last line git said.
    NotACheckout { dir: PathBuf, said: String },
    /// The checkout does not have the commit.
    NoCommit { checkout: PathBuf, commit: String },
    /// The commit could not be exported: how `git archive` and `tar` ended,
    /// and the last lines of their stderr.
    Export {
        checkout: PathBuf,
        commit: String,
        into: PathBuf,
        lines: Vec<String>,
    },
    /// A directory or a file of the export could not be made or removed.
    ExportFile {
        what: &'static str,
        path: PathBuf,
        error: io::Error,
    },
    /// The export has no file at the playbook's path.
    NoPlaybook {
        checkout: PathBuf,
        commit: String,
        playbook: String,
    },
    /// The export has no directory at the inventory's.
    NoInventoryDir {
        checkout: PathBuf,
        commit: String,
        dir: String,
    },
    /// The inventory could not be written.
    Inventory { path: PathBuf, error: io::Error },
    /// The log could not be made.
    Log { path: PathBuf, error: io::Error },
    /// `ansible-playbook` could not be started.
    Start { dir: PathBuf, error: io::Error },
    /// Waiting for it failed.
    Wait { log: PathBuf, error: io::Error },
    /// It was ended by a signal.
    Signal { signal: i32, log: PathBuf },
    /// It exited non-zero: the log's last `fatal` and `FAILED` lines.
    Exit {
        playbook: String,
        code: i32,
        log: PathBuf,
        lines: Vec<String>,
    },
    /// The log could not be read.
    Read { log: PathBuf, error: io::Error },
    /// The log has no `PLAY RECAP`.
    NoRecap { log: PathBuf },
    /// The recap has no line for the host.
    NoHost { log: PathBuf, host: String },
    /// The host's recap line has no `changed=<n>`.
    NoChanged {
        log: PathBuf,
        host: String,
        line: String,
    },
}

impl fmt::Display for AnsibleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnsibleError::ExtraVars { playbook, text } => write!(
                f,
                "the extra vars of {playbook} are not a JSON object: {text}"
            ),
            AnsibleError::Refused { what, value, rule } => {
                write!(f, "the {what} {value:?} is refused: {rule}")
            }
            AnsibleError::NoRoles { play } => write!(f, "the play {play:?} has no role"),
            AnsibleError::NoDir { dir } => {
                write!(f, "no Ansible directory at {}", dir.display())
            }
            AnsibleError::Git { dir, error } => write!(
                f,
                "cannot start git (from PATH) for {}: {error}",
                dir.display()
            ),
            AnsibleError::NotACheckout { dir, said } => write!(
                f,
                "the Ansible directory {} is not a git checkout; git said: {said}",
                dir.display()
            ),
            AnsibleError::NoCommit { checkout, commit } => write!(
                f,
                "the Ansible checkout {} does not have the commit {commit} (nothing is fetched)",
                checkout.display()
            ),
            AnsibleError::Export {
                checkout,
                commit,
                into,
                lines,
            } => {
                write!(
                    f,
                    "cannot export the commit {commit} of {} into {}:",
                    checkout.display(),
                    into.display()
                )?;
                for l in lines {
                    write!(f, "\n  {l}")?;
                }
                Ok(())
            }
            AnsibleError::ExportFile { what, path, error } => {
                write!(f, "cannot {what} {}: {error}", path.display())
            }
            AnsibleError::NoPlaybook {
                checkout,
                commit,
                playbook,
            } => write!(
                f,
                "the commit {commit} of {} has no playbook {playbook}",
                checkout.display()
            ),
            AnsibleError::NoInventoryDir {
                checkout,
                commit,
                dir,
            } => write!(
                f,
                "the commit {commit} of {} has no directory {dir}, where the inventory would be written",
                checkout.display()
            ),
            AnsibleError::Inventory { path, error } => {
                write!(f, "cannot write the inventory {}: {error}", path.display())
            }
            AnsibleError::Log { path, error } => {
                write!(f, "cannot create {}: {error}", path.display())
            }
            AnsibleError::Start { dir, error } => write!(
                f,
                "cannot start ansible-playbook (from PATH) in {}: {error}",
                dir.display()
            ),
            AnsibleError::Wait { log, error } => write!(
                f,
                "waiting for ansible-playbook (its log is {}): {error}",
                log.display()
            ),
            AnsibleError::Signal { signal, log } => write!(
                f,
                "ansible-playbook was ended by signal {signal}; its log is {}",
                log.display()
            ),
            AnsibleError::Exit {
                playbook,
                code,
                log,
                lines,
            } => {
                write!(
                    f,
                    "ansible-playbook {playbook} exited {code}; its log is {}",
                    log.display()
                )?;
                if !lines.is_empty() {
                    f.write_str(":")?;
                }
                for l in lines {
                    write!(f, "\n  {l}")?;
                }
                Ok(())
            }
            AnsibleError::Read { log, error } => {
                write!(f, "cannot read {}: {error}", log.display())
            }
            AnsibleError::NoRecap { log } => write!(f, "{} has no PLAY RECAP", log.display()),
            AnsibleError::NoHost { log, host } => write!(
                f,
                "{}: the PLAY RECAP has no line for {host}",
                log.display()
            ),
            AnsibleError::NoChanged { log, host, line } => write!(
                f,
                "{}: the PLAY RECAP line for {host} has no changed=<n>: {line:?}",
                log.display()
            ),
        }
    }
}

impl std::error::Error for AnsibleError {}
