//! What the tests that run both comparisons share: each comparison run on
//! one capture directory, reduced to what the two must agree on, and a
//! translator from the shell comparison's differences text to the JSON form.
//!
//! Equal means: the same exit code, a byte-identical Ansible state with the
//! differences applied, the same multiset of `+` and `-` lines of the diff, and
//! the same number of applied differences.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use tp::compare::{CompareRequest, Difference, SectionLine, compare};

/// What a comparison answered, in the terms the two must agree on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The exit code: 0 for the same, 1 otherwise.
    pub exit: i32,
    /// The Ansible state with the differences applied; present when a
    /// differences file was given.
    pub applied_state: Option<String>,
    /// The `+` and `-` lines of the unified diff, the two file headers
    /// left out, sorted (a multiset).
    pub diff_lines: Vec<String>,
    /// How many lines of the differences file applied.
    pub applied: usize,
}

/// The shell comparison, as the harness sources it.
pub fn compare_sh() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/harness/lib/compare.sh")
}

/// The `+` and `-` lines of a unified diff, sorted. The two header lines
/// are taken off by position: a removed line `-- <path>` shows as `--- <path>`.
pub fn changed_lines(diff: &str) -> Vec<String> {
    let mut lines: Vec<String> = diff
        .lines()
        .skip(2)
        .filter(|l| l.starts_with('+') || l.starts_with('-'))
        .map(str::to_string)
        .collect();
    lines.sort();
    lines
}

/// The Rust comparison on `dir`, with a differences file in the JSON form.
pub fn rust(dir: &Path, differences: Option<&Path>, distro: Option<&str>) -> Outcome {
    try_rust(dir, differences, distro).unwrap_or_else(|e| panic!("{e}"))
}

/// The Rust comparison on `dir`; an input it cannot read or refuses is the
/// error, naming `dir`.
pub fn try_rust(
    dir: &Path,
    differences: Option<&Path>,
    distro: Option<&str>,
) -> Result<Outcome, String> {
    let req = CompareRequest {
        dir: dir.to_path_buf(),
        differences: differences.map(Path::to_path_buf),
        distro: distro.map(str::to_string),
    };
    let report = compare(&req).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(Outcome {
        exit: i32::from(report.exit_code()),
        applied_state: report.intended_state,
        diff_lines: changed_lines(&report.diff),
        applied: report.applied_lines,
    })
}

/// Runs `compare_captures` and counts what `apply_intended` applied (one line on
/// stdout per applied difference); the last line says both.
const RUN_BASH: &str = r#"source "$1" || exit 99
d=$2 f=$3 dist=$4 n=0
if [[ -n $f ]]; then n=$(apply_intended "$d" "$f" "$dist" 2>/dev/null | wc -l); fi
rc=0
compare_captures "$d" "$f" "$dist" || rc=$?
echo "exit $rc applied $n"
"#;

/// The capture files the shell comparison reads.
const CAPTURE_FILES: [&str; 4] = [
    "ansible.state",
    "telepatch.state",
    "ansible.versions",
    "telepatch.versions",
];

/// The shell comparison on a temporary copy of `dir` (it writes into the
/// directory it is given), with a differences file in the text form.
pub fn bash(dir: &Path, differences: Option<&Path>, distro: Option<&str>) -> Outcome {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    for f in CAPTURE_FILES {
        let from = dir.join(f);
        if from.is_file() {
            std::fs::copy(&from, tmp.path().join(f))
                .unwrap_or_else(|e| panic!("{}: {e}", from.display()));
        }
    }
    let out = Command::new("bash")
        .arg("-c")
        .arg(RUN_BASH)
        .arg("bash")
        .arg(compare_sh())
        .arg(tmp.path())
        .arg(differences.map(Path::as_os_str).unwrap_or_default())
        .arg(distro.unwrap_or_default())
        .output()
        .expect("bash runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}: bash failed: {out:?}",
        dir.display()
    );
    let last = stdout.lines().last().unwrap_or_default();
    let fields: Vec<&str> = last.split(' ').collect();
    let (exit, applied) = match fields[..] {
        ["exit", rc, "applied", n] => (rc.parse().expect("exit"), n.parse().expect("count")),
        _ => panic!("{}: no answer line in {stdout}", dir.display()),
    };
    let read = |name: &str| std::fs::read_to_string(tmp.path().join(name)).ok();
    Outcome {
        exit,
        applied_state: differences.and_then(|_| read("ansible.intended.state")),
        diff_lines: changed_lines(&read("gating.diff").unwrap_or_default()),
        applied,
    }
}

/// What a fixture's `expected/` holds: what the shell comparison produced on it.
pub fn expected(case: &Path) -> Outcome {
    let e = case.join("expected");
    let read = |name: &str| {
        std::fs::read_to_string(e.join(name))
            .unwrap_or_else(|err| panic!("{}: {err}", e.join(name).display()))
    };
    let state = e.join("ansible.intended.state");
    let mut diff_lines: Vec<String> = read("diff.lines").lines().map(str::to_string).collect();
    diff_lines.sort();
    Outcome {
        exit: read("exit").trim().parse().expect("exit"),
        applied_state: state.is_file().then(|| read("ansible.intended.state")),
        diff_lines,
        applied: read("applied").trim().parse().expect("applied"),
    }
}

