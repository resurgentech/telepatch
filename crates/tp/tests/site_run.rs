//! `tp plan`, `tp run`, `tp list` and `tp cache` through the binary, and
//! `tp::site::build`, the function under them. Every case starts the real
//! cargo on a fixture site it writes into a temp directory: a crate with no
//! dependency, the table, and a `main` that prints each of its arguments on
//! a line of its own and then the directory it runs in, and exits with the
//! code a variable names. A case writes source files only, and cargo writes
//! the program: there is no stub cargo and no stub binary. Every start of
//! `tp` has `CARGO_NET_OFFLINE=true`, so a cargo that reached for the network
//! would fail the case. A failure of `tp`'s own goes through [`failure`],
//! which holds what is true of all of them in both faces.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use telepatch::event::Event;
use tp::site::{BuildReport, BuildRequest, build};

/// The table that makes a package a site.
const TABLE: &str = "[package.metadata.telepatch]";
/// The fixture's package.
const PACKAGE: &str = "fixture-site";
/// The fixture's binary, which is not named after its package.
const BIN: &str = "fixture-program";
/// The variable that names the fixture's exit code.
const EXIT: &str = "FIXTURE_SITE_EXIT";
/// What the fixture writes on its stderr, before its process id.
const ITS_STDERR: &str = "the fixture site's own stderr, pid ";
/// The four commands that go to the site.
const COMMANDS: [&str; 4] = ["plan", "run", "list", "cache"];
/// What every failure with no site to name says to do next.
const START_IN_A_SITE: &str = "start in a site's directory, or name one with -C <dir>";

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

/// A program that does not compile: a string where a number is wanted.
const BROKEN_MAIN: &str = "fn main() {\n    let number: u32 = \"not a number\";\n}\n";

/// The fixture's manifest: the package, its one binary, a workspace of its
/// own, then `rest`.
fn manifest(rest: &str) -> String {
    format!(
        "[package]\nname = \"{PACKAGE}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"{BIN}\"\npath = \"src/main.rs\"\n\n[workspace]\n{rest}"
    )
}

