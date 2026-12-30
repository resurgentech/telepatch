//! The case-file runner: the comparisons a site's case file names, run by the
//! crate's runner. It is the whole of the binary `harness-compare`.
//!
//! `harness-compare --cases <file> --site <binary> --ansible <checkout>
//! [<name>...]` runs the named cases of the file, in the order named, or all
//! of them in the file's order. A name is a case's whole name. `--list` needs
//! only `--cases` and prints the names. The three paths, and the paths in the
//! file, are from the directory the runner was started in; an absolute path
//! is taken as it is.
//!
//! The case file is JSON, one object, read strictly: a key it does not know
//! is refused, by the file's name and the key's.
//!
//! ```json
//! {
//!   "ansible_commit": "<the commit of the Ansible source>",
//!   "cases": [
//!     {
//!       "name": "web",
//!       "playbook": "web",
//!       "vars": "vars/web.toml",
//!       "ansible": { "roles": ["web"], "play": "web" },
//!       "inventory_dir": "inventories",
//!       "extra_vars": { "key": "value" },
//!       "users": ["bot"],
//!       "pre_seed": "pre-seed/web.sh",
//!       "differences": "differences/web.json",
//!       "distro": "ubuntu2404"
//!     }
//!   ]
//! }
//! ```
//!
//! `name`, `playbook` (the site's), `ansible` and `inventory_dir` are required.
//! `ansible` is `{"playbook": "<path in the source>"}` or `{"roles": [..],
//! "play": "<name>"}`, never both. There is no key for memory or disk: every
//! machine is asked for with [`MEMORY_GIB`] of memory and the provider's disk.
//!
//! Each case is a [`Comparison`] whose Ansible side is
//! [`Ansible::at_commit`] of the checkout and the file's commit. Before any
//! machine is up, and before the runner prints its first line, everything the
//! picked cases need is looked for, and each thing that is not there is
//! printed by name: the case file, the site's binary, the checkout, the
//! commit in it, and each picked case's vars file, pre-seed and differences
//! file. Then the cases are handed to [`runner::run_with`], so the provider's
//! place, the run's files, the `PASS` and `FAIL` lines and the count are the
//! runner's, as for every other case. A case that passes prints the answer's
//! text face, indented, before its `PASS` line.
//!
//! The exit code is 0 when every picked case passed, and for `--list`; 1
//! when a case failed; 2 when nothing was started: a usage error, a case
//! file that is refused, a name the file does not have, or something missing.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Deserialize;
use tp::compare::{CompareError, parse_differences};

use crate::ansible::{Ansible, AnsibleError, Playbook};
use crate::comparison::{Comparison, indent};
use crate::provider::{DOCKER_PROVIDER_ENV, MACHINE_PROVIDER_ENV, Providers};
use crate::runner::{self, Case};
use crate::site::Site;

/// The memory of each machine of a case, in GiB. A case file has no key for
/// it.
pub const MEMORY_GIB: u32 = 1;

/// The rule a case's name keeps: the runner's own, so the name makes a
/// machine name and a directory.
const NAME_RULE: &str =
    "a case name is lowercase letters, digits, _ and -, starting with a letter or a digit";

/// The file as it is written: every key, and no other.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    ansible_commit: String,
    cases: Vec<RawCase>,
}

/// A case as it is written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCase {
    name: String,
    playbook: String,
    #[serde(default)]
    vars: Option<PathBuf>,
    ansible: RawAnsible,
    inventory_dir: String,
    #[serde(default = "no_extra_vars")]
    extra_vars: serde_json::Value,
    #[serde(default)]
    users: Vec<String>,
    #[serde(default)]
    pre_seed: Option<PathBuf>,
    #[serde(default)]
    differences: Option<PathBuf>,
    #[serde(default)]
    distro: Option<String>,
}

/// The Ansible side as it is written: one of its two forms.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAnsible {
    #[serde(default)]
    playbook: Option<String>,
    #[serde(default)]
    roles: Option<Vec<String>>,
    #[serde(default)]
    play: Option<String>,
}

