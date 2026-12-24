//! `tp match`: whether a port did what its Ansible original does, said for
//! a person or an agent to read.
//!
//! A port is proved by capturing what the Ansible machine and the telepatch
//! machine hold and comparing the two captures. `tp compare` is that
//! comparison, and this is the answer built on it: the reading of the
//! files, the parsing and applying of the written-down differences and the
//! decision to pass or fail are [`crate::compare`]'s, called here. What this adds
//! is every line behind the answer by name, in the shape of the differences
//! file, and an answer of its own for a difference that is written down and
//! did not happen.
//!
//! [`answer`] is the whole command. It builds no machine and runs neither
//! side: it reads the directory `tp capture` fills and the differences file
//! it is given, prints nothing, reads no terminal and writes no file.

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::capture::Side;
use crate::compare::{
    self, AppliedDifference, Captures, CompareError, CompareReport, CompareRequest, Difference,
    List, ProblemKind, SectionLine, Verdict, VersionsReport,
};

/// What `tp match` is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchRequest {
    /// The directory `tp capture` fills: `ansible.state` and
    /// `telepatch.state`, and the two versions captures when they are there.
    pub dir: PathBuf,
    /// The written-down differences (a JSON array of [`Difference`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub differences: Option<PathBuf>,
    /// The distro id of the captured machines, for entries scoped to distros.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distro: Option<String>,
}

/// Why a written-down line did not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// An `adds` line that the telepatch capture does not have.
    TelepatchDoesNotHaveIt,
    /// A `lacks` line that is not in its section of the Ansible capture.
    AnsibleDoesNotHaveIt,
    /// A line whose section the Ansible capture does not have.
    NoSuchSection,
    /// A `lacks` line that the telepatch capture has too, or an `adds`
    /// line that the Ansible capture already has.
    BothHaveIt,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Reason::TelepatchDoesNotHaveIt => "the telepatch machine does not have it",
            Reason::AnsibleDoesNotHaveIt => "the Ansible machine does not have it",
            Reason::NoSuchSection => "the Ansible capture has no such section",
            Reason::BothHaveIt => "both machines have it",
        })
    }
}

/// A line of the differences file that did not happen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DidNotHappen {
    /// The entry's place in the file, from 1.
    pub entry: usize,
    pub why: String,
    /// Which list of the entry the line is in.
    pub list: List,
    pub section: String,
    pub line: String,
    pub reason: Reason,
}

/// The lines only one machine has that nobody wrote down, in the shape of an
/// entry of the differences file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NotWrittenDown {
    /// Lines only the telepatch machine has, in its capture's order.
    pub adds: Vec<SectionLine>,
    /// Lines only the Ansible machine has, in its capture's order.
    pub lacks: Vec<SectionLine>,
}

impl NotWrittenDown {
    pub fn is_empty(&self) -> bool {
        self.adds.is_empty() && self.lacks.is_empty()
    }
}

/// What `tp match` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchReport {
    /// `differences_do_not_fit` when a written-down difference did not
    /// happen, whatever else differs.
    pub verdict: Verdict,
    /// The command's exit code: 0 for the two kinds of same, 1 otherwise.
    pub exit: u8,
    /// The entries that are written down and happened, in file order, each
    /// with its lines that did.
    pub written_down: Vec<AppliedDifference>,
    /// The written-down lines that did not happen, in the file's order: by
    /// entry, an entry's `adds` before its `lacks`.
    pub did_not_happen: Vec<DidNotHappen>,
    /// Every other line only one machine has, a line that repeats once for
    /// each time.
    pub not_written_down: NotWrittenDown,
    /// When no line is on one side only: the sections whose lines are the
    /// same in another order.
    pub reordered: Vec<String>,
    /// The versions captures, compared apart; present when both are there.
    pub versions: Option<VersionsReport>,
}

/// An input that stops the answer. Exit 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchError {
    /// The directory does not hold one machine's capture.
    MissingSide {
        side: Side,
        /// The file that is not there.
        path: PathBuf,
        /// The capture directory.
        dir: PathBuf,
    },
    /// A file that cannot be read, or a differences file that is refused.
    Input(CompareError),
}

