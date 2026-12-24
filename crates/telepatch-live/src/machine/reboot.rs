//! The case `machine_reboot`: a reboot mark, the barrier that acts on it,
//! and `--reboot never`, on a machine that really reboots. Five runs of the
//! fixture site's playbook `reboot` on one machine. The machine's boot id is
//! read over ssh before the first run and after each run:
//!
//! 1. With the playbook's own vars. Both files are written. The marked
//!    file's op leaves a mark, and the barrier reboots the machine once: the
//!    log has one `reboot` event, for the marked file, and its two boot ids
//!    are the one read before the run and the one read after it. The file
//!    after the barrier holds `after=1`, so the run went on after the
//!    reboot, and the mark file is gone.
//! 2. The same again changes nothing, and nothing reboots.
//! 3. A vars file gives both files a new body, and the run gets
//!    `--reboot never`. The marked file is written and marks the machine
//!    again, and the run stops at the barrier: exit 1, the host ended
//!    `reboot pending` with the detail `reboot pending at barrier`, and the
//!    log has one `reboot_pending` event, at the barrier, whose cause is
//!    `never`. The op after the barrier was not run, so its file still
//!    holds `after=1`. The mark file is in place and names the marked file.
//!    Nothing rebooted.
//! 4. Run 3's vars and no `--reboot`. The marked file already has its body,
//!    so its op changes nothing, and the mark run 3 left reboots the machine
//!    once. The file after the barrier holds `after=2`, and the mark file is
//!    gone.
//! 5. The same again changes nothing, and nothing reboots.
//!
//! A run is read from its events and its closing object, and this case
//! reads nothing from what a run printed. The stream's `boot id changed,
//! shells reopened` is the `reboot` event with its two boot ids, and its
//! `reboot pending at barrier` is the closing object's detail and the
//! `reboot_pending` event.

use std::path::Path;

use telepatch::event::{Event, HostState, RebootAt};
use telepatch::report::{Outcome, RebootCause};
use telepatch_harness::{Case, CaseError, CaseResult, Closing, Context, Machine, Site, SiteRun};
use telepatch_live::site::reboot::{AFTER, MARKED, NAME};

use super::{
    Checked, Checks, ShError, case, check_changed, check_changed_ops, check_outcome,
    check_unchanged, expect, files, sh,
};

/// The playbook's two ops, by the description of their headers: the file
/// whose op is marked `.needs_reboot()`, and the file after the barrier.
const MARKED_OP: &str = "file /etc/tp-reboot-marked content";
const AFTER_OP: &str = "file /etc/tp-reboot-after content";
/// What a mark and a `reboot` event call the marked file's op.
const MARK_SUBJECT: &str = "file /etc/tp-reboot-marked";
/// The mark file: a line for each op that asked for a reboot. It is in a
/// tmpfs, so a boot starts without it.
const MARK_FILE: &str = "/run/telepatch/reboot-pending";
/// The detail of a host that stopped at a barrier.
const STOPPED_DETAIL: &str = "reboot pending at barrier";

/// The machine's boot id, a new one at each boot.
const BOOT_ID_CMD: &str = "cat /proc/sys/kernel/random/boot_id";
/// Whether the mark file is there.
const PENDING_CMD: &str = "test -e /run/telepatch/reboot-pending && echo present || echo absent";
/// The mark file's lines. Root reads them.
const MARK_CMD: &str = "sudo -n cat /run/telepatch/reboot-pending";

/// Run 3's vars file, and that of runs 4 and 5: a new body for the marked
/// file, which is a fresh mark, and a new body for the file after the
/// barrier, which shows whether the barrier was crossed.
const VARS_RUN_3: &str = "# Run 3: a fresh mark, and a new body for the file after the barrier.\n[reboot]\nmarked = \"marked=2\\n\"\nafter = \"after=2\\n\"\n";

pub fn cases() -> Vec<Case> {
    vec![case("reboot", reboot)]
}

