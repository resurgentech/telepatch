//! The public tree carries no workstation path, no private word and no
//! reference into the project's planning notes.
//!
//! Over every tracked file (`git ls-files -z` at the repo root): no file may
//! hold a workstation path (a home directory's `repos`, in its `~`, `$HOME`
//! or `/home/<user>` form), and none may hold any word of
//! `TP_PRIVATE_WORDS` (space-separated, case-insensitive, from the
//! environment; just fills it from the gitignored `.env`). With that unset
//! the test checks the paths only and says so.
//!
//! Nor may a file point into planning notes its reader cannot look up. A
//! line is refused when it holds a step id (the letter `T` and a number of
//! up to three digits, with or without one small letter after it; the same
//! with a small `t` and two or three digits, standing alone or inside a
//! name between underscores), a goal number (the word and a digit, or `G`,
//! a number, a hyphen and a digit), or the one phrase `patterns` builds.
//! Each hit names its file, its line and the token, so whoever wrote it can
//! find it. A timestamp, a package name, a version, a hash and a one-digit
//! `t` are not ids.
//!
//! No file is excepted: the path forms, the phrase and the sample lines
//! below are built from pieces so this file does not match itself.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use regex::Regex;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn tracked_files(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
        .expect("git ls-files");
    assert!(out.status.success(), "git ls-files: {out:?}");
    out.stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Every `(line number, line)` of `text` that holds a workstation path.
fn workstation_paths(text: &str) -> Vec<(usize, String)> {
    let repos = ["/", "repos"].concat();
    let tilde = ["~", &repos].concat();
    let home = ["$", "HOME", &repos].concat();
    let home_braced = ["${", "HOME}", &repos].concat();
    let home_dir = ["/", "home/"].concat();
    let mut hits = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut hit = line.contains(&tilde) || line.contains(&home) || line.contains(&home_braced);
        // a home dir: one path segment between it and repos
        let mut rest = line;
        while !hit {
            let Some(at) = rest.find(&home_dir) else {
                break;
            };
            let after = &rest[at + home_dir.len()..];
            let seg_end = after.find('/').unwrap_or(after.len());
            let seg = &after[..seg_end];
            if !seg.is_empty()
                && !seg.contains(char::is_whitespace)
                && after[seg_end..].starts_with(&repos)
            {
                hit = true;
            }
            rest = &rest[at + home_dir.len()..];
        }
        if hit {
            hits.push((i + 1, line.to_string()));
        }
    }
    hits
}

#[test]
fn the_path_check_sees_each_form() {
    let r = ["/", "repos"].concat();
    for line in [
        format!("cd ~{r}/x"),
        format!("$HOME{r}/x"),
        format!("${{HOME}}{r}/x"),
        format!("/home/someone{r}/x"),
    ] {
        assert_eq!(workstation_paths(&line).len(), 1, "{line}");
    }
    for line in ["/home/someone/src", "/srv/repos", "a/home/ x/repos"] {
        assert!(workstation_paths(line).is_empty(), "{line}");
    }
}

/// What a refused pattern finds, which is how its hit is worded.
#[derive(Clone, Copy)]
enum Found {
    StepId,
    GoalNumber,
    Phrase,
}

/// The patterns that point into the planning notes, each with what it finds.
fn patterns() -> &'static [(Regex, Found)] {
    static PATTERNS: OnceLock<Vec<(Regex, Found)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let phrase = ["(?i)lab", " role"].concat();
        [
            (r"\bT[0-9]{1,3}[a-z]?\b", Found::StepId),
            (
                r"(^|[^A-Za-z0-9])t[0-9]{2,3}[a-z]?([^A-Za-z0-9]|$)",
                Found::StepId,
            ),
            (r"_[Tt][0-9]{2,3}[a-z]?_", Found::StepId),
            (r"\b[Gg]oals? ?[0-9]", Found::GoalNumber),
            (r"\bG[0-9]{1,2}-[0-9]", Found::GoalNumber),
            (phrase.as_str(), Found::Phrase),
        ]
        .into_iter()
        .map(|(pattern, found)| (Regex::new(pattern).expect(pattern), found))
        .collect()
    })
}

/// Where the token of a match starts and ends in `line`. A pattern may take
/// in the character on either side of an id and may stop at the first digit
/// of a number: the token is the match with the rest of that number and
/// without those neighbours.
fn token_span(line: &str, start: usize, end: usize) -> (usize, usize) {
    let mut end = end;
    if line[..end].ends_with(|c: char| c.is_ascii_digit()) {
        let more = line[end..].chars().take_while(char::is_ascii_digit);
        end += more.count();
    }
    let inner = line[start..end].trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    let start = end - inner.len();
    let inner = inner.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
    (start, start + inner.len())
}

