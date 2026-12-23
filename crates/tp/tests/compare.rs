//! `tp compare`: the comparison of two captures, case by case, and the
//! command's two faces and exit codes. The cases are those of the shell
//! comparison's self-test (`scripts/harness/lib/compare.sh`), with the
//! written-down differences in JSON, plus the rules that self-test leaves out.

use std::path::Path;

use assert_cmd::Command;
use tp::compare::{
    Captures, CompareReport, CompareRequest, Difference, List, ProblemKind, Verdict, compare,
    compare_captures, parse_differences,
};

/// The Ansible side of the differences cases.
const BASE: &str = "== packages ==\nbash amd64\ncurl amd64\n== /usr/local/bin ==\nuv\n== mise ==\nprofile.d mise.sh\n";
/// The distro the differences cases run on.
const DISTRO: &str = "rockylinux9";
/// One entry: telepatch also installs awk.
const PLUS: &str = r#"[{"why": "telepatch also installs awk",
  "adds": [{"section": "packages", "line": "awk amd64"}]}]"#;

fn captures(ansible: &str, telepatch: &str) -> Captures {
    Captures {
        ansible_state: ansible.to_string(),
        telepatch_state: telepatch.to_string(),
        ansible_versions: None,
        telepatch_versions: None,
    }
}

fn differences(json: &str) -> Vec<Difference> {
    parse_differences(json).unwrap_or_else(|e| panic!("refused: {e:?}"))
}

/// Compare on `DISTRO` with the differences of `json`, or with no file.
fn with(ansible: &str, telepatch: &str, json: Option<&str>) -> CompareReport {
    let d = json.map(differences);
    compare_captures(&captures(ansible, telepatch), d.as_deref(), Some(DISTRO))
}

/// `BASE` with awk installed too.
fn base_with_awk() -> String {
    BASE.replacen("bash", "awk amd64\nbash", 1)
}

/// `BASE` without curl.
fn base_without_curl() -> String {
    BASE.replacen("curl amd64\n", "", 1)
}

/// The diff's lines that start with `sign`, the two file headers left out.
fn changed(diff: &str, sign: char) -> Vec<&str> {
    diff.lines()
        .filter(|l| l.starts_with(sign) && !l.starts_with("---") && !l.starts_with("+++"))
        .collect()
}

fn refusals(json: &str) -> Vec<String> {
    match parse_differences(json) {
        Ok(d) => panic!("accepted: {d:?}"),
        Err(r) => r,
    }
}

fn assert_verdict(r: &CompareReport, want: Verdict) {
    assert_eq!(r.verdict, want, "{r:#?}");
    let code = match want {
        Verdict::Same | Verdict::SameExceptDeclared => 0,
        Verdict::NotSame | Verdict::DifferencesDoNotFit => 1,
    };
    assert_eq!(r.exit_code(), code, "{r:#?}");
}

// ---- the three plain capture cases ----

const STATE: &str = "== packages ==\nbash amd64\ncurl amd64\n== /usr/local/bin ==\nuv\n";
const VERSIONS: &str = "== packages ==\nbash amd64 5.2\ncurl amd64 8.5\n";

fn with_versions(telepatch: &str, telepatch_versions: &str) -> CompareReport {
    let c = Captures {
        ansible_state: STATE.to_string(),
        telepatch_state: telepatch.to_string(),
        ansible_versions: Some(VERSIONS.to_string()),
        telepatch_versions: Some(telepatch_versions.to_string()),
    };
    compare_captures(&c, None, None)
}

#[test]
fn equal_captures_are_the_same() {
    let r = with_versions(STATE, VERSIONS);
    assert_verdict(&r, Verdict::Same);
    assert!(r.diff.is_empty(), "{r:#?}");
    let v = r.versions.expect("versions compared");
    assert!(v.same && v.diff.is_empty(), "{v:?}");
}

#[test]
fn a_package_missing_on_the_telepatch_side_is_not_the_same() {
    let r = with_versions(&STATE.replacen("curl amd64\n", "", 1), VERSIONS);
    assert_verdict(&r, Verdict::NotSame);
    assert_eq!(changed(&r.diff, '-'), ["-curl amd64"], "{}", r.diff);
    assert!(changed(&r.diff, '+').is_empty(), "{}", r.diff);
}