impl MatchError {
    /// The command's exit code.
    pub fn exit_code(&self) -> u8 {
        2
    }
}

impl fmt::Display for MatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MatchError::MissingSide { side, path, dir } => write!(
                f,
                "{} is missing: the {side} machine is not captured; make it with: tp capture --host <dest> --side {side} --out {}",
                path.display(),
                dir.display()
            ),
            MatchError::Input(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for MatchError {}

/// Reads the capture directory and the differences file, compares the two
/// captures with [`compare::compare_captures`], and names every line behind
/// the answer. Prints nothing, writes nothing.
pub fn answer(req: &MatchRequest) -> Result<MatchReport, MatchError> {
    let asked = CompareRequest {
        dir: req.dir.clone(),
        differences: req.differences.clone(),
        distro: req.distro.clone(),
    };
    let (captures, differences) = compare::read(&asked).map_err(|e| missing_side(req, e))?;
    let compared =
        compare::compare_captures(&captures, differences.as_deref(), req.distro.as_deref());
    Ok(named(
        &captures,
        differences.as_deref().unwrap_or_default(),
        compared,
    ))
}

/// A state capture that is not there is a missing side; any other error is
/// the comparison's own.
fn missing_side(req: &MatchRequest, e: CompareError) -> MatchError {
    if let CompareError::Read { path, .. } = &e {
        let side = [Side::Ansible, Side::Telepatch]
            .into_iter()
            .find(|side| *path == req.dir.join(side.state_file()));
        let not_there = matches!(
            std::fs::metadata(path),
            Err(io) if io.kind() == std::io::ErrorKind::NotFound
        );
        if let (Some(side), true) = (side, not_there) {
            return MatchError::MissingSide {
                side,
                path: path.clone(),
                dir: req.dir.clone(),
            };
        }
    }
    MatchError::Input(e)
}

/// The section of the lines before a capture's first header.
const NO_SECTION: &str = "";

/// A capture by section: each section's lines in the capture's order, its
/// header line first. A section named twice is one section here.
#[derive(Default)]
struct Sections<'a> {
    names: Vec<&'a str>,
    lines: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> Sections<'a> {
    fn of(capture: &'a str) -> Self {
        let mut s = Sections::default();
        let mut current = NO_SECTION;
        for l in compare::split_lines(capture) {
            if let Some(name) = compare::header_name(l) {
                current = name;
            }
            if !s.lines.contains_key(current) {
                s.names.push(current);
            }
            s.lines.entry(current).or_default().push(l);
        }
        s
    }

    fn get(&self, section: &str) -> &[&'a str] {
        self.lines
            .get(section)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn has(&self, section: &str, line: &str) -> bool {
        self.get(section).contains(&line)
    }
}

/// The lines of `a` left when each line of `b` takes one away, in `a`'s
/// order.
fn minus<'a>(a: &[&'a str], b: &[&str]) -> Vec<&'a str> {
    let mut take: HashMap<&str, usize> = HashMap::new();
    for l in b {
        *take.entry(*l).or_default() += 1;
    }
    a.iter()
        .copied()
        .filter(|l| match take.get_mut(*l) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

/// What two captures do not share, by section.
#[derive(Default)]
struct OneSided<'a> {
    /// Each (section, line) the first capture has more of, once for each
    /// time, in its order.
    first: Vec<(&'a str, &'a str)>,
    /// The same for the second capture.
    second: Vec<(&'a str, &'a str)>,
    /// The sections that hold the same lines in another order.
    reordered: Vec<&'a str>,
}

