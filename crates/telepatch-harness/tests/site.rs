//! A site binary's run is started as a process with `--log`, and its log is
//! read back into the engine's own event type. The site binary here is a
//! stub that logs its arguments, prints on both streams, writes the log the
//! test put beside it and exits with the code the test chose. The logs are
//! built from `Event` values, so the tests move with the type.

mod support;

use std::path::PathBuf;

use support::{calls, site_stub, write_log};
use telepatch::event::{CheckHost, Event, HostState, RunHost};
use telepatch_harness::{Case, Closing, Machine, Providers, Site, SiteError, SiteRun, run_with};

const DEST: &str = "bot@192.0.2.10";
const LABEL: &str = "20261223t150946z";

struct Fixture {
    _tmp: tempfile::TempDir,
    bin: PathBuf,
    case: PathBuf,
    site: Site,
    providers: Providers,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    let case = tmp.path().join("case");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&case).unwrap();
    let site = Site::new(site_stub(&bin));
    let providers = Providers::resolve(tmp.path(), None, None);
    Fixture {
        _tmp: tmp,
        bin,
        case,
        site,
        providers,
    }
}

impl Fixture {
    /// The next run writes these events as its log and exits with `exit`.
    fn next(&self, events: &[Event], exit: i32) {
        write_log(&self.bin.join("next.jsonl"), events);
        std::fs::write(self.bin.join("exit"), exit.to_string()).unwrap();
    }

    fn run(&self, m: &Machine, extra: &[&str]) -> Result<SiteRun, SiteError> {
        self.site
            .run_in(&self.case, &self.providers, "web", m, extra)
    }
}

fn machine() -> Machine {
    Machine::new(DEST, Vec::new()).unwrap()
}

fn host(name: &str, status: HostState, changed: usize) -> RunHost {
    RunHost {
        name: name.to_string(),
        status,
        ok: 3,
        changed,
        failed: 0,
        not_run: 0,
        detail: String::new(),
    }
}

/// An apply on two hosts: two daemon reloads and one reboot on the first,
/// two ops changed on it and one on the second.
fn apply(exit: i32) -> Vec<Event> {
    vec![
        Event::HostOpen { host: DEST.into() },
        Event::HostOpen {
            host: "bot@192.0.2.11".into(),
        },
        Event::DaemonReload {
            host: DEST.into(),
            window: 1,
            rc: 0,
            reason: "unit changed".into(),
            op: Some(2),
        },
        Event::Reboot {
            host: DEST.into(),
            down_s: 12,
            old_boot_id: "a".into(),
            new_boot_id: "b".into(),
            items: vec!["kernel".into()],
        },
        Event::DaemonReload {
            host: DEST.into(),
            window: 2,
            rc: 0,
            reason: "end of window".into(),
            op: None,
        },
        Event::HostStatus {
            host: DEST.into(),
            status: HostState::Changed,
            detail: String::new(),
        },
        Event::HostStatus {
            host: "bot@192.0.2.11".into(),
            status: HostState::Failed,
            detail: "op 3 failed".into(),
        },
        Event::Run {
            exit,
            hosts: vec![
                host(DEST, HostState::Changed, 2),
                host("bot@192.0.2.11", HostState::Failed, 1),
            ],
        },
    ]
}

/// A check on one host that will change four things and could not check
/// two: what prepare found, one of the ops that would change, a package
/// from another source whose version would change, and the closing object.
fn check(exit: i32) -> Vec<Event> {
    vec![
        Event::HostOpen { host: DEST.into() },
        Event::WillCreate {
            host: DEST.into(),
            window: 1,
            kind: "file".into(),
            name: "/etc/example".into(),
            detail: None,
        },
        Event::WillUpdate {
            host: DEST.into(),
            window: 1,
            source: "script".into(),
            user: "root".into(),
            name: "tool".into(),
            installed: None,
            wanted: "2.0.0".into(),
        },
        Event::WillChange {
            host: DEST.into(),
            window: 1,
            id: 1,
            role: "base".into(),
            op: "file /etc/example".into(),
            verb: "will create".into(),
        },
        Event::HostStatus {
            host: DEST.into(),
            status: HostState::Changed,
            detail: String::new(),
        },
        Event::Check {
            exit,
            will_change: 4,
            ok: 7,
            blocked: 0,
            not_checked: 2,
            hosts: vec![CheckHost {
                name: DEST.into(),
                status: HostState::Changed,
                will_change: 4,
                ok: 7,
                blocked: 0,
                not_checked: 2,
                detail: String::new(),
            }],
        },
    ]
}

