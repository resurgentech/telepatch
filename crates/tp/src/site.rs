//! Finding the site a directory is in, and building it.
//!
//! A site is a package that says so in its `Cargo.toml`, with a table that
//! names its binary:
//!
//! ```toml
//! [package.metadata.telepatch]
//! bin = "my-site"
//! ```
//!
//! The table holds `bin` and no other key. `bin` is required, also when
//! the package has one binary, and names a binary target of that package.
//! Nothing else makes a package a site: not a dependency on telepatch, and
//! not `default-run`, which is not read.
//!
//! `tp` opens no `Cargo.toml`. [`find`] asks cargo to describe the project
//! the directory is in (`cargo metadata --no-deps --format-version 1`, one
//! process, with the `cargo` on `PATH`) and reads the object cargo prints.
//! Of the packages cargo names, the site is the one with the table whose
//! directory is nearest at or above the start directory. With none there,
//! it is the only package of the project that has the table. `tp` looks no
//! further up than the project cargo reports.
//!
//! [`build`] finds the site and asks cargo for a debug build of its binary
//! (`cargo build --bin <bin> --message-format=json-render-diagnostics` for
//! the site's manifest, started in the site package's directory). Cargo's
//! stderr is the caller's own, so its progress, warnings and errors reach
//! the terminal as cargo wrote them. Cargo's stdout is read and none of it
//! is shown: the report holds the path that cargo's artifact line for the
//! binary names as its executable. No path under `target/` is composed
//! here, so a site that builds into another directory works.
//!
//! A request with a [`StaticBuild`] asks for the binary that is copied to
//! a machine: the same cargo call with `--release --target <triple>`, the
//! triple being the Linux musl target of the processor `tp` runs on when
//! the request names none. [`build`] then reads the file cargo names and
//! fails unless it is a static ELF file, one with no interpreter entry among
//! its program headers; it starts no other program to find that out. The
//! report then holds the target and the file's size as well.
//!
//! A failure is a [`SiteError`]: a value with one line of text, the reason
//! and the next step.

use std::ffi::OsStr;
use std::fmt;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The table that makes a package a site, as its manifest writes it.
const TABLE: &str = "[package.metadata.telepatch]";
/// The table's key in what cargo reports as the package's `metadata`.
const TABLE_KEY: &str = "telepatch";
/// The one key of the table: the name of the site's binary.
const BIN: &str = "bin";
/// The file that makes a directory a cargo project.
const MANIFEST: &str = "Cargo.toml";

/// What [`find`] is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindRequest {
    /// The directory to start in.
    pub dir: PathBuf,
}

/// A site: the package with the table, and the binary the table names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Site {
    /// The package's directory.
    pub dir: PathBuf,
    /// The package's `Cargo.toml`.
    pub manifest: PathBuf,
    /// The package's name.
    pub package: String,
    /// The name of the site's binary, a binary target of the package.
    pub bin: String,
}

/// Which failure a [`SiteError`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteErrorKind {
    /// No `Cargo.toml` at or above the directory, or no such directory.
    NoProject,
    /// Cargo could not read the project. The reason is cargo's own words.
    CargoFailed,
    /// Cargo answered, and the answer is not what `tp` reads: the
    /// description of a project, or where a build left the binary.
    CargoAnswer,
    /// No package of the project has the table.
    NotASite,
    /// Several packages have the table and the directory is in none of them.
    SeveralSites,
    /// The table of the package that would be the site is wrong.
    WrongTable,
    /// The `cargo` on `PATH` could not be started.
    NoCargo,
    /// The site did not build. Cargo said why, on stderr.
    BuildFailed,
    /// A static build was asked for with no target named, and `tp` knows
    /// no Linux musl target for the processor it runs on.
    NoStaticTarget,
    /// The static build of the site failed. Cargo said why, on stderr; the
    /// next step is the rustup command that adds the target.
    StaticBuildFailed,
    /// The static build left a file that is not a static ELF file.
    NotStatic,
}

/// Why there is no site, or no binary of it, and what to do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteError {
    pub kind: SiteErrorKind,
    /// What is wrong, in one line. [`fmt::Display`] prints it.
    pub text: String,
    /// The reason in full. It may be several lines: cargo's own words, or a
    /// line for each package it names.
    pub reason: String,
    /// The next step. It may be several lines: the lines to add to a
    /// manifest, or a line for each directory to start in.
    pub next: String,
}

impl fmt::Display for SiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for SiteError {}

/// Finds the site `req.dir` is in. Starts one process, `cargo metadata
/// --no-deps --format-version 1`, in that directory, and reads what it
/// prints. Prints nothing, writes nothing.
pub fn find(req: &FindRequest) -> Result<Site, SiteError> {
    find_with(OsStr::new("cargo"), req)
}

