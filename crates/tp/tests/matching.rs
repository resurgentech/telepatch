//! `tp match`: the answer from a capture directory and a differences file,
//! case by case, through the function and through the binary. Every case
//! goes through [`case`], which also holds what is true of all of them: the
//! exit code is `tp compare`'s on the same input, both faces are the
//! report's, the command writes no file, and every line of the comparison's
//! diff is named once.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use tp::capture::Side;
use tp::compare::{
    CompareError, CompareReport, CompareRequest, Difference, List, SectionLine, Verdict, compare,
    parse_differences,
};
use tp::matching::{MatchError, MatchReport, MatchRequest, Reason, answer};

/// The Ansible side of the small cases.
const BASE: &str = "== packages ==\nbash amd64\ncurl amd64\n== /usr/local/bin ==\nuv\n== mise ==\nprofile.d mise.sh\n";
/// One entry: telepatch also installs awk.
const AWK: &str = r#"[{"why": "telepatch also installs awk",
  "adds": [{"section": "packages", "line": "awk amd64"}]}]"#;
/// The pair that passes with one entry of six lines.
const UBUNTU: &str = "dev_base-ubuntu2404";
/// The pair that passes with two entries of eight lines.
const ROCKY: &str = "dev_base-rockylinux10";
/// The older pair, whose captures have no `mise` section.
const DEBIAN: &str = "dev_base-debian13";

const NOT_WRITTEN_DOWN: &str = "Not the same. This difference is not written down.";
const DID_NOT_HAPPEN: &str = "A written-down difference did not happen.";
const WRITE_IT_DOWN: &str =
    "If that is still what you want, write it down with the other agreed differences.";
const TAKE_IT_OUT: &str = "Take it out of the differences file, or find out why it stopped.";

/// `BASE` with awk installed too.
fn base_with_awk() -> String {
    BASE.replacen("bash", "awk amd64\nbash", 1)
}

/// A committed capture pair.
fn fixture(pair: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/captures")
        .join(pair)
}

/// The differences file committed beside a pair.
fn its_file(pair: &str) -> PathBuf {
    fixture(pair).join("differences.json")
}

/// The distro a pair was captured on.
fn its_distro(pair: &str) -> String {
    let path = fixture(pair).join("distro");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .trim()
        .to_string()
}

/// The entries of the file committed beside a pair.
fn its_entries(pair: &str) -> Vec<Difference> {
    let text = std::fs::read_to_string(its_file(pair)).expect("the committed file");
    parse_differences(&text).unwrap_or_else(|e| panic!("refused: {e:?}"))
}

fn capture_dir(ansible: &str, telepatch: &str) -> tempfile::TempDir {
    let d = tempfile::tempdir().expect("a temporary directory");
    std::fs::write(d.path().join("ansible.state"), ansible).unwrap();
    std::fs::write(d.path().join("telepatch.state"), telepatch).unwrap();
    d
}

/// A differences file in a directory of its own: a capture directory holds
/// captures only. The directory lives as long as the first value.
fn differences_file(json: &str) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().expect("a temporary directory");
    let path = d.path().join("differences.json");
    std::fs::write(&path, json).unwrap();
    (d, path)
}

/// The same, from entries.
fn file_of(entries: &[Difference]) -> (tempfile::TempDir, PathBuf) {
    differences_file(&serde_json::to_string_pretty(entries).unwrap())
}

fn entry(why: &str, adds: &[(&str, &str)], lacks: &[(&str, &str)]) -> Difference {
    let lines = |l: &[(&str, &str)]| l.iter().map(|(s, t)| line(s, t)).collect();
    Difference {
        why: why.to_string(),
        distros: None,
        adds: lines(adds),
        lacks: lines(lacks),
    }
}

fn line(section: &str, line: &str) -> SectionLine {
    SectionLine {
        section: section.to_string(),
        line: line.to_string(),
    }
}

fn sorted(mut lines: Vec<SectionLine>) -> Vec<SectionLine> {
    lines.sort_by(|a, b| (&a.section, &a.line).cmp(&(&b.section, &b.line)));
    lines
}

fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Run `tp <command>` and return (exit code, stdout, stderr).
fn tp(command: &str, args: &[String]) -> (i32, String, String) {
    let out = Command::cargo_bin("tp")
        .unwrap()
        .arg(command)
        .args(args)
        .output()
        .expect("tp runs");
    (
        out.status.code().expect("an exit code"),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

/// The command line of a case, after the subcommand.
fn arguments(dir: &Path, differences: Option<&Path>, distro: Option<&str>) -> Vec<String> {
    let mut args = vec![dir.to_str().unwrap().to_string()];
    if let Some(f) = differences {
        args.extend(["--differences".to_string(), f.to_str().unwrap().to_string()]);
    }
    if let Some(d) = distro {
        args.extend(["--distro".to_string(), d.to_string()]);
    }
    args
}

fn request(dir: &Path, differences: Option<&Path>, distro: Option<&str>) -> MatchRequest {
    MatchRequest {
        dir: dir.to_path_buf(),
        differences: differences.map(Path::to_path_buf),
        distro: distro.map(str::to_string),
    }
}

/// The `+` and `-` lines of a unified diff as (sign, line). The two file
/// headers are left out by position: a removed line `-- <path>` shows as
/// `--- <path>`.
fn signed_lines(diff: &str) -> Vec<(char, &str)> {
    diff.lines()
        .skip(2)
        .filter(|l| l.starts_with('+') || l.starts_with('-'))
        .map(|l| l.split_at(1))
        .map(|(sign, text)| (sign.chars().next().unwrap(), text))
        .collect()
}

/// Every `+` and `-` line of the comparison's diff is in exactly one of
/// `did_not_happen` and `not_written_down`.
///
/// Stated so that it also holds for a line the diff shows on both signs,
/// which is a line in another place that neither side has more of: for
/// every line, the diff's `-` lines less its `+` lines are the times it is
/// named on the Ansible side less the times it is named on the telepatch
/// side. So a line on one sign only is named on that side as often as the
/// diff has it, a line named in both lists or in neither breaks the count,
/// and the lines of a section that is only in another order are named
/// nowhere. When the comparison made no diff because its file does not fit,
/// the diff is made here, the same way.
fn assert_every_diff_line_is_named(dir: &Path, compared: &CompareReport, report: &MatchReport) {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    let diff = if compared.diff.is_empty() {
        let left = compared
            .intended_state
            .clone()
            .unwrap_or_else(|| read("ansible.state"));
        let right = read("telepatch.state");
        similar::TextDiff::from_lines(&left, &right)
            .unified_diff()
            .header("ansible.state", "telepatch.state")
            .to_string()
    } else {
        compared.diff.clone()
    };
    // for each line: (times on the Ansible side, times on the telepatch side)
    let mut in_diff: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for (sign, text) in signed_lines(&diff) {
        let n = in_diff.entry(text).or_default();
        if sign == '-' { n.0 += 1 } else { n.1 += 1 }
    }
    let mut named: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for l in &report.not_written_down.lacks {
        named.entry(&l.line).or_default().0 += 1;
    }
    for l in &report.not_written_down.adds {
        named.entry(&l.line).or_default().1 += 1;
    }
    for d in &report.did_not_happen {
        match (d.list, d.reason) {
            // the file put it on the Ansible side, and the telepatch side has no more of it
            (List::Adds, Reason::TelepatchDoesNotHaveIt | Reason::BothHaveIt) => {
                named.entry(&d.line).or_default().0 += 1;
            }
            // the file took it off the Ansible side, and the telepatch side has it
            (List::Lacks, Reason::BothHaveIt) => named.entry(&d.line).or_default().1 += 1,
            // it does not fit the Ansible capture and was never applied: no line of the diff
            (_, Reason::AnsibleDoesNotHaveIt | Reason::NoSuchSection) => {}
            (List::Lacks, Reason::TelepatchDoesNotHaveIt) => {
                panic!("a `lacks` line the telepatch machine does not have happened: {d:?}")
            }
        }
    }
    let texts: BTreeSet<&str> = in_diff.keys().chain(named.keys()).copied().collect();
    for text in texts {
        let (minus, plus) = in_diff.get(text).copied().unwrap_or_default();
        let (ansible, telepatch) = named.get(text).copied().unwrap_or_default();
        assert_eq!(
            minus - plus,
            ansible - telepatch,
            "{text:?}: the diff has it {minus} times with - and {plus} with +; it is named {ansible} times on the Ansible side and {telepatch} on the telepatch side\n{diff}\n{report:#?}"
        );
    }
}

/// A case's answer: the report of the function and the two faces of the
/// binary.
struct Case {
    report: MatchReport,
    text: String,
    json: serde_json::Value,
}

/// One case through the function and through the binary, with what holds
/// for every case.
fn case(dir: &Path, differences: Option<&Path>, distro: Option<&str>) -> Case {
    let report = answer(&request(dir, differences, distro)).unwrap_or_else(|e| panic!("{e}"));
    let compared = compare(&CompareRequest {
        dir: dir.to_path_buf(),
        differences: differences.map(Path::to_path_buf),
        distro: distro.map(str::to_string),
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        report.exit,
        compared.exit_code(),
        "the exit code is not the comparison's\n{report:#?}"
    );
    assert_eq!(report.exit, report.verdict.exit_code(), "{report:#?}");
    assert_eq!(report.exit_code(), report.exit);
    assert_eq!(report.versions, compared.versions);
    if report.exit == 0 {
        assert_eq!(report.verdict, compared.verdict);
        assert_eq!(report.written_down, compared.applied);
        assert!(
            report.did_not_happen.is_empty()
                && report.not_written_down.is_empty()
                && report.reordered.is_empty(),
            "{report:#?}"
        );
    } else {
        assert_eq!(
            report.verdict == Verdict::DifferencesDoNotFit,
            !report.did_not_happen.is_empty(),
            "{report:#?}"
        );
        assert_every_diff_line_is_named(dir, &compared, &report);
    }

    let before = listing(dir);
    let mut args = arguments(dir, differences, distro);
    let (code, text, err) = tp("match", &args);
    assert_eq!(code, i32::from(report.exit), "{text}{err}");
    assert_eq!(err, "");
    assert_eq!(text, report.to_text());
    let first = text.lines().next().unwrap_or_default();
    match report.verdict {
        Verdict::Same => assert_eq!(first, "Same."),
        Verdict::SameExceptDeclared => assert!(
            first.starts_with("Same, except ") && first.ends_with(" already written down."),
            "{first}"
        ),
        Verdict::NotSame => assert_eq!(first, NOT_WRITTEN_DOWN),
        Verdict::DifferencesDoNotFit => assert_eq!(first, DID_NOT_HAPPEN),
    }
    assert_eq!(
        tp("compare", &args).0,
        code,
        "tp compare exits with another code"
    );
    args.push("--json".to_string());
    let (json_code, out, err) = tp("match", &args);
    assert_eq!(json_code, code, "{out}{err}");
    assert!(
        out.ends_with('\n') && out.lines().count() == 1,
        "not one object on one line: {out}"
    );
    let back: MatchReport = serde_json::from_str(&out).expect("the report");
    assert_eq!(back, report);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["exit"], code);
    assert_eq!(
        listing(dir),
        before,
        "the command wrote a file in the capture directory"
    );
    Case { report, text, json }
}

// ---- the four answers ----

#[test]
fn two_equal_captures_are_the_same() {
    let d = capture_dir(BASE, BASE);
    let c = case(d.path(), None, None);
    assert_eq!(c.report.verdict, Verdict::Same);
    assert_eq!(c.report.exit, 0);
    assert_eq!(c.text, "Same.\n");
    assert_eq!(c.json["verdict"], "same");
    assert!(c.report.written_down.is_empty(), "{:#?}", c.report);
}

#[test]
fn the_ubuntu_pair_with_its_file_is_the_same_except_one_entry_of_six_lines() {
    let dir = fixture(UBUNTU);
    let c = case(&dir, Some(&its_file(UBUNTU)), Some(&its_distro(UBUNTU)));
    assert_eq!(c.report.verdict, Verdict::SameExceptDeclared);
    assert_eq!(c.report.exit, 0);
    assert_eq!(c.report.written_down.len(), 1, "{:#?}", c.report);
    let written = &c.report.written_down[0];
    let wanted = &its_entries(UBUNTU)[0];
    assert_eq!(written.entry, 1);
    assert_eq!(written.why, wanted.why);
    assert_eq!(written.adds.len(), 6);
    assert_eq!(written.adds, wanted.adds);
    assert!(written.lacks.is_empty());
    let why = &wanted.why;
    assert!(
        c.text.starts_with(&format!(
            "Same, except 1 difference already written down.\n  {why}\n    telepatch   /usr/local/bin: mise\n    telepatch   mise: shim just\n"
        )),
        "{}",
        c.text
    );
    assert_eq!(
        c.text.matches("\n    telepatch   ").count(),
        6,
        "{}",
        c.text
    );
    assert!(
        c.text.ends_with("\n\nNothing else differs.\n"),
        "{}",
        c.text
    );
    assert_eq!(c.json["verdict"], "same_except_declared");
    assert_eq!(c.json["written_down"][0]["entry"], 1);
    assert_eq!(
        c.json["written_down"][0]["adds"][0]["section"],
        "/usr/local/bin"
    );
}

#[test]
fn the_ubuntu_pair_with_no_file_names_the_six_lines_under_adds() {
    let c = case(&fixture(UBUNTU), None, None);
    assert_eq!(c.report.verdict, Verdict::NotSame);
    assert_eq!(c.report.exit, 1);
    assert_eq!(c.report.not_written_down.adds.len(), 6, "{:#?}", c.report);
    assert_eq!(
        sorted(c.report.not_written_down.adds.clone()),
        sorted(its_entries(UBUNTU)[0].adds.clone())
    );
    assert!(c.report.not_written_down.lacks.is_empty());
    assert!(c.report.written_down.is_empty() && c.report.did_not_happen.is_empty());
    assert!(c.report.reordered.is_empty());
    assert_eq!(
        c.text,
        format!(
            "{NOT_WRITTEN_DOWN}\n  telepatch   /usr/local/bin: mise\n  telepatch   mise: config [tools]\n  telepatch   mise: config just = \"latest\"\n  telepatch   mise: profile.d mise.sh\n  telepatch   mise: shim just\n  telepatch   mise: tool just\n\n{WRITE_IT_DOWN}\n"
        )
    );
    assert_eq!(c.json["verdict"], "not_same");
    assert_eq!(c.json["not_written_down"]["adds"][0]["line"], "mise");
    assert_eq!(c.json["not_written_down"]["lacks"], serde_json::json!([]));
}

#[test]
fn the_file_less_one_line_names_that_line_and_still_lists_the_entry_with_five() {
    let mut entries = its_entries(UBUNTU);
    let gone = line("mise", "tool just");
    entries[0].adds.retain(|l| *l != gone);
    assert_eq!(entries[0].adds.len(), 5);
    let (_keep, file) = file_of(&entries);
    let c = case(&fixture(UBUNTU), Some(&file), Some(&its_distro(UBUNTU)));
    assert_eq!(c.report.verdict, Verdict::NotSame);
    assert_eq!(c.report.not_written_down.adds, [gone]);
    assert!(c.report.not_written_down.lacks.is_empty());
    assert_eq!(c.report.written_down.len(), 1, "{:#?}", c.report);
    assert_eq!(c.report.written_down[0].entry, 1);
    assert_eq!(c.report.written_down[0].adds, entries[0].adds);
    assert_eq!(
        c.text,
        format!(
            "{NOT_WRITTEN_DOWN}\n  telepatch   mise: tool just\n\n{WRITE_IT_DOWN}\n\n1 difference already written down was taken out first.\n"
        )
    );
}

#[test]
fn each_kind_of_difference_that_did_not_happen_is_named_with_its_reason() {
    let mut entries = its_entries(UBUNTU);
    assert_eq!(entries.len(), 2, "the committed file has two entries");
    entries.extend([
        entry("three", &[("packages", "no-such-package amd64")], &[]),
        entry("four", &[], &[("packages", "bash amd64")]),
        entry(
            "five",
            &[],
            &[("packages", "another-missing-package amd64")],
        ),
        entry("six", &[("no such section", "x")], &[]),
        entry("seven", &[("packages", "curl amd64")], &[]),
    ]);
    let (_keep, file) = file_of(&entries);
    let c = case(&fixture(UBUNTU), Some(&file), Some(&its_distro(UBUNTU)));
    assert_eq!(c.report.verdict, Verdict::DifferencesDoNotFit);
    assert_eq!(c.report.exit, 1);
    let got: Vec<(usize, &str, List, &str, &str, Reason)> = c
        .report
        .did_not_happen
        .iter()
        .map(|d| {
            (
                d.entry,
                d.why.as_str(),
                d.list,
                d.section.as_str(),
                d.line.as_str(),
                d.reason,
            )
        })
        .collect();
    let packages = "packages";
    assert_eq!(
        got,
        [
            (
                3,
                "three",
                List::Adds,
                packages,
                "no-such-package amd64",
                Reason::TelepatchDoesNotHaveIt
            ),
            (
                4,
                "four",
                List::Lacks,
                packages,
                "bash amd64",
                Reason::BothHaveIt
            ),
            (
                5,
                "five",
                List::Lacks,
                packages,
                "another-missing-package amd64",
                Reason::AnsibleDoesNotHaveIt
            ),
            (
                6,
                "six",
                List::Adds,
                "no such section",
                "x",
                Reason::NoSuchSection
            ),
            (
                7,
                "seven",
                List::Adds,
                packages,
                "curl amd64",
                Reason::BothHaveIt
            ),
        ]
    );
    // the entry that happened is still listed, whole
    assert_eq!(c.report.written_down.len(), 1, "{:#?}", c.report);
    assert_eq!(c.report.written_down[0].adds.len(), 6);
    assert!(c.report.not_written_down.is_empty(), "{:#?}", c.report);
    assert_eq!(
        c.text,
        format!(
            "{DID_NOT_HAPPEN}
  three
    telepatch   packages: no-such-package amd64   the telepatch machine does not have it
  four
    ansible     packages: bash amd64   both machines have it
  five
    ansible     packages: another-missing-package amd64   the Ansible machine does not have it
  six
    telepatch   no such section: x   the Ansible capture has no such section
  seven
    telepatch   packages: curl amd64   both machines have it

{TAKE_IT_OUT}

1 difference already written down was taken out first.
"
        )
    );
    assert!(!c.text.contains("Not the same"), "{}", c.text);
    assert_eq!(c.json["verdict"], "differences_do_not_fit");
    assert_eq!(
        c.json["did_not_happen"][0],
        serde_json::json!({
            "entry": 3,
            "why": "three",
            "list": "adds",
            "section": "packages",
            "line": "no-such-package amd64",
            "reason": "telepatch_does_not_have_it"
        })
    );
    let reasons: Vec<&str> = c.json["did_not_happen"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        [
            "telepatch_does_not_have_it",
            "both_have_it",
            "ansible_does_not_have_it",
            "no_such_section",
            "both_have_it"
        ]
    );
}

#[test]
fn equal_captures_and_one_entry_do_not_fit_and_the_text_does_not_say_not_the_same() {
    let d = capture_dir(BASE, BASE);
    let (_keep, file) = differences_file(AWK);
    let c = case(d.path(), Some(&file), None);
    assert_eq!(c.report.verdict, Verdict::DifferencesDoNotFit);
    assert_eq!(c.report.exit, 1);
    assert_eq!(c.report.did_not_happen.len(), 1, "{:#?}", c.report);
    assert_eq!(
        c.report.did_not_happen[0].reason,
        Reason::TelepatchDoesNotHaveIt
    );
    assert!(c.report.written_down.is_empty() && c.report.not_written_down.is_empty());
    assert_eq!(
        c.text,
        format!(
            "{DID_NOT_HAPPEN}\n  telepatch also installs awk\n    telepatch   packages: awk amd64   the telepatch machine does not have it\n\n{TAKE_IT_OUT}\n"
        )
    );
    assert!(!c.text.contains("Not the same"), "{}", c.text);
}

#[test]
fn the_debian_pair_with_its_file_names_the_missing_section() {
    let c = case(
        &fixture(DEBIAN),
        Some(&its_file(DEBIAN)),
        Some(&its_distro(DEBIAN)),
    );
    assert_eq!(c.report.verdict, Verdict::DifferencesDoNotFit);
    assert_eq!(c.report.exit, 1);
    let got: Vec<(&str, &str, Reason)> = c
        .report
        .did_not_happen
        .iter()
        .map(|d| (d.section.as_str(), d.line.as_str(), d.reason))
        .collect();
    // in the file's order
    assert_eq!(
        got,
        [
            ("/usr/local/bin", "mise", Reason::TelepatchDoesNotHaveIt),
            ("mise", "shim just", Reason::NoSuchSection),
            ("mise", "tool just", Reason::NoSuchSection),
            ("mise", "config [tools]", Reason::NoSuchSection),
            ("mise", "config just = \"latest\"", Reason::NoSuchSection),
            ("mise", "profile.d mise.sh", Reason::NoSuchSection),
        ]
    );
    assert!(
        c.report
            .did_not_happen
            .iter()
            .all(|d| d.entry == 1 && d.list == List::Adds)
    );
    // no line of the entry happened, and one line nobody wrote down is listed too
    assert!(c.report.written_down.is_empty(), "{:#?}", c.report);
    assert_eq!(
        c.report.not_written_down.lacks,
        [line("packages", "sq amd64")]
    );
    assert!(c.report.not_written_down.adds.is_empty());
    assert!(
        c.text.contains(
            "\n    telepatch   mise: shim just   the Ansible capture has no such section\n"
        ),
        "{}",
        c.text
    );
    assert!(
        c.text.ends_with(&format!(
            "\n\n{TAKE_IT_OUT}\n\nThis difference is not written down.\n  ansible     packages: sq amd64\n\n{WRITE_IT_DOWN}\n"
        )),
        "{}",
        c.text
    );
    assert!(!c.text.contains("Not the same"), "{}", c.text);
}

#[test]
fn a_section_in_another_order_is_named_under_reordered() {
    let d = capture_dir(
        "== s ==\na\nb\n== packages ==\nbash amd64\n",
        "== s ==\nb\na\n== packages ==\nbash amd64\n",
    );
    let c = case(d.path(), None, None);
    assert_eq!(c.report.verdict, Verdict::NotSame);
    assert_eq!(c.report.reordered, ["s"]);
    assert!(c.report.not_written_down.is_empty(), "{:#?}", c.report);
    assert_eq!(
        c.text,
        format!(
            "{NOT_WRITTEN_DOWN}\n  s: the same lines in another order\n\nA change of order alone cannot be written down.\n"
        )
    );
    assert_eq!(c.json["reordered"], serde_json::json!(["s"]));
    // a line that differs is named, and then the order is not
    let d = capture_dir("== s ==\na\nb\n", "== s ==\nb\na\nc\n");
    let c = case(d.path(), None, None);
    assert_eq!(c.report.not_written_down.adds, [line("s", "c")]);
    assert!(c.report.reordered.is_empty(), "{:#?}", c.report);
}

#[test]
fn an_entry_scoped_to_another_distro_alone_answers_as_no_file() {
    let mut scoped = its_entries(UBUNTU)[0].clone();
    scoped.distros = Some(vec!["fedora43".to_string()]);
    let (_keep, file) = file_of(&[scoped.clone()]);
    let with = case(&fixture(UBUNTU), Some(&file), Some(&its_distro(UBUNTU)));
    let without = case(&fixture(UBUNTU), None, None);
    assert_eq!(with.report, without.report);
    assert_eq!(with.text, without.text);
    assert_eq!(with.report.verdict, Verdict::NotSame);
    // nor is it a difference that did not happen where nothing differs
    let d = capture_dir(BASE, BASE);
    let c = case(d.path(), Some(&file), Some("ubuntu2404"));
    assert_eq!(c.report.verdict, Verdict::Same);
    assert_eq!(c.text, "Same.\n");
    // with no distro given it is skipped too
    assert_eq!(
        case(d.path(), Some(&file), None).report.verdict,
        Verdict::Same
    );
}

// ---- the committed pairs ----

#[test]
fn the_exit_code_is_tp_compares_on_the_three_committed_pairs() {
    for (pair, with_its_file) in [
        (UBUNTU, Verdict::SameExceptDeclared),
        (ROCKY, Verdict::SameExceptDeclared),
        (DEBIAN, Verdict::DifferencesDoNotFit),
    ] {
        let dir = fixture(pair);
        // case() holds the exit code to the comparison's, function and binary
        let c = case(&dir, Some(&its_file(pair)), Some(&its_distro(pair)));
        assert_eq!(c.report.verdict, with_its_file, "{pair}");
        let c = case(&dir, None, None);
        assert_eq!(c.report.verdict, Verdict::NotSame, "{pair}");
        // with no distro an entry scoped to distros is skipped
        case(&dir, Some(&its_file(pair)), None);
    }
}

#[test]
fn the_rocky_pair_passes_with_two_entries_of_eight_lines_and_names_them_with_no_file() {
    let dir = fixture(ROCKY);
    let c = case(&dir, Some(&its_file(ROCKY)), Some(&its_distro(ROCKY)));
    assert_eq!(c.report.written_down.len(), 2, "{:#?}", c.report);
    let lines: usize = c
        .report
        .written_down
        .iter()
        .map(|d| d.adds.len() + d.lacks.len())
        .sum();
    assert_eq!(lines, 8);
    assert!(
        c.text
            .starts_with("Same, except 2 differences already written down.\n"),
        "{}",
        c.text
    );
    // an ansible row is a line the Ansible machine has and the telepatch machine lacks
    assert!(
        c.text.contains("\n    ansible     pip: pyaml\n"),
        "{}",
        c.text
    );
    assert!(
        c.text.contains("\n    ansible     /usr/local/bin: pyaml\n"),
        "{}",
        c.text
    );
    let entries = its_entries(ROCKY);
    let c = case(&dir, None, None);
    assert_eq!(
        sorted(c.report.not_written_down.adds.clone()),
        sorted(entries[0].adds.clone())
    );
    assert_eq!(
        sorted(c.report.not_written_down.lacks.clone()),
        sorted(entries[1].lacks.clone())
    );
    // a section's ansible rows come before its telepatch rows
    assert!(
        c.text.contains(
            "\n  ansible     /usr/local/bin: pyaml\n  telepatch   /usr/local/bin: mise\n"
        ),
        "{}",
        c.text
    );
}

// ---- every line is named once ----

#[test]
fn a_line_that_repeats_is_named_once_for_each_time_and_a_header_is_a_line_of_its_section() {
    let d = capture_dir(
        "== packages ==\nbash amd64\ncurl amd64\ncurl amd64\n== old ==\nx\n",
        "== packages ==\nbash amd64\nzsh amd64\nzsh amd64\n== new ==\nx\n",
    );
    let c = case(d.path(), None, None);
    assert_eq!(c.report.verdict, Verdict::NotSame);
    assert_eq!(
        c.report.not_written_down.lacks,
        [
            line("packages", "curl amd64"),
            line("packages", "curl amd64"),
            line("old", "== old =="),
            line("old", "x"),
        ]
    );
    assert_eq!(
        c.report.not_written_down.adds,
        [
            line("packages", "zsh amd64"),
            line("packages", "zsh amd64"),
            line("new", "== new =="),
            line("new", "x"),
        ]
    );
    assert_eq!(
        c.text,
        format!(
            "{NOT_WRITTEN_DOWN}
  ansible     packages: curl amd64
  ansible     packages: curl amd64
  telepatch   packages: zsh amd64
  telepatch   packages: zsh amd64
  ansible     old: == old ==
  ansible     old: x
  telepatch   new: == new ==
  telepatch   new: x

{WRITE_IT_DOWN}
"
        )
    );
}

#[test]
fn a_block_one_side_adds_is_named_whole_and_in_order_and_passes_once_written_down() {
    // a section in file order: its lines are not sorted
    let ubuntu = "-- /etc/apt/sources.list.d/ubuntu.sources\nTypes: deb\nURIs: u\nSuites: noble\n";
    for path in [
        "/etc/apt/sources.list.d/aa.sources",
        "/etc/apt/sources.list.d/zz.sources",
    ] {
        let block = format!("-- {path}\nTypes: deb\nURIs: other\n");
        let telepatch = if path.contains("aa") {
            format!("== apt sources ==\n{block}{ubuntu}== mise ==\nshim just\n")
        } else {
            format!("== apt sources ==\n{ubuntu}{block}== mise ==\nshim just\n")
        };
        let d = capture_dir(
            &format!("== apt sources ==\n{ubuntu}== mise ==\nshim just\n"),
            &telepatch,
        );
        let c = case(d.path(), None, None);
        let header = format!("-- {path}");
        assert_eq!(
            c.report.not_written_down.adds,
            [
                line("apt sources", &header),
                line("apt sources", "Types: deb"),
                line("apt sources", "URIs: other"),
            ],
            "{path}"
        );
        assert!(c.report.not_written_down.lacks.is_empty());
        // what the answer names, written down as it is, is what makes it pass
        let (_keep, file) = file_of(&[Difference {
            why: "the other repository".to_string(),
            distros: None,
            adds: c.report.not_written_down.adds.clone(),
            lacks: c.report.not_written_down.lacks.clone(),
        }]);
        let c = case(d.path(), Some(&file), None);
        assert_eq!(c.report.verdict, Verdict::SameExceptDeclared, "{path}");
    }
}

#[test]
fn what_the_answer_names_on_the_committed_pairs_passes_once_written_down() {
    for pair in [UBUNTU, ROCKY] {
        let dir = fixture(pair);
        let c = case(&dir, None, None);
        let (_keep, file) = file_of(&[Difference {
            why: "as named".to_string(),
            distros: None,
            adds: c.report.not_written_down.adds.clone(),
            lacks: c.report.not_written_down.lacks.clone(),
        }]);
        let c = case(&dir, Some(&file), None);
        assert_eq!(c.report.verdict, Verdict::SameExceptDeclared, "{pair}");
        assert_eq!(c.report.written_down.len(), 1);
    }
}

#[test]
fn a_difference_that_did_not_happen_and_a_line_nobody_wrote_down_are_both_listed() {
    let telepatch = BASE.replacen("curl amd64\n", "curl amd64\nzsh amd64\n", 1);
    let d = capture_dir(BASE, &telepatch);
    let (_keep, file) = differences_file(AWK);
    let c = case(d.path(), Some(&file), None);
    assert_eq!(c.report.verdict, Verdict::DifferencesDoNotFit);
    assert_eq!(c.report.did_not_happen.len(), 1);
    assert_eq!(
        c.report.not_written_down.adds,
        [line("packages", "zsh amd64")]
    );
    assert_eq!(
        c.text,
        format!(
            "{DID_NOT_HAPPEN}
  telepatch also installs awk
    telepatch   packages: awk amd64   the telepatch machine does not have it

{TAKE_IT_OUT}

This difference is not written down.
  telepatch   packages: zsh amd64

{WRITE_IT_DOWN}
"
        )
    );
}

#[test]
fn an_adds_line_that_both_captures_already_have_did_not_happen() {
    let d = capture_dir(BASE, BASE);
    let (_keep, file) = file_of(&[entry("bash is new", &[("packages", "bash amd64")], &[])]);
    let c = case(d.path(), Some(&file), None);
    assert_eq!(c.report.verdict, Verdict::DifferencesDoNotFit);
    assert_eq!(c.report.did_not_happen.len(), 1, "{:#?}", c.report);
    let did_not = &c.report.did_not_happen[0];
    assert_eq!(
        (did_not.list, did_not.reason),
        (List::Adds, Reason::BothHaveIt)
    );
    assert!(c.report.not_written_down.is_empty(), "{:#?}", c.report);
    assert!(
        c.text
            .contains("\n    telepatch   packages: bash amd64   both machines have it\n"),
        "{}",
        c.text
    );
}

#[test]
fn of_two_entries_that_write_one_line_down_the_later_did_not_happen() {
    let d = capture_dir(BASE, &base_with_awk());
    let (_keep, file) = file_of(&[
        entry("first", &[("packages", "awk amd64")], &[]),
        entry("second", &[("packages", "awk amd64")], &[]),
    ]);
    let c = case(d.path(), Some(&file), None);
    assert_eq!(c.report.verdict, Verdict::DifferencesDoNotFit);
    assert_eq!(c.report.written_down.len(), 1, "{:#?}", c.report);
    assert_eq!(c.report.written_down[0].entry, 1);
    assert_eq!(c.report.did_not_happen.len(), 1);
    assert_eq!(c.report.did_not_happen[0].entry, 2);
    assert_eq!(
        c.report.did_not_happen[0].reason,
        Reason::TelepatchDoesNotHaveIt
    );
}

#[test]
fn captures_that_differ_in_no_line_and_no_order_still_do_not_pass_and_say_so() {
    // the Ansible capture's last line does not end
    let d = capture_dir("== packages ==\nbash amd64", "== packages ==\nbash amd64\n");
    let c = case(d.path(), None, None);
    assert_eq!(c.report.verdict, Verdict::NotSame);
    assert!(c.report.not_written_down.is_empty() && c.report.reordered.is_empty());
    assert!(c.text.starts_with(&format!(
        "{NOT_WRITTEN_DOWN}\n  No line is on one side only"
    )));
    assert!(c.text.contains("tp compare shows the diff"), "{}", c.text);
    assert!(!c.text.contains(WRITE_IT_DOWN), "{}", c.text);
}

// ---- the versions ----

#[test]
fn the_versions_are_reported_apart_and_never_change_the_answer() {
    let versions = "== packages ==\nbash amd64 5.2\ncurl amd64 8.5\n";
    let d = capture_dir(BASE, BASE);
    std::fs::write(d.path().join("ansible.versions"), versions).unwrap();
    std::fs::write(d.path().join("telepatch.versions"), versions).unwrap();
    let c = case(d.path(), None, None);
    assert_eq!(
        c.text,
        "Same.\n\nVersions (never change the verdict): identical.\n"
    );
    assert_eq!(c.json["versions"]["same"], true);
    std::fs::write(
        d.path().join("telepatch.versions"),
        versions.replace("8.5", "8.6"),
    )
    .unwrap();
    let c = case(d.path(), None, None);
    assert_eq!(c.report.verdict, Verdict::Same);
    assert!(!c.report.versions.as_ref().expect("versions").same);
    assert!(
        c.text
            .starts_with("Same.\n\nVersions (never change the verdict) differ:\n"),
        "{}",
        c.text
    );
    assert!(c.text.contains("\n+curl amd64 8.6\n"), "{}", c.text);
    // and under an answer that does not pass
    std::fs::write(d.path().join("telepatch.state"), base_with_awk()).unwrap();
    let c = case(d.path(), None, None);
    assert_eq!(c.report.verdict, Verdict::NotSame);
    assert!(
        c.text.contains(&format!(
            "\n\n{WRITE_IT_DOWN}\n\nVersions (never change the verdict) differ:\n"
        )),
        "{}",
        c.text
    );
    // one versions capture alone is not compared
    std::fs::remove_file(d.path().join("ansible.versions")).unwrap();
    let c = case(d.path(), None, None);
    assert_eq!(c.report.versions, None);
    assert_eq!(c.json["versions"], serde_json::Value::Null);
}

// ---- the faces ----

#[test]
fn the_json_face_has_the_seven_fields() {
    let d = capture_dir(BASE, BASE);
    let c = case(d.path(), None, None);
    let keys: BTreeSet<&str> = c
        .json
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "verdict",
            "exit",
            "written_down",
            "did_not_happen",
            "not_written_down",
            "reordered",
            "versions",
        ])
    );
    assert_eq!(
        c.json,
        serde_json::json!({
            "verdict": "same",
            "exit": 0,
            "written_down": [],
            "did_not_happen": [],
            "not_written_down": {"adds": [], "lacks": []},
            "reordered": [],
            "versions": null
        })
    );
}

