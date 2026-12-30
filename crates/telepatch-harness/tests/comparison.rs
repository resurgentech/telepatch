//! A comparison brings up one machine for Ansible and, once that one is down,
//! a second for the site, captures each, and answers with `tp match`'s
//! answer on the two captures. The whole flow runs through the runner in a child
//! process whose PATH starts with the stub directory: a machine provider, an
//! `ansible-playbook`, an `ssh` that answers the capture, and a site binary that
//! writes a recorded log. Every stub appends its call to one `order` file.

mod support;

use std::path::{Path, PathBuf};

use serde_json::json;
use support::{
    CHILD_DIR, ChildTest, ansible_stub, calls, capture_ssh, machine_provider, site_run_log,
    site_stub, stub, write_log,
};
use telepatch_harness::{Ansible, Case, Comparison, Providers, Site, run_with};
use tp::matching::{MatchReport, MatchRequest, answer};

const LABEL: &str = "20261223t150946z";
const CASE: &str = "compare_web";
const STATE: &str = "== packages ==\nbash amd64\n== pip ==\n";
const VERSIONS: &str = "== packages ==\nbash amd64 5.2\n";

/// The stubs and their files in one directory: the Ansible runs change 5
/// then 1, the site runs 3 then 2, and both machines hold the same state.
fn bed() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    machine_provider(&p.join("provider"), &p.join("order"));
    capture_ssh(p, &p.join("provider"));
    ansible_stub(p);
    site_stub(p);
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(p.join("changed1"), "5").unwrap();
    std::fs::write(p.join("changed2"), "1").unwrap();
    write_log(&p.join("next1.jsonl"), &site_run_log(0, 3));
    write_log(&p.join("next2.jsonl"), &site_run_log(0, 2));
    std::fs::write(p.join("state1"), STATE).unwrap();
    std::fs::write(p.join("state2"), STATE).unwrap();
    std::fs::write(p.join("versions"), VERSIONS).unwrap();
    d
}

fn comparison(d: &Path, differences: Option<PathBuf>) -> Comparison {
    Comparison {
        ansible: Ansible::new(d.join("src"), "site.yml", json!({"pkg": "example"})).unwrap(),
        site: Site::new(d.join("site")),
        site_playbook: "web".to_string(),
        site_args: vec!["--vars".to_string(), "vars.toml".to_string()],
        memory_gib: 2,
        disk_gib: Some(10),
        users: vec!["bot".to_string()],
        differences,
        distro: None,
    }
}

/// Runs the case through the runner in `d`; its output and exit code.
fn run_case(d: &Path, c: Comparison) -> (u8, String) {
    run_case_with(d, c, Seed::Never)
}

/// How a test's case starts its comparison.
enum Seed {
    /// `Comparison::run`, which takes no pre-seed.
    Never,
    /// `Comparison::run_with_pre_seed`, given none.
    None,
    /// `Comparison::run_with_pre_seed`, given the script at this path.
    Script(PathBuf),
}

/// Runs the case through the runner in `d`, started as `seed` says; its
/// output and exit code.
fn run_case_with(d: &Path, c: Comparison, seed: Seed) -> (u8, String) {
    let verdict = d.join("verdict");
    let cases = [Case::new(CASE, move |cx| {
        let r = match &seed {
            Seed::Never => c.run(cx)?,
            Seed::None => c.run_with_pre_seed(cx, None)?,
            Seed::Script(p) => c.run_with_pre_seed(cx, Some(p))?,
        };
        let line = format!(
            "{:?} {} {}",
            r.report.verdict, r.ansible_changed, r.site_changed
        );
        std::fs::write(&verdict, line).unwrap();
        std::fs::write(verdict.with_file_name("report.json"), r.report.to_json()).unwrap();
        Ok(())
    })];
    let providers = Providers::resolve(d, Some(d.join("provider").as_os_str()), None);
    let mut out = Vec::new();
    let code = run_with(
        &cases,
        &["comparison".to_string()],
        d,
        &providers,
        LABEL,
        &mut out,
    );
    (code, String::from_utf8(out).unwrap())
}