#[test]
fn the_argv_is_run_the_playbook_the_machine_the_log_then_what_the_caller_adds() {
    let f = fixture();
    f.next(&apply(0), 0);
    let m = Machine::new(
        DEST,
        vec![
            "IdentitiesOnly=yes".into(),
            "UserKnownHostsFile=/dev/null".into(),
        ],
    )
    .unwrap();
    f.run(&m, &["--vars", "vars.toml", "--check"]).unwrap();
    let log = f.case.join("run1.jsonl");
    assert_eq!(
        calls(&f.bin.join("site")),
        vec![format!(
            "[run][web][--host][{DEST}][--ssh-option][IdentitiesOnly=yes]\
             [--ssh-option][UserKnownHostsFile=/dev/null][--log][{}][--vars][vars.toml][--check]",
            log.display()
        )]
    );
    assert_eq!(
        std::fs::read_to_string(f.bin.join("site.stdin")).unwrap(),
        ""
    );
}

#[test]
fn runs_are_numbered_from_1_in_the_case_directory_across_site_values() {
    let f = fixture();
    f.next(&apply(0), 0);
    let first = f.run(&machine(), &[]).unwrap();
    f.next(&apply(1), 1);
    let second = f.run(&machine(), &[]).unwrap();
    // a second site value in the same case directory goes on from there
    let other = Site::new(f.bin.join("site"));
    f.next(&check(0), 0);
    let third = other
        .run_in(&f.case, &f.providers, "web", &machine(), &[])
        .unwrap();
    for (n, r) in [(1, &first), (2, &second), (3, &third)] {
        assert_eq!(r.log(), f.case.join(format!("run{n}.jsonl")));
        assert_eq!(r.out(), f.case.join(format!("run{n}.out")));
        assert!(r.log().is_file() && r.out().is_file());
    }
    assert_eq!((first.exit(), second.exit(), third.exit()), (0, 1, 0));
    let logs: Vec<String> = calls(&f.bin.join("site"))
        .iter()
        .map(|c| c.split("][--log][").nth(1).unwrap().to_string())
        .collect();
    assert_eq!(
        logs,
        (1..=3)
            .map(|n| format!("{}]", f.case.join(format!("run{n}.jsonl")).display()))
            .collect::<Vec<_>>()
    );
}

#[test]
fn the_out_file_holds_both_streams_in_order_and_the_provider_variables_reach_the_site() {
    let f = fixture();
    f.next(&apply(0), 0);
    let r = f.run(&machine(), &[]).unwrap();
    assert_eq!(
        std::fs::read_to_string(r.out()).unwrap(),
        format!(
            "out one\nerr one\nout two machine={} docker={}\n",
            f.providers.machine_path().display(),
            f.providers.docker_path().display()
        )
    );
}

#[test]
fn an_apply_returns_its_exit_code_its_events_and_the_run_object() {
    let f = fixture();
    let log = apply(2);
    f.next(&log, 2);
    let r = f.run(&machine(), &[]).unwrap();
    assert_eq!(r.exit(), 2);
    assert_eq!(r.events(), &log[..log.len() - 1]);
    let Event::Run { hosts, .. } = log.last().unwrap().clone() else {
        unreachable!()
    };
    assert_eq!(r.closing(), &Closing::Run { hosts });
}

#[test]
fn a_check_returns_its_exit_code_its_events_and_the_check_object() {
    let f = fixture();
    let log = check(0);
    f.next(&log, 0);
    let r = f.run(&machine(), &["--check"]).unwrap();
    assert_eq!(r.exit(), 0);
    assert_eq!(r.events(), &log[..log.len() - 1]);
    let Event::Check {
        will_change,
        ok,
        blocked,
        not_checked,
        hosts,
        ..
    } = log.last().unwrap().clone()
    else {
        unreachable!()
    };
    assert_eq!(not_checked, 2);
    assert_eq!(
        r.closing(),
        &Closing::Check {
            will_change,
            ok,
            blocked,
            not_checked,
            hosts
        }
    );
    // The objects of the ops that would change are among the events.
    assert_eq!(
        r.events()
            .iter()
            .filter(|e| e.name() == "will_change")
            .count(),
        1
    );
}