fn reboot(cx: &mut Context<'_>, machine: &Machine, site: &Site) -> CaseResult {
    // the host's name in a run's closing object is what --host was given
    let host = machine.dest();
    let dir = cx.dir().to_path_buf();
    let (cat_marked, cat_after) = (format!("cat {MARKED}"), format!("cat {AFTER}"));

    let booted =
        boot_id(machine).map_err(|e| format!("the boot id before run 1 is unreadable: {e}"))?;
    cx.say(&format!("before run 1: boot id {booted}"));

    let run = site.run(cx, NAME, machine, &[])?;
    let now = boot_id(machine);
    let mut checks = Checks::new("run 1");
    checks.add(cx, check_changed(&run, host));
    checks.add(cx, check_changed_ops(&run, &[MARKED_OP, AFTER_OP]));
    checks.add(cx, check_reboots(&run, 1));
    checks.add(cx, check_boot_changed(&run, &booted, &now));
    checks.add(cx, check_rebooted_for_the_mark(&run));
    checks.add(
        cx,
        expect(
            machine,
            "/etc/tp-reboot-after (the op after the barrier ran)",
            "after=1",
            &cat_after,
        ),
    );
    checks.add(
        cx,
        expect(machine, "/etc/tp-reboot-marked", "marked=1", &cat_marked),
    );
    checks.add(cx, expect(machine, MARK_FILE, "absent", PENDING_CMD));
    checks.end()?;
    let booted = now?;

    let run = site.run(cx, NAME, machine, &[])?;
    let now = boot_id(machine);
    let mut checks = Checks::new("run 2");
    checks.add(cx, check_unchanged(&run, host));
    checks.add(cx, check_reboots(&run, 0));
    checks.add(cx, check_boot_same(&booted, &now));
    checks.end()?;

    let vars = write_vars(&dir.join("vars-run3.toml"), VARS_RUN_3)?;
    cx.say(&format!(
        "before run 3: vars {vars}, for runs 4 and 5 too; run 3 gets --reboot never"
    ));
    let never = ["--vars", vars.as_str(), "--reboot", "never"];
    let run = site.run(cx, NAME, machine, &never)?;
    let now = boot_id(machine);
    let mut checks = Checks::new("run 3");
    checks.add(cx, check_stopped(&run, host));
    checks.add(cx, check_pending_at_barrier(&run, host));
    checks.add(cx, check_changed_ops(&run, &[MARKED_OP]));
    checks.add(cx, check_outcome(&run, AFTER_OP, Outcome::NotRun));
    checks.add(
        cx,
        expect(
            machine,
            "/etc/tp-reboot-marked (the marked op ran)",
            "marked=2",
            &cat_marked,
        ),
    );
    checks.add(
        cx,
        expect(
            machine,
            "/etc/tp-reboot-after (the op after the barrier did not run)",
            "after=1",
            &cat_after,
        ),
    );
    checks.add(cx, expect(machine, MARK_FILE, "present", PENDING_CMD));
    checks.add(cx, check_mark(sh(machine, MARK_CMD)));
    checks.add(cx, check_reboots(&run, 0));
    checks.add(cx, check_boot_same(&booted, &now));
    checks.end()?;

    let run = site.run(cx, NAME, machine, &["--vars", vars.as_str()])?;
    let now = boot_id(machine);
    let mut checks = Checks::new("run 4");
    checks.add(cx, check_changed(&run, host));
    checks.add(cx, check_changed_ops(&run, &[AFTER_OP]));
    checks.add(cx, check_outcome(&run, MARKED_OP, Outcome::Unchanged));
    checks.add(cx, check_reboots(&run, 1));
    checks.add(cx, check_boot_changed(&run, &booted, &now));
    checks.add(cx, check_rebooted_for_the_mark(&run));
    checks.add(
        cx,
        expect(machine, "/etc/tp-reboot-after", "after=2", &cat_after),
    );
    checks.add(cx, expect(machine, MARK_FILE, "absent", PENDING_CMD));
    checks.end()?;
    let booted = now?;

    let run = site.run(cx, NAME, machine, &["--vars", vars.as_str()])?;
    let now = boot_id(machine);
    let mut checks = Checks::new("run 5");
    checks.add(cx, check_unchanged(&run, host));
    checks.add(cx, check_reboots(&run, 0));
    checks.add(cx, check_boot_same(&booted, &now));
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

/// The machine's boot id now, or why there is none to read.
fn boot_id(machine: &Machine) -> Result<String, String> {
    read_boot_id(sh(machine, BOOT_ID_CMD))
}

/// [`boot_id`] for what [`sh`] gave: a boot id is a line that is not empty.
fn read_boot_id(got: Result<String, ShError>) -> Result<String, String> {
    match got {
        Ok(id) if !id.is_empty() => Ok(id),
        Ok(_) => Err(format!("`{BOOT_ID_CMD}` printed nothing")),
        Err(e) => Err(e.to_string()),
    }
}

/// The log of `run` has `want` `reboot` events: the run rebooted the machine
/// that many times.
fn check_reboots(run: &SiteRun, want: usize) -> Checked {
    let found = run.reboots();
    if found == want {
        return Ok(format!("{found} reboot events"));
    }
    Err(format!(
        "wanted {want} reboot events; found {found}; {}",
        files(run)
    ))
}

/// The run rebooted the machine, and its log says the same as the machine:
/// the boot id read after the run (`now`) is not the one read before it
/// (`before`), and the run's one `reboot` event carries the two, `before` as
/// its old boot id and `now` as its new one. This is what the stream's
/// `boot id changed, shells reopened` says, held to the ids themselves.
fn check_boot_changed(run: &SiteRun, before: &str, now: &Result<String, String>) -> Checked {
    let now = match now {
        Ok(id) => id.as_str(),
        Err(e) => {
            return Err(format!(
                "wanted a new boot id after {before}; the boot id after the run is unreadable: {e}"
            ));
        }
    };
    if now == before {
        return Err(format!(
            "wanted a new boot id; found {before} before the run and after it, so the machine did not reboot; {}",
            files(run)
        ));
    }
    let events: Vec<&Event> = run
        .events()
        .iter()
        .filter(|e| matches!(e, Event::Reboot { .. }))
        .collect();
    let [
        Event::Reboot {
            down_s,
            old_boot_id,
            new_boot_id,
            ..
        },
    ] = events.as_slice()
    else {
        return Err(format!(
            "wanted one reboot event that carries the boot ids {before} -> {now}; found {} reboot events; {}",
            events.len(),
            files(run)
        ));
    };
    if old_boot_id == before && new_boot_id == now {
        return Ok(format!(
            "boot id changed ({before} -> {now}), and the reboot event carries both, down {down_s}s"
        ));
    }
    Err(format!(
        "wanted the reboot event to carry the boot ids read on the machine, {before} -> {now}; found {old_boot_id} -> {new_boot_id}; {}",
        files(run)
    ))
}

/// The machine did not reboot: the boot id read after the run (`now`) is
/// the one read before it (`before`).
fn check_boot_same(before: &str, now: &Result<String, String>) -> Checked {
    match now {
        Ok(id) if id == before => Ok(format!("boot id unchanged ({id})")),
        Ok(id) => Err(format!(
            "wanted the boot id to stay {before}; found {id}, so the machine rebooted"
        )),
        Err(e) => Err(format!(
            "wanted the boot id to stay {before}; the boot id after the run is unreadable: {e}"
        )),
    }
}

/// The run rebooted, and each reboot was for the marked file's op and
/// nothing else: the items of every `reboot` event are that one subject. In
/// run 4, whose marked op changes nothing, this is the mark run 3 left.
fn check_rebooted_for_the_mark(run: &SiteRun) -> Checked {
    let reboots: Vec<&[String]> = run
        .events()
        .iter()
        .filter_map(|e| match e {
            Event::Reboot { items, .. } => Some(items.as_slice()),
            _ => None,
        })
        .collect();
    if !reboots.is_empty() && reboots.iter().all(|items| *items == [MARK_SUBJECT]) {
        return Ok(format!(
            "the reboot was for {MARK_SUBJECT:?} and nothing else"
        ));
    }
    Err(format!(
        "wanted a reboot for {MARK_SUBJECT:?} and nothing else; found reboots for {reboots:?}; {}",
        files(run)
    ))
}

/// The detail of the host `host` in the closing object of `run`; none for a
/// host the run did not have.
fn closing_detail<'r>(run: &'r SiteRun, host: &str) -> Option<&'r str> {
    match run.closing() {
        Closing::Run { hosts } => hosts
            .iter()
            .find(|h| h.name == host)
            .map(|h| h.detail.as_str()),
        Closing::Check { .. } => None,
    }
}