#[test]
fn a_version_only_change_is_the_same_and_the_versions_diff_is_reported() {
    let r = with_versions(STATE, &VERSIONS.replace("8.5", "8.6"));
    assert_verdict(&r, Verdict::Same);
    let v = r.versions.expect("versions compared");
    assert!(!v.same, "{v:?}");
    assert_eq!(changed(&v.diff, '+'), ["+curl amd64 8.6"], "{}", v.diff);
    assert_eq!(changed(&v.diff, '-'), ["-curl amd64 8.5"], "{}", v.diff);
}

#[test]
fn versions_never_change_the_verdict() {
    let r = with_versions(&STATE.replacen("uv\n", "", 1), VERSIONS);
    assert_verdict(&r, Verdict::NotSame);
    assert!(r.versions.expect("versions").same);
    let r = with_versions(STATE, "something else entirely\n");
    assert_verdict(&r, Verdict::Same);
}

// ---- the written-down differences cases ----

#[test]
fn no_differences_file() {
    let r = with(BASE, BASE, None);
    assert_verdict(&r, Verdict::Same);
    assert_eq!(r.intended_state, None, "no file, no applied state");
    assert_eq!(r.applied_lines, 0);
}

#[test]
fn an_add_is_applied_in_sort_order() {
    let r = with(BASE, &base_with_awk(), Some(PLUS));
    assert_verdict(&r, Verdict::SameExceptDeclared);
    assert_eq!(r.applied_lines, 1);
    assert_eq!(r.intended_state.as_deref(), Some(base_with_awk().as_str()));
    assert_eq!(r.applied.len(), 1);
    assert_eq!(r.applied[0].entry, 1);
    assert_eq!(r.applied[0].why, "telepatch also installs awk");
}

#[test]
fn an_add_in_a_section_that_sorts_last() {
    let json = r#"[{"why": "a node shim", "adds": [{"section": "mise", "line": "shim node"}]}]"#;
    let r = with(BASE, &format!("{BASE}shim node\n"), Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
    assert_eq!(r.applied_lines, 1);
}

#[test]
fn an_add_missing_on_the_telepatch_side_fails() {
    let r = with(BASE, BASE, Some(PLUS));
    assert_verdict(&r, Verdict::NotSame);
    assert_eq!(changed(&r.diff, '-'), ["-awk amd64"], "{}", r.diff);
}

#[test]
fn a_lacks_is_applied() {
    let json = r#"[{"why": "no curl", "lacks": [{"section": "packages", "line": "curl amd64"}]}]"#;
    let r = with(BASE, &base_without_curl(), Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
    assert_eq!(r.applied_lines, 1);
    assert_eq!(
        r.intended_state.as_deref(),
        Some(base_without_curl().as_str())
    );
}

#[test]
fn a_lacks_absent_on_the_ansible_side_does_not_fit() {
    let json = r#"[{"why": "no zsh", "lacks": [{"section": "packages", "line": "zsh amd64"}]}]"#;
    let r = with(BASE, BASE, Some(json));
    assert_verdict(&r, Verdict::DifferencesDoNotFit);
    assert_eq!(r.problems.len(), 1, "{r:#?}");
    let p = &r.problems[0];
    assert_eq!(p.kind, ProblemKind::NotOnTheAnsibleSide);
    assert_eq!((p.entry, p.list), (1, List::Lacks));
    assert_eq!(
        (p.section.as_str(), p.line.as_str()),
        ("packages", "zsh amd64")
    );
    assert!(p.to_string().contains("zsh amd64"), "{p}");
    assert!(r.diff.is_empty(), "no diff when the file does not fit");
}

#[test]
fn an_unknown_section_does_not_fit() {
    let json = r#"[{"why": "x", "adds": [{"section": "nosuch", "line": "x"}]}]"#;
    let r = with(BASE, BASE, Some(json));
    assert_verdict(&r, Verdict::DifferencesDoNotFit);
    assert_eq!(r.problems.len(), 1, "{r:#?}");
    assert_eq!(r.problems[0].kind, ProblemKind::UnknownSection);
    assert_eq!(r.problems[0].list, List::Adds);
    assert!(r.problems[0].to_string().contains("nosuch"));
}

#[test]
fn a_difference_nobody_wrote_down_still_fails() {
    let r = with(BASE, &format!("{}zzz amd64\n", base_with_awk()), Some(PLUS));
    assert_verdict(&r, Verdict::NotSame);
    assert_eq!(changed(&r.diff, '+'), ["+zzz amd64"], "{}", r.diff);
    assert!(changed(&r.diff, '-').is_empty(), "{}", r.diff);
    assert_eq!(r.applied_lines, 1);
}

#[test]
fn an_empty_differences_file_is_the_same() {
    let r = with(BASE, BASE, Some("[]"));
    assert_verdict(&r, Verdict::Same);
    assert_eq!(r.applied_lines, 0);
}

// ---- entries scoped to distros ----

#[test]
fn a_scoped_add_is_applied_on_a_listed_distro() {
    let json = r#"[{"why": "awk", "distros": ["rockylinux9", "rockylinux10"],
      "adds": [{"section": "packages", "line": "awk amd64"}]}]"#;
    let r = with(BASE, &base_with_awk(), Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
    assert_eq!(r.applied_lines, 1);
}

#[test]
fn a_scoped_add_is_ignored_on_an_unlisted_distro() {
    let json = r#"[{"why": "awk", "distros": ["fedora43", "debian13"],
      "adds": [{"section": "packages", "line": "awk amd64"}]}]"#;
    let r = with(BASE, BASE, Some(json));
    assert_verdict(&r, Verdict::Same);
    assert_eq!(r.applied_lines, 0);
    assert!(r.applied.is_empty());
}

