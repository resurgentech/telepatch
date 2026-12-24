//! The runner runs the cases it is given, in order and one at a time, and
//! each passes or fails. The tests call the runner's function of its inputs
//! in this process, with a stub machine provider that logs its calls and
//! whose behaviour is set by marker files beside it; the signal test runs it
//! in a child process.

mod support;

use std::path::{Path, PathBuf};

use support::{CHILD_DIR, ChildTest, calls, stub};
use telepatch_harness::{Case, CaseResult, Context, Providers, machine_definition_hash, run_with};

const MACHINE: &str = r#"{"dest": "bot@192.0.2.10", "ssh_options": ["IdentitiesOnly=yes"]}"#;
const LABEL: &str = "20261223t150946z";

/// A machine provider at `<dir>/provider` that logs each call to
/// `<dir>/provider.calls`. `check` writes a line to stderr, and fails with
/// `<dir>/check-fails`; `up` fails with `<dir>/up-fails` and `down` with
/// `<dir>/down-fails`.
fn provider(dir: &Path) -> PathBuf {
    let d = dir.display();
    let body = format!(
        r#"d='{d}'
case "$1" in
check)
    echo "checking the machine provider" >&2
    if [ -f "$d/check-fails" ]; then echo "the lab is asleep" >&2; exit 1; fi
    ;;
up)
    if [ -f "$d/up-fails" ]; then echo "no room for $3" >&2; exit 1; fi
    printf '%s' '{MACHINE}'
    ;;
down)
    if [ -f "$d/down-fails" ]; then echo "cannot reach the host of $3" >&2; exit 1; fi
    ;;
esac"#
    );
    stub(dir, "provider", &body)
}

fn touch(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), "").unwrap();
}

fn providers(dir: &Path, provider: &Path) -> Providers {
    Providers::resolve(dir, Some(provider.as_os_str()), None)
}

/// The provider's calls, short: `check`, `up <name>`, `down <name>`.
fn log(provider: &Path) -> Vec<String> {
    calls(provider)
        .iter()
        .map(|c| {
            let parts: Vec<&str> = c
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split("][")
                .collect();
            match parts.as_slice() {
                [call, "--name", name, ..] => format!("{call} {name}"),
                _ => parts.join(" "),
            }
        })
        .collect()
}

/// The machine name of a case in this run.
fn name(case: &str) -> String {
    format!("{}-{LABEL}", case.replace('_', "-"))
}

struct Ran {
    code: u8,
    out: String,
}

impl Ran {
    /// The PASS and FAIL lines, in order.
    fn results(&self) -> Vec<&str> {
        self.out
            .lines()
            .filter(|l| l.starts_with("PASS ") || l.starts_with("FAIL "))
            .collect()
    }
}

fn run(cases: &[Case], args: &[&str], start: &Path, providers: &Providers) -> Ran {
    let args: Vec<String> = std::iter::once("runner")
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    let mut out = Vec::new();
    let code = run_with(cases, &args, start, providers, LABEL, &mut out);
    Ran {
        code,
        out: String::from_utf8(out).unwrap(),
    }
}

fn with_machine(cx: &mut Context) -> CaseResult {
    let m = cx.machine(1, None)?;
    if m.dest() != "bot@192.0.2.10" {
        return Err(format!("the machine is {}", m.dest()).into());
    }
    Ok(())
}

fn passes(_: &mut Context) -> CaseResult {
    Ok(())
}

fn never_runs(_: &mut Context) -> CaseResult {
    panic!("this case must not run")
}

#[test]
fn cases_run_in_the_order_given_one_at_a_time_and_all_passing_exits_0() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let cases = [
        Case::new("case_c", with_machine),
        Case::new("case_a", with_machine),
        Case::new("case_b", with_machine),
    ];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        r.results(),
        vec!["PASS case_c", "PASS case_a", "PASS case_b"],
        "{}",
        r.out
    );
    assert_eq!(
        log(&s),
        vec![
            "check".to_string(),
            format!("up {}", name("case_c")),
            format!("down {}", name("case_c")),
            format!("up {}", name("case_a")),
            format!("down {}", name("case_a")),
            format!("up {}", name("case_b")),
            format!("down {}", name("case_b")),
        ]
    );
}

