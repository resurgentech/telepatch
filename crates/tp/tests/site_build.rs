//! `tp build` through the binary, and the static request of
//! `tp::site::build` under it. Every case starts the real cargo on the
//! fixture site of `tests/site_run.rs`, which this file writes again for
//! itself: a crate with no dependency, the table, and a `main` that prints
//! each of its arguments on a line of its own and then the directory it runs
//! in. A case writes source files only, and cargo writes the program: there is
//! no stub cargo and no stub binary. Every start of `tp` has
//! `CARGO_NET_OFFLINE=true`, so a cargo that reached for the network would
//! fail the case.
//!
//! The cases are of an x86_64 Linux machine: they build for its musl target,
//! which `rust-toolchain.toml` names, for its gnu target, and for a target
//! of another processor that the toolchain has no standard library for. On
//! any other machine the file holds no case.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use telepatch::event::Event;
use tp::site::{BuildReport, BuildRequest, StaticBuild, build};

/// The table that makes a package a site.
const TABLE: &str = "[package.metadata.telepatch]";
/// The fixture's package.
const PACKAGE: &str = "fixture-site";
/// The fixture's binary, which is not named after its package.
const BIN: &str = "fixture-program";
/// The variable that names the fixture's exit code.
const EXIT: &str = "FIXTURE_SITE_EXIT";
/// What every failure with no site to name says to do next.
const START_IN_A_SITE: &str = "start in a site's directory, or name one with -C <dir>";

/// The Linux musl target of this processor: a static binary, and the target
/// `tp build` uses when none is named.
const MUSL: &str = "x86_64-unknown-linux-musl";
/// The target of the machine itself: a binary that names a loader.
const GNU: &str = "x86_64-unknown-linux-gnu";
/// A target rustup can add and the gate's toolchain does not have: no
/// machine of this processor has a reason to.
const NOT_INSTALLED: &str = "riscv64gc-unknown-linux-musl";

/// The fixture's program: its arguments, one on each line, then the
/// directory it runs in, on stdout; one line on stderr; the exit code the
/// variable names, or 0.
const MAIN: &str = r#"use std::process::ExitCode;

fn main() -> ExitCode {
    for argument in std::env::args().skip(1) {
        println!("{argument}");
    }
    println!("in {}", std::env::current_dir().unwrap().display());
    eprintln!(
        "the fixture site's own stderr, pid {}",
        std::process::id()
    );
    let code = std::env::var("FIXTURE_SITE_EXIT")
        .ok()
        .and_then(|code| code.parse().ok());
    ExitCode::from(code.unwrap_or(0))
}
"#;

/// A temp directory a case writes its source files into.
struct Fixture {
    _tmp: tempfile::TempDir,
    /// The directory as cargo names it: with no link in its path.
    root: PathBuf,
}

impl Fixture {
    /// An empty directory.
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let root = tmp.path().canonicalize().expect("the temporary directory");
        Fixture { _tmp: tmp, root }
    }

    /// A directory that holds the fixture site, in `site`: the package, its
    /// one binary, a workspace of its own and the table.
    fn with_site() -> Self {
        let f = Fixture::new();
        f.file(
            "site/Cargo.toml",
            &format!(
                "[package]\nname = \"{PACKAGE}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"{BIN}\"\npath = \"src/main.rs\"\n\n[workspace]\n\n{TABLE}\nbin = \"{BIN}\"\n"
            ),
        );
        f.file("site/src/main.rs", MAIN);
        f
    }

    /// A path of the fixture; "" is its root.
    fn at(&self, rel: &str) -> PathBuf {
        if rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(rel)
        }
    }

    /// The same, as a line of text names it.
    fn named(&self, rel: &str) -> String {
        self.at(rel).display().to_string()
    }

    fn dir(&self, rel: &str) {
        std::fs::create_dir_all(self.at(rel)).unwrap();
    }

    fn file(&self, rel: &str, text: &str) {
        let path = self.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
    }
}

