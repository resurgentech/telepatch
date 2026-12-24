//! `tp compare`: whether two captures of a machine are the same.
//!
//! A port is proved by running Ansible on one machine and the port on
//! another, capturing what each machine holds, and comparing the two. A
//! capture is sections: a header line `== <name> ==` and the lines up to the
//! next header. The differences someone agreed to are written down in a JSON
//! file, each with its reason, and applied to the Ansible capture first.
//!
//! [`compare`] is the whole command: it reads the files, prints nothing and
//! writes nothing. [`compare_captures`] is the same comparison on text in
//! memory. The rules are those of the shell comparison under
//! `scripts/harness/lib/compare.sh`, which this reproduces exactly.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The Ansible machine's capture, in the capture directory.
pub const ANSIBLE_STATE: &str = "ansible.state";
/// The telepatch machine's capture.
pub const TELEPATCH_STATE: &str = "telepatch.state";
/// The Ansible machine's versions capture (optional).
pub const ANSIBLE_VERSIONS: &str = "ansible.versions";
/// The telepatch machine's versions capture (optional).
pub const TELEPATCH_VERSIONS: &str = "telepatch.versions";

/// What `tp compare` is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompareRequest {
    /// Holds `ansible.state` and `telepatch.state`, and may hold
    /// `ansible.versions` and `telepatch.versions`.
    pub dir: PathBuf,
    /// The written-down differences (a JSON array of [`Difference`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub differences: Option<PathBuf>,
    /// The distro id of the captured machines, for entries scoped to distros.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distro: Option<String>,
}

/// The answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The captures are byte for byte the same.
    Same,
    /// The same once the written-down differences are applied.
    SameExceptDeclared,
    /// Not the same: the report holds the diff.
    NotSame,
    /// The differences file does not fit the captures: the report holds
    /// every line that does not fit.
    DifferencesDoNotFit,
}

impl Verdict {
    /// 0 for the two kinds of same, 1 otherwise.
    pub fn exit_code(self) -> u8 {
        match self {
            Verdict::Same | Verdict::SameExceptDeclared => 0,
            Verdict::NotSame | Verdict::DifferencesDoNotFit => 1,
        }
    }
}

/// One entry of the differences file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Difference {
    /// Why the difference is intended. Required, not empty.
    pub why: String,
    /// The distro ids the entry applies to; absent: every distro.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distros: Option<Vec<String>>,
    /// Lines the telepatch machine has and the Ansible machine does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adds: Vec<SectionLine>,
    /// Lines the Ansible machine has and the telepatch machine does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lacks: Vec<SectionLine>,
}

/// A line of a capture section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionLine {
    /// The text between `== ` and ` ==` of the section's header.
    pub section: String,
    /// The line, whole.
    pub line: String,
}

impl fmt::Display for SectionLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}|{}", self.section, self.line)
    }
}

/// Which list of an entry a line is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum List {
    Adds,
    Lacks,
}

impl fmt::Display for List {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            List::Adds => "adds",
            List::Lacks => "lacks",
        })
    }
}

/// An entry that applied, with the lines of it that applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedDifference {
    /// The entry's place in the file, from 1.
    pub entry: usize,
    pub why: String,
    pub adds: Vec<SectionLine>,
    pub lacks: Vec<SectionLine>,
}

/// Why a line of the differences file does not fit the captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// The Ansible capture has no section of that name.
    UnknownSection,
    /// A `lacks` line that is not in its section of the Ansible capture.
    NotOnTheAnsibleSide,
}

/// A line of the differences file that does not fit the captures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// The entry's place in the file, from 1.
    pub entry: usize,
    pub why: String,
    pub list: List,
    pub kind: ProblemKind,
    pub section: String,
    pub line: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "entry {} ({:?}): {} {}|{}: ",
            self.entry, self.why, self.list, self.section, self.line
        )?;
        match self.kind {
            ProblemKind::UnknownSection => {
                write!(f, "ansible.state has no section '{}'", self.section)
            }
            ProblemKind::NotOnTheAnsibleSide => {
                write!(
                    f,
                    "the line is not in section '{}' of ansible.state",
                    self.section
                )
            }
        }
    }
}