#[test]
fn a_scoped_lacks_is_applied_on_a_listed_distro() {
    let json = r#"[{"why": "no curl", "distros": ["rockylinux9"],
      "lacks": [{"section": "packages", "line": "curl amd64"}]}]"#;
    let r = with(BASE, &base_without_curl(), Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
}

#[test]
fn a_scoped_lacks_absent_on_a_listed_distro_does_not_fit() {
    let json = r#"[{"why": "no zsh", "distros": ["rockylinux9"],
      "lacks": [{"section": "packages", "line": "zsh amd64"}]}]"#;
    let r = with(BASE, BASE, Some(json));
    assert_verdict(&r, Verdict::DifferencesDoNotFit);
    assert_eq!(r.problems[0].kind, ProblemKind::NotOnTheAnsibleSide);
}

#[test]
fn a_scoped_lacks_absent_but_unlisted_is_ignored_and_not_checked() {
    let json = r#"[{"why": "no zsh", "distros": ["fedora43"],
      "lacks": [{"section": "packages", "line": "zsh amd64"}]},
      {"why": "unknown section, unlisted", "distros": ["fedora43"],
      "adds": [{"section": "nosuch", "line": "x"}]}]"#;
    let r = with(BASE, BASE, Some(json));
    assert_verdict(&r, Verdict::Same);
    assert!(r.problems.is_empty(), "{r:#?}");
}

#[test]
fn a_scoped_add_missing_on_the_telepatch_side_of_a_listed_distro_fails() {
    let json = r#"[{"why": "awk", "distros": ["rockylinux9"],
      "adds": [{"section": "packages", "line": "awk amd64"}]}]"#;
    let r = with(BASE, BASE, Some(json));
    assert_verdict(&r, Verdict::NotSame);
}

#[test]
fn with_no_distro_a_scoped_entry_is_ignored() {
    let json = r#"[{"why": "no zsh", "distros": ["rockylinux9"],
      "lacks": [{"section": "packages", "line": "zsh amd64"}]},
      {"why": "awk", "adds": [{"section": "packages", "line": "awk amd64"}]}]"#;
    let d = differences(json);
    let r = compare_captures(&captures(BASE, &base_with_awk()), Some(d.as_slice()), None);
    assert_verdict(&r, Verdict::SameExceptDeclared);
    assert_eq!(r.applied_lines, 1);
    assert_eq!(
        r.applied[0].entry, 2,
        "entries are numbered from 1 in file order"
    );
}

// ---- refusals: the old scope-syntax cases, and the rest ----

#[test]
fn distros_that_are_not_a_list_are_refused() {
    let r = refusals(
        r#"[{"why": "awk", "distros": "rockylinux9", "adds": [{"section": "packages", "line": "awk amd64"}]}]"#,
    );
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(r[0].starts_with("entry 1 (\"awk\")"), "{r:?}");
}

#[test]
fn empty_distros_are_refused() {
    let r = refusals(
        r#"[{"why": "awk", "distros": [], "adds": [{"section": "packages", "line": "awk amd64"}]}]"#,
    );
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(
        r[0].starts_with("entry 1 (\"awk\")") && r[0].contains("distros"),
        "{r:?}"
    );
}

