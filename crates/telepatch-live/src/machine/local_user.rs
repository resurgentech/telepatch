//! The case `machine_local_user`: `as_user` in a run with `--local`, on a
//! machine that has a real second user. No run goes from the runner to the
//! machine: the site binary is put on the machine and started there, and the
//! case only sets up, starts it and reads files back.
//!
//! The setup, as root: the account [`USER`] with a home and `/bin/bash`, the
//! account [`NOLOGIN_USER`] with a home and `/usr/sbin/nologin`, and the site
//! binary at [`BINARY`]. `list` is the first thing the binary is asked, so
//! a binary that does not start on the machine fails the case there. Then
//! three runs, each started whatever the one before did:
//!
//! - A. `sudo -n <binary> run local_user --local`: the caller is root.
//! - B. The same with no sudo: the caller is the machine's login user, who
//!   has sudo without a password.
//! - C. `<binary> run local_user_nologin --local`, as the login user.
//!
//! Before A and before B the two files the playbook writes are removed.
//! After each of the two the run exited 0, its host ended changed, both ops
//! changed and no other, and a listing read as root says `~user/marker`
//! holds the user's name, which is what `id -un` printed in the user's own
//! shell, `~user/file-marker` holds what the file op wrote, and both files
//! are the user's. Run C exits non-zero, its host ends blocked with the
//! transport's sentence, `sudo -n -iu <user> bash refused on this machine
//! (..)`, no op changed, and neither file is in that user's home.
//!
//! Each run writes its log on the machine, in `/tmp`, where root and the
//! login user can each make a file. What the run printed comes back on ssh's
//! stdout and is kept as `run<X>.out` in the case's directory. The log is
//! read back as root into `run<X>.jsonl` beside it, and the run is read with
//! `SiteRun::read`. A check reads the run's events and its closing object,
//! and none reads what a run printed. The host's name is the one the closing
//! object gives: a run with `--local` has one host, the machine itself.

use std::path::{Path, PathBuf};
use std::process::Output;

use telepatch::event::HostState;
use telepatch_harness::{Case, CaseError, CaseResult, Closing, Context, Machine, Site, SiteRun};
use telepatch_live::site::local_user::{NAME, NOLOGIN_NAME, NOLOGIN_USER, USER};

use super::{
    Checked, Checks, ShError, case, changed_ops, check_changed, check_changed_ops, expect, files,
    sh,
};

/// Where the site binary is put on the machine.
const BINARY: &str = "/usr/local/bin/live-site";
/// The directory on the machine each run writes its log in. Run A makes its
/// file as root, runs B and C as the login user, and each file is new.
const LOG_DIR: &str = "/tmp";

/// The two ops of both playbooks, by the description of their headers.
const FILE_OP: &str = "file ~/file-marker content";
const SH_OP: &str = "sh id -un > \"$HOME/marker\"";

/// The file in the user's home the shell line writes `id -un` to.
const MARKER: &str = "marker";
/// The file in the user's home the file op writes.
const FILE_MARKER: &str = "file-marker";
/// What the file op writes, without the newline that ends it.
const WRITTEN: &str = "written by the file op";

/// The keys of a listing's four lines, in their order: what `~user/marker`
/// holds and who owns it, then the same of `~user/file-marker`.
const LISTED: [&str; 4] = ["marker", "markerowner", "file", "fileowner"];

/// ssh's own exit code: it could not connect, or the connection was cut.
const SSH_FAILED: i32 = 255;
/// How many lines of a failed root script's stderr its error carries.
const TAIL_LINES: usize = 10;

/// One run of the site binary on the machine itself.
struct LocalRun {
    /// The name of its files in the case's directory, and of its log on
    /// the machine.
    name: &'static str,
    /// What its checks are printed under.
    stage: &'static str,
    /// Whether it starts under `sudo -n`, so that the caller is root.
    sudo: bool,
    playbook: &'static str,
}

const RUN_A: LocalRun = LocalRun {
    name: "runA",
    stage: "run A, as root",
    sudo: true,
    playbook: NAME,
};
const RUN_B: LocalRun = LocalRun {
    name: "runB",
    stage: "run B, as the login user",
    sudo: false,
    playbook: NAME,
};
const RUN_C: LocalRun = LocalRun {
    name: "runC",
    stage: "run C, the nologin user",
    sudo: false,
    playbook: NOLOGIN_NAME,
};

pub fn cases() -> Vec<Case> {
    vec![case("local_user", local_user)]
}

fn local_user(cx: &mut Context<'_>, machine: &Machine, site: &Site) -> CaseResult {
    let dir = cx.dir().to_path_buf();
    as_root(machine, "the setup of the two accounts", &setup_script())?;
    machine.put(site.binary(), BINARY, 0o755)?;
    cx.say(&format!(
        "setup: {} is on the machine at {BINARY}",
        site.binary().display()
    ));
    let mut checks = Checks::new("setup");
    checks.add(
        cx,
        expect(
            machine,
            "the two accounts, each with its home and its shell",
            &accounts(),
            &accounts_cmd(),
        ),
    );
    checks.add(cx, check_starts(sh(machine, &format!("{BINARY} list"))));
    checks.end()?;

    every(vec![
        user_run(cx, machine, &dir, &RUN_A),
        user_run(cx, machine, &dir, &RUN_B),
        nologin_run(cx, machine, &dir, &RUN_C),
    ])
}

/// Run A or run B: the two files are removed, the playbook runs, and the
/// run and a listing of the user's home are held to what it must have done.
fn user_run(cx: &mut Context<'_>, machine: &Machine, dir: &Path, run: &LocalRun) -> CaseResult {
    cx.say(&run.announce(dir));
    let (ran, listing, kept) =
        ran_and_listed(machine, dir, run).map_err(|e| format!("{}: {e}", run.stage))?;
    let mut checks = Checks::new(run.stage);
    checks.add(cx, check_changed_local(&ran));
    checks.add(cx, check_changed_ops(&ran, &[FILE_OP, SH_OP]));
    for check in check_markers(&listing, USER, &kept) {
        checks.add(cx, check);
    }
    checks.end()
}