/// The versions captures, compared apart. They never change the verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionsReport {
    pub same: bool,
    /// A unified diff, empty when the two are the same.
    pub diff: String,
}

/// What `tp compare` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareReport {
    pub verdict: Verdict,
    /// The entries that applied, in file order, each with its lines that applied.
    pub applied: Vec<AppliedDifference>,
    /// How many lines of the differences file applied.
    pub applied_lines: usize,
    /// Every line of the differences file that does not fit, in file order
    /// (an entry's `adds` before its `lacks`).
    pub problems: Vec<Problem>,
    /// The Ansible capture with every line that fit applied, rebuilt line by
    /// line; present when a differences file was given.
    pub intended_state: Option<String>,
    /// The unified diff of the compared Ansible side against
    /// `telepatch.state`; empty when the same, and when the differences do
    /// not fit.
    pub diff: String,
    /// Present when both versions captures are there.
    pub versions: Option<VersionsReport>,
}

/// The captures, read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Captures {
    pub ansible_state: String,
    pub telepatch_state: String,
    pub ansible_versions: Option<String>,
    pub telepatch_versions: Option<String>,
}

/// An input that cannot be read or is refused. Exit 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompareError {
    /// A file that cannot be read, or is not UTF-8.
    Read { path: PathBuf, message: String },
    /// A differences file that is not JSON or has entries that are refused:
    /// one reason per refused entry, naming it.
    Refused { path: PathBuf, reasons: Vec<String> },
}

impl fmt::Display for CompareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompareError::Read { path, message } => write!(f, "{}: {message}", path.display()),
            CompareError::Refused { path, reasons } => {
                write!(f, "{}: the differences file is refused:", path.display())?;
                for r in reasons {
                    write!(f, "\n  {r}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for CompareError {}

impl CompareReport {
    /// The command's exit code: 0 for the two kinds of same, 1 otherwise.
    pub fn exit_code(&self) -> u8 {
        self.verdict.exit_code()
    }

    /// The text face: the verdict's sentence first, then what backs it, then
    /// the versions apart.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        match self.verdict {
            Verdict::Same => s.push_str("Same.\n"),
            Verdict::SameExceptDeclared => {
                // N counts the entries that applied, each said once with
                // its reason; `applied_lines` counts their lines.
                writeln!(
                    s,
                    "Same, except {} already written down.",
                    differences(self.applied.len())
                )
                .unwrap();
                for a in &self.applied {
                    writeln!(s, "  {}", a.why).unwrap();
                    for l in &a.adds {
                        writeln!(s, "    +{l}").unwrap();
                    }
                    for l in &a.lacks {
                        writeln!(s, "    -{l}").unwrap();
                    }
                }
            }
            Verdict::NotSame => {
                s.push_str("Not the same.\n");
                if !self.applied.is_empty() {
                    writeln!(
                        s,
                        "({} already written down applied first.)",
                        differences(self.applied.len())
                    )
                    .unwrap();
                }
                s.push_str(&self.diff);
            }
            Verdict::DifferencesDoNotFit => {
                s.push_str("Not the same.\n");
                writeln!(
                    s,
                    "The differences file does not fit these captures ({} line(s)):",
                    self.problems.len()
                )
                .unwrap();
                for p in &self.problems {
                    writeln!(s, "  {p}").unwrap();
                }
            }
        }
        if let Some(v) = &self.versions {
            if v.same {
                s.push_str("Versions (never change the verdict): identical.\n");
            } else {
                s.push_str("Versions (never change the verdict) differ:\n");
                s.push_str(&v.diff);
            }
        }
        s
    }

    /// The JSON face: the report as one object on one line.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a report serializes")
    }
}

fn differences(n: usize) -> String {
    if n == 1 {
        "1 difference".to_string()
    } else {
        format!("{n} differences")
    }
}