/// The table, naming the fixture's binary.
fn table() -> String {
    format!("\n{TABLE}\nbin = \"{BIN}\"\n")
}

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

    /// A directory that holds the fixture site, in `site`.
    fn with_site() -> Self {
        let f = Fixture::new();
        f.file("site/Cargo.toml", &manifest(&table()));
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
        .env_remove(EXIT)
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

/// Whether a line is `tp`'s own and not cargo's or the site's.
fn is_tps(line: &str) -> bool {
    line.starts_with("tp ") || line.starts_with("tp:")
}

/// A site that was started: exit 0, the fixture's stdout for the command
/// and its arguments, and on stderr nothing of `tp`'s, the fixture's line
/// last.
fn started(tp: &mut Command, command: &str, arguments: &[&str], dir: &Path) -> Ran {
    let got = ran(tp.arg(command).args(arguments));
    let mut all = vec![command];
    all.extend(arguments);
    assert_eq!(got.stdout, printed(&all, dir), "{got:#?}");
    assert_eq!(got.code, 0, "{got:#?}");
    assert!(!got.stderr.lines().any(is_tps), "{got:#?}");
    let last = got.stderr.lines().last().unwrap_or_default();
    assert!(last.starts_with(ITS_STDERR), "{got:#?}");
    got
}

/// A failure of `tp`'s own.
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

/// Starts `tp <command> <arguments>`, which must fail without starting the
/// site, as text and then with `--json`. In the text face stdout is empty
/// and stderr ends with `tp <command>: ` and the message. In the JSON face
/// stdout is one `error` object and nothing else, which reads back as the
/// engine's event and is written as the engine writes it; its `exit` is the
/// exit code and its `message` the text face's; and `tp` writes no line of
/// its own on stderr.
fn failure(tp: impl Fn() -> Command, command: &str, arguments: &[&str]) -> Failure {
    let text = ran(tp().arg(command).args(arguments));
    assert_eq!(text.stdout, "", "{text:#?}");
    assert!(text.stderr.ends_with('\n'), "{text:#?}");
    let own = format!("tp {command}: ");
    let lines: Vec<&str> = text.stderr.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.starts_with(&own))
        .unwrap_or_else(|| panic!("no line of tp's own: {text:#?}"));
    let before = lines[..at].join("\n");
    assert!(!lines[..at].iter().any(|line| is_tps(line)), "{text:#?}");
    let message = lines[at..].join("\n")[own.len()..].to_string();

    let json = ran(tp().arg(command).args(arguments).arg("--json"));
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

/// A request as a wrapper would make it: from JSON, with the directory and
/// nothing else.
fn request(dir: &Path) -> BuildRequest {
    serde_json::from_value(serde_json::json!({ "dir": dir })).expect("a request is its directory")
}

#[test]
fn the_arguments_reach_the_site_unchanged_and_in_order() {
    let f = Fixture::with_site();
    let site = f.at("site");
    for arguments in [
        &["--distro", "x", "--", "a value with a space", "--help"][..],
        // A bare -- first, and options after it.
        &["--", "--distro", "x", "--"],
        // What a parser would answer itself.
        &["--help"],
        &["-h", "--version", "-V"],
        // After the command's name these are the site's too.
        &["-C", "/no/such/directory", "--json", "plan", "", "-"],
        &[],
    ] {
        started(&mut tp_in(&site), "plan", arguments, &site);
    }
}

#[test]
fn all_four_commands_start_the_site_with_their_name_first() {
    let f = Fixture::with_site();
    let site = f.at("site");
    for command in COMMANDS {
        started(&mut tp_in(&site), command, &["--distro", "x"], &site);
    }
}

#[test]
fn the_exit_code_is_the_sites() {
    let f = Fixture::with_site();
    let site = f.at("site");
    for code in [0, 1, 2, 7] {
        let got = ran(tp_in(&site).env(EXIT, code.to_string()).args(["run", "x"]));
        assert_eq!(got.code, code, "{got:#?}");
        assert_eq!(got.stdout, printed(&["run", "x"], &site), "{got:#?}");
        assert!(!got.stderr.lines().any(is_tps), "{got:#?}");
    }
}

#[test]
fn tp_becomes_the_site() {
    let f = Fixture::with_site();
    let child = tp_in(&f.at("site"))
        .arg("list")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("tp starts");
    let pid = child.id();
    let out = child.wait_with_output().expect("tp ends");
    let stderr = String::from_utf8(out.stderr).unwrap();
    // The process the case started is the one the site ran in.
    assert_eq!(
        stderr.lines().last(),
        Some(format!("{ITS_STDERR}{pid}").as_str()),
        "{stderr}"
    );
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn dash_c_starts_in_another_directory() {
    let f = Fixture::with_site();
    f.dir("elsewhere");
    f.dir("site/vars/hosts");
    let site = f.at("site");
    // From a directory that is in no project, by a full path.
    let mut tp = tp_in(&f.at("elsewhere"));
    tp.args(["-C", &f.named("site")]);
    started(&mut tp, "plan", &["--vars", "vars/x.toml"], &site);
    // By a path from where tp was started, and to a directory below the
    // site: the site runs where -C says, and cargo builds the package.
    let mut tp = tp_in(&f.at(""));
    tp.args(["-C", "site/vars/hosts"]);
    started(&mut tp, "run", &["x"], &f.at("site/vars/hosts"));
    // The value joined to the flag.
    let mut tp = tp_in(&f.at("elsewhere"));
    tp.arg(format!("-C{}", f.named("site")));
    started(&mut tp, "list", &[], &site);
    // Without -C the site runs in the directory tp was started in.
    started(
        &mut tp_in(&f.at("site/src")),
        "list",
        &[],
        &f.at("site/src"),
    );
}

#[test]
fn a_first_call_shows_cargo_compiling_the_fixture_and_a_second_does_not() {
    let f = Fixture::with_site();
    let site = f.at("site");
    let arguments = ["services", "--distro", "ubuntu2404"];
    let first = started(&mut tp_in(&site), "plan", &arguments, &site);
    let second = started(&mut tp_in(&site), "plan", &arguments, &site);
    assert_eq!(first.stdout, second.stdout);

    // Cargo's own progress, as cargo wrote it, on stderr.
    let compiling = format!("Compiling {PACKAGE} v0.1.0 ({})", site.display());
    assert!(
        first.stderr.lines().any(|line| line.trim() == compiling),
        "{first:#?}"
    );
    assert!(!second.stderr.contains("Compiling"), "{second:#?}");
    for got in [&first, &second] {
        assert!(
            got.stderr
                .lines()
                .any(|line| line.trim().starts_with("Finished ")),
            "{got:#?}"
        );
        // None of what cargo prints on its stdout is shown.
        assert!(!got.stdout.contains("compiler-artifact"), "{got:#?}");
        assert!(!got.stderr.contains("compiler-artifact"), "{got:#?}");
    }
}

#[test]
fn a_site_that_builds_into_another_directory_is_started_from_there() {
    // tp starts the path cargo names, wherever cargo was told to build.
    let f = Fixture::with_site();
    f.file(
        "site/.cargo/config.toml",
        "[build]\ntarget-dir = \"../built-elsewhere\"\n",
    );
    let site = f.at("site");
    started(&mut tp_in(&site), "plan", &["x"], &site);
    assert!(f.at("built-elsewhere").is_dir());
    assert!(!f.at("site/target").exists());
}

#[test]
fn build_reports_the_executable_cargo_names() {
    let f = Fixture::with_site();
    let report = build(&request(&f.at("site/src"))).expect("the fixture builds");
    assert!(report.path.is_absolute(), "{report:?}");
    assert!(report.path.is_file(), "{report:?}");
    assert_eq!(report.path.file_name().unwrap(), BIN);

    // Started as it is, in any directory, it is the fixture.
    let out = Command::new(&report.path)
        .args(["list", "a b"])
        .current_dir(f.at(""))
        .env_remove(EXIT)
        .output()
        .expect("the binary starts");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        printed(&["list", "a b"], &f.at(""))
    );

    // Asked again, from the package's own directory, the answer is the same.
    assert_eq!(build(&request(&f.at("site"))), Ok(report.clone()));

    // The report is JSON, and reads back.
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["path"], report.path.to_str().unwrap());
    assert_eq!(serde_json::from_value::<BuildReport>(json).unwrap(), report);
}