/// [`find`], with the program to start as cargo.
fn find_with(cargo: &OsStr, req: &FindRequest) -> Result<Site, SiteError> {
    // Cargo names every path from the real directory it runs in, so the
    // start directory is compared in that form.
    let dir = match std::fs::canonicalize(&req.dir) {
        Ok(dir) if dir.is_dir() => dir,
        Ok(_) => return Err(no_directory(&req.dir, "not a directory")),
        Err(e) => return Err(no_directory(&req.dir, &e.to_string())),
    };
    // Looked for here, as cargo looks for it, so that this failure does not
    // hang on how cargo words its own.
    if !dir.ancestors().any(|d| d.join(MANIFEST).exists()) {
        return Err(no_project(&dir));
    }
    let output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| no_cargo(&dir, &e))?;
    if !output.status.success() {
        return Err(cargo_failed(&dir, &output));
    }
    let project: Project =
        serde_json::from_slice(&output.stdout).map_err(|e| cargo_answer(&dir, &e))?;
    site_of(choose(&project, &dir)?)
}

/// The part of cargo's description of a project that is read.
#[derive(Deserialize)]
struct Project {
    /// The members of the project: with `--no-deps`, nothing else.
    packages: Vec<Package>,
    workspace_root: PathBuf,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    /// The manifest's `[package.metadata]`; null when it has none.
    metadata: Value,
    targets: Vec<Target>,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    /// `dev`, `build`, or null for a normal dependency.
    kind: Option<String>,
}

impl Package {
    fn dir(&self) -> &Path {
        self.manifest_path.parent().unwrap_or(&self.manifest_path)
    }

    /// What the manifest has as `[package.metadata.telepatch]`.
    fn table(&self) -> Option<&Value> {
        self.metadata.get(TABLE_KEY)
    }

    /// The names of the package's binaries, sorted.
    fn bins(&self) -> Vec<&str> {
        let mut bins: Vec<&str> = self
            .targets
            .iter()
            .filter(|t| t.kind.iter().any(|k| k == "bin"))
            .map(|t| t.name.as_str())
            .collect();
        bins.sort_unstable();
        bins
    }

    /// Whether the package is what a site is made of: a normal dependency
    /// on telepatch, and a binary. It is a hint for a failure's text and
    /// makes no package a site.
    fn looks_like_a_site(&self) -> bool {
        let depends = self
            .dependencies
            .iter()
            .any(|d| d.name == "telepatch" && d.kind.is_none());
        depends && !self.bins().is_empty()
    }

    /// The lines that make the package a site, for its manifest.
    fn lines(&self) -> String {
        match self.bins().as_slice() {
            [] => table_lines("<the name of its binary>"),
            [one] => table_lines(one),
            several => table_lines(&format!("<one of: {}>", several.join(", "))),
        }
    }

    /// The package's binaries, as a sentence names them.
    fn its_binaries(&self) -> String {
        match self.bins().as_slice() {
            [] => format!("the package {} has no binary", self.name),
            [one] => format!("the package {} has one binary: {one}", self.name),
            several => format!(
                "the binaries of the package {} are: {}",
                self.name,
                several.join(", ")
            ),
        }
    }
}

/// The table, with `bin` as its value.
fn table_lines(bin: &str) -> String {
    format!("    {TABLE}\n    {BIN} = \"{bin}\"")
}

/// The package that is the site of `dir`: the one with the table whose
/// directory is nearest at or above it, or else the project's only one.
fn choose<'a>(project: &'a Project, dir: &Path) -> Result<&'a Package, SiteError> {
    let marked: Vec<&Package> = project
        .packages
        .iter()
        .filter(|p| p.table().is_some())
        .collect();
    let nearest = marked
        .iter()
        .copied()
        .filter(|p| dir.starts_with(p.dir()))
        .max_by_key(|p| p.dir().components().count());
    match (nearest, marked.as_slice()) {
        (Some(package), _) => Ok(package),
        (None, &[only]) => Ok(only),
        (None, []) => Err(not_a_site(project)),
        (None, several) => Err(several_sites(project, dir, several)),
    }
}

/// The site a package with the table is, or what is wrong with its table.
fn site_of(package: &Package) -> Result<Site, SiteError> {
    let wrong = |fault: String, reason: String| Err(wrong_table(package, &fault, reason));
    let Some(table) = package.table().and_then(Value::as_object) else {
        return wrong(
            "is not a table".to_string(),
            format!(
                "`{TABLE_KEY}` under [package.metadata] must be a table that names the site's binary; {}",
                package.its_binaries()
            ),
        );
    };
    let unknown: Vec<String> = table
        .keys()
        .filter(|key| *key != BIN)
        .map(|key| format!("`{key}`"))
        .collect();
    if !unknown.is_empty() {
        let unknown = unknown.join(", ");
        return wrong(
            format!("has a key tp does not know: {unknown}"),
            format!("the table holds `{BIN}` and no other key, and this one also has {unknown}"),
        );
    }
    let bin = match table.get(BIN) {
        Some(Value::String(bin)) => bin,
        Some(other) => {
            return wrong(
                format!("has a `{BIN}` that is not a string: {other}"),
                format!(
                    "`{BIN}` is the name of the site's binary, in quotes; {}",
                    package.its_binaries()
                ),
            );
        }
        None => {
            return wrong(
                format!("has no `{BIN}`"),
                format!(
                    "the table must name the site's binary, also when the package has one; {}",
                    package.its_binaries()
                ),
            );
        }
    };
    if !package.bins().contains(&bin.as_str()) {
        return wrong(
            format!(
                "names `{bin}`, which is no binary of the package {}",
                package.name
            ),
            package.its_binaries(),
        );
    }
    Ok(Site {
        dir: package.dir().to_path_buf(),
        manifest: package.manifest_path.clone(),
        package: package.name.clone(),
        bin: bin.clone(),
    })
}