/// Parses a differences file: a JSON array of [`Difference`]. An unknown key,
/// a missing or empty `why`, a bad `distros` and an entry with neither
/// `adds` nor `lacks` are refused: one reason per refused entry, naming it
/// by its place from 1 and its `why`.
pub fn parse_differences(json: &str) -> Result<Vec<Difference>, Vec<String>> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| vec![format!("not JSON: {e}")])?;
    let serde_json::Value::Array(items) = value else {
        return Err(vec!["not a JSON array of entries".to_string()]);
    };
    let mut out = Vec::with_capacity(items.len());
    let mut refused = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        let name = match item.get("why").and_then(serde_json::Value::as_str) {
            Some(w) if !w.trim().is_empty() => format!("entry {} ({w:?})", i + 1),
            _ => format!("entry {}", i + 1),
        };
        match serde_json::from_value::<Difference>(item) {
            Err(e) => refused.push(format!("{name}: {e}")),
            Ok(d) => {
                let reasons = d.refusals();
                if reasons.is_empty() {
                    out.push(d);
                } else {
                    refused.push(format!("{name}: {}", reasons.join("; ")));
                }
            }
        }
    }
    if refused.is_empty() {
        Ok(out)
    } else {
        Err(refused)
    }
}

impl Difference {
    /// Why the entry is refused, beyond what its type checks.
    fn refusals(&self) -> Vec<String> {
        let mut r = Vec::new();
        if self.why.trim().is_empty() {
            r.push("`why` is empty: say why the difference is intended".to_string());
        }
        if let Some(ds) = &self.distros {
            if ds.is_empty() {
                r.push("`distros` is empty: leave it out to apply on every distro".to_string());
            }
            for d in ds {
                if d.is_empty()
                    || !d
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                {
                    r.push(format!("`distros` member {d:?} is not [a-z0-9]+"));
                }
            }
        }
        if self.adds.is_empty() && self.lacks.is_empty() {
            r.push("has neither `adds` nor `lacks`".to_string());
        }
        r
    }

    /// Whether the entry applies on `distro`. An entry with no `distros`
    /// applies everywhere; a scoped one only on a distro it lists, and never
    /// when no distro is given.
    pub fn applies_to(&self, distro: Option<&str>) -> bool {
        match (&self.distros, distro) {
            (None, _) => true,
            (Some(ds), Some(d)) if !d.is_empty() => ds.iter().any(|m| m == d),
            (Some(_), _) => false,
        }
    }
}

/// Reads the capture directory and the differences file, and compares.
/// Prints nothing, writes nothing.
pub fn compare(req: &CompareRequest) -> Result<CompareReport, CompareError> {
    let (captures, differences) = read(req)?;
    Ok(compare_captures(
        &captures,
        differences.as_deref(),
        req.distro.as_deref(),
    ))
}

/// The reading half of [`compare`]: the captures of the directory, and the
/// differences file parsed when one is named. Writes nothing.
pub fn read(req: &CompareRequest) -> Result<(Captures, Option<Vec<Difference>>), CompareError> {
    let read = |path: PathBuf| {
        std::fs::read_to_string(&path).map_err(|e| CompareError::Read {
            path,
            message: e.to_string(),
        })
    };
    let ansible_state = read(req.dir.join(ANSIBLE_STATE))?;
    let telepatch_state = read(req.dir.join(TELEPATCH_STATE))?;
    let (av, tv) = (
        req.dir.join(ANSIBLE_VERSIONS),
        req.dir.join(TELEPATCH_VERSIONS),
    );
    let (ansible_versions, telepatch_versions) = if av.is_file() && tv.is_file() {
        (Some(read(av)?), Some(read(tv)?))
    } else {
        (None, None)
    };
    let differences = match &req.differences {
        None => None,
        Some(path) => {
            let text = read(path.clone())?;
            Some(
                parse_differences(&text).map_err(|reasons| CompareError::Refused {
                    path: path.clone(),
                    reasons,
                })?,
            )
        }
    };
    let captures = Captures {
        ansible_state,
        telepatch_state,
        ansible_versions,
        telepatch_versions,
    };
    Ok((captures, differences))
}