/// The extra vars of a case that names none: an empty object.
fn no_extra_vars() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

/// A case file that was read and found right.
#[derive(Debug, Clone)]
pub struct CaseFile {
    path: PathBuf,
    commit: String,
    cases: Vec<CaseEntry>,
}

/// One case of a case file. Its paths are from the directory the runner was
/// started in.
#[derive(Debug, Clone)]
pub struct CaseEntry {
    name: String,
    playbook: String,
    vars: Option<PathBuf>,
    ansible: Playbook,
    inventory_dir: String,
    extra_vars: serde_json::Value,
    users: Vec<String>,
    pre_seed: Option<PathBuf>,
    differences: Option<PathBuf>,
    distro: Option<String>,
}

/// Why a case file was not read.
#[derive(Debug)]
pub enum CaseFileError {
    /// No file is at the path.
    Missing { path: PathBuf },
    /// The file is there and could not be read.
    Read { path: PathBuf, error: io::Error },
    /// The file is not the JSON a case file is, or holds something that
    /// cannot be used: `why` names the key, or the case.
    Refused { path: PathBuf, why: String },
}

impl fmt::Display for CaseFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaseFileError::Missing { path } => write!(f, "no case file at {}", path.display()),
            CaseFileError::Read { path, error } => {
                write!(f, "cannot read the case file {}: {error}", path.display())
            }
            CaseFileError::Refused { path, why } => {
                write!(f, "the case file {} is refused: {why}", path.display())
            }
        }
    }
}

impl std::error::Error for CaseFileError {}

impl CaseFile {
    /// Reads the case file at `file`, a path from `start`, the directory the
    /// runner was started in (an absolute one is taken as it is). The paths
    /// the file's cases name are from `start` too. Nothing they name is
    /// looked for.
    ///
    /// The file is one JSON object, and so is each case and each case's
    /// `ansible`. A key that is not a case file's is refused, and so are: no
    /// case; a case name the runner would refuse, or one given twice; an
    /// empty `playbook`; an `ansible` that is both of its forms or neither;
    /// `extra_vars` that are not an object; and what [`Ansible::at_commit`]
    /// refuses. A refusal names the file and the key, or the case.
    pub fn read(file: &Path, start: &Path) -> Result<CaseFile, CaseFileError> {
        let path = start.join(file);
        if !path.is_file() {
            return Err(CaseFileError::Missing { path });
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(error) => return Err(CaseFileError::Read { path, error }),
        };
        match read_cases(&text, start) {
            Ok((commit, cases)) => Ok(CaseFile {
                path,
                commit,
                cases,
            }),
            Err(why) => Err(CaseFileError::Refused { path, why }),
        }
    }

    /// The file's path, from the directory the runner was started in.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The commit of the Ansible source, as the file gives it.
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// The cases, in the file's order.
    pub fn cases(&self) -> &[CaseEntry] {
        &self.cases
    }

    /// The cases' names, in the file's order.
    pub fn names(&self) -> Vec<&str> {
        self.cases.iter().map(|c| c.name.as_str()).collect()
    }

    /// The cases of those whole names, in the order named; all of them, in
    /// the file's order, for no name. A name the file does not have is an
    /// error that lists the file's names.
    pub fn pick(&self, names: &[&str]) -> Result<Vec<&CaseEntry>, String> {
        if names.is_empty() {
            return Ok(self.cases.iter().collect());
        }
        let find = |name: &str| self.cases.iter().find(|c| c.name == name);
        let unknown: Vec<String> = names
            .iter()
            .filter(|n| find(n).is_none())
            .map(|n| format!("{n:?}"))
            .collect();
        if !unknown.is_empty() {
            return Err(format!(
                "the case file {} has no case {}; its cases are: {}",
                self.path.display(),
                unknown.join(", "),
                self.names().join(", ")
            ));
        }
        Ok(names.iter().filter_map(|n| find(n)).collect())
    }
}