/// What every failure that has no project to name says to do next.
const START_IN_A_SITE: &str = "start in a site's directory, or name one with -C <dir>";

fn no_directory(dir: &Path, why: &str) -> SiteError {
    SiteError {
        kind: SiteErrorKind::NoProject,
        text: format!("{}: {why}", dir.display()),
        reason: format!(
            "{} is not a directory tp can start in: {why}",
            dir.display()
        ),
        next: START_IN_A_SITE.to_string(),
    }
}

fn no_project(dir: &Path) -> SiteError {
    SiteError {
        kind: SiteErrorKind::NoProject,
        text: format!("no cargo project at {}", dir.display()),
        reason: format!(
            "there is no {MANIFEST} in {} or in any directory above it",
            dir.display()
        ),
        next: START_IN_A_SITE.to_string(),
    }
}

fn no_cargo(dir: &Path, e: &std::io::Error) -> SiteError {
    let text = if e.kind() == std::io::ErrorKind::NotFound {
        "no cargo on PATH: a site is built with cargo"
    } else {
        "the cargo on PATH could not be started: a site is built with cargo"
    };
    SiteError {
        kind: SiteErrorKind::NoCargo,
        text: text.to_string(),
        reason: format!(
            "tp asks cargo which project {} is in, and builds the site with it; starting `cargo` failed: {e}",
            dir.display()
        ),
        next: "install cargo, or put the directory that holds it on PATH".to_string(),
    }
}

fn cargo_failed(dir: &Path, output: &std::process::Output) -> SiteError {
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim_end();
    SiteError {
        kind: SiteErrorKind::CargoFailed,
        text: format!("cargo could not read the project at {}", dir.display()),
        reason: if said.is_empty() {
            format!(
                "cargo metadata ended with {} and said nothing",
                output.status
            )
        } else {
            said.to_string()
        },
        next:
            "correct what cargo names; `cargo metadata --no-deps` in that directory says the same"
                .to_string(),
    }
}

fn cargo_answer(dir: &Path, e: &serde_json::Error) -> SiteError {
    SiteError {
        kind: SiteErrorKind::CargoAnswer,
        text: format!(
            "tp could not read what cargo says of the project at {}",
            dir.display()
        ),
        reason: format!(
            "`cargo metadata --no-deps --format-version 1` printed something other than the description tp reads: {e}"
        ),
        next: "see which cargo is on PATH: cargo --version".to_string(),
    }
}

fn not_a_site(project: &Project) -> SiteError {
    let root = project.workspace_root.display();
    let likely: Vec<&Package> = project
        .packages
        .iter()
        .filter(|p| p.looks_like_a_site())
        .collect();
    let mut reason = format!(
        "a site is a package whose {MANIFEST} has a {TABLE} table, and no package of the cargo project at {root} has one"
    );
    let mut next = "add the table to the manifest of the package that is the site:".to_string();
    if likely.is_empty() {
        reason.push_str("; none of them depends on telepatch and has a binary");
        next.push('\n');
        next.push_str(&table_lines("<the name of its binary>"));
    } else {
        reason.push_str("; these depend on telepatch and have a binary:");
        for package in likely {
            reason.push_str(&format!(
                "\n  {} in {}",
                package.name,
                package.dir().display()
            ));
            next.push_str(&format!(
                "\n  {}\n{}",
                package.manifest_path.display(),
                package.lines()
            ));
        }
    }
    SiteError {
        kind: SiteErrorKind::NotASite,
        text: format!(
            "no site in the cargo project at {root}: no package there has a {TABLE} table"
        ),
        reason,
        next,
    }
}

fn several_sites(project: &Project, dir: &Path, sites: &[&Package]) -> SiteError {
    let names: Vec<&str> = sites.iter().map(|p| p.name.as_str()).collect();
    let mut reason = format!("these packages have a {TABLE} table:");
    let mut next = "start in one of them, or name it with -C:".to_string();
    for package in sites {
        reason.push_str(&format!(
            "\n  {} in {}",
            package.name,
            package.dir().display()
        ));
        next.push_str(&format!("\n  -C {}", package.dir().display()));
    }
    SiteError {
        kind: SiteErrorKind::SeveralSites,
        text: format!(
            "{} sites in the cargo project at {} and {} is in none of them: {}",
            sites.len(),
            project.workspace_root.display(),
            dir.display(),
            names.join(", ")
        ),
        reason,
        next,
    }
}