/// Compares two captures section by section. Which of a line's repeats is
/// the one a side has more of is the line diff's answer, so that a block
/// one side adds comes out whole and in order; a line the diff shows on
/// both sides is in another place, and neither side has more of it.
fn one_sided<'a>(first: &Sections<'a>, second: &Sections<'a>) -> OneSided<'a> {
    let mut out = OneSided::default();
    let names = first.names.iter().chain(
        second
            .names
            .iter()
            .filter(|n| !first.lines.contains_key(*n)),
    );
    for name in names.copied() {
        let (old, new) = (first.get(name), second.get(name));
        if old == new {
            continue;
        }
        let (mut gone, mut come) = (Vec::new(), Vec::new());
        for op in similar::capture_diff_slices(similar::Algorithm::Myers, old, new) {
            let (tag, o, n) = op.as_tag_tuple();
            if tag != similar::DiffTag::Equal {
                gone.extend_from_slice(&old[o]);
                come.extend_from_slice(&new[n]);
            }
        }
        let (gone, come) = (minus(&gone, &come), minus(&come, &gone));
        if gone.is_empty() && come.is_empty() {
            out.reordered.push(name);
        }
        out.first.extend(gone.into_iter().map(|l| (name, l)));
        out.second.extend(come.into_iter().map(|l| (name, l)));
    }
    out
}

/// How many times each (section, line) is in `lines`.
fn counted<'a>(lines: impl Iterator<Item = &'a SectionLine>) -> HashMap<(&'a str, &'a str), usize> {
    let mut n = HashMap::new();
    for l in lines {
        *n.entry((l.section.as_str(), l.line.as_str())).or_default() += 1;
    }
    n
}

/// Takes out of `one_sided` each line that `applied` counts, one for one,
/// and leaves in `applied` how many of each line happened.
fn take_stale<'a>(
    one_sided: &mut Vec<(&'a str, &'a str)>,
    applied: &mut HashMap<(&'a str, &'a str), usize>,
) {
    one_sided.retain(|key| match applied.get_mut(key) {
        Some(n) if *n > 0 => {
            *n -= 1;
            false
        }
        _ => true,
    });
}

/// Whether one more of this applied line happened, counting it off.
fn happened<'a>(left: &mut HashMap<(&'a str, &'a str), usize>, l: &'a SectionLine) -> bool {
    match left.get_mut(&(l.section.as_str(), l.line.as_str())) {
        Some(n) if *n > 0 => {
            *n -= 1;
            true
        }
        _ => false,
    }
}

fn section_lines(lines: Vec<(&str, &str)>) -> Vec<SectionLine> {
    lines
        .into_iter()
        .map(|(section, line)| SectionLine {
            section: section.to_string(),
            line: line.to_string(),
        })
        .collect()
}