/// The run stopped at the barrier: it exited 1, and in its closing object
/// the host `host` ended `reboot pending` with the detail `reboot pending at
/// barrier`.
fn check_stopped(run: &SiteRun, host: &str) -> Checked {
    let status = run.host_status(host);
    let detail = closing_detail(run, host);
    if run.exit() == 1 && status == Some(HostState::RebootPending) && detail == Some(STOPPED_DETAIL)
    {
        return Ok(format!(
            "exit 1, the host ended reboot pending, {STOPPED_DETAIL}"
        ));
    }
    Err(format!(
        "wanted exit 1 and the host {host} reboot pending with the detail {STOPPED_DETAIL:?}; found exit {}, the host {}, the detail {:?}; {}",
        run.exit(),
        status.map_or("not in the closing object", HostState::label),
        detail.unwrap_or_default(),
        files(run)
    ))
}

/// The log of `run` has one `reboot_pending` event of the host `host`: at the
/// barrier, with the cause `never` (the run was told not to reboot), for the
/// marked file's op and nothing else.
fn check_pending_at_barrier(run: &SiteRun, host: &str) -> Checked {
    let mut found = Vec::new();
    let mut held = 0;
    for e in run.events() {
        let Event::RebootPending {
            host: h,
            at,
            cause,
            items,
            ..
        } = e
        else {
            continue;
        };
        if h != host {
            continue;
        }
        let subjects: Vec<&str> = items.iter().map(|i| i.subject.as_str()).collect();
        if *at == RebootAt::Barrier
            && *cause == Some(RebootCause::Never)
            && subjects == [MARK_SUBJECT]
        {
            held += 1;
        }
        found.push(format!(
            "at the {} (cause {}) for {subjects:?}",
            at.label(),
            cause.map_or("none", RebootCause::label)
        ));
    }
    if held == 1 && found.len() == 1 {
        return Ok(format!("one reboot_pending event, {}", found[0]));
    }
    Err(format!(
        "wanted one reboot_pending event, at the barrier (cause never) for [{MARK_SUBJECT:?}]; found {found:?}; {}",
        files(run)
    ))
}