fn child_dir() -> Option<PathBuf> {
    std::env::var_os(CHILD_DIR).map(PathBuf::from)
}

#[test]
#[ignore = "a child process of the comparison tests"]
fn child_runs_a_comparison() {
    let Some(d) = child_dir() else {
        return;
    };
    let differences = d.join("differences.json");
    let differences = differences.is_file().then_some(differences);
    // a test asks for a pre-seed by leaving the script in the directory, and
    // for the entry point that takes one, given none, by leaving `no-pre-seed`
    let seed = if d.join(PRE_SEED_FILE).is_file() {
        Seed::Script(d.join(PRE_SEED_FILE))
    } else if d.join("no-pre-seed").is_file() {
        Seed::None
    } else {
        Seed::Never
    };
    let (code, out) = run_case_with(&d, comparison(&d, differences), seed);
    std::fs::write(d.join("runner.out"), out).unwrap();
    std::fs::write(d.join("runner.code"), code.to_string()).unwrap();
}

struct Ran {
    code: u8,
    out: String,
    order: Vec<String>,
}

/// The comparison run in a child with the stubs first on its PATH.
fn compare_in_child(d: &Path) -> Ran {
    let mut ch = ChildTest::start(
        d,
        "child_runs_a_comparison",
        &[(CHILD_DIR, d.as_os_str())],
        Some(d),
    );
    let st = ch.wait("the child test to finish");
    let child = ch.output();
    assert!(
        st.success() && child.contains("1 passed"),
        "the child failed:\n{child}"
    );
    let read = |n: &str| std::fs::read_to_string(d.join(n)).unwrap_or_default();
    Ran {
        code: read("runner.code").parse().unwrap(),
        out: read("runner.out"),
        order: read("order").lines().map(str::to_string).collect(),
    }
}

fn case_dir(d: &Path) -> PathBuf {
    d.join("target/harness").join(LABEL).join(CASE)
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// `tp match`'s answer on the captures the case left, with `differences`.
fn answer_in(case: &Path, differences: Option<PathBuf>) -> MatchReport {
    answer(&MatchRequest {
        dir: case.to_path_buf(),
        differences,
        distro: None,
    })
    .unwrap()
}

/// The runner's output holds the case's FAIL line, which says that the
/// comparison of the captures in `case` does not pass, and under it every line
/// of `text`, indented by two spaces, in order and with nothing between.
fn assert_fails_with_the_answer(out: &str, case: &Path, text: &str) {
    let fail = format!(
        "FAIL {CASE}: the comparison of the captures in {} does not pass:\n",
        case.display()
    );
    let at = out.find(&fail).unwrap_or_else(|| panic!("{out}"));
    let rest: Vec<&str> = out[at + fail.len()..].lines().collect();
    let want: Vec<String> = text
        .lines()
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("  {l}")
            }
        })
        .collect();
    assert!(!want.is_empty(), "the answer has no text");
    assert!(
        rest.len() >= want.len() && rest[..want.len()] == want[..],
        "the FAIL text is not the answer's text face, indented:\n{out}\nwanted:\n{}",
        want.join("\n")
    );
}

/// The order of the calls of a whole comparison.
const WHOLE: &[&str] = &[
    "check",
    "up",
    "ansible",
    "ansible",
    "ssh state",
    "ssh versions",
    "down",
    "up",
    "site",
    "site",
    "ssh state",
    "ssh versions",
    "down",
];