#[test]
fn an_empty_distro_member_is_refused() {
    let r = refusals(
        r#"[{"why": "awk", "distros": ["rockylinux9", ""], "adds": [{"section": "packages", "line": "awk amd64"}]}]"#,
    );
    assert!(r[0].contains("distros"), "{r:?}");
}

#[test]
fn a_distro_member_of_other_characters_is_refused() {
    let r = refusals(
        r#"[{"why": "awk", "distros": ["Rocky-9"], "adds": [{"section": "packages", "line": "awk amd64"}]}]"#,
    );
    assert!(r[0].contains("Rocky-9"), "{r:?}");
}

#[test]
fn bad_distros_are_refused_even_for_an_unlisted_distro_naming_the_entry() {
    let json = r#"[{"why": "fine", "distros": ["fedora43"], "adds": [{"section": "packages", "line": "x"}]},
      {"why": "bad", "distros": ["fedora43", ""], "adds": [{"section": "packages", "line": "x"}]}]"#;
    let r = refusals(json);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(r[0].starts_with("entry 2 (\"bad\")"), "{r:?}");
}

#[test]
fn lines_under_neither_adds_nor_lacks_are_refused() {
    // The old form's line with no + or - sign.
    let r =
        refusals(r#"[{"why": "awk", "lines": [{"section": "packages", "line": "awk amd64"}]}]"#);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(
        r[0].starts_with("entry 1 (\"awk\")") && r[0].contains("lines"),
        "{r:?}"
    );
}

#[test]
fn an_unknown_key_is_refused_naming_the_entry() {
    let r = refusals(
        r#"[{"why": "ok", "adds": [{"section": "packages", "line": "x"}]},
            {"why": "typo", "add": [{"section": "packages", "line": "x"}]}]"#,
    );
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(
        r[0].starts_with("entry 2 (\"typo\")") && r[0].contains("add"),
        "{r:?}"
    );
    let r =
        refusals(r#"[{"why": "w", "adds": [{"section": "packages", "line": "x", "extra": 1}]}]"#);
    assert!(
        r[0].starts_with("entry 1 (\"w\")") && r[0].contains("extra"),
        "{r:?}"
    );
}