/// A table that is wrong: `fault` finishes the sentence that starts with
/// the manifest and the table.
fn wrong_table(package: &Package, fault: &str, reason: String) -> SiteError {
    let manifest = package.manifest_path.display();
    SiteError {
        kind: SiteErrorKind::WrongTable,
        text: format!("{manifest}: {TABLE} {fault}"),
        reason,
        next: format!("make the table in {manifest} read:\n{}", package.lines()),
    }
}

/// What [`build`] is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildRequest {
    /// The directory to start in: the site is found from it, as [`find`]
    /// finds it.
    pub dir: PathBuf,
    /// Absent, the build is a debug build for the machine cargo runs on.
    /// Present, it is a static build: a release build for a target, whose
    /// file [`build`] reads, and it fails unless the file is static. In
    /// JSON the key is `static`.
    #[serde(default, rename = "static", skip_serializing_if = "Option::is_none")]
    pub static_build: Option<StaticBuild>,
}

/// The static build of a [`BuildRequest`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticBuild {
    /// The target triple cargo builds for. Absent, it is the Linux musl
    /// target of the processor `tp` runs on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// What [`build`] left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildReport {
    /// The site's binary: the path that cargo's artifact line for it names
    /// as its executable.
    pub path: PathBuf,
    /// The target triple of a static build. Absent for a debug build, where
    /// cargo was given none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The size of the file in bytes, for a static build: [`build`] read
    /// that many to see that the file is static. Absent for a debug build,
    /// whose file is not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// Finds the site `req.dir` is in, as [`find`] does, and builds its binary,
/// by the `cargo` on `PATH`, started in the site package's directory: a
/// debug build, or for a request with a [`StaticBuild`] a release build for
/// its target, whose file is then read here and must be a static ELF file.
/// Cargo's stderr is the caller's; its stdout is read here and none of it is
/// shown. Prints nothing of its own, copies nothing, and starts nothing but
/// cargo.
pub fn build(req: &BuildRequest) -> Result<BuildReport, SiteError> {
    build_with(OsStr::new("cargo"), req)
}

/// [`build`], with the program to start as cargo.
fn build_with(cargo: &OsStr, req: &BuildRequest) -> Result<BuildReport, SiteError> {
    let site = find_with(
        cargo,
        &FindRequest {
            dir: req.dir.clone(),
        },
    )?;
    let target = match &req.static_build {
        Some(wanted) => Some(static_target(wanted, std::env::consts::ARCH)?),
        None => None,
    };
    let target = target.as_deref();
    let mut command = Command::new(cargo);
    command.arg("build");
    if let Some(target) = target {
        command.args(["--release", "--target", target]);
    }
    let mut child = command
        .args(["--bin", &site.bin])
        .arg("--message-format=json-render-diagnostics")
        .arg("--manifest-path")
        .arg(&site.manifest)
        .current_dir(&site.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| no_cargo(&site.dir, &e))?;
    // Cargo prints one JSON object per line. The one read is the artifact
    // line of the site's binary; a line that is anything else is passed
    // over.
    let mut path = None;
    if let Some(stdout) = child.stdout.take() {
        let mut stdout = BufReader::new(stdout);
        let mut line = Vec::new();
        while matches!(stdout.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            if let Ok(message) = serde_json::from_slice::<Message>(&line)
                && message.reason == "compiler-artifact"
                && message.target.as_ref().is_some_and(|t| t.is(&site.bin))
                && message.executable.is_some()
            {
                path = message.executable;
            }
            line.clear();
        }
    }
    let status = child
        .wait()
        .map_err(|e| no_executable(&site, target, &format!("waiting for cargo failed: {e}")))?;
    if !status.success() {
        return Err(match target {
            Some(target) => static_build_failed(&site, target, status),
            None => build_failed(&site, status),
        });
    }
    let Some(path) = path else {
        return Err(no_executable(
            &site,
            target,
            "cargo ended well and printed no artifact line that names an executable for that binary",
        ));
    };
    let Some(target) = target else {
        return Ok(BuildReport {
            path,
            target: None,
            size: None,
        });
    };
    // A static build: the file is read here, whole, and no other program
    // is asked what it is.
    let bytes = std::fs::read(&path).map_err(|e| {
        let why = format!(
            "the file cargo names, {}, could not be read: {e}",
            path.display()
        );
        no_executable(&site, Some(target), &why)
    })?;
    match linkage(&bytes) {
        Ok(Linkage::Static) => Ok(BuildReport {
            path,
            target: Some(target.to_string()),
            size: Some(bytes.len() as u64),
        }),
        Ok(Linkage::Dynamic { loader }) => Err(not_static(
            &path,
            target,
            &format!("it is an ELF file with an interpreter entry, {loader}"),
        )),
        Err(fault) => Err(not_static(&path, target, &fault)),
    }
}