/// What [`user_run`] checks: the run, and the listing of the user's home
/// after it with the file in the case's directory that keeps it.
fn ran_and_listed(
    machine: &Machine,
    dir: &Path,
    run: &LocalRun,
) -> Result<(SiteRun, String, PathBuf), CaseError> {
    sh(machine, &remove_cmd(USER))?;
    let ran = run.start(machine, dir)?;
    let listing = as_root(
        machine,
        &format!("the listing of ~{USER}"),
        &listing_script(USER),
    )?;
    let kept = dir.join(format!("{}.listing", run.name));
    std::fs::write(&kept, &listing).map_err(|e| format!("cannot write {}: {e}", kept.display()))?;
    Ok((ran, listing, kept))
}

/// Run C: the playbook that names the nologin user is refused, and nothing
/// of it is in that user's home.
fn nologin_run(cx: &mut Context<'_>, machine: &Machine, dir: &Path, run: &LocalRun) -> CaseResult {
    cx.say(&run.announce(dir));
    let ran = run
        .start(machine, dir)
        .map_err(|e| format!("{}: {e}", run.stage))?;
    let mut checks = Checks::new(run.stage);
    checks.add(cx, check_refused(&ran, NOLOGIN_USER));
    checks.add(cx, check_no_op_changed(&ran));
    checks.add(
        cx,
        expect(
            machine,
            &format!("~{NOLOGIN_USER}/{MARKER} and ~{NOLOGIN_USER}/{FILE_MARKER}"),
            "absent",
            &absent_cmd(NOLOGIN_USER),
        ),
    );
    checks.end()
}

/// The case's result from its stages': passed when each did, and otherwise
/// the sentence of every stage that failed, a stage to a line or more.
fn every(stages: Vec<CaseResult>) -> CaseResult {
    let failed: Vec<String> = stages
        .into_iter()
        .filter_map(Result::err)
        .map(|e| e.to_string())
        .collect();
    if failed.is_empty() {
        return Ok(());
    }
    Err(failed.join("\n").into())
}

/// The home directory the setup gives `user`.
fn home(user: &str) -> String {
    format!("/home/{user}")
}

/// The setup's script, for a root shell: [`USER`] with a home and bash as
/// its login shell, [`NOLOGIN_USER`] with a home and a shell that refuses.
/// An account that is there is left as it is.
fn setup_script() -> String {
    format!(
        "set -e\n\
         id {USER} >/dev/null 2>&1 || useradd -m -s /bin/bash {USER}\n\
         id {NOLOGIN_USER} >/dev/null 2>&1 || useradd -m -s /usr/sbin/nologin {NOLOGIN_USER}\n"
    )
}

/// Prints the two accounts on one line, each as `name:home:shell`.
fn accounts_cmd() -> String {
    format!("getent passwd {USER} {NOLOGIN_USER} | cut -d: -f1,6,7 | tr '\\n' ' '")
}

/// What [`accounts_cmd`] prints after the setup, without the space that
/// ends it.
fn accounts() -> String {
    format!(
        "{USER}:{}:/bin/bash {NOLOGIN_USER}:{}:/usr/sbin/nologin",
        home(USER),
        home(NOLOGIN_USER)
    )
}

/// Removes the two files a run writes in `user`'s home, as root.
fn remove_cmd(user: &str) -> String {
    let home = home(user);
    format!("sudo -n rm -f {home}/{MARKER} {home}/{FILE_MARKER}")
}

/// The script, for a root shell, that lists what a run left in `user`'s
/// home: the four lines of [`LISTED`], each `key=value`. A file that is not
/// there gives an empty value.
fn listing_script(user: &str) -> String {
    let home = home(user);
    format!(
        "printf 'marker=%s\\n' \"$(cat {home}/{MARKER} 2>/dev/null)\"\n\
         printf 'markerowner=%s\\n' \"$(stat -c %U {home}/{MARKER} 2>/dev/null)\"\n\
         printf 'file=%s\\n' \"$(cat {home}/{FILE_MARKER} 2>/dev/null)\"\n\
         printf 'fileowner=%s\\n' \"$(stat -c %U {home}/{FILE_MARKER} 2>/dev/null)\"\n"
    )
}

/// Prints `absent` when neither file a run writes is in `user`'s home, read
/// as root; a file that is there is printed by its path, before the word.
fn absent_cmd(user: &str) -> String {
    let home = home(user);
    format!("sudo -n sh -c 'ls -d {home}/{MARKER} {home}/{FILE_MARKER} 2>/dev/null || echo absent'")
}

impl LocalRun {
    /// The run's log on the machine.
    fn log(&self) -> String {
        format!("{LOG_DIR}/local-user-{}.jsonl", self.name)
    }

    /// What starts the run on the machine. What it writes to stderr comes
    /// back with its stdout, in the order it was written.
    fn cmd(&self) -> String {
        let sudo = if self.sudo { "sudo -n " } else { "" };
        format!(
            "{sudo}{BINARY} run {} --local --log {} 2>&1",
            self.playbook,
            self.log()
        )
    }

    /// Prints the run's log, read as root: run A's file is root's.
    fn log_cmd(&self) -> String {
        format!("sudo -n cat {}", self.log())
    }

    /// The line the case prints before the run starts.
    fn announce(&self, dir: &Path) -> String {
        format!(
            "{}: `{}` on the machine; {name}.jsonl and {name}.out in {}",
            self.stage,
            self.cmd(),
            dir.display(),
            name = self.name
        )
    }

    /// Starts the run on the machine, once, and reads it back
    /// ([`keep_run`]) with its two files in `dir`.
    fn start(&self, machine: &Machine, dir: &Path) -> Result<SiteRun, CaseError> {
        let cmd = self.cmd();
        let out = machine.run(&cmd)?;
        let run = keep_run(dir, self.name, &cmd, &out, || sh(machine, &self.log_cmd()))?;
        Ok(run)
    }
}

/// Runs `script` on the machine as root, with `Machine::run_script`, and
/// gives what it printed. `what` names the script in an error.
fn as_root(machine: &Machine, what: &str, script: &str) -> Result<String, CaseError> {
    let out = machine.run_script(script.as_bytes(), &[])?;
    Ok(script_stdout(what, machine.dest(), &out)?)
}