#[test]
fn equal_captures_pass_with_ansible_first_and_one_machine_up_at_a_time() {
    let d = bed();
    let p = d.path();
    let r = compare_in_child(p);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.order, strings(WHOLE), "{}", r.out);
    let lines: Vec<&str> = r.out.lines().skip(1).collect();
    assert_eq!(
        lines,
        vec![
            "start compare_web",
            "the second Ansible run changed 1",
            "the second site run changed 2",
            "PASS compare_web",
            "1 passed, 0 failed",
        ]
    );
    assert_eq!(
        std::fs::read_to_string(p.join("verdict")).unwrap(),
        "Same 1 2"
    );

    let case = case_dir(p);
    let name = format!("compare-web-{LABEL}");
    assert_eq!(
        calls(&p.join("provider")),
        vec![
            "[check]".to_string(),
            format!(
                "[up][--name][{name}][--memory-gib][2][--disk-gib][10][--out][{}]",
                case.display()
            ),
            format!("[down][--name][{name}]"),
            format!(
                "[up][--name][{name}][--memory-gib][2][--disk-gib][10][--out][{}]",
                case.display()
            ),
            format!("[down][--name][{name}]"),
        ]
    );
    let state = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --users bot]";
    let versions = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --versions]";
    assert_eq!(
        calls(&p.join("ssh")),
        strings(&[state, versions, state, versions])
    );
    let inventory = std::fs::read_to_string(case.join("inventory.yml")).unwrap();
    assert!(inventory.contains(&format!("    {name}:\n")), "{inventory}");
    assert_eq!(
        calls(&p.join("site")),
        (1..=2)
            .map(|n| format!(
                "[run][web][--host][bot@192.0.2.10][--ssh-option][IdentitiesOnly=yes]\
                 [--log][{}][--vars][vars.toml]",
                case.join(format!("run{n}.jsonl")).display()
            ))
            .collect::<Vec<_>>()
    );
    for f in [
        "ansible1.log",
        "ansible2.log",
        "run1.jsonl",
        "run2.jsonl",
        "ansible.versions",
        "telepatch.versions",
    ] {
        assert!(case.join(f).is_file(), "{f} is not in {}", case.display());
    }
    for side in ["ansible", "telepatch"] {
        assert_eq!(
            std::fs::read_to_string(case.join(format!("{side}.state"))).unwrap(),
            STATE
        );
    }
}

#[test]
fn captures_that_differ_fail_the_case_with_the_answers_text() {
    let d = bed();
    let p = d.path();
    std::fs::write(p.join("state2"), format!("{STATE}zsh amd64\n")).unwrap();
    let r = compare_in_child(p);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(r.order, strings(WHOLE), "{}", r.out);
    let case = case_dir(p);
    let text = answer_in(&case, None).to_text();
    assert!(
        text.starts_with(
            "Not the same. This difference is not written down.\n  telepatch   pip: zsh amd64\n"
        ),
        "{text}"
    );
    assert_fails_with_the_answer(&r.out, &case, &text);
    assert!(
        r.out.contains("the second Ansible run changed 1"),
        "{}",
        r.out
    );
    assert!(r.out.contains("the second site run changed 2"), "{}", r.out);
    assert!(!p.join("verdict").exists());
}

#[test]
fn a_difference_written_down_passes_as_same_except_declared() {
    let d = bed();
    let p = d.path();
    std::fs::write(p.join("state2"), format!("{STATE}zsh amd64\n")).unwrap();
    std::fs::write(
        p.join("differences.json"),
        r#"[{"why": "the site installs zsh", "adds": [{"section": "pip", "line": "zsh amd64"}]}]"#,
    )
    .unwrap();
    let r = compare_in_child(p);
    assert_eq!(r.code, 0, "{}", r.out);
    assert!(r.out.contains(&format!("PASS {CASE}\n")), "{}", r.out);
    assert_eq!(
        std::fs::read_to_string(p.join("verdict")).unwrap(),
        "SameExceptDeclared 1 2"
    );
    // what the comparison hands back is `tp match`'s report on the case's
    // captures with the same file
    let json = std::fs::read_to_string(p.join("report.json")).unwrap();
    let report: MatchReport = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{e}: {json}"));
    assert_eq!(
        report,
        answer_in(&case_dir(p), Some(p.join("differences.json")))
    );
    assert_eq!(report.written_down.len(), 1, "{json}");
    assert_eq!(report.written_down[0].why, "the site installs zsh");
}

