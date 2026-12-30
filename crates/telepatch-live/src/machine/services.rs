//! The case `machine_services`: service states, units, and a restart and a
//! reload that are guarded, under a running systemd. Five runs of the
//! fixture site's playbook `services` on one machine:
//!
//! 1. With the playbook's own vars. `tp-probe.service` ends enabled and
//!    active with its drop-in applied, `tp-probe-off.service` disabled and
//!    inactive, and `tp-probe-masked.service` masked. The state op started
//!    the probe, so the restart and the reload, guarded on the unit's and
//!    the conf file's writes, were both skipped, and the stream says the
//!    start held the guard false: `skipped (when .. & !started(..))`.
//! 2. The same again changes nothing, and both guarded ops are skipped.
//! 3. A vars file changes the unit's `Description=` and nothing else. The
//!    ops that change are the unit's content and the restart: one restart,
//!    one daemon-reload (one `daemon_reload` event, and one more reload
//!    request in systemd's journal), and the unit's start time moved.
//! 4. A vars file keeps that description and changes the conf file's body.
//!    The ops that change are the conf file and the reload: the reload ran,
//!    with no restart, the same main PID, and no daemon-reload.
//! 5. The same vars again change nothing.
//!
//! A run is read from its events. The one thing read from what a run
//! printed is run 1's guard text, which no event carries
//! ([`check_suppressed_by_start`]). It is in the engine's stream, the text
//! a site prints with `--shell`, so the case starts every run with that
//! flag ([`run_shell`]) and its five `run<N>.out` files are all the stream.

use std::path::Path;

use telepatch::report::Outcome;
use telepatch_harness::{Case, CaseError, CaseResult, Context, Machine, Site, SiteRun};
use telepatch_live::site::services::NAME;

use super::{
    Checked, Checks, case, changed_ops, check_changed, check_changed_ops, check_outcome,
    check_unchanged, expect, files, op_of, out_text, run_shell, sh,
};

/// The four ops the checks name, by the description of their headers.
const UNIT_OP: &str = "unit tp-probe.service content";
const CONF_OP: &str = "file /etc/tp-probe.conf content";
const RESTART_OP: &str = "svc tp-probe.service restart";
const RELOAD_OP: &str = "svc tp-probe.service reload";

/// What each read of the machine after run 1 must print: what is read, the
/// stdout wanted, and the command. `is-enabled` and `is-active` exit non-zero
/// for a unit that is disabled, masked or inactive, and the word they print
/// is what is held.
const AFTER_RUN_1: [(&str, &str, &str); 6] = [
    (
        "tp-probe.service is-enabled",
        "enabled",
        "systemctl is-enabled tp-probe.service",
    ),
    (
        "tp-probe.service is-active",
        "active",
        "systemctl is-active tp-probe.service",
    ),
    (
        "tp-probe.service has its drop-in's Environment",
        "Environment=TP_PROBE=1",
        "systemctl show -p Environment tp-probe.service",
    ),
    (
        "tp-probe-off.service is-enabled",
        "disabled",
        "systemctl is-enabled tp-probe-off.service || true",
    ),
    (
        "tp-probe-off.service is-active",
        "inactive",
        "systemctl is-active tp-probe-off.service || true",
    ),
    (
        "tp-probe-masked.service is-enabled",
        "masked",
        "systemctl is-enabled tp-probe-masked.service || true",
    ),
];

/// The probe unit's description from run 3 on.
const NEW_DESCRIPTION: &str = "telepatch services probe, changed";
/// Run 3's vars file: the description changes, and the conf file's body is
/// left to the playbook, so the conf file's op does not move.
const VARS_RUN_3: &str = "# Run 3: the probe unit's Description= changes.\n[services]\nprobe_description = \"telepatch services probe, changed\"\n";
/// Run 4's vars file, and run 5's: run 3's description, which the machine
/// already has, so the unit does not change back, and a new body for the
/// conf file.
const VARS_RUN_4: &str = "# Run 4: only /etc/tp-probe.conf changes.\n[services]\nprobe_description = \"telepatch services probe, changed\"\nprobe_conf = \"probe=2\\n\"\n";