#[test]
fn check_runs_once_in_a_run_before_the_first_up() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let cases = [
        Case::new("first", passes),
        Case::new("second", with_machine),
        Case::new("third", with_machine),
    ];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 0, "{}", r.out);
    let l = log(&s);
    assert_eq!(l.iter().filter(|c| *c == "check").count(), 1, "{l:?}");
    assert_eq!(l[0], "check", "{l:?}");
    assert_eq!(l[1], format!("up {}", name("second")), "{l:?}");
    assert_eq!(l.len(), 5, "{l:?}");
}

#[test]
fn a_name_selects_the_cases_it_is_a_substring_of() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let cases = [
        Case::new("alpha_one", passes),
        Case::new("beta", never_runs),
        Case::new("two_alpha", passes),
    ];
    let r = run(&cases, &["alpha"], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        r.results(),
        vec!["PASS alpha_one", "PASS two_alpha"],
        "{}",
        r.out
    );
    assert!(!r.out.contains("beta"), "{}", r.out);
}

#[test]
fn list_prints_the_names_in_order_and_runs_nothing() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    let cases = [
        Case::new("alpha_one", never_runs),
        Case::new("beta", never_runs),
        Case::new("two_alpha", never_runs),
    ];
    let r = run(&cases, &["--list"], d.path(), &p);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.out, "alpha_one\nbeta\ntwo_alpha\n");
    for args in [["--list", "alpha"], ["alpha", "--list"]] {
        let r = run(&cases, &args, d.path(), &p);
        assert_eq!(r.code, 0, "{}", r.out);
        assert_eq!(r.out, "alpha_one\ntwo_alpha\n");
    }
    assert!(calls(&s).is_empty(), "{:?}", calls(&s));
    assert!(!d.path().join("target").exists());
}

#[test]
fn a_name_that_matches_nothing_exits_1_and_says_so() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    let cases = [Case::new("alpha", never_runs)];
    for args in [&["gamma"][..], &["--list", "gamma"][..]] {
        let r = run(&cases, args, d.path(), &p);
        assert_eq!(r.code, 1, "{}", r.out);
        assert!(r.out.contains("no case matches \"gamma\""), "{}", r.out);
        assert!(r.results().is_empty(), "{}", r.out);
    }
    assert!(calls(&s).is_empty(), "{:?}", calls(&s));
}

#[test]
fn no_case_at_all_exits_1() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let r = run(&[], &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(r.out.contains("no case to run"), "{}", r.out);
}

#[test]
fn any_other_argument_is_a_usage_error() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    let cases = [Case::new("alpha", never_runs)];
    for args in [
        &["--keep"][..],
        &["alpha", "beta"][..],
        &["--list", "--list"][..],
        &[""][..],
    ] {
        let r = run(&cases, args, d.path(), &p);
        assert_eq!(r.code, 2, "{args:?}: {}", r.out);
        assert!(
            r.out.contains("usage: runner [--list] [<name>]"),
            "{args:?}: {}",
            r.out
        );
    }
}

#[test]
fn a_case_name_that_cannot_make_a_machine_name_is_refused_before_anything_runs() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let p = providers(d.path(), &s);
    for bad in ["Reboot_VM", "a b", "-a", "_a", "", "a/b"] {
        let cases = [Case::new("good", never_runs), Case::new(bad, never_runs)];
        for args in [&[][..], &["--list"][..]] {
            let r = run(&cases, args, d.path(), &p);
            assert_eq!(r.code, 2, "{bad:?}: {}", r.out);
            assert!(r.out.contains(&format!("{bad:?}")), "{bad:?}: {}", r.out);
            assert!(r.results().is_empty(), "{bad:?}: {}", r.out);
        }
    }
    let cases = [
        Case::new("twice", never_runs),
        Case::new("twice", never_runs),
    ];
    let r = run(&cases, &[], d.path(), &p);
    assert_eq!(r.code, 2, "{}", r.out);
    assert!(r.out.contains("\"twice\""), "{}", r.out);
    assert!(calls(&s).is_empty(), "{:?}", calls(&s));
}