#[test]
fn the_helpers_answer_from_the_events_and_the_closing_object() {
    let f = fixture();
    f.next(&apply(1), 1);
    let a = f.run(&machine(), &[]).unwrap();
    assert_eq!(a.reboots(), 1);
    assert_eq!(a.daemon_reloads(), 2);
    assert_eq!(
        a.changed(),
        3,
        "an apply: the ops changed, summed over the hosts"
    );
    assert_eq!(a.host_status(DEST), Some(HostState::Changed));
    assert_eq!(a.host_status("bot@192.0.2.11"), Some(HostState::Failed));
    assert_eq!(a.host_status("bot@192.0.2.99"), None);

    f.next(&check(0), 0);
    let c = f.run(&machine(), &["--check"]).unwrap();
    assert_eq!(c.reboots(), 0);
    assert_eq!(c.daemon_reloads(), 0);
    assert_eq!(c.changed(), 4, "a check: the things it will change");
    assert_eq!(c.host_status(DEST), Some(HostState::Changed));

    // a second run that changed nothing
    let mut quiet = vec![Event::HostOpen { host: DEST.into() }];
    quiet.push(Event::Run {
        exit: 0,
        hosts: vec![host(DEST, HostState::Ok, 0)],
    });
    f.next(&quiet, 0);
    let q = f.run(&machine(), &[]).unwrap();
    assert!(q.changed() == 0 && q.reboots() == 0);
    assert_eq!(q.host_status(DEST), Some(HostState::Ok));
}

#[test]
fn a_closing_exit_that_is_not_the_process_exit_is_an_error_naming_the_log() {
    let f = fixture();
    f.next(&apply(0), 1);
    let e = f.run(&machine(), &[]).unwrap_err().to_string();
    let log = f.case.join("run1.jsonl");
    assert_eq!(
        e,
        format!(
            "{}: the closing object says exit 0, but the process exited 1",
            log.display()
        )
    );
}

#[test]
fn a_bad_log_from_the_process_is_an_error_naming_the_file_and_line() {
    let f = fixture();
    let mut text = Event::HostOpen { host: DEST.into() }.line();
    text.push_str("\nnot json\n");
    std::fs::write(f.bin.join("next.jsonl"), text).unwrap();
    let e = f.run(&machine(), &[]).unwrap_err().to_string();
    let at = format!("{}:2: ", f.case.join("run1.jsonl").display());
    assert!(e.starts_with(&at), "{e}");
    assert!(!e.contains('\n'), "{e}");
}

#[test]
fn a_log_never_written_is_an_error_that_points_at_the_out_file() {
    let f = fixture();
    std::fs::write(f.bin.join("exit"), "2").unwrap();
    let e = f.run(&machine(), &["--bogus"]).unwrap_err().to_string();
    let log = f.case.join("run1.jsonl");
    let out = f.case.join("run1.out");
    assert_eq!(
        e,
        format!(
            "{} exited 2 and never wrote its log {} (exit 2 is a usage error, \
             found before the log is opened): it printed \"out one\"; all of it is in {}",
            f.bin.join("site").display(),
            log.display(),
            out.display()
        )
    );
}

#[test]
fn a_site_ended_by_a_signal_is_an_error() {
    let f = fixture();
    f.next(&apply(0), 0);
    std::fs::write(f.bin.join("kill"), "").unwrap();
    let e = f.run(&machine(), &[]).unwrap_err().to_string();
    assert_eq!(
        e,
        format!(
            "{} was ended by signal 15; what it printed is in {}",
            f.bin.join("site").display(),
            f.case.join("run1.out").display()
        )
    );
}

#[test]
fn a_site_binary_that_cannot_start_is_an_error_naming_it() {
    let f = fixture();
    let missing = f.bin.join("no-such-site");
    let e = Site::new(&missing)
        .run_in(&f.case, &f.providers, "web", &machine(), &[])
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with(&format!(
            "cannot start the site binary {}: ",
            missing.display()
        )),
        "{e}"
    );
    assert!(!e.contains('\n'), "{e}");
}

#[test]
fn a_case_runs_its_site_through_the_context_into_the_case_directory() {
    let f = fixture();
    f.next(&apply(0), 0);
    let start = f.bin.parent().unwrap().to_path_buf();
    let site = f.bin.join("site");
    let cases = [Case::new("site_run", move |cx| {
        let r = Site::new(&site).run(cx, "web", &machine(), &[])?;
        if r.log() != cx.dir().join("run1.jsonl") || r.changed() != 3 {
            return Err(format!("unexpected run: {}", r.log().display()).into());
        }
        Ok(())
    })];
    let mut out = Vec::new();
    let code = run_with(
        &cases,
        &["t".to_string()],
        &start,
        &f.providers,
        LABEL,
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(code, 0, "{out}");
    assert!(
        start
            .join("target/harness")
            .join(LABEL)
            .join("site_run/run1.out")
            .is_file()
    );
}