/// The stdout of a script that ran as root on the machine `dest`. A status
/// that is not success is an error that says `what` the script was, and
/// carries the status and the end of stderr.
fn script_stdout(what: &str, dest: &str, out: &Output) -> Result<String, String> {
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = stderr.lines().collect();
    let tail = &lines[lines.len().saturating_sub(TAIL_LINES)..];
    let mut e = format!("{what}, as root on {dest}, failed ({})", out.status);
    if tail.is_empty() {
        e.push_str("; it wrote nothing to stderr");
    } else {
        e.push_str("; the end of its stderr:");
        for l in tail {
            e.push_str("\n  ");
            e.push_str(l);
        }
    }
    Err(e)
}

/// Keeps a run the machine made and reads it back. `out` is what ssh gave
/// for `cmd`, the command that started the run: its stdout, then ssh's own
/// stderr, become `<name>.out` in `dir`. `log` reads the run's log from the
/// machine, and its lines become `<name>.jsonl` beside it. The run is then
/// read with `SiteRun::read`, which holds the closing object's exit code to
/// the one ssh gave.
///
/// A non-zero exit is a run, not an error. An ssh that gave no exit code of
/// the run (its own 255, or a signal) is an error, and `log` is not asked;
/// so is a log that cannot be read back. Each error names the file that
/// holds what was printed.
fn keep_run(
    dir: &Path,
    name: &str,
    cmd: &str,
    out: &Output,
    log: impl FnOnce() -> Result<String, ShError>,
) -> Result<SiteRun, String> {
    let printed = dir.join(format!("{name}.out"));
    let mut text = out.stdout.clone();
    text.extend_from_slice(&out.stderr);
    std::fs::write(&printed, &text)
        .map_err(|e| format!("cannot write {}: {e}", printed.display()))?;
    let exit = match out.status.code() {
        Some(code) if code != SSH_FAILED => code,
        _ => {
            return Err(format!(
                "ssh gave no exit code of `{cmd}` ({}): it could not connect, or it was cut; what it printed is in {}",
                out.status,
                printed.display()
            ));
        }
    };
    let lines = log().map_err(|e| {
        format!(
            "`{cmd}` exited {exit} and its log could not be read back: {e}\n  what the run printed is in {}",
            printed.display()
        )
    })?;
    let kept = dir.join(format!("{name}.jsonl"));
    std::fs::write(&kept, lines + "\n")
        .map_err(|e| format!("cannot write {}: {e}", kept.display()))?;
    SiteRun::read(kept, &printed, exit)
        .map_err(|e| format!("{e}; what the run printed is in {}", printed.display()))
}

/// The name of the one host of an apply, from its closing object. A run
/// with `--local` has one host, the machine it runs on, and the engine
/// names it.
fn the_host(run: &SiteRun) -> Result<String, String> {
    let found = match run.closing() {
        Closing::Run { hosts } => match hosts.as_slice() {
            [host] => return Ok(host.name.clone()),
            _ => {
                let names: Vec<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
                format!("the hosts {names:?}")
            }
        },
        Closing::Check { .. } => "the closing object of a check".to_string(),
    };
    Err(format!(
        "wanted one host in the closing object of an apply, the machine itself; found {found}; {}",
        files(run)
    ))
}

/// The site binary starts on the machine: `listed` is what `<binary> list`
/// gave there, and it names both playbooks, each on a line of its own.
fn check_starts(listed: Result<String, ShError>) -> Checked {
    match listed {
        Ok(text)
            if [NAME, NOLOGIN_NAME]
                .iter()
                .all(|n| text.lines().any(|l| l == *n)) =>
        {
            Ok(format!(
                "{BINARY} starts on the machine and lists {NAME} and {NOLOGIN_NAME}"
            ))
        }
        Ok(text) => Err(format!(
            "wanted `{BINARY} list` on the machine to print the playbooks {NAME} and {NOLOGIN_NAME}; found {text:?}"
        )),
        Err(e) => Err(format!(
            "the site binary does not start on the machine: {e}"
        )),
    }
}

/// The run exited 0 and its one host, the machine itself, ended `changed`.
fn check_changed_local(run: &SiteRun) -> Checked {
    let host = the_host(run)?;
    check_changed(run, &host)
}

/// The four values of a listing, in the order of [`LISTED`]; none when the
/// text is not those four lines and no other.
fn listed(listing: &str) -> Option<[&str; 4]> {
    let lines: Vec<&str> = listing.lines().collect();
    if lines.len() != LISTED.len() {
        return None;
    }
    let mut values = [""; 4];
    for ((value, line), key) in values.iter_mut().zip(&lines).zip(LISTED) {
        *value = line.strip_prefix(key)?.strip_prefix('=')?;
    }
    Some(values)
}

/// What a run left in `user`'s home, from the `listing` read as root after
/// it (kept in the file `kept`). Four checks: `~user/marker` holds the
/// user's name, which is what `id -un` printed in the shell the op ran in,
/// so that shell was the user's own and not root's; the file is the user's;
/// `~user/file-marker` holds what the file op wrote; and it is the user's.
/// A listing that is not the four lines is one failed check.
fn check_markers(listing: &str, user: &str, kept: &Path) -> Vec<Checked> {
    let Some([marker, marker_owner, file, file_owner]) = listed(listing) else {
        return vec![Err(format!(
            "wanted the listing of ~{user} to be the four lines {}; found {listing:?}; it is kept in {}",
            LISTED.map(|k| format!("{k}=..")).join(", "),
            kept.display()
        ))];
    };
    let held = |wanted: String, want: &str, found: &str, holds: String| -> Checked {
        if found == want {
            return Ok(holds);
        }
        Err(format!(
            "wanted {wanted} {want:?}; found {found:?}; the listing is kept in {}",
            kept.display()
        ))
    };
    let (marker_path, file_path) = (
        format!("~{user}/{MARKER}"),
        format!("~{user}/{FILE_MARKER}"),
    );
    vec![
        held(
            format!("{marker_path} to hold what id -un prints in the user's own shell,"),
            user,
            marker,
            format!("{marker_path} holds {user:?}, what id -un printed in the op's shell"),
        ),
        held(
            format!("the owner of {marker_path} to be"),
            user,
            marker_owner,
            format!("{marker_path} is owned by {user}"),
        ),
        held(
            format!("{file_path} to hold what the file op wrote,"),
            WRITTEN,
            file,
            format!("{file_path} holds what the file op wrote"),
        ),
        held(
            format!("the owner of {file_path} to be"),
            user,
            file_owner,
            format!("{file_path} is owned by {user}"),
        ),
    ]
}