#[test]
fn the_build_request_is_json() {
    let req = request(Path::new("/srv/site"));
    assert_eq!(req.dir, Path::new("/srv/site"));
    assert_eq!(serde_json::to_value(&req).unwrap()["dir"], "/srv/site");
    // A field the request does not have is refused, not dropped.
    assert!(
        serde_json::from_str::<BuildRequest>(r#"{"dir": "/srv/site", "no_such_field": 1}"#)
            .is_err()
    );
    assert!(serde_json::from_str::<BuildRequest>("{}").is_err());
}

#[test]
fn no_project_exits_2_with_its_line_and_its_next_step() {
    let f = Fixture::new();
    f.dir("some/where");
    let dir = f.at("some/where");
    for command in COMMANDS {
        let e = failure(|| tp_in(&dir), command, &["x", "--distro", "y"]);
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
fn a_project_with_no_site_exits_2_with_the_lines_to_add() {
    let f = Fixture::new();
    f.file("plain/Cargo.toml", &manifest(""));
    f.file("plain/src/main.rs", MAIN);
    let e = failure(|| tp_in(&f.at("plain")), "plan", &["x"]);
    assert_eq!(e.exit, 2, "{e:#?}");
    let lines = e.lines();
    assert_eq!(
        lines[0],
        format!(
            "no site in the cargo project at {}: no package there has a {TABLE} table",
            f.named("plain")
        ),
        "{e:#?}"
    );
    // The next step: the lines to add. The reason is not printed.
    assert_eq!(
        lines[1], "add the table to the manifest of the package that is the site:",
        "{e:#?}"
    );
    assert_eq!(lines[2].trim(), TABLE, "{e:#?}");
    assert!(lines[3].trim().starts_with("bin = "), "{e:#?}");
    assert_eq!(lines.len(), 4, "{e:#?}");
    assert_eq!(e.before, "", "{e:#?}");
    // Nothing was built.
    assert!(!f.at("plain/target").exists());
}

#[test]
fn several_sites_exit_2_and_the_next_step_is_dash_c() {
    let f = Fixture::new();
    f.file(
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"one\", \"two\"]\n",
    );
    for (dir, name) in [("one", "site-one"), ("two", "site-two")] {
        f.file(
            &format!("{dir}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{TABLE}\nbin = \"{name}\"\n"
            ),
        );
        f.file(&format!("{dir}/src/main.rs"), MAIN);
    }
    let e = failure(|| tp_in(&f.at("")), "run", &["x", "--local"]);
    assert_eq!(e.exit, 2, "{e:#?}");
    let lines = e.lines();
    assert!(
        lines[0].starts_with("2 sites in the cargo project at "),
        "{e:#?}"
    );
    assert_eq!(
        lines[1..],
        [
            "start in one of them, or name it with -C:".to_string(),
            format!("  -C {}", f.named("one")),
            format!("  -C {}", f.named("two")),
        ],
        "{e:#?}"
    );
    // In one of them, that one is started.
    let one = f.at("one");
    started(&mut tp_in(&one), "list", &[], &one);
}

#[test]
fn a_wrong_table_exits_2_with_the_table_as_it_should_read() {
    let f = Fixture::new();
    f.file("site/Cargo.toml", &manifest(&format!("\n{TABLE}\n")));
    f.file("site/src/main.rs", MAIN);
    let e = failure(|| tp_in(&f.at("site")), "cache", &["usage"]);
    assert_eq!(e.exit, 2, "{e:#?}");
    let manifest = f.named("site/Cargo.toml");
    assert_eq!(
        e.lines(),
        [
            format!("{manifest}: {TABLE} has no `bin`").as_str(),
            format!("make the table in {manifest} read:").as_str(),
            format!("    {TABLE}").as_str(),
            format!("    bin = \"{BIN}\"").as_str(),
        ],
        "{e:#?}"
    );
    assert!(!f.at("site/target").exists());
}

#[test]
fn a_directory_dash_c_cannot_enter_exits_2_and_names_it() {
    let f = Fixture::with_site();
    let missing = f.named("not-there");
    let e = failure(
        || {
            let mut tp = tp_in(&f.at("site"));
            tp.args(["-C", &missing]);
            tp
        },
        "plan",
        &["x"],
    );
    assert_eq!(e.exit, 2, "{e:#?}");
    assert_eq!(e.lines().len(), 1, "{e:#?}");
    assert!(e.message.starts_with(&format!("-C {missing}: ")), "{e:#?}");
    // The site tp was started in is not built in its place.
    assert!(!f.at("site/target").exists());
}

#[test]
fn a_project_cargo_cannot_read_exits_1_with_cargos_own_words() {
    let f = Fixture::new();
    f.file("broken/Cargo.toml", "[package\nname = \n");
    f.file("broken/src/main.rs", MAIN);
    let dir = f.at("broken");
    let e = failure(|| tp_in(&dir), "plan", &["x"]);
    assert_eq!(e.exit, 1, "{e:#?}");

    // What cargo says when it is asked the same by hand.
    let by_hand = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(&dir)
        .output()
        .expect("cargo starts");
    assert!(!by_hand.status.success());
    let said = String::from_utf8(by_hand.stderr).unwrap();
    assert!(!said.trim().is_empty(), "cargo says why");

    // tp's line says where, then cargo's words whole, then the next step.
    assert_eq!(
        e.message,
        format!(
            "cargo could not read the project at {}\n{}\ncorrect what cargo names; `cargo metadata --no-deps` in that directory says the same",
            dir.display(),
            said.trim_end()
        ),
        "{e:#?}"
    );
    assert_eq!(e.before, "", "{e:#?}");
}

#[test]
fn a_site_that_does_not_compile_exits_1_after_cargos_errors_and_is_not_started() {
    let f = Fixture::new();
    f.file("site/Cargo.toml", &manifest(&table()));
    f.file("site/src/main.rs", BROKEN_MAIN);
    let site = f.at("site");
    let e = failure(|| tp_in(&site), "plan", &["x", "--distro", "y"]);
    assert_eq!(e.exit, 1, "{e:#?}");

    // One line from tp, after cargo's.
    assert_eq!(
        e.message,
        format!(
            "the site in {} did not build; cargo said why on stderr",
            site.display()
        ),
        "{e:#?}"
    );
    // Cargo's errors, as cargo printed them, in both faces.
    for stderr in [&e.before, &e.json_stderr] {
        assert!(stderr.contains("error[E0308]: mismatched types"), "{e:#?}");
        assert!(stderr.contains("--> src/main.rs:2:"), "{e:#?}");
        assert!(
            stderr.contains(&format!("error: could not compile `{PACKAGE}`")),
            "{e:#?}"
        );
        // And none of the JSON cargo prints on its stdout.
        assert!(!stderr.contains("compiler-message"), "{e:#?}");
        assert!(!stderr.contains(ITS_STDERR), "{e:#?}");
    }
}

#[test]
fn no_cargo_on_path_exits_1_and_says_a_site_is_built_with_cargo() {
    let f = Fixture::with_site();
    f.dir("no-cargo-here");
    let path = f.at("no-cargo-here");
    let e = failure(
        || {
            let mut tp = tp_in(&f.at("site"));
            tp.env("PATH", &path);
            tp
        },
        "run",
        &["x", "--local"],
    );
    assert_eq!(e.exit, 1, "{e:#?}");
    let lines = e.lines();
    assert_eq!(
        lines[0], "no cargo on PATH: a site is built with cargo",
        "{e:#?}"
    );
    // The reason, which has the system's own words, then the next step.
    assert!(lines[1].contains("starting `cargo` failed: "), "{e:#?}");
    assert_eq!(
        lines[2], "install cargo, or put the directory that holds it on PATH",
        "{e:#?}"
    );
    assert_eq!(lines.len(), 3, "{e:#?}");
    assert_eq!(e.before, "", "{e:#?}");
    assert!(!f.at("site/target").exists());
}

#[test]
fn the_json_face_is_chosen_by_json_anywhere_among_the_arguments() {
    let f = Fixture::new();
    let dir = f.at("");
    for arguments in [
        &["--json", "x"][..],
        &["x", "--distro", "y", "--json", "--vars", "v.toml"],
        &["x", "--", "--json"],
    ] {
        let got = ran(tp_in(&dir).arg("plan").args(arguments));
        assert_eq!(got.code, 2, "{got:#?}");
        assert_eq!(got.stderr, "", "{got:#?}");
        let event: Event = serde_json::from_str(got.stdout.trim_end()).expect("an event");
        assert!(matches!(event, Event::Error { exit: 2, .. }), "{got:#?}");
    }
    // A word that only holds it is not the flag.
    let got = ran(tp_in(&dir).args(["plan", "x", "--json-lines", "--vars=--json"]));
    assert_eq!(got.code, 2, "{got:#?}");
    assert_eq!(got.stdout, "", "{got:#?}");
}