/// `tp`, to be started in `dir` with a cargo that may not use the network.
/// The build directory is the one cargo chooses for the fixture, whatever
/// the variables of the test run say.
fn tp_in(dir: &Path) -> Command {
    let mut tp = Command::new(env!("CARGO_BIN_EXE_tp"));
    tp.current_dir(dir)
        .env("CARGO_NET_OFFLINE", "true")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET")
        .stdin(Stdio::null());
    tp
}

/// What a start of `tp` left.
#[derive(Debug)]
struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

fn ran(tp: &mut Command) -> Ran {
    let out = tp.output().expect("tp starts");
    Ran {
        code: out.status.code().expect("an exit code"),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

/// Whether a line is `tp`'s own and not cargo's.
fn is_tps(line: &str) -> bool {
    line.starts_with("tp ") || line.starts_with("tp:")
}

/// A build that worked: exit 0, stdout one line and nothing else, and on
/// stderr nothing of `tp`'s. The line, without its end.
fn one_line(got: &Ran) -> &str {
    assert_eq!(got.code, 0, "{got:#?}");
    let line = got
        .stdout
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("stdout is not a line: {got:#?}"));
    assert!(!line.is_empty() && !line.contains('\n'), "{got:#?}");
    assert!(!got.stderr.lines().any(is_tps), "{got:#?}");
    line
}

/// `tp build <arguments>`, which must work: the path it prints.
fn built(tp: &mut Command, arguments: &[&str]) -> (PathBuf, Ran) {
    let got = ran(tp.arg("build").args(arguments));
    let path = PathBuf::from(one_line(&got));
    (path, got)
}

/// A failure of `tp build`.
#[derive(Debug)]
struct Failure {
    /// The exit code, the same in both faces.
    exit: i32,
    /// What `tp` said after its own name: the same in both faces.
    message: String,
    /// What stderr held before `tp`'s first line, in the text face.
    before: String,
    /// The whole stderr of the JSON face.
    json_stderr: String,
}

impl Failure {
    fn lines(&self) -> Vec<&str> {
        self.message.lines().collect()
    }
}

/// Starts `tp build <arguments>`, which must fail, as text and then with
/// `--json`. In the text face stdout is empty and stderr ends with
/// `tp build: ` and the message. In the JSON face stdout is one `error`
/// object and nothing else, which reads back as the engine's event and is
/// written as the engine writes it; its `exit` is the exit code and its
/// `message` the text face's; and `tp` writes no line of its own on stderr.
fn failure(tp: impl Fn() -> Command, arguments: &[&str]) -> Failure {
    let text = ran(tp().arg("build").args(arguments));
    assert_eq!(text.stdout, "", "{text:#?}");
    assert!(text.stderr.ends_with('\n'), "{text:#?}");
    let own = "tp build: ";
    let lines: Vec<&str> = text.stderr.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.starts_with(own))
        .unwrap_or_else(|| panic!("no line of tp's own: {text:#?}"));
    let before = lines[..at].join("\n");
    assert!(!lines[..at].iter().any(|line| is_tps(line)), "{text:#?}");
    let message = lines[at..].join("\n")[own.len()..].to_string();

    let json = ran(tp().arg("build").args(arguments).arg("--json"));
    assert_eq!(json.code, text.code, "{json:#?}");
    let line = json
        .stdout
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("stdout is not a line: {json:#?}"));
    assert!(
        !line.contains('\n'),
        "one object and nothing else: {json:#?}"
    );
    let event: Event =
        serde_json::from_str(line).unwrap_or_else(|e| panic!("not an event ({e}): {json:#?}"));
    assert_eq!(event.line(), line, "written as the engine writes it");
    assert_eq!(
        event,
        Event::Error {
            exit: text.code,
            message: message.clone(),
        }
    );
    assert!(!json.stderr.lines().any(is_tps), "{json:#?}");

    Failure {
        exit: text.code,
        message,
        before,
        json_stderr: json.stderr,
    }
}