/// The part of a line of `cargo build --message-format=json..` that is
/// read.
#[derive(Deserialize)]
struct Message {
    reason: String,
    /// What was compiled; on a `compiler-artifact` line.
    target: Option<Target>,
    /// The executable the step left; null when it left none.
    executable: Option<PathBuf>,
}

impl Target {
    /// Whether this is the binary target of this name.
    fn is(&self, bin: &str) -> bool {
        self.name == bin && self.kind.iter().any(|k| k == "bin")
    }
}

/// The Linux musl target of a processor, by the name Rust gives the
/// processor (`std::env::consts::ARCH`): the target whose binaries are
/// static with no setting. `tp` knows it for the two processors below.
fn musl_target(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("x86_64-unknown-linux-musl"),
        "aarch64" => Some("aarch64-unknown-linux-musl"),
        _ => None,
    }
}

/// The target of a static build: the one the request names, or else the
/// Linux musl target of the processor `arch`, which is the one `tp` runs
/// on.
fn static_target(wanted: &StaticBuild, arch: &str) -> Result<String, SiteError> {
    match &wanted.target {
        Some(target) => Ok(target.clone()),
        None => musl_target(arch)
            .map(str::to_string)
            .ok_or_else(|| no_static_target(arch)),
    }
}

/// How an ELF file is linked, as its program headers say.
#[derive(Debug, PartialEq, Eq)]
enum Linkage {
    /// No interpreter entry: the kernel starts the file as it is, on a
    /// machine that has none of its libraries.
    Static,
    /// An interpreter entry: the kernel starts the loader the entry names,
    /// which looks on the machine for the libraries the file wants.
    Dynamic { loader: String },
}

/// The type of the program header that is the interpreter entry
/// (`PT_INTERP`).
const INTERPRETER_ENTRY: u32 = 3;

/// Reads how the ELF file whose bytes these are is linked: its header, for
/// the word size, the byte order and where the program headers are, and
/// then each program header's type. An error is what is wrong with the
/// bytes as an ELF file: a clause that starts with "it".
fn linkage(bytes: &[u8]) -> Result<Linkage, String> {
    if !bytes.starts_with(b"\x7fELF") {
        return Err("it does not start with the four bytes every ELF file starts with".to_string());
    }
    let wide = match bytes.get(4) {
        Some(1) => false,
        Some(2) => true,
        _ => return Err("it is neither a 32-bit nor a 64-bit ELF file".to_string()),
    };
    let little = match bytes.get(5) {
        Some(1) => true,
        Some(2) => false,
        _ => return Err("its header names neither byte order".to_string()),
    };
    let elf = Elf { bytes, little };
    // Where the program headers start, the size of one, and their number.
    let (table, size, count) = if wide {
        (elf.u64(0x20)?, elf.u16(0x36)?, elf.u16(0x38)?)
    } else {
        (u64::from(elf.u32(0x1c)?), elf.u16(0x2a)?, elf.u16(0x2c)?)
    };
    for n in 0..u64::from(count) {
        let at = table.saturating_add(n * u64::from(size));
        if elf.u32(at)? != INTERPRETER_ENTRY {
            continue;
        }
        // Where the entry says the loader's name is in the file, and how
        // long it is.
        let (start, len) = if wide {
            (elf.u64(at + 8)?, elf.u64(at + 0x20)?)
        } else {
            (u64::from(elf.u32(at + 4)?), u64::from(elf.u32(at + 0x10)?))
        };
        let name = elf.bytes(start, len)?;
        let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
        return Ok(Linkage::Dynamic {
            loader: String::from_utf8_lossy(name).into_owned(),
        });
    }
    Ok(Linkage::Static)
}

/// The bytes of an ELF file, and the byte order its header names.
struct Elf<'a> {
    bytes: &'a [u8],
    little: bool,
}