#[test]
fn a_missing_or_empty_why_is_refused() {
    let r = refusals(r#"[{"adds": [{"section": "packages", "line": "x"}]}]"#);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(
        r[0].starts_with("entry 1:") && r[0].contains("why"),
        "{r:?}"
    );
    let r = refusals(r#"[{"why": "  ", "adds": [{"section": "packages", "line": "x"}]}]"#);
    assert!(
        r[0].starts_with("entry 1:") && r[0].contains("why"),
        "{r:?}"
    );
}

#[test]
fn an_entry_with_neither_adds_nor_lacks_is_refused() {
    let r = refusals(r#"[{"why": "nothing"}]"#);
    assert!(r[0].starts_with("entry 1 (\"nothing\")"), "{r:?}");
    let r = refusals(r#"[{"why": "nothing", "adds": [], "lacks": []}]"#);
    assert!(r[0].starts_with("entry 1 (\"nothing\")"), "{r:?}");
}

#[test]
fn every_refused_entry_is_named() {
    let r = refusals(
        r#"[{"why": ""}, {"why": "ok", "adds": [{"section": "s", "line": "l"}]}, {"why": "none"}]"#,
    );
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(r[0].starts_with("entry 1"), "{r:?}");
    assert!(r[1].starts_with("entry 3 (\"none\")"), "{r:?}");
}

#[test]
fn a_file_that_is_not_an_array_of_entries_is_refused() {
    assert_eq!(refusals(r#"{"why": "x"}"#).len(), 1);
    assert_eq!(refusals("not json").len(), 1);
    assert_eq!(refusals(r#"["just a string"]"#).len(), 1);
}

// ---- a section in file order (apt sources) ----

const SRC: &str = "== apt sources ==\n-- /etc/apt/sources.list\n# moved\n-- /etc/apt/sources.list.d/h.list\ndeb h noble main\n-- /etc/apt/sources.list.d/ubuntu.sources\nTypes: deb\n== mise ==\nprofile.d mise.sh\n";

#[test]
fn an_added_block_is_placed_by_its_header_in_a_file_ordered_section() {
    let json = r#"[{"why": "the h repo moves to deb822",
      "lacks": [{"section": "apt sources", "line": "-- /etc/apt/sources.list.d/h.list"},
                {"section": "apt sources", "line": "deb h noble main"}],
      "adds": [{"section": "apt sources", "line": "-- /etc/apt/sources.list.d/h.sources"},
               {"section": "apt sources", "line": "Types: deb"},
               {"section": "apt sources", "line": "URIs: h"}]}]"#;
    let out = "== apt sources ==\n-- /etc/apt/sources.list\n# moved\n-- /etc/apt/sources.list.d/h.sources\nTypes: deb\nURIs: h\n-- /etc/apt/sources.list.d/ubuntu.sources\nTypes: deb\n== mise ==\nprofile.d mise.sh\n";
    let r = with(SRC, out, Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
    assert_eq!(r.applied_lines, 5);
    assert_eq!(r.intended_state.as_deref(), Some(out));
}

#[test]
fn an_added_block_whose_header_sorts_last_goes_at_the_end() {
    let ansible = SRC.replacen(
        "-- /etc/apt/sources.list.d/h.list\ndeb h noble main\n",
        "",
        1,
    );
    let json = r#"[{"why": "z", "adds": [{"section": "apt sources", "line": "-- /etc/apt/sources.list.d/z.sources"},
      {"section": "apt sources", "line": "URIs: z"}]}]"#;
    let out = "== apt sources ==\n-- /etc/apt/sources.list\n# moved\n-- /etc/apt/sources.list.d/ubuntu.sources\nTypes: deb\n-- /etc/apt/sources.list.d/z.sources\nURIs: z\n== mise ==\nprofile.d mise.sh\n";
    let r = with(&ansible, out, Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
    assert_eq!(r.intended_state.as_deref(), Some(out));
}

#[test]
fn a_file_ordered_merge_keeps_leading_lines_first_and_ties_existing_first() {
    // Not sorted: "z first" before the headers; added lines before any added
    // header go at the end; an added block with an existing header comes after it.
    let ansible = "== s ==\nz first\n-- /b\nb1\n-- /d\nd1\n";
    let json = r#"[{"why": "w", "adds": [
      {"section": "s", "line": "loose"},
      {"section": "s", "line": "-- /a"}, {"section": "s", "line": "a1"},
      {"section": "s", "line": "-- /b"}, {"section": "s", "line": "b2"},
      {"section": "s", "line": "-- /e"}]}]"#;
    let want = "== s ==\nz first\n-- /a\na1\n-- /b\nb1\n-- /b\nb2\n-- /d\nd1\n-- /e\nloose\n";
    let r = with(ansible, want, Some(json));
    assert_eq!(r.intended_state.as_deref(), Some(want), "{r:#?}");
    assert_verdict(&r, Verdict::SameExceptDeclared);
}

// ---- the rules the self-test leaves out ----

#[test]
fn a_lacks_removes_one_occurrence() {
    let ansible = "== s ==\na\nb\nb\nc\n";
    let json = r#"[{"why": "w", "lacks": [{"section": "s", "line": "b"}]}]"#;
    let r = with(ansible, "== s ==\na\nb\nc\n", Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
}

#[test]
fn two_lacks_of_a_line_that_occurs_once_both_apply_and_remove_it_once() {
    // The check that a lacks line is on the Ansible side counts no occurrences.
    let ansible = "== s ==\na\nb\nc\n";
    let json = r#"[{"why": "w", "lacks": [{"section": "s", "line": "b"}, {"section": "s", "line": "b"}]}]"#;
    let r = with(ansible, "== s ==\na\nc\n", Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
    assert_eq!(r.applied_lines, 2);
}

#[test]
fn whether_a_section_is_sorted_is_judged_after_the_removals() {
    let ansible = "== s ==\nb\na\nc\n";
    let json = r#"[{"why": "w", "lacks": [{"section": "s", "line": "b"}], "adds": [{"section": "s", "line": "bb"}]}]"#;
    let r = with(ansible, "== s ==\na\nbb\nc\n", Some(json));
    assert_eq!(r.intended_state.as_deref(), Some("== s ==\na\nbb\nc\n"));
    assert_verdict(&r, Verdict::SameExceptDeclared);
}

#[test]
fn a_sorted_section_merges_in_byte_order() {
    let ansible = "== s ==\nB\nb\n";
    let json = r#"[{"why": "w", "adds": [{"section": "s", "line": "a"}, {"section": "s", "line": "C"}, {"section": "s", "line": "b"}]}]"#;
    let r = with(ansible, "", Some(json));
    assert_eq!(
        r.intended_state.as_deref(),
        Some("== s ==\nB\nC\na\nb\nb\n")
    );
}

#[test]
fn every_unknown_section_is_reported_and_the_lines_that_fit_are_still_applied() {
    // An older capture with no mise section: five lines do not fit, one does.
    let ansible = "== packages ==\nbash amd64\n== /usr/local/bin ==\nuv\n";
    let json = r#"[{"why": "mise is installed by telepatch",
      "adds": [{"section": "mise", "line": "a"}, {"section": "mise", "line": "b"},
               {"section": "mise", "line": "c"}, {"section": "mise", "line": "d"},
               {"section": "/usr/local/bin", "line": "mise"},
               {"section": "mise", "line": "e"}]}]"#;
    let r = with(ansible, ansible, Some(json));
    assert_verdict(&r, Verdict::DifferencesDoNotFit);
    assert_eq!(r.problems.len(), 5, "{r:#?}");
    assert!(
        r.problems
            .iter()
            .all(|p| p.kind == ProblemKind::UnknownSection)
    );
    let lines: Vec<&str> = r.problems.iter().map(|p| p.line.as_str()).collect();
    assert_eq!(lines, ["a", "b", "c", "d", "e"], "in file order");
    assert_eq!(r.applied_lines, 1);
    assert_eq!(
        r.intended_state.as_deref(),
        Some("== packages ==\nbash amd64\n== /usr/local/bin ==\nmise\nuv\n")
    );
    assert!(r.diff.is_empty());
}

#[test]
fn an_unknown_section_is_reported_before_the_lacks_check_and_problems_keep_file_order() {
    let json = r#"[{"why": "one", "lacks": [{"section": "nosuch", "line": "x"}]},
      {"why": "two", "lacks": [{"section": "packages", "line": "zsh amd64"}]},
      {"why": "three", "adds": [{"section": "nosuch2", "line": "y"}]}]"#;
    let r = with(BASE, BASE, Some(json));
    assert_verdict(&r, Verdict::DifferencesDoNotFit);
    let got: Vec<(usize, ProblemKind)> = r.problems.iter().map(|p| (p.entry, p.kind)).collect();
    assert_eq!(
        got,
        [
            (1, ProblemKind::UnknownSection),
            (2, ProblemKind::NotOnTheAnsibleSide),
            (3, ProblemKind::UnknownSection)
        ]
    );
}