#[test]
fn a_written_down_difference_that_did_not_happen_fails_the_case_and_says_so() {
    let d = bed();
    let p = d.path();
    // both machines hold the line the file says only Ansible's has
    let both = format!("{STATE}zsh amd64\n");
    std::fs::write(p.join("state1"), &both).unwrap();
    std::fs::write(p.join("state2"), &both).unwrap();
    std::fs::write(
        p.join("differences.json"),
        r#"[{"why": "the site leaves zsh out", "lacks": [{"section": "pip", "line": "zsh amd64"}]}]"#,
    )
    .unwrap();
    let r = compare_in_child(p);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(r.order, strings(WHOLE), "{}", r.out);
    let case = case_dir(p);
    let text = answer_in(&case, Some(p.join("differences.json"))).to_text();
    assert!(
        text.starts_with(
            "A written-down difference did not happen.\n  the site leaves zsh out\n    ansible     pip: zsh amd64   both machines have it\n"
        ),
        "{text}"
    );
    assert_fails_with_the_answer(&r.out, &case, &text);
    // the machines are the same and the file is what is wrong: nothing says
    // otherwise
    assert!(!r.out.to_lowercase().contains("not the same"), "{}", r.out);
    assert!(!p.join("verdict").exists());
}

#[test]
fn a_failed_ansible_run_fails_the_case_takes_the_machine_down_and_starts_no_site() {
    let d = bed();
    let p = d.path();
    std::fs::write(p.join("ansible.fail"), "").unwrap();
    let r = compare_in_child(p);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        r.order,
        strings(&["check", "up", "ansible", "down"]),
        "{}",
        r.out
    );
    let log = case_dir(p).join("ansible1.log");
    assert!(
        r.out.contains(&format!(
            "FAIL {CASE}: ansible-playbook site.yml exited 2; its log is {}:\n  fatal: [compare-web-{LABEL}]: FAILED!",
            log.display()
        )),
        "{}",
        r.out
    );
    assert!(calls(&p.join("site")).is_empty());
    assert!(calls(&p.join("ssh")).is_empty());
}

#[test]
fn a_site_run_that_exits_non_zero_fails_the_case_naming_its_output() {
    let d = bed();
    let p = d.path();
    write_log(&p.join("next1.jsonl"), &site_run_log(1, 0));
    std::fs::write(p.join("exit"), "1").unwrap();
    let r = compare_in_child(p);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        r.order,
        strings(&[
            "check",
            "up",
            "ansible",
            "ansible",
            "ssh state",
            "ssh versions",
            "down",
            "up",
            "site",
            "down"
        ]),
        "{}",
        r.out
    );
    let case = case_dir(p);
    assert!(
        r.out.contains(&format!(
            "FAIL {CASE}: {} run web exited 1; what it printed is in {} and its log is {}",
            p.join("site").display(),
            case.join("run1.out").display(),
            case.join("run1.jsonl").display()
        )),
        "{}",
        r.out
    );
}

#[test]
fn a_missing_input_fails_the_case_before_any_machine() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    machine_provider(&p.join("provider"), &p.join("order"));
    std::fs::create_dir_all(p.join("src")).unwrap();
    site_stub(p);
    let missing = p.join("no-such-differences.json");
    let (code, out) = run_case(p, comparison(p, Some(missing.clone())));
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "FAIL {CASE}: no differences file at {}\n",
            missing.display()
        )),
        "{out}"
    );
    let mut c = comparison(p, None);
    c.site = Site::new(p.join("no-such-site"));
    let (code, out) = run_case(p, c);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "FAIL {CASE}: no site binary at {}\n",
            p.join("no-such-site").display()
        )),
        "{out}"
    );
    let mut c = comparison(p, None);
    c.ansible = Ansible::new(p.join("no-such-src"), "site.yml", json!({})).unwrap();
    let (code, out) = run_case(p, c);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "FAIL {CASE}: no Ansible directory at {}\n",
            p.join("no-such-src").display()
        )),
        "{out}"
    );
    assert!(calls(&p.join("provider")).is_empty());
}

/// The pre-seed script's name in a test's directory.
const PRE_SEED_FILE: &str = "pre-seed.sh";

/// The pre-seed script of these tests. No test runs it: the stub `ssh` keeps
/// what it was sent.
const PRE_SEED: &str =
    "#!/bin/sh\n# what the roles expect to find on a machine\nmkdir -p /etc/example\n";