/// Panics naming every way `got` is not equal to `want`; a state is shown by
/// its first differing line, not whole.
pub fn assert_equal(what: &str, want: &Outcome, got: &Outcome) {
    let why = unequal(want, got);
    assert!(why.is_empty(), "{what}:\n{why}");
}

/// Every way `got` is not equal to `want`, one line each; empty when equal.
pub fn unequal(want: &Outcome, got: &Outcome) -> String {
    let mut why = String::new();
    if want.exit != got.exit {
        writeln!(why, "exit {} wanted {}", got.exit, want.exit).unwrap();
    }
    if want.applied != got.applied {
        writeln!(why, "{} applied, wanted {}", got.applied, want.applied).unwrap();
    }
    match (&want.applied_state, &got.applied_state) {
        (Some(w), Some(g)) if w != g => {
            let at = w
                .lines()
                .zip(g.lines())
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| w.lines().count().min(g.lines().count()));
            writeln!(
                why,
                "applied state differs at line {}: {:?} wanted {:?} ({} and {} bytes)",
                at + 1,
                g.lines().nth(at),
                w.lines().nth(at),
                g.len(),
                w.len()
            )
            .unwrap();
        }
        (Some(_), None) | (None, Some(_)) => writeln!(
            why,
            "applied state present: {}, wanted {}",
            got.applied_state.is_some(),
            want.applied_state.is_some()
        )
        .unwrap(),
        _ => {}
    }
    if want.diff_lines != got.diff_lines {
        writeln!(
            why,
            "changed lines differ: {:?} only here, {:?} only wanted ({} and {} lines)",
            only_in(&got.diff_lines, &want.diff_lines),
            only_in(&want.diff_lines, &got.diff_lines),
            got.diff_lines.len(),
            want.diff_lines.len()
        )
        .unwrap();
    }
    why
}

/// The lines of `a` left when each line of `b` takes one occurrence away.
fn only_in<'a>(a: &'a [String], b: &[String]) -> Vec<&'a str> {
    let mut left: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for l in b {
        *left.entry(l.as_str()).or_default() += 1;
    }
    a.iter()
        .filter(|l| match left.get_mut(l.as_str()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .map(String::as_str)
        .collect()
}

/// What a rule line with no comment above it gets as its `why`.
pub const NO_COMMENT: &str = "no reason was written above this line in the text form";

/// Turns the shell comparison's differences text into the JSON form. Each
/// rule line's `why` is the comment block above it (consecutive `#` lines,
/// joined by spaces; a comment line after any other line starts a new
/// block). Consecutive rule lines of one block and one scope are one entry;
/// a change of scope starts another. A line the shell comparison would
/// refuse is refused, naming its line.
pub fn translate(text: &str) -> Result<Vec<Difference>, String> {
    let mut out: Vec<Difference> = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    let mut block_id = 0usize;
    let mut in_comment = false;
    // the block and scope of the last entry
    let mut last: Option<(usize, Option<Vec<String>>)> = None;
    for (i, line) in text.split_terminator('\n').enumerate() {
        let at = i + 1;
        if line.trim().is_empty() {
            in_comment = false;
            continue;
        }
        if let Some(c) = line.strip_prefix('#') {
            if !in_comment {
                block.clear();
                block_id += 1;
                in_comment = true;
            }
            block.push(c.trim());
            continue;
        }
        in_comment = false;
        let (distros, rule) = match line.strip_prefix('[') {
            None => (None, line),
            Some(rest) => {
                let (members, rule) = rest
                    .split_once(']')
                    .ok_or_else(|| format!("line {at}: unclosed scope: {line}"))?;
                let ds: Vec<String> = members.split(',').map(str::to_string).collect();
                if ds.iter().any(|d| {
                    d.is_empty()
                        || !d
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                }) {
                    return Err(format!("line {at}: bad scope: {line}"));
                }
                (Some(ds), rule)
            }
        };
        let (kind, rest) = rule.split_at(rule.chars().next().map_or(0, char::len_utf8));
        let (section, text) = rest
            .split_once('|')
            .filter(|_| kind == "+" || kind == "-")
            .ok_or_else(|| format!("line {at}: want +section|line or -section|line: {line}"))?;
        let l = SectionLine {
            section: section.to_string(),
            line: text.to_string(),
        };
        let key = (block_id, distros.clone());
        if last.as_ref() != Some(&key) {
            let said: Vec<&str> = block.iter().copied().filter(|c| !c.is_empty()).collect();
            let why = if said.is_empty() {
                NO_COMMENT.to_string()
            } else {
                said.join(" ")
            };
            out.push(Difference {
                why,
                distros,
                adds: Vec::new(),
                lacks: Vec::new(),
            });
            last = Some(key);
        }
        let entry = out.last_mut().expect("an entry");
        if kind == "+" {
            entry.adds.push(l);
        } else {
            entry.lacks.push(l);
        }
    }
    Ok(out)
}