/// The sentence the local transport gives for a login shell of `user` that
/// sudo did not open.
fn refusal(user: &str) -> String {
    format!(
        "sudo -n -iu {user} bash refused on this machine (no sudo rights for {user}, or a login shell that refuses, such as nologin)"
    )
}

/// The run was refused for `user`: it exited non-zero, and its one host
/// ended `blocked` with the transport's sentence ([`refusal`]) in the
/// detail the closing object carries.
fn check_refused(run: &SiteRun, user: &str) -> Checked {
    let want = refusal(user);
    let found = match run.closing() {
        Closing::Run { hosts } => match hosts.as_slice() {
            [host] => {
                if run.exit() != 0
                    && host.status == HostState::Blocked
                    && host.detail.contains(&want)
                {
                    return Ok(format!(
                        "exit {}, the host ended blocked with {:?}",
                        run.exit(),
                        host.detail
                    ));
                }
                format!(
                    "the host {} with the detail {:?}",
                    host.status.label(),
                    host.detail
                )
            }
            _ => format!("{} hosts in the closing object", hosts.len()),
        },
        Closing::Check { .. } => "the closing object of a check".to_string(),
    };
    Err(format!(
        "wanted a non-zero exit and the host blocked with {want:?} in its detail; found exit {}, {found}; {}",
        run.exit(),
        files(run)
    ))
}