/// The `ssh` call of a pre-seed: a root shell that reads the script on stdin,
/// with no argument after `--`.
const PRE_SEED_CALL: &str = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s --]";

/// What the stub `ssh` prints for a pre-seed, stdout and then stderr.
const PRE_SEED_PRINTED: &str = "seeded out\nseeded err\n";

/// The `ssh` of a comparison with a pre-seed, at `<dir>/ssh` in place of
/// [`capture_ssh`]'s. It answers the two capture calls as that one does. A
/// call whose remote command is `sudo -n sh -s --` and nothing more is the
/// pre-seed: it appends `pre-seed` to `<dir>/order`, keeps its stdin as
/// `<dir>/pre-seed.got<N>` on the Nth machine the stub provider brought up,
/// prints one line on stdout and one on stderr, and exits 3 when
/// `<dir>/pre-seed.fails<N>` is there.
fn seeding_ssh(dir: &Path, provider: &Path) -> PathBuf {
    let d = dir.display();
    let p = provider.display();
    let body = format!(
        r#"d='{d}'
k=$(grep -c '^\[up\]' '{p}.calls')
last=
for a in "$@"; do last=$a; done
case $last in
"sudo -n sh -s --")
    echo "pre-seed" >> "$d/order"
    cat > "$d/pre-seed.got$k"
    printf 'seeded out\n'
    printf 'seeded err\n' >&2
    if [ -f "$d/pre-seed.fails$k" ]; then exit 3; fi ;;
*--versions*) cat > /dev/null; echo "ssh versions" >> "$d/order"; cat "$d/versions" ;;
*) cat > /dev/null; echo "ssh state" >> "$d/order"; cat "$d/state$k" ;;
esac"#
    );
    stub(dir, "ssh", &body)
}

/// A [`bed`] whose `ssh` answers a pre-seed too, with the script in place
/// when `script`.
fn seeding_bed(script: bool) -> tempfile::TempDir {
    let d = bed();
    let p = d.path();
    seeding_ssh(p, &p.join("provider"));
    if script {
        std::fs::write(p.join(PRE_SEED_FILE), PRE_SEED).unwrap();
    }
    d
}

/// The file of the case's directory that keeps what the pre-seed printed on
/// `side`'s machine.
fn pre_seed_log(d: &Path, side: &str) -> PathBuf {
    case_dir(d).join(format!("{side}.pre-seed.log"))
}

/// The order of the calls of a whole comparison that has a pre-seed.
const WHOLE_SEEDED: &[&str] = &[
    "check",
    "up",
    "pre-seed",
    "ansible",
    "ansible",
    "ssh state",
    "ssh versions",
    "down",
    "up",
    "pre-seed",
    "site",
    "site",
    "ssh state",
    "ssh versions",
    "down",
];

#[test]
fn a_pre_seed_runs_as_root_on_each_machine_after_up_and_before_that_sides_first_run() {
    let d = seeding_bed(true);
    let p = d.path();
    let r = compare_in_child(p);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.order, strings(WHOLE_SEEDED), "{}", r.out);
    assert_eq!(
        std::fs::read_to_string(p.join("verdict")).unwrap(),
        "Same 1 2"
    );
    // each machine's first ssh call is the pre-seed, a root shell, and the
    // script's own bytes are what it was sent
    let state = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --users bot]";
    let versions = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --versions]";
    assert_eq!(
        calls(&p.join("ssh")),
        strings(&[
            PRE_SEED_CALL,
            state,
            versions,
            PRE_SEED_CALL,
            state,
            versions
        ])
    );
    for n in 1..=2 {
        assert_eq!(
            std::fs::read_to_string(p.join(format!("pre-seed.got{n}"))).unwrap(),
            PRE_SEED,
            "what machine {n} was sent"
        );
    }
    // what it printed on each machine is kept when it passes too
    for side in ["ansible", "telepatch"] {
        assert_eq!(
            std::fs::read_to_string(pre_seed_log(p, side)).unwrap(),
            PRE_SEED_PRINTED,
            "{side}"
        );
    }
}