#[test]
fn a_failing_case_then_a_passing_one_exits_1_with_both_lines() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let cases = [
        Case::new("fails", |cx| {
            cx.machine(1, None)?;
            Err("run 2 changed 3 things".into())
        }),
        Case::new("passes", with_machine),
    ];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        r.results(),
        vec!["FAIL fails: run 2 changed 3 things", "PASS passes"],
        "{}",
        r.out
    );
    assert_eq!(
        log(&s)[1..3],
        [
            format!("up {}", name("fails")),
            format!("down {}", name("fails"))
        ]
    );
}

#[test]
fn a_panic_is_a_fail_and_its_machine_is_taken_down() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let cases = [
        Case::new("panics", |cx| {
            cx.machine(1, None)?;
            panic!("the machine answered {}", 42)
        }),
        Case::new("after", passes),
    ];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        r.results(),
        vec![
            "FAIL panics: panicked: the machine answered 42",
            "PASS after"
        ],
        "{}",
        r.out
    );
    assert_eq!(
        log(&s),
        vec![
            "check".to_string(),
            format!("up {}", name("panics")),
            format!("down {}", name("panics")),
        ]
    );
}

#[test]
fn a_failed_check_fails_the_case_and_up_is_not_called() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    touch(d.path(), "check-fails");
    let cases = [
        Case::new("first", with_machine),
        Case::new("second", with_machine),
    ];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 1, "{}", r.out);
    let res = r.results();
    assert_eq!(res.len(), 2, "{}", r.out);
    for (line, case) in res.iter().zip(["first", "second"]) {
        assert!(line.starts_with(&format!("FAIL {case}: ")), "{}", r.out);
        assert!(line.contains(&s.display().to_string()), "{}", r.out);
        assert!(line.contains("check failed"), "{}", r.out);
    }
    assert!(r.out.contains("the lab is asleep"), "{}", r.out);
    // a check that failed is tried again by the next case; up never runs
    assert_eq!(log(&s), vec!["check", "check"]);
}

#[test]
fn no_provider_fails_the_case_with_the_one_line_naming_the_path() {
    let d = tempfile::tempdir().unwrap();
    let p = Providers::resolve(d.path(), None, None);
    let cases = [
        Case::new("needs_one", with_machine),
        Case::new("needs_none", passes),
    ];
    let r = run(&cases, &[], d.path(), &p);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        r.results(),
        vec![
            format!(
                "FAIL needs_one: no machine provider at {}",
                d.path().join("tests/machine-provider").display()
            )
            .as_str(),
            "PASS needs_none",
        ],
        "{}",
        r.out
    );
}

#[test]
fn the_machine_is_named_for_the_case_and_the_run_and_its_files_go_in_the_case_directory() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let dir = d.path().join("target/harness").join(LABEL).join("case_a");
    let want = dir.clone();
    let cases = [Case::new("case_a", move |cx| {
        if cx.dir() != want.as_path() || !cx.dir().is_dir() {
            return Err(format!("the case directory is {}", cx.dir().display()).into());
        }
        if cx.name() != "case_a" || cx.run_label() != LABEL {
            return Err(format!("name {} label {}", cx.name(), cx.run_label()).into());
        }
        let m = cx.machine(2, Some(10))?;
        if m.ssh_options() != ["IdentitiesOnly=yes"] {
            return Err(format!("options {:?}", m.ssh_options()).into());
        }
        Ok(())
    })];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        calls(&s),
        vec![
            "[check]".to_string(),
            format!(
                "[up][--name][case-a-{LABEL}][--memory-gib][2][--disk-gib][10][--out][{}]",
                dir.display()
            ),
            format!("[down][--name][case-a-{LABEL}]"),
        ]
    );
    let plog = std::fs::read_to_string(dir.join("provider.log")).unwrap();
    assert!(plog.contains("checking the machine provider"), "{plog}");
}