/// When the probe's main process started.
const STARTED_CMD: &str = "systemctl show -p ExecMainStartTimestamp --value tp-probe.service";
/// The probe's main PID, 0 when it has none.
const PID_CMD: &str = "systemctl show -p MainPID --value tp-probe.service";
/// What systemd itself logged since the machine booted.
const JOURNAL_CMD: &str = "sudo -n journalctl -b -o cat _PID=1 --no-pager";
/// The line systemd logs for each daemon-reload it is asked for.
const RELOAD_REQUEST: &str = "Reloading requested from client";

pub fn cases() -> Vec<Case> {
    vec![case("services", services)]
}

fn services(cx: &mut Context<'_>, machine: &Machine, site: &Site) -> CaseResult {
    // the host's name in a run's closing object is what --host was given
    let host = machine.dest();
    let dir = cx.dir().to_path_buf();

    let run = run_shell(cx, site, NAME, machine, &[])?;
    let mut checks = Checks::new("run 1");
    checks.add(cx, check_changed(&run, host));
    for (label, want, cmd) in AFTER_RUN_1 {
        checks.add(cx, expect(machine, label, want, cmd));
    }
    for op in [RESTART_OP, RELOAD_OP] {
        checks.add(cx, check_suppressed_by_start(&run, op));
    }
    checks.end()?;

    let run = run_shell(cx, site, NAME, machine, &[])?;
    let mut checks = Checks::new("run 2");
    checks.add(cx, check_unchanged(&run, host));
    for op in [RESTART_OP, RELOAD_OP] {
        checks.add(cx, check_outcome(&run, op, Outcome::Skipped));
    }
    checks.end()?;

    let started = sh(machine, STARTED_CMD)?;
    let reloads = journal_reloads(machine, &dir.join("journal-before-run3.txt"))?;
    let vars = write_vars(&dir.join("vars-run3.toml"), VARS_RUN_3)?;
    cx.say(&format!(
        "before run 3: the probe started {started:?}, the journal has {reloads} reload requests, vars {vars}"
    ));
    let run = run_shell(cx, site, NAME, machine, &["--vars", vars.as_str()])?;
    let started_after = sh(machine, STARTED_CMD)?;
    let reloads_after = journal_reloads(machine, &dir.join("journal-after-run3.txt"))?;
    let mut checks = Checks::new("run 3");
    checks.add(cx, check_changed(&run, host));
    checks.add(cx, check_changed_ops(&run, &[UNIT_OP, RESTART_OP]));
    checks.add(cx, check_restarts(&run, 1));
    checks.add(cx, check_start_moved(&started, &started_after));
    checks.add(cx, check_reloads(&run, 1, reloads, reloads_after));
    checks.add(
        cx,
        expect(
            machine,
            "tp-probe.service is-active",
            "active",
            "systemctl is-active tp-probe.service",
        ),
    );
    checks.add(
        cx,
        expect(
            machine,
            "tp-probe.service has the new Description",
            &format!("Description={NEW_DESCRIPTION}"),
            "systemctl show -p Description tp-probe.service",
        ),
    );
    checks.end()?;

    let pid = sh(machine, PID_CMD)?;
    let reloads = journal_reloads(machine, &dir.join("journal-before-run4.txt"))?;
    let vars = write_vars(&dir.join("vars-run4.toml"), VARS_RUN_4)?;
    cx.say(&format!(
        "before run 4: the probe's main PID is {pid:?}, the journal has {reloads} reload requests, vars {vars}"
    ));
    let run = run_shell(cx, site, NAME, machine, &["--vars", vars.as_str()])?;
    let pid_after = sh(machine, PID_CMD)?;
    let reloads_after = journal_reloads(machine, &dir.join("journal-after-run4.txt"))?;
    let mut checks = Checks::new("run 4");
    checks.add(cx, check_changed(&run, host));
    checks.add(cx, check_changed_ops(&run, &[CONF_OP, RELOAD_OP]));
    checks.add(cx, check_outcome(&run, RELOAD_OP, Outcome::Changed));
    checks.add(cx, check_restarts(&run, 0));
    checks.add(cx, check_same_pid(&pid, &pid_after));
    checks.add(cx, check_reloads(&run, 0, reloads, reloads_after));
    checks.end()?;

    let run = run_shell(cx, site, NAME, machine, &["--vars", vars.as_str()])?;
    let mut checks = Checks::new("run 5");
    checks.add(cx, check_unchanged(&run, host));
    checks.end()
}