/// The comparison on captures in memory. With `differences`, every line of
/// every entry that applies on `distro` is applied to the Ansible capture
/// first; the applied capture is compared when a line applied or one did not
/// fit, and the Ansible capture as it is otherwise.
pub fn compare_captures(
    c: &Captures,
    differences: Option<&[Difference]>,
    distro: Option<&str>,
) -> CompareReport {
    let applied = differences.map(|d| apply(&c.ansible_state, d, distro));
    let left = match &applied {
        Some(a) if a.lines > 0 || !a.problems.is_empty() => a.state.as_str(),
        _ => c.ansible_state.as_str(),
    };
    let (verdict, diff) = match &applied {
        Some(a) if !a.problems.is_empty() => (Verdict::DifferencesDoNotFit, String::new()),
        _ if left == c.telepatch_state => match &applied {
            Some(a) if a.lines > 0 => (Verdict::SameExceptDeclared, String::new()),
            _ => (Verdict::Same, String::new()),
        },
        _ => (
            Verdict::NotSame,
            unified(left, &c.telepatch_state, ANSIBLE_STATE, TELEPATCH_STATE),
        ),
    };
    let versions = match (&c.ansible_versions, &c.telepatch_versions) {
        (Some(a), Some(t)) if a == t => Some(VersionsReport {
            same: true,
            diff: String::new(),
        }),
        (Some(a), Some(t)) => Some(VersionsReport {
            same: false,
            diff: unified(a, t, ANSIBLE_VERSIONS, TELEPATCH_VERSIONS),
        }),
        _ => None,
    };
    let (applied, applied_lines, problems, intended_state) = match applied {
        Some(a) => (a.applied, a.lines, a.problems, Some(a.state)),
        None => (Vec::new(), 0, Vec::new(), None),
    };
    CompareReport {
        verdict,
        applied,
        applied_lines,
        problems,
        intended_state,
        diff,
        versions,
    }
}

/// A unified diff with three lines of context, as `diff -u` prints one.
fn unified(old: &str, new: &str, old_name: &str, new_name: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(old_name, new_name)
        .to_string()
}

/// The differences applied to the Ansible capture.
struct Applied {
    state: String,
    applied: Vec<AppliedDifference>,
    lines: usize,
    problems: Vec<Problem>,
}

/// A capture's lines: each ends at a newline; a last line with none counts.
pub fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect()
}

/// The section name of a header line `== <name> ==`.
pub fn header_name(line: &str) -> Option<&str> {
    (line.len() >= 6 && line.starts_with("== ") && line.ends_with(" =="))
        .then(|| &line[3..line.len() - 3])
}

/// Whether `line` is on the Ansible side of `section`: read from each header
/// line of the section up to and including the next line that starts with
/// `== `, header lines included, occurrences not counted.
fn on_the_ansible_side(lines: &[&str], section: &str, line: &str) -> bool {
    let header = format!("== {section} ==");
    let mut open = false;
    for l in lines {
        if open {
            if *l == line {
                return true;
            }
            if l.starts_with("== ") {
                open = false;
            }
        } else if *l == header {
            open = true;
            if *l == line {
                return true;
            }
        }
    }
    false
}