#[test]
fn the_lacks_check_reads_a_section_up_to_the_next_line_that_starts_like_a_header() {
    // "== note" is a line of the section, but the check stops there.
    let ansible = "== s ==\na\n== note\nb\n";
    let json = r#"[{"why": "w", "lacks": [{"section": "s", "line": "b"}]}]"#;
    let r = with(ansible, ansible, Some(json));
    assert_verdict(&r, Verdict::DifferencesDoNotFit);
    let json = r#"[{"why": "w", "lacks": [{"section": "s", "line": "== note"}]}]"#;
    let r = with(ansible, "== s ==\na\nb\n", Some(json));
    assert_verdict(&r, Verdict::SameExceptDeclared);
}

#[test]
fn a_section_named_twice_gets_the_lines_in_each() {
    let ansible = "== s ==\nb\n== t ==\nx\n== s ==\nc\n";
    let json = r#"[{"why": "w", "adds": [{"section": "s", "line": "a"}]}]"#;
    let r = with(ansible, "", Some(json));
    assert_eq!(
        r.intended_state.as_deref(),
        Some("== s ==\na\nb\n== t ==\nx\n== s ==\na\nc\n")
    );
}

#[test]
fn lines_before_the_first_header_are_kept() {
    let ansible = "# captured\n== packages ==\nbash amd64\n";
    let json = r#"[{"why": "w", "adds": [{"section": "packages", "line": "awk amd64"}]}]"#;
    let want = "# captured\n== packages ==\nawk amd64\nbash amd64\n";
    let r = with(ansible, want, Some(json));
    assert_eq!(r.intended_state.as_deref(), Some(want));
    assert_verdict(&r, Verdict::SameExceptDeclared);
}