/// The loader a file names, or none: this file's own reading of a 64-bit
/// little-endian ELF file, which is what both targets of this machine are.
/// It walks the program headers for the interpreter entry, type 3.
fn loader(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(&bytes[..6], b"\x7fELF\x02\x01", "{}", path.display());
    let short = |at: usize| u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()) as usize;
    let long = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) as usize;
    let (table, size, count) = (long(0x20), short(0x36), short(0x38));
    assert!(count > 0, "{} has no program header", path.display());
    (0..count)
        .map(|n| table + n * size)
        .find(|at| bytes[*at..*at + 4] == [3, 0, 0, 0])
        .map(|at| {
            let (start, len) = (long(at + 8), long(at + 0x20));
            String::from_utf8_lossy(&bytes[start..start + len])
                .trim_end_matches('\0')
                .to_string()
        })
}

/// What the fixture prints on stdout for these arguments, started in `dir`.
fn printed(arguments: &[&str], dir: &Path) -> String {
    let mut text = String::new();
    for argument in arguments {
        text.push_str(argument);
        text.push('\n');
    }
    text.push_str(&format!("in {}\n", dir.display()));
    text
}

/// The names of what a directory holds, sorted.
fn holds(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A static request as a wrapper would make it: from JSON.
fn request(dir: &Path, target: Option<&str>) -> BuildRequest {
    let wanted = match target {
        Some(target) => serde_json::json!({ "target": target }),
        None => serde_json::json!({}),
    };
    serde_json::from_value(serde_json::json!({ "dir": dir, "static": wanted }))
        .expect("a static request is its directory and its target")
}

#[test]
fn built_for_musl_stdout_is_one_path_and_the_file_there_is_static_and_is_the_fixture() {
    let f = Fixture::with_site();
    let site = f.at("site");
    let (path, first) = built(&mut tp_in(&site), &["--target", MUSL]);
    assert!(path.is_absolute(), "{first:#?}");
    assert!(path.is_file(), "{first:#?}");
    assert_eq!(path.file_name().unwrap(), BIN, "{first:#?}");

    // Static: no program header of the file names a loader.
    assert_eq!(loader(&path), None);

    // Started as it is, in any directory, it is the fixture.
    let out = Command::new(&path)
        .args(["list", "a b", "--", "--help"])
        .current_dir(f.at(""))
        .env_remove(EXIT)
        .output()
        .expect("the binary starts");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        printed(&["list", "a b", "--", "--help"], &f.at(""))
    );

    // Cargo's own progress, as cargo wrote it, on stderr: a release build.
    let compiling = format!("Compiling {PACKAGE} v0.1.0 ({})", site.display());
    assert!(
        first.stderr.lines().any(|line| line.trim() == compiling),
        "{first:#?}"
    );
    let finished = |got: &Ran| {
        got.stderr.lines().any(|line| {
            let line = line.trim();
            line.starts_with("Finished ") && line.contains("release")
        })
    };
    assert!(finished(&first), "{first:#?}");
    // None of what cargo prints on its stdout is shown.
    assert!(!first.stderr.contains("compiler-artifact"), "{first:#?}");

    // A second call compiles nothing and prints the same line.
    let (again, second) = built(&mut tp_in(&site), &["--target", MUSL]);
    assert_eq!(again, path);
    assert_eq!(second.stdout, first.stdout);
    assert!(!second.stderr.contains("Compiling"), "{second:#?}");
    assert!(finished(&second), "{second:#?}");

    // Nothing was copied: the site holds what the case wrote and what cargo
    // writes, and the root nothing else.
    assert_eq!(holds(&site), ["Cargo.lock", "Cargo.toml", "src", "target"]);
    assert_eq!(holds(&f.at("")), ["site"]);
}