fn apply(ansible: &str, differences: &[Difference], distro: Option<&str>) -> Applied {
    let lines = split_lines(ansible);
    let mut before: Vec<&str> = Vec::new();
    let mut sections: Vec<(&str, Vec<&str>)> = Vec::new();
    for l in &lines {
        match header_name(l) {
            Some(name) => sections.push((name, Vec::new())),
            None => match sections.last_mut() {
                Some((_, body)) => body.push(l),
                None => before.push(l),
            },
        }
    }
    let known: HashSet<&str> = sections.iter().map(|(n, _)| *n).collect();
    let mut adds: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut lacks: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut applied = Vec::new();
    let mut problems = Vec::new();
    let mut count = 0;
    for (i, d) in differences.iter().enumerate() {
        if !d.applies_to(distro) {
            continue;
        }
        let entry = i + 1;
        let problem = |list, kind, l: &SectionLine| Problem {
            entry,
            why: d.why.clone(),
            list,
            kind,
            section: l.section.clone(),
            line: l.line.clone(),
        };
        let mut done = AppliedDifference {
            entry,
            why: d.why.clone(),
            adds: Vec::new(),
            lacks: Vec::new(),
        };
        for l in &d.adds {
            if !known.contains(l.section.as_str()) {
                problems.push(problem(List::Adds, ProblemKind::UnknownSection, l));
                continue;
            }
            adds.entry(l.section.as_str())
                .or_default()
                .push(l.line.as_str());
            done.adds.push(l.clone());
        }
        for l in &d.lacks {
            if !known.contains(l.section.as_str()) {
                problems.push(problem(List::Lacks, ProblemKind::UnknownSection, l));
                continue;
            }
            if !on_the_ansible_side(&lines, &l.section, &l.line) {
                problems.push(problem(List::Lacks, ProblemKind::NotOnTheAnsibleSide, l));
                continue;
            }
            lacks
                .entry(l.section.as_str())
                .or_default()
                .push(l.line.as_str());
            done.lacks.push(l.clone());
        }
        let n = done.adds.len() + done.lacks.len();
        if n > 0 {
            count += n;
            applied.push(done);
        }
    }
    let mut state = String::with_capacity(ansible.len() + 64);
    let mut put = |l: &str| {
        state.push_str(l);
        state.push('\n');
    };
    before.iter().for_each(|l| put(l));
    for (name, body) in sections {
        let mut body = body;
        if let Some(gone) = lacks.get(name) {
            remove_one_each(&mut body, gone);
        }
        if let Some(new) = adds.get(name) {
            if body.is_sorted() {
                body.extend(new.iter().copied());
                body.sort_unstable();
            } else {
                body = merge_blocks(&body, new);
            }
        }
        put(&format!("== {name} =="));
        body.iter().for_each(|l| put(l));
    }
    Applied {
        state,
        applied,
        lines: count,
        problems,
    }
}

/// Removes the first occurrence of each line of `gone` (a line listed twice
/// removes two).
fn remove_one_each(body: &mut Vec<&str>, gone: &[&str]) {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for g in gone {
        *left.entry(g).or_default() += 1;
    }
    body.retain(|l| match left.get_mut(l) {
        Some(n) if *n > 0 => {
            *n -= 1;
            false
        }
        _ => true,
    });
}

/// A section in file order: lines before the first `-- <path>` header, then
/// one block per header.
struct Blocks<'a> {
    before: Vec<&'a str>,
    blocks: Vec<(&'a str, Vec<&'a str>)>,
}

impl<'a> Blocks<'a> {
    fn of(lines: &[&'a str]) -> Self {
        let mut b = Blocks {
            before: Vec::new(),
            blocks: Vec::new(),
        };
        for l in lines {
            if l.starts_with("-- ") {
                b.blocks.push((l, Vec::new()));
            } else if let Some((_, body)) = b.blocks.last_mut() {
                body.push(l);
            } else {
                b.before.push(l);
            }
        }
        b
    }
}

/// Merges added lines into a section that is not sorted: the section's lines
/// before any header stay first; existing and added blocks merge by header in
/// byte order, an existing block first on a tie; added lines before any added
/// header go last.
fn merge_blocks<'a>(existing: &[&'a str], added: &[&'a str]) -> Vec<&'a str> {
    let e = Blocks::of(existing);
    let a = Blocks::of(added);
    let mut out = e.before;
    let (mut i, mut j) = (0, 0);
    while i < e.blocks.len() || j < a.blocks.len() {
        let (header, body) =
            if j >= a.blocks.len() || (i < e.blocks.len() && e.blocks[i].0 <= a.blocks[j].0) {
                i += 1;
                &e.blocks[i - 1]
            } else {
                j += 1;
                &a.blocks[j - 1]
            };
        out.push(header);
        out.extend(body.iter().copied());
    }
    out.extend(a.before);
    out
}