#[test]
fn a_machine_handed_back_early_lets_the_case_bring_up_a_second_of_the_same_name() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let cases = [Case::new("two_sides", |cx| {
        let first = cx.machine(1, None)?;
        cx.release(first)?;
        let _second = cx.machine(2, None)?;
        Ok(())
    })];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.results(), vec!["PASS two_sides"], "{}", r.out);
    let n = name("two_sides");
    assert_eq!(
        log(&s),
        vec![
            "check".to_string(),
            format!("up {n}"),
            format!("down {n}"),
            format!("up {n}"),
            format!("down {n}"),
        ]
    );
}

#[test]
fn a_failed_down_fails_a_case_that_passed_and_names_the_machine() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let marker = d.path().to_path_buf();
    let cases = [
        Case::new("passes", move |cx| {
            cx.machine(1, None)?;
            touch(&marker, "down-fails");
            Ok(())
        }),
        Case::new("later", passes),
    ];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 1, "{}", r.out);
    let res = r.results();
    assert_eq!(res.len(), 2, "{}", r.out);
    assert!(
        res[0].starts_with(&format!(
            "FAIL passes: machine {} was not taken down: ",
            name("passes")
        )),
        "{}",
        r.out
    );
    assert!(r.out.contains("cannot reach the host of"), "{}", r.out);
    assert_eq!(res[1], "PASS later", "{}", r.out);
}

#[test]
fn a_failed_hand_back_fails_the_case_even_when_the_case_goes_on() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let marker = d.path().to_path_buf();
    let cases = [Case::new("ignores_it", move |cx| {
        let m = cx.machine(1, None)?;
        touch(&marker, "down-fails");
        let _ = cx.release(m);
        std::fs::remove_file(marker.join("down-fails")).unwrap();
        Ok(())
    })];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 1, "{}", r.out);
    let res = r.results();
    assert_eq!(res.len(), 1, "{}", r.out);
    assert!(
        res[0].starts_with(&format!(
            "FAIL ignores_it: machine {} was not taken down: ",
            name("ignores_it")
        )),
        "{}",
        r.out
    );
    // the failed name stayed recorded, and the end of the case took it down
    let n = name("ignores_it");
    assert_eq!(
        log(&s),
        vec![
            "check".to_string(),
            format!("up {n}"),
            format!("down {n}"),
            format!("down {n}"),
        ]
    );
}

/// Run by the signal test as a child process, with `TP_HARNESS_TEST_CHILD_DIR`
/// naming a directory that holds a [`provider`]. Its one case brings a machine
/// up, writes `<dir>/ready`, and waits; the child exits with the runner's code.
#[test]
#[ignore = "a child process of the signal test"]
fn child_runs_a_case_that_waits() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let p = Providers::resolve(&dir, Some(dir.join("provider").as_os_str()), None);
    let ready = dir.clone();
    let cases = [Case::new("waits", move |cx| {
        cx.machine(1, None)?;
        touch(&ready, "ready");
        support::wait_until(120, || false);
        Ok(())
    })];
    let args = vec!["runner".to_string()];
    let code = run_with(&cases, &args, &dir, &p, LABEL, &mut std::io::stdout());
    std::process::exit(i32::from(code));
}