/// No op of the run changed anything: no op's own result says so, and the
/// closing object counts none.
fn check_no_op_changed(run: &SiteRun) -> Checked {
    let changed = changed_ops(run);
    if changed.is_empty() && run.changed() == 0 {
        return Ok("no op changed anything".to_string());
    }
    Err(format!(
        "wanted no op to change anything; found the ops that changed {changed:?}, and {} changed in the closing object; {}",
        run.changed(),
        files(run)
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;
    use std::rc::Rc;

    use telepatch::Playbook;
    use telepatch::event::{Event, RunHost};
    use telepatch::facts::os::Os;
    use telepatch::report::Outcome;
    use telepatch::testing::{FixtureHost, plan_events, plan_for};
    use telepatch_live::site::Vars;
    use telepatch_live::site::local_user::{nologin_playbook, playbook};

    use super::super::fake::{self, HOST};
    use super::*;

    /// The distro of the machine a case gets.
    const DISTRO: &str = "ubuntu2404";
    /// What the engine names the host of a run with `--local`.
    const LOCAL: &str = "local";

    /// The ops of the plan of `pb` for Ubuntu 24.04, each with the id and
    /// the description a run's `op_start` gives it.
    fn planned(pb: &Playbook<Vars>) -> Vec<(usize, String)> {
        let os = Os::fixture(DISTRO).unwrap();
        let host = FixtureHost::new(DISTRO, os, Rc::new(Vars::default()));
        plan_events(pb, &host)
            .into_iter()
            .filter_map(|e| match e {
                Event::PlanOp { id, desc, .. } => Some((id, desc)),
                _ => None,
            })
            .collect()
    }

    /// A run of the two ops of the plan: the file op ended `file` and the
    /// shell line `sh`.
    fn a_run(file: Outcome, sh: Outcome) -> fake::Fake {
        let mut run = fake::run();
        for (id, desc) in planned(&playbook()) {
            let outcome = match desc.as_str() {
                FILE_OP => file,
                SH_OP => sh,
                other => panic!("an op the checks do not name: {other}"),
            };
            run = run.op(id, &desc, outcome);
        }
        run
    }

    /// The closing object's host of a run that ran no op to its end: it
    /// ended `status` with `detail`.
    fn ended(status: HostState, detail: &str) -> RunHost {
        RunHost {
            name: HOST.into(),
            status,
            ok: 0,
            changed: 0,
            failed: 0,
            not_run: 2,
            detail: detail.into(),
        }
    }

    /// What ssh gave: an exit code and its two streams.
    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// The events of a run with `--local` whose host ended `status` with
    /// `detail`, the closing object last.
    fn local_events(exit: i32, status: HostState, detail: &str) -> Vec<Event> {
        let host = RunHost {
            name: LOCAL.into(),
            ..ended(status, detail)
        };
        vec![
            Event::HostOpen { host: LOCAL.into() },
            Event::HostStatus {
                host: LOCAL.into(),
                status,
                detail: detail.into(),
            },
            Event::Run {
                exit,
                hosts: vec![host],
            },
        ]
    }

    /// The text of a log that holds `events`, as it comes back from the
    /// machine: no newline after the last line.
    fn log_of(events: &[Event]) -> String {
        let lines: Vec<String> = events.iter().map(Event::line).collect();
        lines.join("\n")
    }

    /// A run whose log holds `events`, read back as a run on the machine
    /// is, and the directory that holds its two files.
    fn read_back(events: &[Event], exit: i32) -> (tempfile::TempDir, SiteRun) {
        let d = tempfile::tempdir().unwrap();
        let out = output(exit, "", "");
        let run = keep_run(d.path(), "runA", "a command", &out, || Ok(log_of(events))).unwrap();
        (d, run)
    }

    /// Base64 of `bytes`, padded: how a file op's script carries its body.
    fn base64(bytes: &[u8]) -> String {
        const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let bits = chunk.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b));
            let bits = bits << (8 * (3 - chunk.len()));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(char::from(ABC[(bits >> (18 - 6 * i)) as usize & 63]));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// A good listing of `~tpuser`.
    const LISTING: &str =
        "marker=tpuser\nmarkerowner=tpuser\nfile=written by the file op\nfileowner=tpuser\n";

    #[test]
    fn the_two_ops_the_checks_name_are_the_whole_plan_of_both_playbooks() {
        for pb in [playbook(), nologin_playbook()] {
            let descs: Vec<String> = planned(&pb).into_iter().map(|(_, d)| d).collect();
            assert_eq!(descs, [FILE_OP, SH_OP], "{}", pb.name);
        }
    }

    #[test]
    fn the_plan_writes_in_the_users_own_shell_the_two_files_the_listing_reads() {
        assert_eq!(base64(b"probe=1\n"), "cHJvYmU9MQo=");
        assert_eq!(base64(b"a"), "YQ==");
        for (pb, user) in [(playbook(), USER), (nologin_playbook(), NOLOGIN_USER)] {
            let plan = plan_for(DISTRO, &pb, Vars::default());
            for want in [
                format!("file as login:{user} "),
                format!("sh as login:{user} "),
                format!("tp_p=~/'{FILE_MARKER}'"),
                format!("tp_b='{}'", base64(format!("{WRITTEN}\n").as_bytes())),
                format!("id -un > \"$HOME/{MARKER}\""),
            ] {
                assert!(
                    plan.contains(&want),
                    "the plan of {} lacks {want:?}:\n{plan}",
                    pb.name
                );
            }
        }
    }

    #[test]
    fn the_setup_makes_a_user_with_bash_and_one_with_nologin_and_one_line_reads_both_back() {
        assert_eq!(
            setup_script(),
            "set -e\n\
             id tpuser >/dev/null 2>&1 || useradd -m -s /bin/bash tpuser\n\
             id tpnologin >/dev/null 2>&1 || useradd -m -s /usr/sbin/nologin tpnologin\n"
        );
        assert_eq!(
            accounts_cmd(),
            "getent passwd tpuser tpnologin | cut -d: -f1,6,7 | tr '\\n' ' '"
        );
        assert_eq!(
            accounts(),
            "tpuser:/home/tpuser:/bin/bash tpnologin:/home/tpnologin:/usr/sbin/nologin"
        );
    }

    #[test]
    fn run_a_is_under_sudo_and_runs_b_and_c_are_the_login_users_each_with_a_log_of_its_own() {
        assert_eq!(BINARY, "/usr/local/bin/live-site");
        assert_eq!(
            RUN_A.cmd(),
            "sudo -n /usr/local/bin/live-site run local_user --local --log /tmp/local-user-runA.jsonl 2>&1"
        );
        assert_eq!(
            RUN_B.cmd(),
            "/usr/local/bin/live-site run local_user --local --log /tmp/local-user-runB.jsonl 2>&1"
        );
        assert_eq!(
            RUN_C.cmd(),
            "/usr/local/bin/live-site run local_user_nologin --local --log /tmp/local-user-runC.jsonl 2>&1"
        );
        // run A's log is root's file, so every log is read back as root
        assert_eq!(RUN_A.log_cmd(), "sudo -n cat /tmp/local-user-runA.jsonl");
        assert_eq!(RUN_C.log_cmd(), "sudo -n cat /tmp/local-user-runC.jsonl");
        assert_eq!(
            RUN_B.announce(Path::new("/case")),
            "run B, as the login user: `/usr/local/bin/live-site run local_user --local --log /tmp/local-user-runB.jsonl 2>&1` on the machine; runB.jsonl and runB.out in /case"
        );
    }

    #[test]
    fn the_two_files_are_removed_listed_and_looked_for_as_root_in_the_users_home() {
        assert_eq!(
            remove_cmd(USER),
            "sudo -n rm -f /home/tpuser/marker /home/tpuser/file-marker"
        );
        assert_eq!(
            listing_script(USER),
            "printf 'marker=%s\\n' \"$(cat /home/tpuser/marker 2>/dev/null)\"\n\
             printf 'markerowner=%s\\n' \"$(stat -c %U /home/tpuser/marker 2>/dev/null)\"\n\
             printf 'file=%s\\n' \"$(cat /home/tpuser/file-marker 2>/dev/null)\"\n\
             printf 'fileowner=%s\\n' \"$(stat -c %U /home/tpuser/file-marker 2>/dev/null)\"\n"
        );
        // each line of the script prints one key of the listing, in order
        let keys: Vec<String> = listing_script(USER)
            .lines()
            .map(|l| l.split(['\'', '=']).nth(1).unwrap().to_string())
            .collect();
        assert_eq!(keys, LISTED);
        assert_eq!(
            absent_cmd(NOLOGIN_USER),
            "sudo -n sh -c 'ls -d /home/tpnologin/marker /home/tpnologin/file-marker 2>/dev/null || echo absent'"
        );
    }

    #[test]
    fn a_root_script_gives_its_stdout_whole_and_a_failed_one_is_an_error_with_the_end_of_stderr() {
        assert_eq!(
            script_stdout("the listing", HOST, &output(0, LISTING, "a warning\n")).unwrap(),
            LISTING
        );
        let stderr: String = (1..=12).map(|n| format!("line {n}\n")).collect();
        let tail: String = (3..=12).map(|n| format!("\n  line {n}")).collect();
        assert_eq!(
            script_stdout("the setup", HOST, &output(9, "half\n", &stderr)).unwrap_err(),
            format!(
                "the setup, as root on {HOST}, failed (exit status: 9); the end of its stderr:{tail}"
            )
        );
        assert_eq!(
            script_stdout("the setup", HOST, &output(1, "", "")).unwrap_err(),
            format!(
                "the setup, as root on {HOST}, failed (exit status: 1); it wrote nothing to stderr"
            )
        );
    }

    #[test]
    fn a_run_on_the_machine_is_kept_in_the_cases_directory_and_read_from_the_log_brought_back() {
        let d = tempfile::tempdir().unwrap();
        let printed = "== local [(no role)] #0 file ~/file-marker content ==\n-> changed\n";
        let events = local_events(0, HostState::Changed, "");
        let out = output(0, printed, "");
        let run = keep_run(d.path(), "runA", &RUN_A.cmd(), &out, || Ok(log_of(&events))).unwrap();
        assert_eq!(run.exit(), 0);
        assert_eq!(run.out(), d.path().join("runA.out"));
        assert_eq!(run.log(), d.path().join("runA.jsonl"));
        assert_eq!(std::fs::read_to_string(run.out()).unwrap(), printed);
        assert_eq!(
            std::fs::read_to_string(run.log()).unwrap(),
            log_of(&events) + "\n"
        );
        assert_eq!(run.events(), &events[..2]);
        assert_eq!(run.host_status(LOCAL), Some(HostState::Changed));
        // a run that was refused is a run, and what ssh itself wrote to
        // stderr is kept after what the run printed
        let detail = refusal(NOLOGIN_USER);
        let events = local_events(1, HostState::Blocked, &detail);
        let out = output(1, "HOST   STATUS\n", "Connection to 192.0.2.10 closed.\n");
        let run = keep_run(d.path(), "runC", &RUN_C.cmd(), &out, || Ok(log_of(&events))).unwrap();
        assert_eq!(run.exit(), 1);
        assert_eq!(run.host_status(LOCAL), Some(HostState::Blocked));
        assert_eq!(
            std::fs::read_to_string(d.path().join("runC.out")).unwrap(),
            "HOST   STATUS\nConnection to 192.0.2.10 closed.\n"
        );
        // the first run's files are still there
        assert!(d.path().join("runA.jsonl").is_file());
    }

    #[test]
    fn a_run_ssh_gave_no_exit_code_of_is_an_error_and_its_log_is_not_asked_for() {
        let d = tempfile::tempdir().unwrap();
        let printed = d.path().join("runB.out");
        let refused = "ssh: connect to host 192.0.2.10 port 22: Connection refused\n";
        let e = keep_run(
            d.path(),
            "runB",
            "live-site run",
            &output(255, "", refused),
            || panic!("the log of a run that may not have started is not read"),
        )
        .unwrap_err();
        assert_eq!(
            e,
            format!(
                "ssh gave no exit code of `live-site run` (exit status: 255): it could not connect, or it was cut; what it printed is in {}",
                printed.display()
            )
        );
        assert_eq!(std::fs::read_to_string(&printed).unwrap(), refused);
        assert!(!d.path().join("runB.jsonl").exists());
        // an ssh that a signal ended
        let killed = Output {
            status: ExitStatus::from_raw(9),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        let e = keep_run(d.path(), "runB", "live-site run", &killed, || {
            panic!("the log of a run that was cut is not read")
        })
        .unwrap_err();
        assert!(
            e.starts_with("ssh gave no exit code of `live-site run` (signal: 9"),
            "{e}"
        );
    }

    #[test]
    fn a_log_that_cannot_be_read_back_or_disagrees_with_the_exit_is_an_error_that_names_the_output()
    {
        let d = tempfile::tempdir().unwrap();
        let printed = d.path().join("runA.out");
        // the binary ended before it opened its log: a usage error, say
        let no_log = || {
            Err(ShError::Failed {
                dest: HOST.to_string(),
                cmd: RUN_A.log_cmd(),
                status: ExitStatus::from_raw(1 << 8),
                tail: "cat: /tmp/local-user-runA.jsonl: No such file or directory".to_string(),
                tries: 1,
            })
        };
        let out = output(2, "error: unexpected argument\n", "");
        let e = keep_run(d.path(), "runA", "live-site run", &out, no_log).unwrap_err();
        assert_eq!(
            e,
            format!(
                "`live-site run` exited 2 and its log could not be read back: `sudo -n cat /tmp/local-user-runA.jsonl` on {HOST} failed (exit status: 1); the end of its stderr:\n  cat: /tmp/local-user-runA.jsonl: No such file or directory\n  what the run printed is in {}",
                printed.display()
            )
        );
        assert_eq!(
            std::fs::read_to_string(&printed).unwrap(),
            "error: unexpected argument\n"
        );
        // the log's closing object says another exit code than ssh gave
        let events = local_events(0, HostState::Changed, "");
        let e = keep_run(
            d.path(),
            "runA",
            "live-site run",
            &output(1, "", ""),
            || Ok(log_of(&events)),
        )
        .unwrap_err();
        assert_eq!(
            e,
            format!(
                "{}: the closing object says exit 0, but the process exited 1; what the run printed is in {}",
                d.path().join("runA.jsonl").display(),
                printed.display()
            )
        );
        // a log with no closing object: the run was cut
        let e = keep_run(
            d.path(),
            "runA",
            "live-site run",
            &output(1, "", ""),
            || Ok(log_of(&events[..1])),
        )
        .unwrap_err();
        assert!(e.contains("not the closing run or check object"), "{e}");
        assert!(
            e.ends_with(&format!("what the run printed is in {}", printed.display())),
            "{e}"
        );
    }

    #[test]
    fn the_host_of_a_local_run_is_the_one_host_its_closing_object_names() {
        let (_d, run) = read_back(&local_events(0, HostState::Changed, ""), 0);
        assert_eq!(the_host(&run).unwrap(), "local");
        let faked = a_run(Outcome::Changed, Outcome::Changed).end(0, HostState::Changed);
        assert_eq!(the_host(&faked).unwrap(), HOST);
        // two hosts: not a run of the machine itself
        let mut two = local_events(0, HostState::Changed, "");
        two.pop();
        two.push(Event::Run {
            exit: 0,
            hosts: vec![ended(HostState::Changed, ""), ended(HostState::Ok, "")],
        });
        let (_d, run) = read_back(&two, 0);
        assert_eq!(
            the_host(&run).unwrap_err(),
            format!(
                "wanted one host in the closing object of an apply, the machine itself; found the hosts [{HOST:?}, {HOST:?}]; log {}, output {}",
                run.log().display(),
                run.out().display()
            )
        );
        let none = [Event::Run {
            exit: 0,
            hosts: Vec::new(),
        }];
        let (_d, run) = read_back(&none, 0);
        assert!(
            the_host(&run)
                .unwrap_err()
                .contains("found the hosts []; log ")
        );
        // a check is not an apply
        let check = [Event::Check {
            exit: 0,
            will_change: 0,
            ok: 0,
            blocked: 0,
            not_checked: 0,
            hosts: Vec::new(),
        }];
        let (_d, run) = read_back(&check, 0);
        let e = the_host(&run).unwrap_err();
        assert!(
            e.contains("found the closing object of a check; log "),
            "{e}"
        );
    }

    #[test]
    fn the_site_binary_must_start_on_the_machine_and_list_both_playbooks() {
        let all = "services\nreboot\nundo_fs\nlocal_user\nlocal_user_nologin";
        assert_eq!(
            check_starts(Ok(all.to_string())).unwrap(),
            "/usr/local/bin/live-site starts on the machine and lists local_user and local_user_nologin"
        );
        // the fault: a binary that is not the fixture site's
        assert_eq!(
            check_starts(Ok("services\nlocal_user_nologin".to_string())).unwrap_err(),
            "wanted `/usr/local/bin/live-site list` on the machine to print the playbooks local_user and local_user_nologin; found \"services\\nlocal_user_nologin\""
        );
        assert!(check_starts(Ok(String::new())).is_err());
        // the fault: a binary that is not static does not start there
        let no_start = ShError::Failed {
            dest: HOST.to_string(),
            cmd: "/usr/local/bin/live-site list".to_string(),
            status: ExitStatus::from_raw(127 << 8),
            tail: "sh: 1: /usr/local/bin/live-site: not found".to_string(),
            tries: 1,
        };
        assert_eq!(
            check_starts(Err(no_start)).unwrap_err(),
            format!(
                "the site binary does not start on the machine: `/usr/local/bin/live-site list` on {HOST} failed (exit status: 127); the end of its stderr:\n  sh: 1: /usr/local/bin/live-site: not found"
            )
        );
    }

    #[test]
    fn runs_a_and_b_pass_when_both_ops_changed_and_refuse_a_run_that_wrote_nothing_or_was_blocked()
    {
        let good = a_run(Outcome::Changed, Outcome::Changed).end(0, HostState::Changed);
        assert_eq!(
            check_changed_local(&good).unwrap(),
            "exit 0, the host ended changed"
        );
        assert!(check_changed_ops(&good, &[FILE_OP, SH_OP]).is_ok());
        // the fault: the file was there already, so the file op wrote nothing
        let stale = a_run(Outcome::Unchanged, Outcome::Changed).end(0, HostState::Changed);
        assert!(check_changed_local(&stale).is_ok());
        let e = check_changed_ops(&stale, &[FILE_OP, SH_OP]).unwrap_err();
        assert!(
            e.contains("and no other; found [\"sh id -un > \\\"$HOME/marker\\\"\"]; log "),
            "{e}"
        );
        // the fault: the user's shell did not open, and the host is blocked
        let blocked = a_run(Outcome::NotRun, Outcome::NotRun)
            .end_as(1, ended(HostState::Blocked, &refusal(USER)));
        let e = check_changed_local(&blocked).unwrap_err();
        assert!(
            e.starts_with(&format!(
                "wanted exit 0 and the host {HOST} changed; found exit 1, the host blocked; log "
            )),
            "{e}"
        );
        assert!(check_changed_ops(&blocked, &[FILE_OP, SH_OP]).is_err());
        // the fault: the shell line failed
        let failed = a_run(Outcome::Changed, Outcome::Failed).end(1, HostState::Failed);
        let e = check_changed_local(&failed).unwrap_err();
        assert!(e.contains("found exit 1, the host failed; log "), "{e}");
        // a run with no one host has no host to have changed
        let none = [Event::Run {
            exit: 0,
            hosts: Vec::new(),
        }];
        let (_d, run) = read_back(&none, 0);
        let e = check_changed_local(&run).unwrap_err();
        assert!(
            e.starts_with("wanted one host in the closing object"),
            "{e}"
        );
    }

    #[test]
    fn the_listing_passes_the_users_two_files_and_refuses_roots_name_roots_file_or_no_file() {
        let kept = Path::new("/case/runA.listing");
        assert_eq!(
            check_markers(LISTING, USER, kept),
            [
                Ok(
                    "~tpuser/marker holds \"tpuser\", what id -un printed in the op's shell"
                        .to_string()
                ),
                Ok("~tpuser/marker is owned by tpuser".to_string()),
                Ok("~tpuser/file-marker holds what the file op wrote".to_string()),
                Ok("~tpuser/file-marker is owned by tpuser".to_string()),
            ]
        );
        // the fault: the op ran in root's shell, not the user's
        let as_root =
            "marker=root\nmarkerowner=root\nfile=written by the file op\nfileowner=root\n";
        assert_eq!(
            check_markers(as_root, USER, kept),
            [
                Err("wanted ~tpuser/marker to hold what id -un prints in the user's own shell, \"tpuser\"; found \"root\"; the listing is kept in /case/runA.listing".to_string()),
                Err("wanted the owner of ~tpuser/marker to be \"tpuser\"; found \"root\"; the listing is kept in /case/runA.listing".to_string()),
                Ok("~tpuser/file-marker holds what the file op wrote".to_string()),
                Err("wanted the owner of ~tpuser/file-marker to be \"tpuser\"; found \"root\"; the listing is kept in /case/runA.listing".to_string()),
            ]
        );
        // the fault: the run wrote neither file
        let nothing = "marker=\nmarkerowner=\nfile=\nfileowner=\n";
        let found = check_markers(nothing, USER, kept);
        assert_eq!(found.len(), 4);
        assert!(found.iter().all(Result::is_err), "{found:?}");
        assert_eq!(
            found[2],
            Err("wanted ~tpuser/file-marker to hold what the file op wrote, \"written by the file op\"; found \"\"; the listing is kept in /case/runA.listing".to_string())
        );
        // the fault: the file op wrote another body
        let other = LISTING.replace("written by the file op", "written by another op");
        let found = check_markers(&other, USER, kept);
        assert_eq!(found.iter().filter(|c| c.is_err()).count(), 1);
        assert!(found[2].is_err());
        // a file the user owns, of another user's run, is not this user's
        let found = check_markers(LISTING, NOLOGIN_USER, kept);
        assert!(found[0].is_err() && found[1].is_err() && found[3].is_err());
    }

    #[test]
    fn a_listing_that_is_not_the_four_lines_is_one_failed_check_that_shows_it() {
        let kept = Path::new("/case/runB.listing");
        assert_eq!(
            listed(LISTING),
            Some(["tpuser", "tpuser", "written by the file op", "tpuser"])
        );
        // a marker of two lines: something else wrote to it
        let two = LISTING.replace("marker=tpuser\n", "marker=tpuser\nroot\n");
        assert_eq!(listed(&two), None);
        assert_eq!(
            check_markers(&two, USER, kept),
            [Err(format!(
                "wanted the listing of ~tpuser to be the four lines marker=.., markerowner=.., file=.., fileowner=..; found {two:?}; it is kept in /case/runB.listing"
            ))]
        );
        // sudo's refusal instead of a listing, a line that is missing, and
        // lines in another order
        for bad in [
            "",
            "sudo: a password is required\n",
            "marker=tpuser\nmarkerowner=tpuser\nfile=written by the file op\n",
            "markerowner=tpuser\nmarker=tpuser\nfile=written by the file op\nfileowner=tpuser\n",
            "marker=tpuser\nmarkerowner=tpuser\nfile=written by the file op\nfileowner\n",
        ] {
            assert_eq!(listed(bad), None, "{bad:?}");
            assert_eq!(check_markers(bad, USER, kept).len(), 1, "{bad:?}");
        }
        // a value may hold the sign
        assert_eq!(
            listed("marker=a=b\nmarkerowner=\nfile=\nfileowner=\n"),
            Some(["a=b", "", "", ""])
        );
    }

    #[test]
    fn run_c_passes_the_transports_refusal_and_refuses_a_run_that_it_did_not_block() {
        assert_eq!(
            refusal(NOLOGIN_USER),
            "sudo -n -iu tpnologin bash refused on this machine (no sudo rights for tpnologin, or a login shell that refuses, such as nologin)"
        );
        // nologin says its piece on stdout, so the transport adds this
        let detail = format!(
            "{}: it printed nothing on stderr and closed",
            refusal(NOLOGIN_USER)
        );
        let good = fake::run().end_as(1, ended(HostState::Blocked, &detail));
        assert_eq!(
            check_refused(&good, NOLOGIN_USER).unwrap(),
            format!("exit 1, the host ended blocked with {detail:?}")
        );
        let not_run = a_run(Outcome::NotRun, Outcome::NotRun)
            .end_as(1, ended(HostState::Blocked, &refusal(NOLOGIN_USER)));
        assert!(check_refused(&not_run, NOLOGIN_USER).is_ok());
        // the fault: the nologin user got a shell, and the run wrote its files
        let ran = a_run(Outcome::Changed, Outcome::Changed).end(0, HostState::Changed);
        assert_eq!(
            check_refused(&ran, NOLOGIN_USER).unwrap_err(),
            format!(
                "wanted a non-zero exit and the host blocked with {:?} in its detail; found exit 0, the host changed with the detail \"\"; log {}, output {}",
                refusal(NOLOGIN_USER),
                ran.log().display(),
                ran.out().display()
            )
        );
        // the fault: blocked, but by the root shell's refusal
        let no_root = "sudo refused: `sudo -n` needs passwordless sudo (or run as root)";
        let other = fake::run().end_as(1, ended(HostState::Blocked, no_root));
        let e = check_refused(&other, NOLOGIN_USER).unwrap_err();
        assert!(
            e.contains(&format!(
                "found exit 1, the host blocked with the detail {no_root:?}; log "
            )),
            "{e}"
        );
        // the fault: the sentence names another user
        let another = fake::run().end_as(1, ended(HostState::Blocked, &refusal(USER)));
        assert!(check_refused(&another, NOLOGIN_USER).is_err());
        // the fault: the shell opened and an op failed
        let failed = a_run(Outcome::Changed, Outcome::Failed).end(1, HostState::Failed);
        let e = check_refused(&failed, NOLOGIN_USER).unwrap_err();
        assert!(
            e.contains("found exit 1, the host failed with the detail"),
            "{e}"
        );
        // the fault: the sentence with an exit of 0
        let zero = fake::run().end_as(0, ended(HostState::Blocked, &detail));
        let e = check_refused(&zero, NOLOGIN_USER).unwrap_err();
        assert!(
            e.contains("found exit 0, the host blocked with the detail"),
            "{e}"
        );
        // a run that is not an apply of one host
        let check = [Event::Check {
            exit: 1,
            will_change: 0,
            ok: 0,
            blocked: 1,
            not_checked: 0,
            hosts: Vec::new(),
        }];
        let (_d, run) = read_back(&check, 1);
        let e = check_refused(&run, NOLOGIN_USER).unwrap_err();
        assert!(
            e.contains("found exit 1, the closing object of a check; log "),
            "{e}"
        );
        let none = [Event::Run {
            exit: 1,
            hosts: Vec::new(),
        }];
        let (_d, run) = read_back(&none, 1);
        let e = check_refused(&run, NOLOGIN_USER).unwrap_err();
        assert!(
            e.contains("found exit 1, 0 hosts in the closing object; log "),
            "{e}"
        );
    }

    #[test]
    fn a_refused_run_passes_with_no_changed_op_and_refuses_one_that_wrote_before_it_was_blocked() {
        let detail = refusal(NOLOGIN_USER);
        let good =
            a_run(Outcome::NotRun, Outcome::NotRun).end_as(1, ended(HostState::Blocked, &detail));
        assert_eq!(
            check_no_op_changed(&good).unwrap(),
            "no op changed anything"
        );
        assert!(
            check_no_op_changed(&fake::run().end_as(1, ended(HostState::Blocked, &detail))).is_ok()
        );
        // the fault: the file op wrote in a run that ended blocked
        let wrote =
            a_run(Outcome::Changed, Outcome::NotRun).end_as(1, ended(HostState::Blocked, &detail));
        assert_eq!(
            check_no_op_changed(&wrote).unwrap_err(),
            format!(
                "wanted no op to change anything; found the ops that changed [\"file ~/file-marker content\"], and 0 changed in the closing object; log {}, output {}",
                wrote.log().display(),
                wrote.out().display()
            )
        );
        // the fault: the closing object counts a change no op's result shows
        let counted = fake::run().end_as(
            1,
            RunHost {
                changed: 1,
                ..ended(HostState::Blocked, &detail)
            },
        );
        let e = check_no_op_changed(&counted).unwrap_err();
        assert!(
            e.contains("found the ops that changed [], and 1 changed in the closing object"),
            "{e}"
        );
    }

    #[test]
    fn the_case_passes_when_every_stage_did_and_fails_with_the_sentence_of_each_that_did_not() {
        assert!(every(vec![Ok(()), Ok(()), Ok(())]).is_ok());
        assert!(every(Vec::new()).is_ok());
        let e = every(vec![
            Err("run A, as root: no log".into()),
            Ok(()),
            Err(
                "1 of the 3 checks of run C, the nologin user failed:\n  wanted a non-zero exit"
                    .into(),
            ),
        ])
        .unwrap_err();
        assert_eq!(
            e.to_string(),
            "run A, as root: no log\n1 of the 3 checks of run C, the nologin user failed:\n  wanted a non-zero exit"
        );
    }
}