#[test]
fn with_no_target_named_the_build_is_for_the_musl_target_of_this_processor() {
    let f = Fixture::with_site();
    let site = f.at("site");
    let (path, first) = built(&mut tp_in(&site), &[]);
    assert_eq!(loader(&path), None, "{first:#?}");
    // The same file as when the target is named, with nothing to compile.
    let (named, second) = built(&mut tp_in(&site), &["--target", MUSL]);
    assert_eq!(named, path);
    assert!(!second.stderr.contains("Compiling"), "{second:#?}");
    // And the report says which target that was.
    let got = ran(tp_in(&site).args(["build", "--json"]));
    let report: BuildReport = serde_json::from_str(one_line(&got)).expect("a report");
    assert_eq!(report.target.as_deref(), Some(MUSL), "{got:#?}");
    assert_eq!(report.path, path, "{got:#?}");
}

#[test]
fn json_prints_the_report_as_one_object_the_path_the_target_and_the_size() {
    let f = Fixture::with_site();
    let site = f.at("site");
    let (path, _) = built(&mut tp_in(&site), &["--target", MUSL]);
    let size = std::fs::metadata(&path).unwrap().len();
    assert!(size > 0);

    let got = ran(tp_in(&site).args(["build", "--target", MUSL, "--json"]));
    // The three keys in this order, on one line, and nothing else.
    assert_eq!(
        one_line(&got),
        format!(
            "{{\"path\":{},\"target\":\"{MUSL}\",\"size\":{size}}}",
            serde_json::to_string(&path).unwrap()
        ),
        "{got:#?}"
    );
    // It reads back as the report of the function under the command.
    let report: BuildReport = serde_json::from_str(one_line(&got)).unwrap();
    assert_eq!(
        report,
        BuildReport {
            path,
            target: Some(MUSL.to_string()),
            size: Some(size),
        }
    );
    // The function gives the same report for the same request, with the
    // target named and with none, from a directory below the site's.
    assert_eq!(
        build(&request(&f.at("site/src"), Some(MUSL))),
        Ok(report.clone())
    );
    assert_eq!(build(&request(&site, None)), Ok(report));
}

#[test]
fn built_for_gnu_the_command_fails_and_says_the_file_is_not_static() {
    let f = Fixture::with_site();
    let site = f.at("site");
    let e = failure(|| tp_in(&site), &["--target", GNU]);
    assert_eq!(e.exit, 1, "{e:#?}");
    let lines = e.lines();
    assert_eq!(lines.len(), 2, "{e:#?}");

    // The line names the file, says it is not static, and names the loader
    // the file asks for. The file is there, and this file's own reading of
    // it finds that loader.
    let (path, why) = lines[0]
        .split_once(" is not static: ")
        .unwrap_or_else(|| panic!("the line does not say the file is not static: {e:#?}"));
    let path = Path::new(path);
    assert!(path.is_absolute() && path.is_file(), "{e:#?}");
    assert_eq!(path.file_name().unwrap(), BIN, "{e:#?}");
    let its_loader = loader(path).expect("a binary for the gnu target names a loader");
    assert_eq!(
        why,
        format!("it is an ELF file with an interpreter entry, {its_loader}"),
        "{e:#?}"
    );
    // The next step: the target that is static here.
    assert_eq!(
        lines[1],
        format!(
            "build for a target that links static, as a Linux musl target does: tp build --target {MUSL}"
        ),
        "{e:#?}"
    );

    // Cargo built it, and said so on stderr in both faces.
    for stderr in [&e.before, &e.json_stderr] {
        assert!(
            stderr
                .lines()
                .any(|line| line.trim().starts_with("Finished ")),
            "{e:#?}"
        );
    }
}

#[test]
fn a_target_with_no_standard_library_fails_with_the_triple_and_the_rustup_command() {
    let f = Fixture::with_site();
    let site = f.at("site");
    let e = failure(|| tp_in(&site), &["--target", NOT_INSTALLED]);
    assert_eq!(e.exit, 1, "{e:#?}");
    assert_eq!(
        e.lines(),
        [
            format!(
                "the site in {} did not build for {NOT_INSTALLED}; cargo said why on stderr",
                site.display()
            )
            .as_str(),
            format!(
                "when cargo says the target is not installed, add it: rustup target add {NOT_INSTALLED}"
            )
            .as_str(),
        ],
        "{e:#?}"
    );
    // Cargo's own words come first, in both faces, and name the target.
    for stderr in [&e.before, &e.json_stderr] {
        assert!(stderr.contains(NOT_INSTALLED), "{e:#?}");
        assert!(!stderr.contains("compiler-message"), "{e:#?}");
    }
}