impl CaseEntry {
    /// The case's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The case's vars file, pre-seed script and differences file, each with
    /// what it is called when it is missing.
    fn files(&self) -> [(&'static str, Option<&Path>); 3] {
        [
            ("vars file", self.vars.as_deref()),
            ("pre-seed script", self.pre_seed.as_deref()),
            ("differences file", self.differences.as_deref()),
        ]
    }

    /// The case as a comparison: the Ansible side from `commit` of
    /// `checkout`, the site binary at `site` given the case's vars file as
    /// `--vars <path>` after `--log`, and machines of [`MEMORY_GIB`] with the
    /// provider's disk.
    pub fn comparison(
        &self,
        commit: &str,
        site: &Path,
        checkout: &Path,
    ) -> Result<Comparison, AnsibleError> {
        let site_args = match &self.vars {
            Some(vars) => vec!["--vars".to_string(), vars.display().to_string()],
            None => Vec::new(),
        };
        Ok(Comparison {
            ansible: Ansible::at_commit(
                checkout,
                commit,
                self.ansible.clone(),
                self.inventory_dir.as_str(),
                self.extra_vars.clone(),
            )?,
            site: Site::new(site),
            site_playbook: self.playbook.clone(),
            site_args,
            memory_gib: MEMORY_GIB,
            disk_gib: None,
            users: self.users.clone(),
            pre_seed: self.pre_seed.clone(),
            differences: self.differences.clone(),
            distro: self.distro.clone(),
        })
    }
}

/// The commit and the cases of the case file's `text`, or why it is refused.
fn read_cases(text: &str, start: &Path) -> Result<(String, Vec<CaseEntry>), String> {
    // A derived type also reads a list as its fields in order: the file,
    // a case and a case's Ansible side are objects and nothing else.
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !value.is_object() {
        return Err("it is not a JSON object".to_string());
    }
    let listed = value.get("cases").and_then(serde_json::Value::as_array);
    for (i, case) in listed.into_iter().flatten().enumerate() {
        if !case.is_object() {
            return Err(format!("case {} is not a JSON object", i + 1));
        }
        if case.get("ansible").is_some_and(|a| !a.is_object()) {
            return Err(format!("case {}: ansible is not a JSON object", i + 1));
        }
    }
    let raw: RawFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if raw.cases.is_empty() {
        return Err("it holds no case".to_string());
    }
    let mut cases: Vec<CaseEntry> = Vec::with_capacity(raw.cases.len());
    for case in raw.cases {
        if cases.iter().any(|c| c.name == case.name) {
            return Err(format!("case {:?} is given twice", case.name));
        }
        let name = case.name.clone();
        let entry = entry(case, start).map_err(|why| format!("case {name:?}: {why}"))?;
        // What the Ansible side refuses is refused here, where the file and
        // the case can be named: no checkout is looked at.
        match entry.comparison(&raw.ansible_commit, Path::new(""), Path::new("")) {
            Ok(_) => {}
            Err(e @ AnsibleError::Refused { what: "commit", .. }) => {
                return Err(format!("ansible_commit: {e}"));
            }
            Err(e) => return Err(format!("case {name:?}: {e}")),
        }
        cases.push(entry);
    }
    Ok((raw.ansible_commit, cases))
}

/// One case as it is written, made a case that can be run, or why it cannot.
fn entry(case: RawCase, start: &Path) -> Result<CaseEntry, String> {
    if !runner::name_ok(&case.name, true) {
        return Err(NAME_RULE.to_string());
    }
    if case.playbook.is_empty() {
        return Err("playbook is empty".to_string());
    }
    if !case.extra_vars.is_object() {
        return Err(format!(
            "extra_vars is not a JSON object: {}",
            case.extra_vars
        ));
    }
    let a = case.ansible;
    let ansible = match (a.playbook, a.roles, a.play) {
        (Some(path), None, None) => Playbook::File(path),
        (None, Some(roles), Some(play)) => Playbook::Roles { play, roles },
        (Some(_), _, _) => {
            return Err(
                "ansible has a playbook and also roles or a play: it is one or the other"
                    .to_string(),
            );
        }
        (None, None, None) => {
            return Err("ansible has neither a playbook nor roles with a play".to_string());
        }
        (None, Some(_), None) => return Err("ansible has roles and no play".to_string()),
        (None, None, Some(_)) => return Err("ansible has a play and no roles".to_string()),
    };
    let from_start = |p: Option<PathBuf>| p.map(|p| start.join(p));
    Ok(CaseEntry {
        name: case.name,
        playbook: case.playbook,
        vars: from_start(case.vars),
        ansible,
        inventory_dir: case.inventory_dir,
        extra_vars: case.extra_vars,
        users: case.users,
        pre_seed: from_start(case.pre_seed),
        differences: from_start(case.differences),
        distro: case.distro,
    })
}

/// What the command line asks for.
#[derive(Debug)]
struct Asked<'a> {
    cases: &'a str,
    list: bool,
    site: Option<&'a str>,
    ansible: Option<&'a str>,
    names: Vec<&'a str>,
}