#[test]
fn the_applied_state_ends_every_line_and_is_compared_only_when_a_line_applied() {
    let ansible = "== packages ==\nbash amd64";
    let telepatch = "== packages ==\nbash amd64\n";
    // No line applied: the Ansible capture is compared as it is.
    let r = with(ansible, telepatch, Some("[]"));
    assert_verdict(&r, Verdict::NotSame);
    assert_eq!(
        r.intended_state.as_deref(),
        Some(telepatch),
        "still rebuilt"
    );
    let scoped_out = r#"[{"why": "w", "distros": ["fedora43"], "adds": [{"section": "packages", "line": "x"}]}]"#;
    assert_verdict(
        &with(ansible, telepatch, Some(scoped_out)),
        Verdict::NotSame,
    );
    // A line applied: the rebuilt state, every line ended, is compared.
    let json = r#"[{"why": "w", "adds": [{"section": "packages", "line": "awk amd64"}]}]"#;
    let r = with(
        ansible,
        "== packages ==\nawk amd64\nbash amd64\n",
        Some(json),
    );
    assert_verdict(&r, Verdict::SameExceptDeclared);
}

#[test]
fn the_diff_is_against_the_applied_state_with_the_capture_names() {
    let r = with(BASE, BASE, Some(PLUS));
    assert!(
        r.diff
            .starts_with("--- ansible.state\n+++ telepatch.state\n"),
        "{}",
        r.diff
    );
}

// ---- the faces ----

#[test]
fn the_text_face_starts_with_the_verdict() {
    assert!(with(BASE, BASE, None).to_text().starts_with("Same.\n"));
    let t = with(BASE, &base_with_awk(), Some(PLUS)).to_text();
    assert!(
        t.starts_with("Same, except 1 difference already written down.\n"),
        "{t}"
    );
    assert!(t.contains("telepatch also installs awk"), "{t}");
    assert!(t.contains("+packages|awk amd64"), "{t}");
    let json = r#"[{"why": "two", "adds": [{"section": "packages", "line": "awk amd64"}],
      "lacks": [{"section": "packages", "line": "curl amd64"}]}]"#;
    let t = with(
        BASE,
        &base_with_awk().replacen("curl amd64\n", "", 1),
        Some(json),
    )
    .to_text();
    // N counts the entries that applied, not their lines: one entry of two
    // lines is one difference, said once with its reason.
    assert!(
        t.starts_with("Same, except 1 difference already written down.\n"),
        "{t}"
    );
    assert_eq!(t.matches("\n  two\n").count(), 1, "{t}");
    let json = r#"[{"why": "one", "adds": [{"section": "packages", "line": "awk amd64"}]},
      {"why": "other", "lacks": [{"section": "packages", "line": "curl amd64"}]}]"#;
    let r = with(
        BASE,
        &base_with_awk().replacen("curl amd64\n", "", 1),
        Some(json),
    );
    assert_eq!(r.applied_lines, 2);
    let t = r.to_text();
    assert!(
        t.starts_with("Same, except 2 differences already written down.\n"),
        "{t}"
    );
    let t = with(BASE, &base_without_curl(), None).to_text();
    assert!(t.starts_with("Not the same.\n"), "{t}");
    assert!(t.contains("\n-curl amd64\n"), "{t}");
    let json = r#"[{"why": "x", "adds": [{"section": "nosuch", "line": "x"}]}]"#;
    let t = with(BASE, BASE, Some(json)).to_text();
    assert!(t.starts_with("Not the same.\n"), "{t}");
    assert!(t.contains("nosuch"), "{t}");
}

#[test]
fn the_text_face_reports_the_versions_apart() {
    let t = with_versions(STATE, &VERSIONS.replace("8.5", "8.6")).to_text();
    assert!(t.starts_with("Same.\n"), "{t}");
    assert!(t.contains("+curl amd64 8.6"), "{t}");
}

#[test]
fn the_report_round_trips_through_json() {
    let r = with(BASE, &format!("{}zzz amd64\n", base_with_awk()), Some(PLUS));
    let back: CompareReport = serde_json::from_str(&r.to_json()).expect("a report");
    assert_eq!(back, r);
    let v: serde_json::Value = serde_json::from_str(&r.to_json()).unwrap();
    assert_eq!(v["verdict"], "not_same");
    let req = CompareRequest {
        dir: "captures".into(),
        differences: Some("d.json".into()),
        distro: Some(DISTRO.into()),
    };
    let back: CompareRequest = serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
    assert_eq!(back, req);
}

// ---- the command: files, exit codes ----

fn capture_dir(ansible: &str, telepatch: &str) -> tempfile::TempDir {
    let d = tempfile::tempdir().expect("a temporary directory");
    std::fs::write(d.path().join("ansible.state"), ansible).unwrap();
    std::fs::write(d.path().join("telepatch.state"), telepatch).unwrap();
    d
}

fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Run `tp compare` and return (exit code, stdout, stderr).
fn tp_compare(args: &[&str]) -> (i32, String, String) {
    let out = Command::cargo_bin("tp")
        .unwrap()
        .arg("compare")
        .args(args)
        .output()
        .expect("tp runs");
    (
        out.status.code().expect("an exit code"),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn the_request_reads_the_directory_and_the_versions_only_in_pairs() {
    let d = capture_dir(STATE, STATE);
    let req = CompareRequest {
        dir: d.path().to_path_buf(),
        differences: None,
        distro: None,
    };
    std::fs::write(d.path().join("ansible.versions"), VERSIONS).unwrap();
    let r = compare(&req).expect("compared");
    assert_eq!(r.versions, None, "one versions file is not compared");
    std::fs::write(
        d.path().join("telepatch.versions"),
        VERSIONS.replace("8.5", "8.6"),
    )
    .unwrap();
    let r = compare(&req).expect("compared");
    assert!(!r.versions.expect("versions").same);
}

#[test]
fn the_command_exits_0_on_same_and_writes_no_file() {
    let d = capture_dir(BASE, &base_with_awk());
    let json = d.path().join("differences.json");
    std::fs::write(&json, PLUS).unwrap();
    let before = listing(d.path());
    let dir = d.path().to_str().unwrap();
    let (code, out, _) = tp_compare(&[dir]);
    assert_eq!(code, 1, "{out}");
    let (code, out, _) = tp_compare(&[
        dir,
        "--differences",
        json.to_str().unwrap(),
        "--distro",
        DISTRO,
    ]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.starts_with("Same, except 1 difference already written down.\n"),
        "{out}"
    );
    assert_eq!(listing(d.path()), before, "the command wrote a file");
    let d = capture_dir(BASE, BASE);
    let (code, out, _) = tp_compare(&[d.path().to_str().unwrap()]);
    assert_eq!((code, out.as_str()), (0, "Same.\n"));
}

#[test]
fn the_command_exits_1_when_the_differences_do_not_fit() {
    let d = capture_dir(BASE, BASE);
    let json = d.path().join("differences.json");
    std::fs::write(
        &json,
        r#"[{"why": "x", "adds": [{"section": "nosuch", "line": "x"}]}]"#,
    )
    .unwrap();
    let (code, out, _) = tp_compare(&[
        d.path().to_str().unwrap(),
        "--differences",
        json.to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.starts_with("Not the same.\n") && out.contains("nosuch"),
        "{out}"
    );
}

#[test]
fn the_json_face_is_one_object() {
    let d = capture_dir(BASE, &base_with_awk());
    let json = d.path().join("differences.json");
    std::fs::write(&json, PLUS).unwrap();
    let (code, out, _) = tp_compare(&[
        d.path().to_str().unwrap(),
        "--differences",
        json.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.lines().count(), 1, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("one JSON object");
    assert_eq!(v["verdict"], "same_except_declared");
    assert_eq!(v["applied_lines"], 1);
    assert_eq!(v["applied"][0]["why"], "telepatch also installs awk");
}

#[test]
fn a_bad_input_exits_2() {
    let d = capture_dir(BASE, BASE);
    let dir = d.path().to_str().unwrap();
    let json = d.path().join("differences.json");
    // a refused entry, even on a distro it does not list
    std::fs::write(&json, r#"[{"why": "bad", "distros": ["fedora43", ""], "adds": [{"section": "packages", "line": "x"}]}]"#).unwrap();
    let (code, _, err) = tp_compare(&[
        dir,
        "--differences",
        json.to_str().unwrap(),
        "--distro",
        DISTRO,
    ]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("entry 1 (\"bad\")"), "{err}");
    // malformed JSON
    std::fs::write(&json, "[{").unwrap();
    assert_eq!(
        tp_compare(&[dir, "--differences", json.to_str().unwrap()]).0,
        2
    );
    // a missing differences file
    let gone = d.path().join("gone.json");
    assert_eq!(
        tp_compare(&[dir, "--differences", gone.to_str().unwrap()]).0,
        2
    );
    // a missing capture
    std::fs::remove_file(d.path().join("telepatch.state")).unwrap();
    let (code, _, err) = tp_compare(&[dir]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("telepatch.state"), "{err}");
    // a usage error
    assert_eq!(tp_compare(&[]).0, 2);
    assert_eq!(tp_compare(&[dir, "--no-such-flag"]).0, 2);
}