/// The comparison's answer with every line behind it named. A comparison
/// that passes is the answer as it is. One that does not: the lines only one
/// side has, once the written-down lines are applied to the Ansible side,
/// are each a written-down line that did not happen or a line nobody wrote
/// down. `differences` is the file's entries, for the order of its lines.
fn named(c: &Captures, differences: &[Difference], compared: CompareReport) -> MatchReport {
    let exit = compared.exit_code();
    if exit == 0 {
        return MatchReport {
            verdict: compared.verdict,
            exit,
            written_down: compared.applied,
            did_not_happen: Vec::new(),
            not_written_down: NotWrittenDown::default(),
            reordered: Vec::new(),
            versions: compared.versions,
        };
    }
    let applied_state = compared
        .intended_state
        .as_deref()
        .unwrap_or(&c.ansible_state);
    let ansible = Sections::of(&c.ansible_state);
    let telepatch = Sections::of(&c.telepatch_state);
    let mut only = one_sided(&Sections::of(applied_state), &telepatch);
    let no_line_differs = only.first.is_empty() && only.second.is_empty();

    // An applied `adds` line is on the Ansible side now: one that only that
    // side has did not happen. An applied `lacks` line is gone from it: one
    // that only the telepatch side has did not happen. Of several entries
    // that write the same line down, the later ones are the ones that did
    // not.
    let mut adds = counted(compared.applied.iter().flat_map(|a| &a.adds));
    let mut lacks = counted(compared.applied.iter().flat_map(|a| &a.lacks));
    take_stale(&mut only.first, &mut adds);
    take_stale(&mut only.second, &mut lacks);

    let mut did_not_happen: Vec<DidNotHappen> = compared
        .problems
        .iter()
        .map(|p| DidNotHappen {
            entry: p.entry,
            why: p.why.clone(),
            list: p.list,
            section: p.section.clone(),
            line: p.line.clone(),
            reason: match p.kind {
                ProblemKind::UnknownSection => Reason::NoSuchSection,
                ProblemKind::NotOnTheAnsibleSide => Reason::AnsibleDoesNotHaveIt,
            },
        })
        .collect();
    let mut written_down = Vec::new();
    for a in &compared.applied {
        let mut kept = AppliedDifference {
            entry: a.entry,
            why: a.why.clone(),
            adds: Vec::new(),
            lacks: Vec::new(),
        };
        let mut stale = |list, l: &SectionLine, reason| {
            did_not_happen.push(DidNotHappen {
                entry: a.entry,
                why: a.why.clone(),
                list,
                section: l.section.clone(),
                line: l.line.clone(),
                reason,
            });
        };
        for l in &a.adds {
            if happened(&mut adds, l) {
                kept.adds.push(l.clone());
            } else if ansible.has(&l.section, &l.line) && telepatch.has(&l.section, &l.line) {
                stale(List::Adds, l, Reason::BothHaveIt);
            } else {
                stale(List::Adds, l, Reason::TelepatchDoesNotHaveIt);
            }
        }
        for l in &a.lacks {
            if happened(&mut lacks, l) {
                kept.lacks.push(l.clone());
            } else {
                stale(List::Lacks, l, Reason::BothHaveIt);
            }
        }
        if !kept.adds.is_empty() || !kept.lacks.is_empty() {
            written_down.push(kept);
        }
    }
    // In the file's order: by entry, an entry's `adds` before its `lacks`,
    // a list's lines as it has them.
    did_not_happen.sort_by_cached_key(|d| {
        let place = differences.get(d.entry - 1).and_then(|e| {
            let lines = match d.list {
                List::Adds => &e.adds,
                List::Lacks => &e.lacks,
            };
            lines
                .iter()
                .position(|l| l.section == d.section && l.line == d.line)
        });
        (d.entry, d.list == List::Lacks, place)
    });

    MatchReport {
        verdict: if did_not_happen.is_empty() {
            Verdict::NotSame
        } else {
            Verdict::DifferencesDoNotFit
        },
        exit,
        written_down,
        did_not_happen,
        not_written_down: NotWrittenDown {
            adds: section_lines(only.second),
            lacks: section_lines(only.first),
        },
        reordered: if no_line_differs {
            only.reordered.iter().map(|s| (*s).to_string()).collect()
        } else {
            Vec::new()
        },
        versions: compared.versions,
    }
}

/// The start of a row for a line the Ansible machine has and the telepatch
/// machine lacks.
const ANSIBLE_ROW: &str = "ansible     ";
/// The start of a row for a line the telepatch machine has and the Ansible
/// machine lacks.
const TELEPATCH_ROW: &str = "telepatch   ";

fn differences(n: usize) -> String {
    if n == 1 {
        "1 difference".to_string()
    } else {
        format!("{n} differences")
    }
}

/// A line as a row shows it: `<section>: <line>`.
fn shown(section: &str, line: &str) -> String {
    if section == NO_SECTION {
        format!("(no section): {line}")
    } else {
        format!("{section}: {line}")
    }
}

/// One row per line, section by section in the order the sections are first
/// named, a section's `ansible` rows before its `telepatch` rows.
fn rows(s: &mut String, indent: &str, lacks: &[SectionLine], adds: &[SectionLine]) {
    let mut sections: Vec<&str> = Vec::new();
    for l in lacks.iter().chain(adds) {
        if !sections.contains(&l.section.as_str()) {
            sections.push(&l.section);
        }
    }
    for section in sections {
        for (label, lines) in [(ANSIBLE_ROW, lacks), (TELEPATCH_ROW, adds)] {
            for l in lines.iter().filter(|l| l.section == section) {
                writeln!(s, "{indent}{label}{}", shown(&l.section, &l.line)).unwrap();
            }
        }
    }
}