/// The usage line of a runner started as `prog`.
fn usage(prog: &str) -> String {
    format!(
        "usage: {prog} --cases <file> (--list | --site <binary> --ansible <checkout> [<name>...])"
    )
}

/// The flags and the names, from the arguments after the program's name.
/// `--list` needs `--cases` only, and takes no name; a run needs all three
/// paths. A flag is given once, and its value is the next argument, which
/// does not start with `-`.
fn parse_args(args: &[String]) -> Result<Asked<'_>, String> {
    let (mut cases, mut site, mut ansible) = (None, None, None);
    let mut list = false;
    let mut names: Vec<&str> = Vec::new();
    let mut rest = args.iter().map(String::as_str);
    while let Some(a) = rest.next() {
        let slot = match a {
            "--cases" => &mut cases,
            "--site" => &mut site,
            "--ansible" => &mut ansible,
            "--list" => {
                if list {
                    return Err("--list is given twice".to_string());
                }
                list = true;
                continue;
            }
            _ if a.starts_with('-') => return Err(format!("unknown argument {a:?}")),
            "" => return Err("a name is empty".to_string()),
            _ => {
                if names.contains(&a) {
                    return Err(format!("the name {a:?} is given twice"));
                }
                names.push(a);
                continue;
            }
        };
        if slot.is_some() {
            return Err(format!("{a} is given twice"));
        }
        match rest.next() {
            Some(value) if !value.is_empty() && !value.starts_with('-') => *slot = Some(value),
            _ => return Err(format!("{a} needs a value")),
        }
    }
    let Some(cases) = cases else {
        return Err("--cases is missing".to_string());
    };
    if list {
        if !names.is_empty() {
            return Err("--list takes no name: it prints every name of the file".to_string());
        }
    } else if site.is_none() {
        return Err("--site is missing".to_string());
    } else if ansible.is_none() {
        return Err("--ansible is missing".to_string());
    }
    Ok(Asked {
        cases,
        list,
        site,
        ansible,
        names,
    })
}

/// Runs the binary `harness-compare`: [`run_with`] with this process's
/// arguments, its working directory, `TP_MACHINE_PROVIDER` and
/// `TP_DOCKER_PROVIDER`, a label from the clock, and stdout.
pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let start = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("cannot read the working directory: {e}");
            return ExitCode::from(2);
        }
    };
    let providers = Providers::resolve(
        &start,
        std::env::var_os(MACHINE_PROVIDER_ENV).as_deref(),
        std::env::var_os(DOCKER_PROVIDER_ENV).as_deref(),
    );
    let label = runner::label_now();
    ExitCode::from(run_with(
        &args,
        &start,
        &providers,
        &label,
        &mut io::stdout(),
    ))
}