/// Every `(line number, what was found)` of `text` that points into the
/// planning notes: `step id <token>`, `goal number <token>` or
/// `the phrase "<token>"`. A token is named once for each line it is on.
fn planning_references(text: &str) -> Vec<(usize, String)> {
    let mut hits = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut on_line: Vec<String> = Vec::new();
        for (pattern, found) in patterns() {
            let mut at = 0;
            // The search goes on from the end of the token, not of the
            // match, so the character between two ids serves both.
            while let Some(m) = pattern.find_at(line, at) {
                let (start, end) = token_span(line, m.start(), m.end());
                let token = &line[start..end];
                let hit = match found {
                    Found::StepId => format!("step id {token}"),
                    Found::GoalNumber => format!("goal number {token}"),
                    Found::Phrase => format!("the phrase \"{token}\""),
                };
                if !on_line.contains(&hit) {
                    on_line.push(hit);
                }
                at = end;
            }
        }
        hits.extend(on_line.into_iter().map(|hit| (i + 1, hit)));
    }
    hits
}

#[test]
fn the_planning_check_sees_each_form() {
    let t = "T";
    let low = "t";
    let goal = ["go", "al"].concat();
    let phrase = ["lab", " role"].concat();
    let q = ["G", "4", "-", "1"].concat();
    for (line, want) in [
        // the letter and a number, alone
        (format!("{t}11 calls this"), format!("step id {t}11")),
        (format!("as ({t}192)."), format!("step id {t}192")),
        (format!("see {t}5, then"), format!("step id {t}5")),
        (format!("after {t}77b"), format!("step id {t}77b")),
        // in lower case, alone or inside a string
        (format!("\"{low}104\""), format!("step id {low}104")),
        (format!("{low}12 x"), format!("step id {low}12")),
        (format!("x-{low}77b"), format!("step id {low}77b")),
        // inside a name
        (format!("TP_{t}88_NO_SUCH"), format!("step id {t}88")),
        (format!("fn x_{low}104b_y()"), format!("step id {low}104b")),
        // a goal number, whole
        (
            format!("G{}s 1 and", &goal[1..]),
            format!("goal number G{}s 1", &goal[1..]),
        ),
        (
            format!("G{} 10 is", &goal[1..]),
            format!("goal number G{} 10", &goal[1..]),
        ),
        (format!("of {goal} 3,"), format!("goal number {goal} 3")),
        (format!("{goal}7"), format!("goal number {goal}7")),
        // a numbered question of a goal
        (format!("({q})"), format!("goal number {q}")),
        (format!("{q}2 says"), format!("goal number {q}2")),
        // the phrase, in any case, printed as written
        (
            format!("through a {phrase}."),
            format!("the phrase \"{phrase}\""),
        ),
        (
            format!("{}:", phrase.to_uppercase()),
            format!("the phrase \"{}\"", phrase.to_uppercase()),
        ),
    ] {
        assert_eq!(planning_references(&line), [(1, want)], "{line}");
    }
    // the line is counted from 1, and each token of a line is named once
    let text = format!("clean\nx_{low}12_y and {t}3\n{low}12 {low}13 {low}12\n");
    assert_eq!(
        planning_references(&text),
        [
            (2, format!("step id {t}3")),
            (2, format!("step id {low}12")),
            (3, format!("step id {low}12")),
            (3, format!("step id {low}13")),
        ]
    );
    for line in [
        "20261223T150946Z",
        "2020-01-02T03:04:05Z",
        "20261223t150946z",
        "__tp_t0n",
        "t0",
        "t1",
        "libssl3t64",
        "x86_64",
        "s390x",
        "u32",
        "b64",
        "e2e",
        "/f43/",
        "h1",
        "%C3%A9",
        "F5",
        "V4",
        "W1",
        "v2",
        "1.27.2",
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "let t0 = now(); let t1 = t0 + 1; // a goal, a role in the lab",
    ] {
        let found = planning_references(line);
        assert!(found.is_empty(), "{line}: {found:?}");
    }
}

#[test]
fn no_tracked_file_holds_a_workstation_path_or_a_private_word() {
    let root = repo_root();
    let words: Vec<String> = std::env::var("TP_PRIVATE_WORDS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() {
        println!("public_tree: TP_PRIVATE_WORDS is not set: checked workstation paths only");
    } else {
        println!(
            "public_tree: checked workstation paths and {} private words",
            words.len()
        );
    }
    let mut bad = Vec::new();
    for f in tracked_files(&root) {
        let Ok(bytes) = std::fs::read(root.join(&f)) else {
            continue; // a tracked file deleted in the work tree
        };
        let text = String::from_utf8_lossy(&bytes);
        for (n, line) in workstation_paths(&text) {
            bad.push(format!("{f}:{n}: workstation path: {}", line.trim()));
        }
        for (i, line) in text.lines().enumerate() {
            let low = line.to_lowercase();
            for w in &words {
                if low.contains(w.as_str()) {
                    bad.push(format!(
                        "{f}:{}: private word #{}",
                        i + 1,
                        words.iter().position(|x| x == w).unwrap() + 1
                    ));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} hits in tracked files:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

#[test]
fn no_tracked_file_points_into_the_planning_notes() {
    let root = repo_root();
    let mut bad = Vec::new();
    for f in tracked_files(&root) {
        let Ok(bytes) = std::fs::read(root.join(&f)) else {
            continue; // a tracked file deleted in the work tree
        };
        let text = String::from_utf8_lossy(&bytes);
        for (n, hit) in planning_references(&text) {
            bad.push(format!("{f}:{n}: {hit}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} hits in tracked files:\n{}",
        bad.len(),
        bad.join("\n")
    );
}