#[test]
fn request_and_report_convert_to_and_from_json() {
    let req = request(
        Path::new("captures"),
        Some(Path::new("differences.json")),
        Some("ubuntu2404"),
    );
    let json = serde_json::to_string(&req).unwrap();
    assert_eq!(
        json,
        r#"{"dir":"captures","differences":"differences.json","distro":"ubuntu2404"}"#
    );
    let back: MatchRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(back, req);
    let bare: MatchRequest = serde_json::from_str(r#"{"dir":"captures"}"#).unwrap();
    assert_eq!(bare, request(Path::new("captures"), None, None));
    assert!(serde_json::from_str::<MatchRequest>(r#"{"dir":"c","role":"tmux"}"#).is_err());
    // a report with every list filled
    let telepatch = BASE.replacen("curl amd64\n", "zsh amd64\n", 1);
    let d = capture_dir(BASE, &telepatch);
    let (_keep, file) = differences_file(AWK);
    let report = answer(&request(d.path(), Some(&file), None)).expect("an answer");
    assert!(!report.did_not_happen.is_empty() && !report.not_written_down.is_empty());
    let back: MatchReport = serde_json::from_str(&report.to_json()).expect("a report");
    assert_eq!(back, report);
    assert_eq!(report.to_json().lines().count(), 1);
}

// ---- exit 2 ----

#[test]
fn a_missing_side_exits_2_with_one_line_naming_the_file_and_the_capture_call() {
    for (side, name) in [(Side::Telepatch, "telepatch"), (Side::Ansible, "ansible")] {
        let d = capture_dir(BASE, BASE);
        let gone = d.path().join(format!("{name}.state"));
        std::fs::remove_file(&gone).unwrap();
        let dir = d.path().to_str().unwrap();
        match answer(&request(d.path(), None, None)) {
            Err(MatchError::MissingSide {
                side: s,
                path,
                dir: named,
            }) => {
                assert_eq!(
                    (s, path.as_path(), named.as_path()),
                    (side, gone.as_path(), d.path())
                );
            }
            other => panic!("{other:?}"),
        }
        let args = arguments(d.path(), None, None);
        let (code, out, err) = tp("match", &args);
        assert_eq!(code, 2, "{out}{err}");
        assert_eq!(out, "");
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.starts_with("tp match: "), "{err}");
        assert!(err.contains(gone.to_str().unwrap()), "{err}");
        assert!(
            err.contains(&format!(
                "tp capture --host <dest> --side {name} --out {dir}"
            )),
            "{err}"
        );
        assert_eq!(tp("compare", &args).0, 2);
        // --json changes neither the code nor where the line goes
        let mut args = args;
        args.push("--json".to_string());
        let (code, out, json_err) = tp("match", &args);
        assert_eq!((code, out.as_str()), (2, ""));
        assert_eq!(json_err, err);
    }
    // a directory that is not there is its Ansible side missing
    let d = tempfile::tempdir().unwrap();
    let nowhere = d.path().join("captures");
    let (code, _, err) = tp("match", &arguments(&nowhere, None, None));
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--side ansible"), "{err}");
}

#[test]
fn a_refused_file_exits_2_and_names_the_entry_and_the_command_writes_no_file() {
    let d = capture_dir(BASE, &base_with_awk());
    let before = listing(d.path());
    // refused even on a distro it does not list
    let (_keep, file) = differences_file(
        r#"[{"why": "fine", "adds": [{"section": "packages", "line": "awk amd64"}]},
            {"why": "bad", "distros": ["fedora43", ""], "adds": [{"section": "packages", "line": "x"}]}]"#,
    );
    match answer(&request(d.path(), Some(&file), Some("ubuntu2404"))) {
        Err(MatchError::Input(CompareError::Refused { path, reasons })) => {
            assert_eq!(path, file);
            assert_eq!(reasons.len(), 1, "{reasons:?}");
            assert!(reasons[0].starts_with("entry 2 (\"bad\")"), "{reasons:?}");
        }
        other => panic!("{other:?}"),
    }
    let args = arguments(d.path(), Some(&file), Some("ubuntu2404"));
    let (code, out, err) = tp("match", &args);
    assert_eq!(code, 2, "{out}{err}");
    assert_eq!(out, "");
    assert!(err.starts_with("tp match: "), "{err}");
    assert!(err.contains("entry 2 (\"bad\")"), "{err}");
    // the refusal is the comparison's, word for word
    let (compare_code, _, compare_err) = tp("compare", &args);
    assert_eq!(compare_code, 2);
    assert_eq!(
        err.strip_prefix("tp match: "),
        compare_err.strip_prefix("tp compare: ")
    );
    assert_eq!(listing(d.path()), before, "the command wrote a file");
    assert_eq!(listing(file.parent().unwrap()), ["differences.json"]);
}

#[test]
fn an_unreadable_or_malformed_input_and_a_usage_error_exit_2() {
    let d = capture_dir(BASE, BASE);
    let (_keep, file) = differences_file("[{");
    for args in [
        // malformed JSON
        arguments(d.path(), Some(&file), None),
        // a differences file that is not there
        arguments(d.path(), Some(&d.path().join("gone.json")), None),
        // not an array of entries
        arguments(d.path(), Some(&d.path().join("ansible.state")), None),
        // usage errors
        vec![],
        vec![
            d.path().to_str().unwrap().to_string(),
            "--no-such-flag".to_string(),
        ],
        vec![
            d.path().to_str().unwrap().to_string(),
            "--differences".to_string(),
        ],
    ] {
        let (code, out, err) = tp("match", &args);
        assert_eq!(code, 2, "{args:?}: {out}{err}");
        assert_eq!(out, "", "{args:?}");
        assert!(!err.is_empty(), "{args:?}");
        assert_eq!(tp("compare", &args).0, 2, "{args:?}");
    }
    assert!(matches!(
        answer(&request(d.path(), Some(&d.path().join("gone.json")), None)),
        Err(MatchError::Input(CompareError::Read { .. }))
    ));
}