#[test]
fn a_pre_seed_that_fails_on_ansibles_machine_fails_the_case_and_the_machine_goes_down() {
    let d = seeding_bed(true);
    let p = d.path();
    std::fs::write(p.join("pre-seed.fails1"), "").unwrap();
    let r = compare_in_child(p);
    assert_eq!(r.code, 1, "{}", r.out);
    // nothing ran on the machine after the pre-seed, and it was taken down
    assert_eq!(
        r.order,
        strings(&["check", "up", "pre-seed", "down"]),
        "{}",
        r.out
    );
    let log = pre_seed_log(p, "ansible");
    assert!(
        r.out.contains(&format!(
            "FAIL {CASE}: the pre-seed script {} failed on the ansible machine bot@192.0.2.10 \
             (exit status: 3); what it printed is in {}\n",
            p.join(PRE_SEED_FILE).display(),
            log.display()
        )),
        "{}",
        r.out
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), PRE_SEED_PRINTED);
    assert!(calls(&p.join("ansible-playbook")).is_empty());
    assert!(calls(&p.join("site")).is_empty());
    assert!(!p.join("verdict").exists());
}

#[test]
fn a_pre_seed_that_fails_on_the_sites_machine_fails_the_case_and_the_machine_goes_down() {
    let d = seeding_bed(true);
    let p = d.path();
    std::fs::write(p.join("pre-seed.fails2"), "").unwrap();
    let r = compare_in_child(p);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        r.order,
        strings(&[
            "check",
            "up",
            "pre-seed",
            "ansible",
            "ansible",
            "ssh state",
            "ssh versions",
            "down",
            "up",
            "pre-seed",
            "down"
        ]),
        "{}",
        r.out
    );
    let log = pre_seed_log(p, "telepatch");
    assert!(
        r.out.contains(&format!(
            "FAIL {CASE}: the pre-seed script {} failed on the telepatch machine bot@192.0.2.10 \
             (exit status: 3); what it printed is in {}\n",
            p.join(PRE_SEED_FILE).display(),
            log.display()
        )),
        "{}",
        r.out
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), PRE_SEED_PRINTED);
    // the first machine's pre-seed passed, and what it printed is kept too
    assert_eq!(
        std::fs::read_to_string(pre_seed_log(p, "ansible")).unwrap(),
        PRE_SEED_PRINTED
    );
    assert!(calls(&p.join("site")).is_empty());
    assert!(!p.join("verdict").exists());
}

#[test]
fn a_pre_seed_script_that_is_not_there_is_refused_before_any_machine() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path();
    machine_provider(&p.join("provider"), &p.join("order"));
    std::fs::create_dir_all(p.join("src")).unwrap();
    site_stub(p);
    let missing = p.join("no-such-pre-seed.sh");
    let (code, out) = run_case_with(p, comparison(p, None), Seed::Script(missing.clone()));
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "FAIL {CASE}: no pre-seed script at {}\n",
            missing.display()
        )),
        "{out}"
    );
    // a directory is not a script either
    let (code, out) = run_case_with(p, comparison(p, None), Seed::Script(p.join("src")));
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "FAIL {CASE}: no pre-seed script at {}\n",
            p.join("src").display()
        )),
        "{out}"
    );
    assert!(calls(&p.join("provider")).is_empty());
    assert!(!p.join("order").exists());
}

#[test]
fn a_comparison_given_no_pre_seed_makes_the_calls_of_one_that_takes_none() {
    let d = seeding_bed(false);
    let p = d.path();
    std::fs::write(p.join("no-pre-seed"), "").unwrap();
    let r = compare_in_child(p);
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.order, strings(WHOLE), "{}", r.out);
    let state = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --users bot]";
    let versions = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --versions]";
    assert_eq!(
        calls(&p.join("ssh")),
        strings(&[state, versions, state, versions])
    );
    for side in ["ansible", "telepatch"] {
        assert!(!pre_seed_log(p, side).exists(), "{side}");
    }
}