/// Parses `args` (the program's name first), reads the case file, and lists
/// its cases' names or runs the ones picked, printing to `out`; the exit code.
/// `start` is the directory the runner was started in: the paths of the
/// command line and of the case file are from it, and a run's files go under
/// `<start>/target/harness/<label>/`.
///
/// Nothing is started, and the code is 2, for a usage error, a case file
/// that is not there or is refused, a name the file does not have, and
/// anything a picked case needs that is missing; each missing thing is one
/// line. Otherwise the picked cases are [`runner::run_with`]'s, and so is the
/// code: 0 when every one passed, 1 when one failed.
pub fn run_with(
    args: &[String],
    start: &Path,
    providers: &Providers,
    label: &str,
    out: &mut dyn Write,
) -> u8 {
    let prog = args.first().map_or("harness-compare", String::as_str);
    let asked = match parse_args(args.get(1..).unwrap_or_default()) {
        Ok(a) => a,
        Err(why) => {
            say(out, &format!("{why}\n{}", usage(prog)));
            return 2;
        }
    };
    let file = CaseFile::read(Path::new(asked.cases), start);
    if asked.list {
        return match file {
            Ok(file) => {
                for name in file.names() {
                    say(out, name);
                }
                0
            }
            Err(e) => {
                say(out, &e.to_string());
                2
            }
        };
    }
    // A run has both: the arguments were refused without either.
    let site = start.join(asked.site.unwrap_or_default());
    let checkout = start.join(asked.ansible.unwrap_or_default());
    let no_site = (!site.is_file()).then(|| format!("no site binary at {}", site.display()));
    let file = match file {
        Ok(file) => file,
        Err(e) => {
            // The commit and the cases are the file's: without it, what is
            // left to look for is the binary and the checkout's directory.
            say(out, &e.to_string());
            let no_checkout = (!checkout.is_dir()).then(|| {
                AnsibleError::NoDir {
                    dir: checkout.clone(),
                }
                .to_string()
            });
            for line in no_site.into_iter().chain(no_checkout) {
                say(out, &line);
            }
            return 2;
        }
    };
    let picked = match file.pick(&asked.names) {
        Ok(picked) => picked,
        Err(why) => {
            say(out, &why);
            return 2;
        }
    };

    let mut missing: Vec<String> = no_site.into_iter().collect();
    let mut comparisons = Vec::with_capacity(picked.len());
    for (i, case) in picked.iter().enumerate() {
        match case.comparison(file.commit(), &site, &checkout) {
            Ok(c) => {
                // The checkout and the commit are every case's: looked for once.
                if i == 0
                    && let Err(e) = c.ansible.check_commit()
                {
                    missing.push(e.to_string());
                }
                comparisons.push((case.name.clone(), c));
            }
            Err(e) => missing.push(format!("case {:?}: {e}", case.name)),
        }
    }
    for case in &picked {
        for (what, path) in case.files() {
            if let Some(path) = path
                && !path.is_file()
            {
                missing.push(format!(
                    "case {:?}: no {what} at {}",
                    case.name,
                    path.display()
                ));
            }
        }
        if let Some(why) = case.differences.as_deref().and_then(refused_differences) {
            missing.push(format!("case {:?}: {why}", case.name));
        }
    }
    if !missing.is_empty() {
        for line in &missing {
            say(out, line);
        }
        return 2;
    }

    let cases: Vec<Case> = comparisons
        .into_iter()
        .map(|(name, c)| {
            Case::new(name, move |cx| {
                let compared = c.run(cx)?;
                cx.say(&indent(&compared.report.to_text()));
                Ok(())
            })
        })
        .collect();
    runner::run_with(&cases, &[prog.to_string()], start, providers, label, out)
}

/// Why the differences file at `path` would be refused when the captures
/// are compared, in the comparison's own words; none for a file that is not
/// there, which is missing and said so, and for one that is taken.
fn refused_differences(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let refused = match std::fs::read_to_string(path) {
        Ok(text) => CompareError::Refused {
            path: path.to_path_buf(),
            reasons: parse_differences(&text).err()?,
        },
        Err(e) => CompareError::Read {
            path: path.to_path_buf(),
            message: e.to_string(),
        },
    };
    Some(refused.to_string())
}

/// One line to `out`, written at once. A closed stdout does not stop the run.
fn say(out: &mut dyn Write, line: &str) {
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}