/// Writes a run's vars file into the case's directory and gives its path,
/// as the argument after `--vars`.
fn write_vars(path: &Path, text: &str) -> Result<String, CaseError> {
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    match path.to_str() {
        Some(p) => Ok(p.to_string()),
        None => Err(format!("the path {} is not UTF-8", path.display()).into()),
    }
}

/// How many daemon-reloads systemd has logged since the machine booted. The
/// journal's text is kept in the case's directory, at `keep`.
fn journal_reloads(machine: &Machine, keep: &Path) -> Result<usize, CaseError> {
    let journal = sh(machine, JOURNAL_CMD)?;
    std::fs::write(keep, &journal).map_err(|e| format!("cannot write {}: {e}", keep.display()))?;
    Ok(reload_requests(&journal))
}

/// How many lines of systemd's own journal are a request for a
/// daemon-reload: `Reloading requested from client PID <n> ..`, one for each
/// reload. `Reloading finished in <t>`, which follows it, is not one.
fn reload_requests(journal: &str) -> usize {
    journal
        .lines()
        .filter(|l| l.contains(RELOAD_REQUEST))
        .count()
}

/// The line that ends the op `desc` in what the run printed: the first
/// `-> ..` line under the header `== <host> [<roles>] #<id> <desc> ==`, the id
/// being the op's in the log.
fn result_line(run: &SiteRun, desc: &str) -> Result<String, String> {
    let op =
        op_of(run, desc).ok_or_else(|| format!("the run has no op {desc:?}; {}", files(run)))?;
    let text = out_text(run)?;
    let header = format!(" #{} {desc} ==", op.id);
    let mut lines = text
        .lines()
        .skip_while(|l| !(l.starts_with("== ") && l.ends_with(&header)));
    if lines.next().is_none() {
        return Err(format!(
            "{} has no header of the op #{} {desc}",
            run.out().display(),
            op.id
        ));
    }
    lines
        .take_while(|l| !l.starts_with("== "))
        .find(|l| l.starts_with("-> "))
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "{} has no result line under the header of the op #{} {desc}",
                run.out().display(),
                op.id
            )
        })
}

/// Run 1: the guarded op `desc` was skipped, and by the start. The state op
/// started the probe in this run, and a unit that has just started already
/// has the new unit file and the new conf, so the guard holds
/// `!started(#<the state op>)` beside `changed(#<the write>)`. That the op was
/// skipped is its outcome in the log. Which guard skipped it is in no event:
/// the stream's result line, `-> skipped (when changed(#0) & !started(#4))`,
/// is the one place that says it, so it is read from what the run printed.
fn check_suppressed_by_start(run: &SiteRun, desc: &str) -> Checked {
    check_outcome(run, desc, Outcome::Skipped)?;
    let line = result_line(run, desc)?;
    if line.starts_with("-> skipped (when ") && line.contains("!started(") {
        return Ok(format!("{desc} was suppressed by the start: {line}"));
    }
    Err(format!(
        "wanted {desc} to end `-> skipped (when .. & !started(..))`; found {line:?} in {}",
        run.out().display()
    ))
}

/// The probe's restart op changed `want` times.
fn check_restarts(run: &SiteRun, want: usize) -> Checked {
    let found = changed_ops(run).iter().filter(|d| *d == RESTART_OP).count();
    if found == want {
        return Ok(format!("{found} restarts of tp-probe.service"));
    }
    Err(format!(
        "wanted {want} restarts of tp-probe.service; found {found}; {}",
        files(run)
    ))
}