impl MatchReport {
    /// The command's exit code: 0 for the two kinds of same, 1 otherwise.
    pub fn exit_code(&self) -> u8 {
        self.exit
    }

    /// The text face: the answer's sentence first, then the lines behind it,
    /// then what to do, then the versions apart. Paragraphs are one empty
    /// line apart.
    pub fn to_text(&self) -> String {
        let mut paragraphs: Vec<String> = Vec::new();
        match self.verdict {
            Verdict::Same => paragraphs.push("Same.\n".to_string()),
            Verdict::SameExceptDeclared => {
                let mut s = format!(
                    "Same, except {} already written down.\n",
                    differences(self.written_down.len())
                );
                for d in &self.written_down {
                    writeln!(s, "  {}", d.why).unwrap();
                    rows(&mut s, "    ", &d.lacks, &d.adds);
                }
                paragraphs.push(s);
                paragraphs.push("Nothing else differs.\n".to_string());
            }
            Verdict::NotSame | Verdict::DifferencesDoNotFit => self.failing(&mut paragraphs),
        }
        if let Some(v) = &self.versions {
            // The two sentences are the comparison's own.
            paragraphs.push(if v.same {
                "Versions (never change the verdict): identical.\n".to_string()
            } else {
                format!("Versions (never change the verdict) differ:\n{}", v.diff)
            });
        }
        paragraphs.join("\n")
    }

    /// The paragraphs of an answer that does not pass: the written-down
    /// differences that did not happen, then the lines nobody wrote down,
    /// each with what to do about it, then how many written-down differences
    /// were taken out first.
    fn failing(&self, paragraphs: &mut Vec<String>) {
        let fits = self.did_not_happen.is_empty();
        if !fits {
            let mut s = "A written-down difference did not happen.\n".to_string();
            let mut entry = 0;
            for d in &self.did_not_happen {
                if d.entry != entry {
                    entry = d.entry;
                    writeln!(s, "  {}", d.why).unwrap();
                }
                let label = match d.list {
                    List::Adds => TELEPATCH_ROW,
                    List::Lacks => ANSIBLE_ROW,
                };
                writeln!(
                    s,
                    "    {label}{}   {}",
                    shown(&d.section, &d.line),
                    d.reason
                )
                .unwrap();
            }
            paragraphs.push(s);
            paragraphs.push(
                "Take it out of the differences file, or find out why it stopped.\n".to_string(),
            );
        }
        let nobody = &self.not_written_down;
        if fits || !nobody.is_empty() || !self.reordered.is_empty() {
            let mut s = if fits {
                "Not the same. This difference is not written down.\n".to_string()
            } else {
                "This difference is not written down.\n".to_string()
            };
            rows(&mut s, "  ", &nobody.lacks, &nobody.adds);
            for section in &self.reordered {
                writeln!(s, "  {section}: the same lines in another order").unwrap();
            }
            if !nobody.is_empty() {
                paragraphs.push(s);
                paragraphs.push(
                    "If that is still what you want, write it down with the other agreed differences.\n"
                        .to_string(),
                );
            } else if !self.reordered.is_empty() {
                paragraphs.push(s);
                paragraphs.push("A change of order alone cannot be written down.\n".to_string());
            } else {
                s.push_str(
                    "  No line is on one side only and no section's lines are in another order: the sections come in another order, or a last line ends differently. tp compare shows the diff.\n",
                );
                paragraphs.push(s);
            }
        }
        match self.written_down.len() {
            0 => {}
            1 => paragraphs
                .push("1 difference already written down was taken out first.\n".to_string()),
            n => paragraphs.push(format!(
                "{n} differences already written down were taken out first.\n"
            )),
        }
    }

    /// The JSON face: the report as one object on one line.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a report serializes")
    }
}