#[test]
fn sigterm_during_a_case_takes_its_machine_down_and_prints_no_result() {
    let d = tempfile::tempdir().unwrap();
    let s = provider(d.path());
    let mut ch = ChildTest::start(
        d.path(),
        "child_runs_a_case_that_waits",
        &[(CHILD_DIR, d.path().as_os_str())],
        None,
    );
    ch.wait_for_file(&d.path().join("ready"), "the case to bring its machine up");
    ch.signal("TERM");
    let st = ch.wait("the runner to exit after SIGTERM");
    let out = ch.output();
    assert_eq!(st.code(), Some(143), "{out}");
    assert!(!out.contains("PASS waits"), "{out}");
    assert!(!out.contains("FAIL waits"), "{out}");
    assert_eq!(
        log(&s),
        vec![
            "check".to_string(),
            format!("up {}", name("waits")),
            format!("down {}", name("waits")),
        ],
        "{out}"
    );
}

/// A machine provider at `<dir>/printing` whose `check` prints `printed` and
/// exits 0, and that logs each call to `<dir>/printing.calls`.
fn provider_printing_at_check(dir: &Path, printed: &str) -> PathBuf {
    std::fs::write(dir.join("check-prints"), printed).unwrap();
    let d = dir.display();
    let body = format!(
        r#"case "$1" in
check) cat '{d}/check-prints' ;;
up) printf '%s' '{MACHINE}' ;;
esac"#
    );
    stub(dir, "printing", &body)
}

/// A hash that is no definition's.
const OTHER_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn a_check_that_prints_nothing_or_the_harnesss_hash_lets_the_run_go_on() {
    let hash = machine_definition_hash();
    assert_eq!(hash.len(), 64, "{hash:?}");
    for printed in [String::new(), format!("{hash}\n")] {
        let d = tempfile::tempdir().unwrap();
        let s = provider_printing_at_check(d.path(), &printed);
        let cases = [
            Case::new("first", with_machine),
            Case::new("second", with_machine),
        ];
        let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
        assert_eq!(r.code, 0, "{printed:?}: {}", r.out);
        assert_eq!(
            log(&s),
            vec![
                "check".to_string(),
                format!("up {}", name("first")),
                format!("down {}", name("first")),
                format!("up {}", name("second")),
                format!("down {}", name("second")),
            ],
            "{printed:?}"
        );
    }
}

#[test]
fn a_check_that_prints_another_hash_fails_each_case_that_asks_and_up_is_not_called() {
    let d = tempfile::tempdir().unwrap();
    let s = provider_printing_at_check(d.path(), &format!("{OTHER_HASH}\n"));
    let cases = [
        Case::new("first", with_machine),
        Case::new("needs_none", passes),
        Case::new("second", with_machine),
    ];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 1, "{}", r.out);
    let why = format!(
        "machine provider {}: check printed the definition hash {OTHER_HASH}, and the harness's is {}: the provider was built for another definition",
        s.display(),
        machine_definition_hash()
    );
    assert_eq!(
        r.results(),
        vec![
            format!("FAIL first: {why}").as_str(),
            "PASS needs_none",
            format!("FAIL second: {why}").as_str(),
        ],
        "{}",
        r.out
    );
    // each case that asks gets the same answer from check; up never runs
    assert_eq!(log(&s), vec!["check", "check"]);
}

#[test]
fn a_check_that_prints_anything_else_is_refused_for_each_case_that_asks_and_up_is_not_called() {
    let d = tempfile::tempdir().unwrap();
    let s = provider_printing_at_check(d.path(), "ready\n");
    let cases = [
        Case::new("first", with_machine),
        Case::new("second", with_machine),
    ];
    let r = run(&cases, &[], d.path(), &providers(d.path(), &s));
    assert_eq!(r.code, 1, "{}", r.out);
    let res = r.results();
    assert_eq!(res.len(), 2, "{}", r.out);
    for (line, case) in res.iter().zip(["first", "second"]) {
        assert!(
            line.starts_with(&format!(
                "FAIL {case}: machine provider {}: the answer to check is refused: ",
                s.display()
            )),
            "{}",
            r.out
        );
        assert!(line.ends_with(r#"; it printed "ready\n""#), "{}", r.out);
    }
    assert_eq!(log(&s), vec!["check", "check"]);
}