/// The mark file, whose lines [`sh`] gave, has a line that names the marked
/// file: the op that asked for the reboot is on record on the machine.
fn check_mark(got: Result<String, ShError>) -> Checked {
    match got {
        Ok(mark) if mark.lines().any(|l| l.contains(MARKED)) => {
            Ok(format!("{MARK_FILE} names {MARKED}: {mark:?}"))
        }
        Ok(mark) => Err(format!(
            "wanted a line of {MARK_FILE} that names {MARKED}; found {mark:?}"
        )),
        Err(e) => Err(format!(
            "wanted a line of {MARK_FILE} that names {MARKED}; {e}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;
    use std::rc::Rc;

    use telepatch::event::RunHost;
    use telepatch::facts::os::Os;
    use telepatch::report::RebootItem;
    use telepatch::testing::{FixtureHost, plan_events};
    use telepatch::vars::load_for;
    use telepatch_live::site::Vars;
    use telepatch_live::site::reboot::playbook;

    use super::super::fake::{self, HOST};
    use super::*;

    /// The machine's boot ids, in the order it has them: before run 1,
    /// after run 1's reboot, after run 4's.
    const BOOTS: [&str; 3] = ["boot-1", "boot-2", "boot-3"];
    /// Where the playbook's barrier is, as an event names it.
    const BARRIER_SITE: &str = "src/site/reboot.rs:47";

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

    /// A line of the mark, as an event carries it: the op `subject` of the
    /// playbook asked for a reboot.
    fn mark(subject: &str) -> RebootItem {
        RebootItem {
            subject: subject.into(),
            role: Some(NAME.into()),
            site: Some("src/site/reboot.rs:44".into()),
        }
    }

    /// The event of a host found marked for `subject`, at the barrier or at
    /// the end of the run. `cause` is why the run cannot reboot it, none
    /// when it can.
    fn pending(at: RebootAt, cause: Option<RebootCause>, subject: &str) -> Event {
        let barrier = at == RebootAt::Barrier;
        Event::RebootPending {
            host: HOST.into(),
            at,
            role: barrier.then(|| NAME.to_string()),
            barrier_site: barrier.then(|| BARRIER_SITE.to_string()),
            cause,
            items: vec![mark(subject)],
        }
    }

    /// The event of a run that stopped at the barrier under `--reboot never`.
    fn stopped() -> Event {
        Event::RebootStopped {
            host: HOST.into(),
            role: NAME.into(),
            barrier_site: Some(BARRIER_SITE.into()),
            cause: RebootCause::Never,
            items: vec![mark(MARK_SUBJECT)],
        }
    }

    /// The event of one reboot for `subject`, from the boot `old` to the
    /// boot `new`.
    fn rebooted(old: &str, new: &str, subject: &str) -> Event {
        Event::Reboot {
            host: HOST.into(),
            down_s: 31,
            old_boot_id: old.into(),
            new_boot_id: new.into(),
            items: vec![subject.into()],
        }
    }

    /// What a barrier that reboots for the marked file writes: the host is
    /// pending, then it rebooted from `old` to `new`.
    fn crossed(old: &str, new: &str) -> Vec<Event> {
        vec![
            pending(RebootAt::Barrier, None, MARK_SUBJECT),
            rebooted(old, new, MARK_SUBJECT),
        ]
    }

    /// A run of the playbook, in the order a run writes it: the marked
    /// file's op ended `marked`, the barrier wrote `barrier`, and the op
    /// after it ended `after`. The ids are the plan's.
    fn a_run(marked: Outcome, barrier: Vec<Event>, after: Outcome) -> fake::Fake {
        let mut run = fake::run().op(id_of(MARKED_OP), MARKED_OP, marked);
        for e in barrier {
            run = run.event(e);
        }
        run.op(id_of(AFTER_OP), AFTER_OP, after)
    }

    /// A first run: both files are written, and the barrier reboots once.
    fn run_1() -> fake::Run {
        a_run(
            Outcome::Changed,
            crossed(BOOTS[0], BOOTS[1]),
            Outcome::Changed,
        )
        .end(0, HostState::Changed)
    }

    /// A run that changes nothing: no mark, so the barrier writes nothing.
    fn nothing() -> fake::Run {
        a_run(Outcome::Unchanged, Vec::new(), Outcome::Unchanged).end(0, HostState::Ok)
    }

    /// The closing object's host of a run that wrote the marked file and
    /// did not run the op after the barrier: `status`, with `detail`.
    fn ended(status: HostState, detail: &str) -> RunHost {
        RunHost {
            name: HOST.into(),
            status,
            ok: 0,
            changed: 1,
            failed: 0,
            not_run: 1,
            detail: detail.into(),
        }
    }

    /// The events of a third run: a fresh mark, and `--reboot never` stops
    /// the host at the barrier.
    fn stops() -> fake::Fake {
        let never = Some(RebootCause::Never);
        a_run(
            Outcome::Changed,
            vec![pending(RebootAt::Barrier, never, MARK_SUBJECT), stopped()],
            Outcome::NotRun,
        )
    }

    /// A third run.
    fn run_3() -> fake::Run {
        stops().end_as(1, ended(HostState::RebootPending, STOPPED_DETAIL))
    }

    /// A fourth run: the marked file has its body already, the barrier
    /// reboots for the mark run 3 left, and the file after it is written.
    fn run_4() -> fake::Run {
        a_run(
            Outcome::Unchanged,
            crossed(BOOTS[1], BOOTS[2]),
            Outcome::Changed,
        )
        .end(0, HostState::Changed)
    }

    /// A boot id read on the machine.
    fn read(id: &str) -> Result<String, String> {
        Ok(id.to_string())
    }

    /// What [`sh`] gives for `cmd` when ssh could not connect at any try.
    fn no_ssh(cmd: &str) -> ShError {
        ShError::Failed {
            dest: HOST.into(),
            cmd: cmd.into(),
            status: ExitStatus::from_raw(255 << 8),
            tail: "ssh: connect to host 192.0.2.10 port 22: Connection refused".into(),
            tries: 20,
        }
    }

    #[test]
    fn the_ops_the_checks_name_are_the_two_ops_of_the_playbooks_plan() {
        let descs: Vec<String> = planned().into_iter().map(|(_, d)| d).collect();
        assert_eq!(descs, [MARKED_OP, AFTER_OP]);
        assert_eq!(MARKED_OP, format!("file {MARKED} content"));
        assert_eq!(AFTER_OP, format!("file {AFTER} content"));
        assert_eq!(MARK_SUBJECT, format!("file {MARKED}"));
        // both reads of the mark file name it
        assert!(PENDING_CMD.starts_with(&format!("test -e {MARK_FILE} && ")));
        assert_eq!(MARK_CMD, format!("sudo -n cat {MARK_FILE}"));
    }

    #[test]
    fn run_3s_vars_give_both_files_a_new_body_and_change_no_other_playbooks_vars() {
        let own = vars("");
        assert_eq!(own.reboot.marked, "marked=1\n");
        assert_eq!(own.reboot.after, "after=1\n");
        let third = vars(VARS_RUN_3);
        assert_eq!(third.reboot.marked, "marked=2\n");
        assert_eq!(third.reboot.after, "after=2\n");
        assert_eq!(third.services, own.services);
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
    fn a_boot_id_is_the_line_the_machine_printed_and_no_line_or_a_failed_read_is_none() {
        assert_eq!(read_boot_id(Ok(BOOTS[0].to_string())), read(BOOTS[0]));
        assert_eq!(
            read_boot_id(Ok(String::new())).unwrap_err(),
            "`cat /proc/sys/kernel/random/boot_id` printed nothing"
        );
        let e = read_boot_id(Err(no_ssh(BOOT_ID_CMD))).unwrap_err();
        assert!(
            e.starts_with(&format!(
                "`{BOOT_ID_CMD}` on {HOST} failed (exit status: 255) at each of 20 tries; "
            )),
            "{e}"
        );
    }

    #[test]
    fn run_1_passes_one_reboot_with_the_boot_ids_the_machine_had_and_refuses_a_second_reboot_event()
    {
        let good = run_1();
        assert!(check_changed(&good, HOST).is_ok());
        assert!(check_changed_ops(&good, &[MARKED_OP, AFTER_OP]).is_ok());
        assert_eq!(check_reboots(&good, 1).unwrap(), "1 reboot events");
        assert_eq!(
            check_boot_changed(&good, BOOTS[0], &read(BOOTS[1])).unwrap(),
            "boot id changed (boot-1 -> boot-2), and the reboot event carries both, down 31s"
        );
        assert_eq!(
            check_rebooted_for_the_mark(&good).unwrap(),
            "the reboot was for \"file /etc/tp-reboot-marked\" and nothing else"
        );
        // the fault: a second reboot event
        let mut twice = crossed(BOOTS[0], BOOTS[1]);
        twice.push(rebooted(BOOTS[1], BOOTS[2], MARK_SUBJECT));
        let twice = a_run(Outcome::Changed, twice, Outcome::Changed).end(0, HostState::Changed);
        assert_eq!(
            check_reboots(&twice, 1).unwrap_err(),
            format!(
                "wanted 1 reboot events; found 2; log {}, output {}",
                twice.log().display(),
                twice.out().display()
            )
        );
        assert_eq!(
            check_boot_changed(&twice, BOOTS[0], &read(BOOTS[2])).unwrap_err(),
            format!(
                "wanted one reboot event that carries the boot ids boot-1 -> boot-3; found 2 reboot events; log {}, output {}",
                twice.log().display(),
                twice.out().display()
            )
        );
        // the fault: the run wrote both files and did not reboot
        let none = a_run(Outcome::Changed, Vec::new(), Outcome::Changed).end(0, HostState::Changed);
        let e = check_reboots(&none, 1).unwrap_err();
        assert!(
            e.starts_with("wanted 1 reboot events; found 0; log "),
            "{e}"
        );
        assert_eq!(
            check_boot_changed(&none, BOOTS[0], &read(BOOTS[0])).unwrap_err(),
            format!(
                "wanted a new boot id; found boot-1 before the run and after it, so the machine did not reboot; log {}, output {}",
                none.log().display(),
                none.out().display()
            )
        );
        let e = check_boot_changed(&none, BOOTS[0], &read(BOOTS[1])).unwrap_err();
        assert!(e.contains("found 0 reboot events; log "), "{e}");
        let e = check_rebooted_for_the_mark(&none).unwrap_err();
        assert!(e.contains("found reboots for []; log "), "{e}");
        // the fault: the log says a reboot and the machine's boot id stayed
        let e = check_boot_changed(&good, BOOTS[0], &read(BOOTS[0])).unwrap_err();
        assert!(e.contains("so the machine did not reboot"), "{e}");
        // the fault: the event's boot ids are not the machine's
        for (before, now) in [(BOOTS[2], BOOTS[1]), (BOOTS[0], BOOTS[2])] {
            assert_eq!(
                check_boot_changed(&good, before, &read(now)).unwrap_err(),
                format!(
                    "wanted the reboot event to carry the boot ids read on the machine, {before} -> {now}; found boot-1 -> boot-2; log {}, output {}",
                    good.log().display(),
                    good.out().display()
                )
            );
        }
        // the fault: the machine did not answer after the run
        let unread = read_boot_id(Err(no_ssh(BOOT_ID_CMD)));
        let e = check_boot_changed(&good, BOOTS[0], &unread).unwrap_err();
        assert!(
            e.starts_with(
                "wanted a new boot id after boot-1; the boot id after the run is unreadable: `cat "
            ),
            "{e}"
        );
        // the fault: the reboot was for something the playbook did not mark
        let other = vec![
            pending(RebootAt::Barrier, None, "pkg linux-generic"),
            rebooted(BOOTS[0], BOOTS[1], "pkg linux-generic"),
        ];
        let other = a_run(Outcome::Changed, other, Outcome::Changed).end(0, HostState::Changed);
        assert_eq!(
            check_rebooted_for_the_mark(&other).unwrap_err(),
            format!(
                "wanted a reboot for \"file /etc/tp-reboot-marked\" and nothing else; found reboots for [[\"pkg linux-generic\"]]; log {}, output {}",
                other.log().display(),
                other.out().display()
            )
        );
    }

    #[test]
    fn runs_2_and_5_pass_when_nothing_changed_and_nothing_rebooted_and_refuse_a_changed_op_or_a_reboot()
     {
        let good = nothing();
        assert!(check_unchanged(&good, HOST).is_ok());
        assert_eq!(check_reboots(&good, 0).unwrap(), "0 reboot events");
        assert_eq!(
            check_boot_same(BOOTS[1], &read(BOOTS[1])).unwrap(),
            "boot id unchanged (boot-2)"
        );
        // the fault: an op changed in a run that must change nothing
        let again =
            a_run(Outcome::Changed, Vec::new(), Outcome::Unchanged).end(0, HostState::Changed);
        let e = check_unchanged(&again, HOST).unwrap_err();
        assert!(
            e.contains("the ops that changed [\"file /etc/tp-reboot-marked content\"]"),
            "{e}"
        );
        // the fault: a reboot in a run that changed nothing
        let rebooted = a_run(
            Outcome::Unchanged,
            crossed(BOOTS[1], BOOTS[2]),
            Outcome::Unchanged,
        )
        .end(0, HostState::Ok);
        assert!(check_unchanged(&rebooted, HOST).is_ok());
        assert_eq!(
            check_reboots(&rebooted, 0).unwrap_err(),
            format!(
                "wanted 0 reboot events; found 1; log {}, output {}",
                rebooted.log().display(),
                rebooted.out().display()
            )
        );
        // the fault: the machine's boot id moved
        assert_eq!(
            check_boot_same(BOOTS[1], &read(BOOTS[2])).unwrap_err(),
            "wanted the boot id to stay boot-2; found boot-3, so the machine rebooted"
        );
        // the fault: the machine did not answer after the run
        let unread = read_boot_id(Err(no_ssh(BOOT_ID_CMD)));
        let e = check_boot_same(BOOTS[1], &unread).unwrap_err();
        assert!(
            e.starts_with(
                "wanted the boot id to stay boot-2; the boot id after the run is unreadable: `cat "
            ),
            "{e}"
        );
    }

    #[test]
    fn run_3_passes_a_stop_at_the_barrier_and_refuses_a_run_that_crossed_it_or_ended_another_way() {
        let good = run_3();
        assert_eq!(
            check_stopped(&good, HOST).unwrap(),
            "exit 1, the host ended reboot pending, reboot pending at barrier"
        );
        assert_eq!(
            check_pending_at_barrier(&good, HOST).unwrap(),
            "one reboot_pending event, at the barrier (cause never) for [\"file /etc/tp-reboot-marked\"]"
        );
        assert!(check_changed_ops(&good, &[MARKED_OP]).is_ok());
        assert!(check_outcome(&good, AFTER_OP, Outcome::NotRun).is_ok());
        assert!(check_reboots(&good, 0).is_ok());
        // the fault: --reboot never was not obeyed, and the run crossed the barrier
        let crossing = run_1();
        assert_eq!(
            check_stopped(&crossing, HOST).unwrap_err(),
            format!(
                "wanted exit 1 and the host {HOST} reboot pending with the detail \"reboot pending at barrier\"; found exit 0, the host changed, the detail \"\"; log {}, output {}",
                crossing.log().display(),
                crossing.out().display()
            )
        );
        assert_eq!(
            check_pending_at_barrier(&crossing, HOST).unwrap_err(),
            format!(
                "wanted one reboot_pending event, at the barrier (cause never) for [\"file /etc/tp-reboot-marked\"]; found [\"at the barrier (cause none) for [\\\"file /etc/tp-reboot-marked\\\"]\"]; log {}, output {}",
                crossing.log().display(),
                crossing.out().display()
            )
        );
        assert!(check_outcome(&crossing, AFTER_OP, Outcome::NotRun).is_err());
        assert!(check_reboots(&crossing, 0).is_err());
        // the fault: exit 1 for another reason
        let failed = stops().end_as(1, ended(HostState::Failed, "role reboot: sh false (rc 1)"));
        let e = check_stopped(&failed, HOST).unwrap_err();
        assert!(
            e.contains(
                "found exit 1, the host failed, the detail \"role reboot: sh false (rc 1)\"; log "
            ),
            "{e}"
        );
        // the fault: pending, and the closing object does not say where
        let nowhere = stops().end_as(1, ended(HostState::RebootPending, ""));
        let e = check_stopped(&nowhere, HOST).unwrap_err();
        assert!(
            e.contains("found exit 1, the host reboot pending, the detail \"\"; log "),
            "{e}"
        );
        // the fault: pending at the barrier, and the run exited 0
        let quiet = stops().end_as(0, ended(HostState::RebootPending, STOPPED_DETAIL));
        let e = check_stopped(&quiet, HOST).unwrap_err();
        assert!(e.contains("found exit 0, the host reboot pending, "), "{e}");
        // a run of another host is not this host's
        let e = check_stopped(&good, "bot@192.0.2.11").unwrap_err();
        assert!(
            e.contains("the host not in the closing object, the detail \"\"; log "),
            "{e}"
        );
        assert!(check_pending_at_barrier(&good, "bot@192.0.2.11").is_err());
        // the fault: the barrier wrote no reboot_pending event
        let silent = a_run(Outcome::Changed, vec![stopped()], Outcome::NotRun)
            .end_as(1, ended(HostState::RebootPending, STOPPED_DETAIL));
        let e = check_pending_at_barrier(&silent, HOST).unwrap_err();
        assert!(e.contains("; found []; log "), "{e}");
        // the fault: the mark was found at the end of the run, past the barrier
        let never = Some(RebootCause::Never);
        let late = a_run(Outcome::Changed, Vec::new(), Outcome::Changed)
            .event(pending(RebootAt::End, never, MARK_SUBJECT))
            .end(0, HostState::Changed);
        let e = check_pending_at_barrier(&late, HOST).unwrap_err();
        assert!(e.contains("found [\"at the end (cause never) for "), "{e}");
        // the fault: the host is pending for something the playbook did not mark
        let other = a_run(
            Outcome::Changed,
            vec![pending(RebootAt::Barrier, never, "pkg linux-generic")],
            Outcome::NotRun,
        )
        .end_as(1, ended(HostState::RebootPending, STOPPED_DETAIL));
        let e = check_pending_at_barrier(&other, HOST).unwrap_err();
        assert!(
            e.contains("found [\"at the barrier (cause never) for [\\\"pkg linux-generic\\\"]\"]"),
            "{e}"
        );
        // the fault: two reboot_pending events
        let twice = stops()
            .event(pending(RebootAt::Barrier, never, MARK_SUBJECT))
            .end_as(1, ended(HostState::RebootPending, STOPPED_DETAIL));
        assert!(check_pending_at_barrier(&twice, HOST).is_err());
    }

    #[test]
    fn the_mark_file_must_hold_a_line_that_names_the_marked_file() {
        let line = "file /etc/tp-reboot-marked\treboot\tsrc/site/reboot.rs:44";
        assert_eq!(
            check_mark(Ok(line.to_string())).unwrap(),
            "/run/telepatch/reboot-pending names /etc/tp-reboot-marked: \"file /etc/tp-reboot-marked\\treboot\\tsrc/site/reboot.rs:44\""
        );
        // a mark of an earlier line and the marked file's after it
        assert!(check_mark(Ok(format!("pkg linux-generic\n{line}"))).is_ok());
        // the fault: the mark is for something else
        assert_eq!(
            check_mark(Ok("pkg linux-generic\tkernel\t".to_string())).unwrap_err(),
            "wanted a line of /run/telepatch/reboot-pending that names /etc/tp-reboot-marked; found \"pkg linux-generic\\tkernel\\t\""
        );
        // the fault: the mark file is empty
        assert!(check_mark(Ok(String::new())).is_err());
        // the fault: there is no mark file to read
        let gone = ShError::Failed {
            dest: HOST.into(),
            cmd: MARK_CMD.into(),
            status: ExitStatus::from_raw(1 << 8),
            tail: "cat: /run/telepatch/reboot-pending: No such file or directory".into(),
            tries: 1,
        };
        let e = check_mark(Err(gone)).unwrap_err();
        assert!(
            e.starts_with(&format!(
                "wanted a line of /run/telepatch/reboot-pending that names /etc/tp-reboot-marked; `{MARK_CMD}` on {HOST} failed (exit status: 1); the end of its stderr:"
            )),
            "{e}"
        );
        assert!(e.ends_with("No such file or directory"), "{e}");
    }

    #[test]
    fn run_4_passes_a_reboot_from_the_mark_run_3_left_and_refuses_a_marked_op_that_changed() {
        let good = run_4();
        assert!(check_changed(&good, HOST).is_ok());
        assert!(check_changed_ops(&good, &[AFTER_OP]).is_ok());
        assert_eq!(
            check_outcome(&good, MARKED_OP, Outcome::Unchanged).unwrap(),
            "the op \"file /etc/tp-reboot-marked content\" ended Unchanged"
        );
        assert!(check_reboots(&good, 1).is_ok());
        assert_eq!(
            check_boot_changed(&good, BOOTS[1], &read(BOOTS[2])).unwrap(),
            "boot id changed (boot-2 -> boot-3), and the reboot event carries both, down 31s"
        );
        assert!(check_rebooted_for_the_mark(&good).is_ok());
        // the fault: the marked op changed again, so the reboot is this run's own mark
        let fresh = a_run(
            Outcome::Changed,
            crossed(BOOTS[1], BOOTS[2]),
            Outcome::Changed,
        )
        .end(0, HostState::Changed);
        let e = check_outcome(&fresh, MARKED_OP, Outcome::Unchanged).unwrap_err();
        assert!(e.contains("to end Unchanged; found Changed"), "{e}");
        assert!(check_changed_ops(&fresh, &[AFTER_OP]).is_err());
        // the fault: the mark run 3 left was lost, and nothing rebooted
        let lost =
            a_run(Outcome::Unchanged, Vec::new(), Outcome::Changed).end(0, HostState::Changed);
        assert!(check_changed(&lost, HOST).is_ok());
        let e = check_reboots(&lost, 1).unwrap_err();
        assert!(
            e.starts_with("wanted 1 reboot events; found 0; log "),
            "{e}"
        );
        assert!(check_boot_changed(&lost, BOOTS[1], &read(BOOTS[1])).is_err());
        assert!(check_rebooted_for_the_mark(&lost).is_err());
        // the fault: the run stopped at the barrier again
        let held = run_3();
        let e = check_changed(&held, HOST).unwrap_err();
        assert!(
            e.contains("found exit 1, the host reboot pending; log "),
            "{e}"
        );
    }
}