impl<'a> Elf<'a> {
    /// `len` bytes of the file from `at`, or the fault when the file has
    /// fewer.
    fn bytes(&self, at: u64, len: u64) -> Result<&'a [u8], String> {
        let range = usize::try_from(at).ok().zip(
            at.checked_add(len)
                .and_then(|end| usize::try_from(end).ok()),
        );
        range
            .and_then(|(at, end)| self.bytes.get(at..end))
            .ok_or_else(|| {
                format!(
                    "it ends after {} bytes, before what its headers name at byte {at}",
                    self.bytes.len()
                )
            })
    }

    /// The `N` bytes at `at`, as an array.
    fn array<const N: usize>(&self, at: u64) -> Result<[u8; N], String> {
        let bytes = self.bytes(at, N as u64)?;
        Ok(<[u8; N]>::try_from(bytes).expect("as many bytes as were asked for"))
    }

    fn u16(&self, at: u64) -> Result<u16, String> {
        let bytes = self.array(at)?;
        Ok(if self.little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    }

    fn u32(&self, at: u64) -> Result<u32, String> {
        let bytes = self.array(at)?;
        Ok(if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    fn u64(&self, at: u64) -> Result<u64, String> {
        let bytes = self.array(at)?;
        Ok(if self.little {
            u64::from_le_bytes(bytes)
        } else {
            u64::from_be_bytes(bytes)
        })
    }
}

/// The build asked of cargo, as a reason names it.
fn cargo_build(site: &Site, target: Option<&str>) -> String {
    match target {
        Some(target) => format!("cargo build --release --target {target} --bin {}", site.bin),
        None => format!("cargo build --bin {}", site.bin),
    }
}

fn build_failed(site: &Site, status: ExitStatus) -> SiteError {
    SiteError {
        kind: SiteErrorKind::BuildFailed,
        text: format!(
            "the site in {} did not build; cargo said why on stderr",
            site.dir.display()
        ),
        reason: format!(
            "`{}` for {} ended with {status}",
            cargo_build(site, None),
            site.manifest.display()
        ),
        next: "correct what cargo names, then start the command again".to_string(),
    }
}

/// A static build that failed. `tp` does not read cargo's stderr, so it
/// cannot tell a target that is not installed from a site that does not
/// compile: the next step is worded for both.
fn static_build_failed(site: &Site, target: &str, status: ExitStatus) -> SiteError {
    SiteError {
        kind: SiteErrorKind::StaticBuildFailed,
        text: format!(
            "the site in {} did not build for {target}; cargo said why on stderr",
            site.dir.display()
        ),
        reason: format!(
            "`{}` for {} ended with {status}",
            cargo_build(site, Some(target)),
            site.manifest.display()
        ),
        next: format!(
            "when cargo says the target is not installed, add it: rustup target add {target}"
        ),
    }
}

fn no_static_target(arch: &str) -> SiteError {
    SiteError {
        kind: SiteErrorKind::NoStaticTarget,
        text: format!("tp knows no Linux musl target for the processor it runs on, {arch}"),
        reason: "with no target named, a static build is for the Linux musl target of the processor tp runs on, and tp knows that target for x86_64 and aarch64 only".to_string(),
        next: "name the target to build for: --target <triple>".to_string(),
    }
}

/// A static build whose file is not static: `why` finishes the sentence
/// that starts with the file.
fn not_static(path: &Path, target: &str, why: &str) -> SiteError {
    let musl = musl_target(std::env::consts::ARCH).unwrap_or("<triple>");
    SiteError {
        kind: SiteErrorKind::NotStatic,
        text: format!("{} is not static: {why}", path.display()),
        reason: format!(
            "a static binary is an ELF file with no interpreter entry among its program headers, and the build for {target} left another: it starts only on a machine that has its loader and its libraries"
        ),
        next: format!(
            "build for a target that links static, as a Linux musl target does: tp build --target {musl}"
        ),
    }
}

fn no_executable(site: &Site, target: Option<&str>, why: &str) -> SiteError {
    SiteError {
        kind: SiteErrorKind::CargoAnswer,
        text: format!(
            "tp could not read where cargo left the binary {} of {}",
            site.bin,
            site.manifest.display()
        ),
        reason: format!(
            "`{} --message-format=json-render-diagnostics`: {why}",
            cargo_build(site, target)
        ),
        next: "see which cargo is on PATH: cargo --version".to_string(),
    }
}

impl SiteError {
    /// The exit code of a command that ends with this failure. 2 when cargo
    /// described the project, or there was none to describe, and `tp` has
    /// no one build to ask for: no project, no site, several sites, a wrong
    /// table, no target for a static build. 1 when the failure is cargo's or
    /// the build's: cargo is not there, it could not read the project, its
    /// answer could not be read, the site did not build, or the file a
    /// static build left is not static.
    pub fn exit_code(&self) -> u8 {
        match self.kind {
            SiteErrorKind::NoProject
            | SiteErrorKind::NotASite
            | SiteErrorKind::SeveralSites
            | SiteErrorKind::WrongTable
            | SiteErrorKind::NoStaticTarget => 2,
            SiteErrorKind::NoCargo
            | SiteErrorKind::CargoFailed
            | SiteErrorKind::CargoAnswer
            | SiteErrorKind::BuildFailed
            | SiteErrorKind::StaticBuildFailed
            | SiteErrorKind::NotStatic => 1,
        }
    }

    /// What a command says of this failure, after its own name: the line,
    /// then the next step. Between the two comes the reason, when it holds
    /// words that are not `tp`'s and that nothing else shows: cargo's, when
    /// it could not read the project or its answer could not be read, and
    /// the system's, when cargo could not be started. A site that did not
    /// build is the line alone: cargo printed its errors itself. A static
    /// build that failed adds its next step, the rustup command that adds
    /// the target.
    pub fn message(&self) -> String {
        match self.kind {
            SiteErrorKind::BuildFailed => self.text.clone(),
            SiteErrorKind::NoCargo | SiteErrorKind::CargoFailed | SiteErrorKind::CargoAnswer => {
                format!("{}\n{}\n{}", self.text, self.reason, self.next)
            }
            SiteErrorKind::NoProject
            | SiteErrorKind::NotASite
            | SiteErrorKind::SeveralSites
            | SiteErrorKind::WrongTable
            | SiteErrorKind::NoStaticTarget
            | SiteErrorKind::StaticBuildFailed
            | SiteErrorKind::NotStatic => format!("{}\n{}", self.text, self.next),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(kind: SiteErrorKind) -> SiteError {
        SiteError {
            kind,
            text: "the line".to_string(),
            reason: "the reason".to_string(),
            next: "the next step".to_string(),
        }
    }

    #[test]
    fn no_one_site_to_start_exits_2_and_a_failure_of_cargos_exits_1() {
        use SiteErrorKind::*;
        for kind in [
            NoProject,
            NotASite,
            SeveralSites,
            WrongTable,
            NoStaticTarget,
        ] {
            assert_eq!(failure(kind).exit_code(), 2, "{kind:?}");
        }
        for kind in [
            NoCargo,
            CargoFailed,
            CargoAnswer,
            BuildFailed,
            StaticBuildFailed,
            NotStatic,
        ] {
            assert_eq!(failure(kind).exit_code(), 1, "{kind:?}");
        }
    }

    #[test]
    fn a_failure_says_its_line_and_its_next_step_and_its_reason_when_that_is_cargos() {
        use SiteErrorKind::*;
        for kind in [
            NoProject,
            NotASite,
            SeveralSites,
            WrongTable,
            NoStaticTarget,
            // The next step of these two is the target to add or to name.
            StaticBuildFailed,
            NotStatic,
        ] {
            assert_eq!(
                failure(kind).message(),
                "the line\nthe next step",
                "{kind:?}"
            );
        }
        for kind in [NoCargo, CargoFailed, CargoAnswer] {
            assert_eq!(
                failure(kind).message(),
                "the line\nthe reason\nthe next step",
                "{kind:?}"
            );
        }
        // Cargo printed its errors itself: one line.
        assert_eq!(failure(BuildFailed).message(), "the line");
    }

    /// The other failures are held by `tests/site_find.rs`, which starts
    /// the real cargo. This one needs a `PATH` with no cargo, and a test
    /// does not change the variables of its process: the name is changed.
    #[test]
    fn a_cargo_that_is_not_on_path_says_a_site_is_built_with_cargo() {
        let req = FindRequest {
            dir: env!("CARGO_MANIFEST_DIR").into(),
        };
        let e = find_with(OsStr::new("no-cargo-of-this-name-is-on-path"), &req).unwrap_err();
        assert_eq!(e.kind, SiteErrorKind::NoCargo);
        assert_eq!(e.text, "no cargo on PATH: a site is built with cargo");
        assert!(e.reason.contains(env!("CARGO_MANIFEST_DIR")), "{e:?}");
        assert!(e.next.contains("PATH"), "{e:?}");
    }

    #[test]
    fn the_static_target_is_the_one_named_or_the_musl_target_of_the_processor() {
        let named = StaticBuild {
            target: Some("x86_64-unknown-linux-gnu".to_string()),
        };
        // A named target is taken as it is, on any processor.
        for arch in ["x86_64", "sparc64"] {
            assert_eq!(
                static_target(&named, arch).as_deref(),
                Ok("x86_64-unknown-linux-gnu")
            );
        }
        let none = StaticBuild::default();
        assert_eq!(
            static_target(&none, "x86_64").as_deref(),
            Ok("x86_64-unknown-linux-musl")
        );
        assert_eq!(
            static_target(&none, "aarch64").as_deref(),
            Ok("aarch64-unknown-linux-musl")
        );
        // A processor tp knows no musl target for: the target must be named.
        let e = static_target(&none, "sparc64").unwrap_err();
        assert_eq!(e.kind, SiteErrorKind::NoStaticTarget);
        assert!(e.text.contains("sparc64"), "{e:?}");
        assert!(e.next.contains("--target"), "{e:?}");
    }

    /// The types of program headers the headers below are written with.
    const LOAD: u32 = 1;
    const DYNAMIC: u32 = 2;
    const INTERPRETER: u32 = 3;
    const HEADERS: u32 = 6;
    /// Every word size and byte order: 64-bit or not, little-endian or not.
    const LAYOUTS: [(bool, bool); 4] = [(true, true), (true, false), (false, true), (false, false)];

    /// The start of an ELF file as a test writes it: the header, then one
    /// program header for each of `entries`, its type and the bytes it
    /// points at, then those bytes.
    fn elf(wide: bool, little: bool, entries: &[(u32, &[u8])]) -> Vec<u8> {
        let put = |bytes: &mut [u8], value: u64| {
            let all = if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            };
            let width = bytes.len();
            let part = if little {
                &all[..width]
            } else {
                &all[8 - width..]
            };
            bytes.copy_from_slice(part);
        };
        let (header, entry) = if wide { (64, 56) } else { (52, 32) };
        let mut bytes = vec![0; header];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = if wide { 2 } else { 1 };
        bytes[5] = if little { 1 } else { 2 };
        // Where the program headers start, the size of one, and their number.
        if wide {
            put(&mut bytes[0x20..0x28], header as u64);
            put(&mut bytes[0x36..0x38], entry as u64);
            put(&mut bytes[0x38..0x3a], entries.len() as u64);
        } else {
            put(&mut bytes[0x1c..0x20], header as u64);
            put(&mut bytes[0x2a..0x2c], entry as u64);
            put(&mut bytes[0x2c..0x2e], entries.len() as u64);
        }
        let mut at = (header + entry * entries.len()) as u64;
        for (kind, data) in entries {
            let mut one = vec![0; entry];
            put(&mut one[..4], u64::from(*kind));
            // Where in the file the entry's bytes are, and how many.
            if wide {
                put(&mut one[8..16], at);
                put(&mut one[0x20..0x28], data.len() as u64);
            } else {
                put(&mut one[4..8], at);
                put(&mut one[0x10..0x14], data.len() as u64);
            }
            bytes.extend(one);
            at += data.len() as u64;
        }
        for (_, data) in entries {
            bytes.extend_from_slice(data);
        }
        bytes
    }

    #[test]
    fn a_header_with_no_interpreter_entry_is_static() {
        for (wide, little) in LAYOUTS {
            // What a static binary that can be loaded anywhere has: parts to
            // load and a dynamic section, and no loader.
            let bytes = elf(
                wide,
                little,
                &[(LOAD, b""), (LOAD, b"code"), (DYNAMIC, b"dynamic")],
            );
            assert_eq!(linkage(&bytes), Ok(Linkage::Static), "{wide} {little}");
            // The headers alone say so: the rest of the file is not read.
            let headers = if wide { 64 + 3 * 56 } else { 52 + 3 * 32 };
            assert_eq!(linkage(&bytes[..headers]), Ok(Linkage::Static));
            // No program header at all is no interpreter entry.
            assert_eq!(linkage(&elf(wide, little, &[])), Ok(Linkage::Static));
        }
    }

    #[test]
    fn a_header_with_an_interpreter_entry_is_dynamic_and_names_its_loader() {
        for (wide, little) in LAYOUTS {
            let bytes = elf(
                wide,
                little,
                &[
                    (HEADERS, b""),
                    (INTERPRETER, b"/lib64/ld-linux-x86-64.so.2\0"),
                    (LOAD, b"code"),
                    (DYNAMIC, b"dynamic"),
                ],
            );
            assert_eq!(
                linkage(&bytes),
                Ok(Linkage::Dynamic {
                    loader: "/lib64/ld-linux-x86-64.so.2".to_string()
                }),
                "{wide} {little}"
            );
            // The entry is found wherever it stands among the headers.
            let last = elf(
                wide,
                little,
                &[(LOAD, b"code"), (INTERPRETER, b"/lib/ld.so\0")],
            );
            assert_eq!(
                linkage(&last),
                Ok(Linkage::Dynamic {
                    loader: "/lib/ld.so".to_string()
                })
            );
        }
    }

    #[test]
    fn bytes_that_are_no_elf_file_or_end_early_are_a_fault_and_never_static() {
        // Not an ELF file: nothing, a script, another kind of program, and
        // the four bytes cut short.
        for bytes in [
            &b""[..],
            b"#!/bin/sh\nexit 0\n",
            b"MZ\x90\0\x03\0\0\0",
            b"\x7fEL",
        ] {
            let fault = linkage(bytes).unwrap_err();
            assert!(fault.starts_with("it does not start with"), "{fault}");
        }
        for (wide, little) in LAYOUTS {
            let whole = elf(
                wide,
                little,
                &[(LOAD, b"code"), (INTERPRETER, b"/lib/ld.so\0")],
            );
            assert!(linkage(&whole).is_ok());
            // A header that names no word size, or no byte order.
            let mut bytes = whole.clone();
            bytes[4] = 3;
            assert!(linkage(&bytes).unwrap_err().contains("64-bit"));
            let mut bytes = whole.clone();
            bytes[5] = 0;
            assert!(linkage(&bytes).unwrap_err().contains("byte order"));
            // Cut in the header, in the first program header, in the second,
            // and in the loader's name: each is a fault that says where the
            // file ends.
            let (header, entry) = if wide { (64, 56) } else { (52, 32) };
            for end in [
                6,
                header - 1,
                header + 3,
                header + entry + 3,
                whole.len() - 1,
            ] {
                let fault = linkage(&whole[..end]).unwrap_err();
                assert!(
                    fault.starts_with(&format!("it ends after {end} bytes")),
                    "{wide} {little} {end}: {fault}"
                );
            }
        }
    }
}