/// The run made `want` daemon-reloads: it has that many `daemon_reload`
/// events, and systemd's journal has that many more reload requests after
/// the run (`after`) than before it (`before`).
fn check_reloads(run: &SiteRun, want: usize, before: usize, after: usize) -> Checked {
    let events = run.daemon_reloads();
    if events == want && before + want == after {
        return Ok(format!(
            "{events} daemon_reload events, and the journal's reload requests went from {before} to {after}"
        ));
    }
    Err(format!(
        "wanted {want} daemon_reload events and {want} more reload requests in the journal; found {events} events, and the journal's requests went from {before} to {after}; {}",
        files(run)
    ))
}

/// The probe's start time, read before and after a run, moved: the probe
/// was restarted.
fn check_start_moved(before: &str, after: &str) -> Checked {
    if !before.is_empty() && !after.is_empty() && before != after {
        return Ok(format!(
            "ExecMainStartTimestamp moved ({before} -> {after})"
        ));
    }
    Err(format!(
        "wanted ExecMainStartTimestamp of tp-probe.service to move; found {before:?} before the run and {after:?} after it"
    ))
}

/// The probe's main PID, read before and after a run, is the same and is a
/// process: the probe was not restarted.
fn check_same_pid(before: &str, after: &str) -> Checked {
    if !before.is_empty() && before != "0" && before == after {
        return Ok(format!("MainPID unchanged ({before})"));
    }
    Err(format!(
        "wanted the MainPID of tp-probe.service to stay, and not 0; found {before:?} before the run and {after:?} after it"
    ))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use telepatch::event::{Event, HostState};
    use telepatch::facts::os::Os;
    use telepatch::testing::{FixtureHost, plan_events};
    use telepatch::vars::load_for;
    use telepatch_live::site::Vars;
    use telepatch_live::site::services::playbook;

    use super::super::fake::{self, HOST};
    use super::*;

    /// The playbook's vars with the vars file `text`, as a run loads them.
    fn vars(text: &str) -> Vars {
        load_for(&playbook(), "vars", text).unwrap()
    }

    /// The ops of the playbook's plan for Ubuntu 24.04, each with the id and
    /// the description a run's `op_start` gives it.
    fn planned() -> Vec<(usize, String)> {
        let os = Os::fixture("ubuntu2404").unwrap();
        let host = FixtureHost::new("ubuntu2404", os, Rc::new(vars("")));
        plan_events(&playbook(), &host)
            .into_iter()
            .filter_map(|e| match e {
                Event::PlanOp { id, desc, .. } => Some((id, desc)),
                _ => None,
            })
            .collect()
    }

    /// The id of the planned op `desc`.
    fn id_of(desc: &str) -> usize {
        let ops = planned();
        let op = ops.iter().find(|(_, d)| d == desc);
        op.unwrap_or_else(|| panic!("the plan has no op {desc:?}: {ops:?}"))
            .0
    }

    /// A run of every op of the plan. An op `ends` names ended that way, and
    /// every other op changed nothing.
    fn a_run(ends: &[(&str, Outcome)]) -> fake::Fake {
        for (desc, _) in ends {
            id_of(desc);
        }
        let mut run = fake::run();
        for (id, desc) in planned() {
            let named = ends.iter().find(|(d, _)| *d == desc);
            run = run.op(id, &desc, named.map_or(Outcome::Unchanged, |(_, o)| *o));
        }
        run
    }

    /// What a run prints for an op: its header, a line of its output and
    /// its result line.
    fn printed(desc: &str, result: &str) -> String {
        format!(
            "== {HOST} [(no role)] #{} {desc} ==\n{HOST} | a line of output\n-> {result}\n",
            id_of(desc)
        )
    }

    /// A first run: everything is written and the probe is started. The
    /// restart ended `restart`, and its result line says `restart_line`.
    fn run_1(restart: Outcome, restart_line: &str) -> fake::Run {
        let out = [
            printed(UNIT_OP, "changed"),
            printed(RESTART_OP, restart_line),
            printed(RELOAD_OP, "skipped (when changed(#2) & !started(#4))"),
        ]
        .concat();
        a_run(&[
            (UNIT_OP, Outcome::Changed),
            (CONF_OP, Outcome::Changed),
            ("svc tp-probe.service", Outcome::Changed),
            (RESTART_OP, restart),
            (RELOAD_OP, Outcome::Skipped),
        ])
        .out(&out)
        .end(0, HostState::Changed)
    }

    /// The event of one daemon-reload inside the restart op.
    fn daemon_reload() -> Event {
        Event::DaemonReload {
            host: HOST.into(),
            window: 1,
            rc: 0,
            reason: "need".into(),
            op: Some(id_of(RESTART_OP)),
        }
    }

    /// A third run: the unit's content changed and the probe was restarted,
    /// with one daemon-reload.
    fn run_3() -> fake::Fake {
        a_run(&[
            (UNIT_OP, Outcome::Changed),
            (RESTART_OP, Outcome::Changed),
            (RELOAD_OP, Outcome::Skipped),
        ])
        .event(daemon_reload())
    }

    /// A fourth run: the conf file changed and the probe was reloaded.
    fn run_4() -> fake::Fake {
        a_run(&[
            (CONF_OP, Outcome::Changed),
            (RESTART_OP, Outcome::Skipped),
            (RELOAD_OP, Outcome::Changed),
        ])
    }

    /// Run 1's check reads the stream, so every run of the case is started
    /// with `--shell`: the body starts the site through `run_shell` alone,
    /// five times.
    #[test]
    fn the_case_starts_each_of_its_five_runs_with_shell() {
        let source = include_str!("services.rs");
        let from = source.find("\nfn services(").unwrap();
        let body = &source[from..from + source[from..].find("\n}\n").unwrap()];
        assert_eq!(body.matches("site.run(").count(), 0, "{body}");
        assert_eq!(
            body.matches("run_shell(cx, site, NAME, machine, ").count(),
            5,
            "{body}"
        );
    }

    #[test]
    fn the_ops_the_checks_name_are_ops_of_the_playbooks_plan_once_each() {
        let ops = planned();
        for desc in [UNIT_OP, CONF_OP, RESTART_OP, RELOAD_OP] {
            let n = ops.iter().filter(|(_, d)| d == desc).count();
            assert_eq!(n, 1, "{desc:?} in {ops:?}");
        }
    }

    #[test]
    fn run_3s_vars_change_the_description_only_and_run_4s_keep_it_and_change_the_conf() {
        let own = vars("").services;
        let third = vars(VARS_RUN_3).services;
        assert_eq!(third.probe_description, NEW_DESCRIPTION);
        assert_ne!(third.probe_description, own.probe_description);
        assert_eq!(third.probe_conf, own.probe_conf);
        let fourth = vars(VARS_RUN_4).services;
        assert_eq!(fourth.probe_description, third.probe_description);
        assert_eq!(fourth.probe_conf, "probe=2\n");
        assert_ne!(fourth.probe_conf, own.probe_conf);
        // neither file holds a key of another playbook
        assert_eq!(vars(VARS_RUN_3).reboot, vars("").reboot);
        assert_eq!(vars(VARS_RUN_4).reboot, vars("").reboot);
    }

    #[test]
    fn write_vars_leaves_the_text_at_the_path_it_gives_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vars-run3.toml");
        let given = write_vars(&path, VARS_RUN_3).unwrap();
        assert_eq!(Path::new(&given), path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), VARS_RUN_3);
        let e = write_vars(&dir.path().join("none/vars.toml"), VARS_RUN_3).unwrap_err();
        assert!(e.to_string().starts_with("cannot write "), "{e}");
    }

    #[test]
    fn after_run_1_the_three_units_states_and_the_drop_in_are_read() {
        let wanted: Vec<(&str, &str)> = AFTER_RUN_1.iter().map(|(_, w, c)| (*c, *w)).collect();
        assert_eq!(
            wanted,
            [
                ("systemctl is-enabled tp-probe.service", "enabled"),
                ("systemctl is-active tp-probe.service", "active"),
                (
                    "systemctl show -p Environment tp-probe.service",
                    "Environment=TP_PROBE=1"
                ),
                (
                    "systemctl is-enabled tp-probe-off.service || true",
                    "disabled"
                ),
                (
                    "systemctl is-active tp-probe-off.service || true",
                    "inactive"
                ),
                (
                    "systemctl is-enabled tp-probe-masked.service || true",
                    "masked"
                ),
            ]
        );
    }

    #[test]
    fn a_reload_request_is_counted_once_for_each_reload_systemd_logged() {
        let journal = "Started tp-probe.service - telepatch services probe.\n\
            Reloading requested from client PID 1432 ('systemctl') (unit session-3.scope)...\n\
            Reloading...\n\
            Reloading finished in 211 ms.\n\
            Reloading requested from client PID 1501 ('systemctl') (unit session-3.scope)...\n\
            Reloading finished in 198 ms.";
        assert_eq!(reload_requests(journal), 2);
        assert_eq!(reload_requests("Reloading finished in 211 ms.\n"), 0);
        assert_eq!(reload_requests(""), 0);
    }

    #[test]
    fn the_result_line_of_an_op_is_the_one_under_the_header_with_its_id() {
        let run = run_1(
            Outcome::Skipped,
            "skipped (when changed(#0) & !started(#4))",
        );
        assert_eq!(
            result_line(&run, RESTART_OP).unwrap(),
            "-> skipped (when changed(#0) & !started(#4))"
        );
        assert_eq!(
            result_line(&run, RELOAD_OP).unwrap(),
            "-> skipped (when changed(#2) & !started(#4))"
        );
        assert_eq!(result_line(&run, UNIT_OP).unwrap(), "-> changed");
        // an op the run printed no header for
        let e = result_line(&run, CONF_OP).unwrap_err();
        assert_eq!(
            e,
            format!(
                "{} has no header of the op #{} {CONF_OP}",
                run.out().display(),
                id_of(CONF_OP)
            )
        );
        // an op the log does not have
        let e = result_line(&run, "svc none.service restart").unwrap_err();
        assert!(
            e.starts_with("the run has no op \"svc none.service restart\"; log "),
            "{e}"
        );
        // a header whose op never ended: the next header's result is not its own
        let cut = format!(
            "== {HOST} [(no role)] #{} {RESTART_OP} ==\n{}",
            id_of(RESTART_OP),
            printed(RELOAD_OP, "changed")
        );
        let run = a_run(&[]).out(&cut).end(0, HostState::Ok);
        let e = result_line(&run, RESTART_OP).unwrap_err();
        assert!(
            e.contains(" has no result line under the header of the op #"),
            "{e}"
        );
    }

    #[test]
    fn run_1_passes_a_restart_the_start_suppressed_and_refuses_one_that_ran_or_was_only_guarded() {
        let by_start = "skipped (when changed(#0) & !started(#4))";
        let good = run_1(Outcome::Skipped, by_start);
        assert_eq!(
            check_suppressed_by_start(&good, RESTART_OP).unwrap(),
            format!("{RESTART_OP} was suppressed by the start: -> {by_start}")
        );
        assert!(check_suppressed_by_start(&good, RELOAD_OP).is_ok());
        assert!(check_changed(&good, HOST).is_ok());
        // the fault: the restart ran in the run that started the unit
        let ran = run_1(Outcome::Changed, "changed");
        assert_eq!(
            check_suppressed_by_start(&ran, RESTART_OP).unwrap_err(),
            format!(
                "wanted the op {RESTART_OP:?} to end Skipped; found Changed; log {}, output {}",
                ran.log().display(),
                ran.out().display()
            )
        );
        // the fault: it was skipped, but not because of the start
        let guarded = run_1(Outcome::Skipped, "skipped (when changed(#0))");
        assert_eq!(
            check_suppressed_by_start(&guarded, RESTART_OP).unwrap_err(),
            format!(
                "wanted {RESTART_OP} to end `-> skipped (when .. & !started(..))`; found \"-> skipped (when changed(#0))\" in {}",
                guarded.out().display()
            )
        );
        // the log says skipped and the stream says nothing: not a pass
        let silent = a_run(&[(RESTART_OP, Outcome::Skipped)]).end(0, HostState::Ok);
        let e = check_suppressed_by_start(&silent, RESTART_OP).unwrap_err();
        assert!(e.contains(" has no header of the op #"), "{e}");
    }

    #[test]
    fn run_2_passes_when_nothing_changed_and_both_guarded_ops_were_skipped_and_refuses_a_restart() {
        let skipped = [
            (RESTART_OP, Outcome::Skipped),
            (RELOAD_OP, Outcome::Skipped),
        ];
        let good = a_run(&skipped).end(0, HostState::Ok);
        assert!(check_unchanged(&good, HOST).is_ok());
        for op in [RESTART_OP, RELOAD_OP] {
            assert!(check_outcome(&good, op, Outcome::Skipped).is_ok(), "{op}");
        }
        // the fault: a second run restarts the probe
        let bad = a_run(&[
            (RESTART_OP, Outcome::Changed),
            (RELOAD_OP, Outcome::Skipped),
        ])
        .end(0, HostState::Changed);
        let e = check_unchanged(&bad, HOST).unwrap_err();
        assert!(
            e.contains("the ops that changed [\"svc tp-probe.service restart\"]"),
            "{e}"
        );
        let e = check_outcome(&bad, RESTART_OP, Outcome::Skipped).unwrap_err();
        assert!(e.contains("to end Skipped; found Changed"), "{e}");
        assert!(check_outcome(&bad, RELOAD_OP, Outcome::Skipped).is_ok());
        // the fault: a guarded op ran and changed nothing
        let ran = a_run(&[(RELOAD_OP, Outcome::Skipped)]).end(0, HostState::Ok);
        let e = check_outcome(&ran, RESTART_OP, Outcome::Skipped).unwrap_err();
        assert!(e.contains("to end Skipped; found Unchanged"), "{e}");
    }

    #[test]
    fn run_3_passes_one_restart_with_one_daemon_reload_and_refuses_any_other_count() {
        let good = run_3().end(0, HostState::Changed);
        assert!(check_changed(&good, HOST).is_ok());
        assert!(check_changed_ops(&good, &[UNIT_OP, RESTART_OP]).is_ok());
        assert_eq!(
            check_restarts(&good, 1).unwrap(),
            "1 restarts of tp-probe.service"
        );
        assert_eq!(
            check_reloads(&good, 1, 3, 4).unwrap(),
            "1 daemon_reload events, and the journal's reload requests went from 3 to 4"
        );
        // the fault: the journal shows no reload, or two
        for after in [3, 5] {
            assert_eq!(
                check_reloads(&good, 1, 3, after).unwrap_err(),
                format!(
                    "wanted 1 daemon_reload events and 1 more reload requests in the journal; found 1 events, and the journal's requests went from 3 to {after}; log {}, output {}",
                    good.log().display(),
                    good.out().display()
                )
            );
        }
        // the fault: a second daemon_reload event
        let twice = run_3().event(daemon_reload()).end(0, HostState::Changed);
        let e = check_reloads(&twice, 1, 3, 4).unwrap_err();
        assert!(e.contains("found 2 events"), "{e}");
        // the fault: no daemon_reload event
        let none = run_4().end(0, HostState::Changed);
        let e = check_reloads(&none, 1, 3, 4).unwrap_err();
        assert!(e.contains("found 0 events"), "{e}");
        // the fault: the unit changed and the probe was not restarted
        let stale = a_run(&[(UNIT_OP, Outcome::Changed), (RESTART_OP, Outcome::Skipped)])
            .end(0, HostState::Changed);
        assert_eq!(
            check_restarts(&stale, 1).unwrap_err(),
            format!(
                "wanted 1 restarts of tp-probe.service; found 0; log {}, output {}",
                stale.log().display(),
                stale.out().display()
            )
        );
        assert!(check_changed_ops(&stale, &[UNIT_OP, RESTART_OP]).is_err());
        // the fault: the reload ran as well
        let both = a_run(&[
            (UNIT_OP, Outcome::Changed),
            (RESTART_OP, Outcome::Changed),
            (RELOAD_OP, Outcome::Changed),
        ])
        .end(0, HostState::Changed);
        assert!(check_changed_ops(&both, &[UNIT_OP, RESTART_OP]).is_err());
        assert!(check_restarts(&both, 1).is_ok());
    }

    #[test]
    fn run_4_passes_a_reload_with_no_restart_and_no_daemon_reload_and_refuses_either() {
        let good = run_4().end(0, HostState::Changed);
        assert!(check_changed(&good, HOST).is_ok());
        assert!(check_changed_ops(&good, &[CONF_OP, RELOAD_OP]).is_ok());
        assert!(check_outcome(&good, RELOAD_OP, Outcome::Changed).is_ok());
        assert_eq!(
            check_restarts(&good, 0).unwrap(),
            "0 restarts of tp-probe.service"
        );
        assert_eq!(
            check_reloads(&good, 0, 4, 4).unwrap(),
            "0 daemon_reload events, and the journal's reload requests went from 4 to 4"
        );
        // the fault: the journal shows a reload the log does not
        let e = check_reloads(&good, 0, 4, 5).unwrap_err();
        assert!(
            e.contains("found 0 events, and the journal's requests went from 4 to 5"),
            "{e}"
        );
        // the fault: a daemon_reload event
        let reloaded = run_4().event(daemon_reload()).end(0, HostState::Changed);
        let e = check_reloads(&reloaded, 0, 4, 4).unwrap_err();
        assert!(e.contains("wanted 0 daemon_reload events"), "{e}");
        assert!(e.contains("found 1 events"), "{e}");
        // the fault: the probe was restarted
        let restarted = a_run(&[
            (CONF_OP, Outcome::Changed),
            (RESTART_OP, Outcome::Changed),
            (RELOAD_OP, Outcome::Changed),
        ])
        .end(0, HostState::Changed);
        let e = check_restarts(&restarted, 0).unwrap_err();
        assert!(
            e.starts_with("wanted 0 restarts of tp-probe.service; found 1; log "),
            "{e}"
        );
        assert!(check_changed_ops(&restarted, &[CONF_OP, RELOAD_OP]).is_err());
        // the fault: the conf changed and the reload was skipped
        let skipped = a_run(&[(CONF_OP, Outcome::Changed), (RELOAD_OP, Outcome::Skipped)])
            .end(0, HostState::Changed);
        let e = check_outcome(&skipped, RELOAD_OP, Outcome::Changed).unwrap_err();
        assert!(e.contains("to end Changed; found Skipped"), "{e}");
    }

    #[test]
    fn run_5_passes_when_nothing_changed_and_refuses_a_changed_op() {
        let skipped = [
            (RESTART_OP, Outcome::Skipped),
            (RELOAD_OP, Outcome::Skipped),
        ];
        assert!(check_unchanged(&a_run(&skipped).end(0, HostState::Ok), HOST).is_ok());
        let bad = a_run(&[(CONF_OP, Outcome::Changed)]).end(0, HostState::Changed);
        let e = check_unchanged(&bad, HOST).unwrap_err();
        assert!(
            e.contains("the ops that changed [\"file /etc/tp-probe.conf content\"]"),
            "{e}"
        );
    }

    #[test]
    fn the_start_time_must_move_and_both_reads_must_hold_one() {
        let (a, b) = ("Thu 2026-12-24 10:00:01 UTC", "Thu 2026-12-24 10:03:17 UTC");
        assert_eq!(
            check_start_moved(a, b).unwrap(),
            format!("ExecMainStartTimestamp moved ({a} -> {b})")
        );
        assert_eq!(
            check_start_moved(a, a).unwrap_err(),
            format!(
                "wanted ExecMainStartTimestamp of tp-probe.service to move; found {a:?} before the run and {a:?} after it"
            )
        );
        assert!(check_start_moved("", b).is_err());
        assert!(check_start_moved(a, "").is_err());
    }

    #[test]
    fn the_main_pid_must_stay_and_be_a_process() {
        assert_eq!(
            check_same_pid("812", "812").unwrap(),
            "MainPID unchanged (812)"
        );
        assert_eq!(
            check_same_pid("812", "1907").unwrap_err(),
            "wanted the MainPID of tp-probe.service to stay, and not 0; found \"812\" before the run and \"1907\" after it"
        );
        assert!(check_same_pid("0", "0").is_err());
        assert!(check_same_pid("", "").is_err());
    }
}