#[test]
fn a_directory_that_is_in_no_project_fails_as_it_does_for_the_site_commands() {
    let f = Fixture::new();
    f.dir("some/where");
    let dir = f.at("some/where");
    let none: &[&str] = &[];
    for arguments in [none, &["--target", MUSL]] {
        let e = failure(|| tp_in(&dir), arguments);
        assert_eq!(e.exit, 2, "{e:#?}");
        assert_eq!(
            e.lines(),
            [
                format!("no cargo project at {}", dir.display()).as_str(),
                START_IN_A_SITE
            ],
            "{e:#?}"
        );
        assert_eq!(e.before, "", "{e:#?}");
        assert_eq!(e.json_stderr, "", "{e:#?}");
    }
}

#[test]
fn dash_c_builds_the_site_of_another_directory() {
    let f = Fixture::with_site();
    f.dir("elsewhere");
    let site = f.at("site");
    let (path, _) = built(&mut tp_in(&site), &["--target", MUSL]);
    // From a directory that is in no project, by a full path.
    let mut tp = tp_in(&f.at("elsewhere"));
    tp.args(["-C", &f.named("site")]);
    let (from_elsewhere, got) = built(&mut tp, &["--target", MUSL]);
    assert_eq!(from_elsewhere, path, "{got:#?}");
    assert!(holds(&f.at("elsewhere")).is_empty());

    // A directory -C cannot enter: exit 2, one line that names it, and the
    // site tp was started in is not built in its place.
    let other = Fixture::with_site();
    let missing = other.named("not-there");
    let e = failure(
        || {
            let mut tp = tp_in(&other.at("site"));
            tp.args(["-C", &missing]);
            tp
        },
        &[],
    );
    assert_eq!(e.exit, 2, "{e:#?}");
    assert_eq!(e.lines().len(), 1, "{e:#?}");
    assert!(e.message.starts_with(&format!("-C {missing}: ")), "{e:#?}");
    assert!(!other.at("site/target").exists());
}

#[test]
fn the_static_request_and_its_report_are_json() {
    // The directory alone is the debug build of the site commands.
    let debug: BuildRequest = serde_json::from_str(r#"{"dir": "/srv/site"}"#).unwrap();
    assert_eq!(debug.static_build, None);
    assert_eq!(
        serde_json::to_string(&debug).unwrap(),
        r#"{"dir":"/srv/site"}"#
    );

    // A static request: with the target of this processor, or a named one.
    let req = request(Path::new("/srv/site"), None);
    assert_eq!(req.static_build, Some(StaticBuild { target: None }));
    assert_eq!(
        serde_json::to_string(&req).unwrap(),
        r#"{"dir":"/srv/site","static":{}}"#
    );
    let req = request(Path::new("/srv/site"), Some(MUSL));
    assert_eq!(
        req.static_build,
        Some(StaticBuild {
            target: Some(MUSL.to_string())
        })
    );
    assert_eq!(
        serde_json::to_string(&req).unwrap(),
        format!("{{\"dir\":\"/srv/site\",\"static\":{{\"target\":\"{MUSL}\"}}}}")
    );
    // A field the static request does not have is refused, not dropped.
    assert!(
        serde_json::from_str::<BuildRequest>(r#"{"dir": "/srv/site", "static": {"triple": "x"}}"#)
            .is_err()
    );

    // The report of a debug build is its path and nothing else.
    let report = BuildReport {
        path: "/srv/site/target/debug/site".into(),
        target: None,
        size: None,
    };
    let json = serde_json::to_string(&report).unwrap();
    assert_eq!(json, r#"{"path":"/srv/site/target/debug/site"}"#);
    assert_eq!(serde_json::from_str::<BuildReport>(&json).unwrap(), report);
}
