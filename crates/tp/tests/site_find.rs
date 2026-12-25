//! `tp::site::find`: which package is the site of a directory, or why
//! there is none. Every case calls the function, which starts the real
//! cargo, on a layout the case writes into a temp directory; the last ones
//! start in this repo. Nothing in a layout can be fetched: the git URL of
//! its telepatch is under `.invalid`, so a cargo that reached for the
//! network would fail the case. Every call goes through [`checked`], and
//! every call on a layout through [`Layout::find`], which hold what is true
//! of all of them: the layout holds the same files after the call, an answer
//! and a failure are the same value after a trip through JSON, and a failure
//! has its one line, its reason and its next step.

use std::path::{Path, PathBuf};
use std::process::Command;

use tp::site::{FindRequest, Site, SiteError, SiteErrorKind, find};

/// Where the layouts' telepatch comes from: a host that cannot resolve.
const GIT: &str = "https://telepatch.invalid/telepatch.git";
/// The table that makes a package a site.
const TABLE: &str = "[package.metadata.telepatch]";
const MAIN: &str = "fn main() {}\n";

/// A temp directory a case writes its packages into.
struct Layout {
    _tmp: tempfile::TempDir,
    /// The directory as cargo names it: with no link in its path.
    root: PathBuf,
}

impl Layout {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let root = tmp.path().canonicalize().expect("the temporary directory");
        Layout { _tmp: tmp, root }
    }

    /// A path of the layout; "" is its root.
    fn at(&self, rel: &str) -> PathBuf {
        if rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(rel)
        }
    }

    /// The same, as a failure's text names it.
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

    /// The manifest of a package in `dir`: its `[package]` table, then
    /// `rest`, which starts with more keys of that table or with none.
    fn package(&self, dir: &str, name: &str, rest: &str) {
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{rest}"
        );
        self.file(&format!("{dir}/Cargo.toml"), &manifest);
    }

    /// A package with one binary, named after it.
    fn binary(&self, dir: &str, name: &str, rest: &str) {
        self.package(dir, name, rest);
        self.file(&format!("{dir}/src/main.rs"), MAIN);
    }

    /// A package with a library and no binary.
    fn library(&self, dir: &str, name: &str, rest: &str) {
        self.package(dir, name, rest);
        self.file(&format!("{dir}/src/lib.rs"), "");
    }

    /// The manifest of a workspace with a virtual root, whose members get
    /// telepatch from the URL that cannot resolve.
    fn virtual_root(&self, members: &[&str]) {
        let members: Vec<String> = members.iter().map(|m| format!("\"{m}\"")).collect();
        self.file(
            "Cargo.toml",
            &format!(
                "[workspace]\nresolver = \"3\"\nmembers = [{}]\n\n[workspace.dependencies]\ntelepatch = {{ git = \"{GIT}\", branch = \"main\" }}\n",
                members.join(", ")
            ),
        );
    }

    /// Every file and directory of the layout, sorted.
    fn listing(&self) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, into: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().display().to_string();
                if path.is_dir() {
                    into.push(format!("{name}/"));
                    walk(&path, root, into);
                } else {
                    let bytes = std::fs::metadata(&path).unwrap().len();
                    into.push(format!("{name} ({bytes} bytes)"));
                }
            }
        }
        let mut all = Vec::new();
        walk(&self.root, &self.root, &mut all);
        all.sort();
        all
    }

    /// `find` started in a directory of the layout. The layout holds the
    /// same files afterwards.
    fn find(&self, rel: &str) -> Result<Site, SiteError> {
        let before = self.listing();
        let result = checked(find(&FindRequest { dir: self.at(rel) }));
        assert_eq!(
            self.listing(),
            before,
            "the call left the layout changed (started in {rel:?})"
        );
        result
    }

    /// The site a call must answer: a package of the layout and its binary.
    fn site(&self, dir: &str, package: &str, bin: &str) -> Site {
        Site {
            dir: self.at(dir),
            manifest: self.at(dir).join("Cargo.toml"),
            package: package.to_string(),
            bin: bin.to_string(),
        }
    }
}

/// What is true of every answer and of every failure.
fn checked(result: Result<Site, SiteError>) -> Result<Site, SiteError> {
    match &result {
        Ok(site) => {
            let json = serde_json::to_string(site).unwrap();
            assert_eq!(&serde_json::from_str::<Site>(&json).unwrap(), site);
            assert!(site.dir.is_absolute(), "{site:?}");
            assert_eq!(site.manifest, site.dir.join("Cargo.toml"));
        }
        Err(e) => {
            let json = serde_json::to_value(e).unwrap();
            assert!(json["kind"].is_string(), "{json}");
            for field in ["text", "reason", "next"] {
                let value = json[field].as_str().unwrap_or_default();
                assert!(!value.trim().is_empty(), "no {field} in {json}");
            }
            assert_eq!(&serde_json::from_value::<SiteError>(json).unwrap(), e);
            assert!(!e.text.contains('\n'), "the text is one line: {e:?}");
            assert_eq!(e.to_string(), e.text);
        }
    }
    result
}

/// The failure of a call that must fail in this way.
fn failure(result: Result<Site, SiteError>, kind: SiteErrorKind) -> SiteError {
    match result {
        Err(e) if e.kind == kind => e,
        other => panic!("wanted {kind:?}, got {other:#?}"),
    }
}

#[test]
fn a_single_crate_is_found_from_its_root_and_from_three_levels_below() {
    // What a site's repository looks like: its own empty workspace, telepatch
    // from git, patched to a checkout beside it, and a roles library by path.
    let l = Layout::new();
    l.library("engine", "telepatch", "");
    l.library("roles", "roles", "");
    l.binary(
        "site",
        "site",
        &format!(
            "\n[workspace]\n\n[dependencies]\ntelepatch = {{ git = \"{GIT}\", branch = \"main\" }}\nroles = {{ path = \"../roles\" }}\n\n[patch.\"{GIT}\"]\ntelepatch = {{ path = \"../engine\" }}\n\n{TABLE}\nbin = \"site\"\n"
        ),
    );
    l.dir("site/vars/hosts/web");
    let want = l.site("site", "site", "site");
    assert_eq!(l.find("site"), Ok(want.clone()));
    assert_eq!(l.find("site/vars/hosts/web"), Ok(want));
}

#[test]
fn a_workspace_with_one_site_gives_it_from_its_root_its_library_and_the_site() {
    let l = Layout::new();
    l.virtual_root(&["roles", "roles-test"]);
    l.library(
        "roles",
        "roles",
        "\n[dependencies]\ntelepatch.workspace = true\n",
    );
    // The site's binary is not named after its package.
    l.package(
        "roles-test",
        "roles-test",
        &format!(
            "\n[[bin]]\nname = \"roles-site\"\npath = \"src/main.rs\"\n\n[dependencies]\ntelepatch.workspace = true\nroles = {{ path = \"../roles\" }}\n\n{TABLE}\nbin = \"roles-site\"\n"
        ),
    );
    l.file("roles-test/src/main.rs", MAIN);
    let want = l.site("roles-test", "roles-test", "roles-site");
    assert_eq!(l.find(""), Ok(want.clone()));
    assert_eq!(l.find("roles"), Ok(want.clone()));
    assert_eq!(l.find("roles-test"), Ok(want));
}

#[test]
fn a_member_without_the_table_inside_a_site_gives_the_site() {
    let l = Layout::new();
    l.binary(
        "site",
        "site",
        &format!("\n[workspace]\nmembers = [\"tools/helper\"]\n\n{TABLE}\nbin = \"site\"\n"),
    );
    l.library("site/tools/helper", "helper", "");
    assert_eq!(
        l.find("site/tools/helper"),
        Ok(l.site("site", "site", "site"))
    );
}

#[test]
fn of_a_site_inside_a_site_the_nearest_above_the_directory_is_the_answer() {
    let l = Layout::new();
    l.binary(
        "outer",
        "outer",
        &format!("\n[workspace]\nmembers = [\"inner\"]\n\n{TABLE}\nbin = \"outer\"\n"),
    );
    l.binary(
        "outer/inner",
        "inner",
        &format!("\n{TABLE}\nbin = \"inner\"\n"),
    );
    let outer = l.site("outer", "outer", "outer");
    let inner = l.site("outer/inner", "inner", "inner");
    assert_eq!(l.find("outer"), Ok(outer.clone()));
    assert_eq!(l.find("outer/src"), Ok(outer));
    assert_eq!(l.find("outer/inner"), Ok(inner.clone()));
    assert_eq!(l.find("outer/inner/src"), Ok(inner));
}

#[test]
fn two_sites_give_the_one_the_directory_is_in_and_at_the_root_name_both() {
    let l = Layout::new();
    l.virtual_root(&["one", "two"]);
    l.binary(
        "one",
        "site-one",
        &format!("\n{TABLE}\nbin = \"site-one\"\n"),
    );
    l.binary(
        "two",
        "site-two",
        &format!("\n{TABLE}\nbin = \"site-two\"\n"),
    );
    assert_eq!(l.find("one"), Ok(l.site("one", "site-one", "site-one")));
    assert_eq!(l.find("two/src"), Ok(l.site("two", "site-two", "site-two")));

    let e = failure(l.find(""), SiteErrorKind::SeveralSites);
    for (name, dir) in [("site-one", l.named("one")), ("site-two", l.named("two"))] {
        assert!(e.reason.contains(&format!("{name} in {dir}")), "{e:#?}");
        assert!(e.text.contains(name), "{e:#?}");
        assert!(e.next.contains(&format!("-C {dir}")), "{e:#?}");
    }
    assert!(e.text.contains(&l.named("")), "{e:#?}");
}

#[test]
fn with_no_table_the_package_that_looks_like_a_site_is_named_with_its_lines() {
    let l = Layout::new();
    l.virtual_root(&["lib", "tool", "site"]);
    // Depends on telepatch and has no binary.
    l.library(
        "lib",
        "some-lib",
        "\n[dependencies]\ntelepatch.workspace = true\n",
    );
    // Has a binary, and telepatch only for its tests.
    l.binary(
        "tool",
        "some-tool",
        "\n[dev-dependencies]\ntelepatch.workspace = true\n",
    );
    // Depends on telepatch and has one binary.
    l.package(
        "site",
        "some-site",
        "\n[[bin]]\nname = \"its-binary\"\npath = \"src/main.rs\"\n\n[dependencies]\ntelepatch.workspace = true\n",
    );
    l.file("site/src/main.rs", MAIN);

    for start in ["", "site", "lib"] {
        let e = failure(l.find(start), SiteErrorKind::NotASite);
        assert!(e.text.contains(&l.named("")), "{e:#?}");
        assert!(e.text.contains(TABLE), "{e:#?}");
        assert!(
            e.reason
                .contains(&format!("some-site in {}", l.named("site"))),
            "{e:#?}"
        );
        for other in ["some-lib", "some-tool"] {
            assert!(!e.reason.contains(other), "{other} is named: {e:#?}");
            assert!(!e.next.contains(other), "{other} is named: {e:#?}");
        }
        // The lines to add, with the one binary filled in.
        assert!(e.next.contains(&l.named("site/Cargo.toml")), "{e:#?}");
        let lines: Vec<&str> = e.next.lines().map(str::trim).collect();
        let table = lines.iter().position(|l| *l == TABLE).expect("the table");
        assert_eq!(lines[table + 1], "bin = \"its-binary\"", "{e:#?}");
    }
}

#[test]
fn with_no_table_a_package_with_two_binaries_gets_them_listed_and_none_filled_in() {
    let l = Layout::new();
    l.package(
        "site",
        "site",
        &format!("\n[workspace]\n\n[dependencies]\ntelepatch = {{ git = \"{GIT}\", branch = \"main\" }}\n"),
    );
    l.file("site/src/bin/first.rs", MAIN);
    l.file("site/src/bin/second.rs", MAIN);

    let e = failure(l.find("site"), SiteErrorKind::NotASite);
    assert!(
        e.reason.contains(&format!("site in {}", l.named("site"))),
        "{e:#?}"
    );
    assert!(e.next.contains(&l.named("site/Cargo.toml")), "{e:#?}");
    assert!(e.next.contains(TABLE), "{e:#?}");
    assert!(e.next.contains("first, second"), "{e:#?}");
    for bin in ["first", "second"] {
        assert!(!e.next.contains(&format!("bin = \"{bin}\"")), "{e:#?}");
    }
}

#[test]
fn with_no_table_and_no_package_that_looks_like_a_site_the_lines_are_still_given() {
    let l = Layout::new();
    l.binary("plain", "plain", "\n[workspace]\n");
    let e = failure(l.find("plain"), SiteErrorKind::NotASite);
    assert!(!e.reason.contains("plain in"), "{e:#?}");
    assert!(e.next.contains(TABLE), "{e:#?}");
    assert!(e.next.contains("bin = "), "{e:#?}");
}

/// A package with the binaries `faulty` and `second`, whose manifest ends
/// with `table`; the failure of a call started in it.
fn wrong_table(table: &str) -> (Layout, SiteError) {
    let l = Layout::new();
    l.binary("faulty", "faulty", &format!("\n[workspace]\n\n{table}\n"));
    l.file("faulty/src/bin/second.rs", MAIN);
    let e = failure(l.find("faulty"), SiteErrorKind::WrongTable);
    assert!(e.text.contains(&l.named("faulty/Cargo.toml")), "{e:#?}");
    (l, e)
}

#[test]
fn a_table_with_no_bin_is_wrong() {
    let (_l, e) = wrong_table(TABLE);
    assert!(e.text.contains("no `bin`"), "{e:#?}");
    assert!(e.reason.contains("faulty, second"), "{e:#?}");
}

#[test]
fn a_table_with_no_bin_is_wrong_also_when_the_package_has_one_binary() {
    let l = Layout::new();
    l.binary("single", "single", &format!("\n[workspace]\n\n{TABLE}\n"));
    let e = failure(l.find("single"), SiteErrorKind::WrongTable);
    assert!(e.text.contains("no `bin`"), "{e:#?}");
    // The next step has the line that is missing.
    assert!(e.next.contains("bin = \"single\""), "{e:#?}");
}

#[test]
fn a_bin_that_is_not_a_string_is_wrong() {
    let (_l, e) = wrong_table(&format!("{TABLE}\nbin = 3"));
    assert!(e.text.contains("not a string"), "{e:#?}");
    assert!(e.text.contains('3'), "{e:#?}");
}

#[test]
fn a_key_that_is_not_known_is_wrong_and_named() {
    let (_l, e) = wrong_table(&format!("{TABLE}\nbin = \"faulty\"\ntarget = \"x\""));
    assert!(e.text.contains("`target`"), "{e:#?}");
    // A misspelt key is named, and not reported as a table with no bin.
    let (_l, e) = wrong_table(&format!("{TABLE}\nbinn = \"faulty\""));
    assert!(e.text.contains("`binn`"), "{e:#?}");
}

#[test]
fn a_bin_that_is_no_binary_of_the_package_is_wrong_and_its_binaries_are_named() {
    let (_l, e) = wrong_table(&format!("{TABLE}\nbin = \"third\""));
    assert!(e.text.contains("`third`"), "{e:#?}");
    assert!(e.reason.contains("faulty, second"), "{e:#?}");
}

#[test]
fn a_value_that_is_not_a_table_is_wrong() {
    let (_l, e) = wrong_table("[package.metadata]\ntelepatch = true");
    assert!(e.text.contains("not a table"), "{e:#?}");
}

#[test]
fn default_run_is_not_read() {
    let l = Layout::new();
    l.binary(
        "site",
        "site",
        &format!("default-run = \"site\"\n\n[workspace]\n\n{TABLE}\nbin = \"chosen\"\n"),
    );
    l.file("site/src/bin/chosen.rs", MAIN);
    assert_eq!(l.find("site"), Ok(l.site("site", "site", "chosen")));
}

#[test]
fn a_directory_with_no_manifest_at_or_above_it_is_no_project() {
    let l = Layout::new();
    l.dir("some/where");
    let e = failure(l.find("some/where"), SiteErrorKind::NoProject);
    assert!(e.text.contains(&l.named("some/where")), "{e:#?}");
    assert!(e.reason.contains("Cargo.toml"), "{e:#?}");
}

#[test]
fn a_directory_that_is_not_there_is_no_project() {
    let l = Layout::new();
    l.binary(
        "site",
        "site",
        &format!("\n[workspace]\n\n{TABLE}\nbin = \"site\"\n"),
    );
    let e = failure(l.find("site/not-there"), SiteErrorKind::NoProject);
    assert!(e.text.contains(&l.named("site/not-there")), "{e:#?}");
    // A file is not a directory to start in either.
    let e = failure(l.find("site/Cargo.toml"), SiteErrorKind::NoProject);
    assert!(e.text.contains(&l.named("site/Cargo.toml")), "{e:#?}");
}

#[test]
fn a_manifest_that_does_not_parse_fails_with_cargos_own_words_whole() {
    let l = Layout::new();
    l.file("broken/Cargo.toml", "[package\nname = \n");
    l.file("broken/src/main.rs", MAIN);
    let e = failure(l.find("broken"), SiteErrorKind::CargoFailed);
    assert!(e.text.contains(&l.named("broken")), "{e:#?}");

    // What cargo says when it is asked the same by hand.
    let by_hand = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(l.at("broken"))
        .output()
        .expect("cargo starts");
    assert!(!by_hand.status.success());
    let said = String::from_utf8(by_hand.stderr).unwrap();
    assert!(!said.trim().is_empty(), "cargo says why");
    assert_eq!(e.reason, said.trim_end());
}

/// This repo's root.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repo's root")
}

#[test]
fn this_repos_fixture_site_is_found_from_its_crate_and_from_the_root() {
    let root = repo_root();
    let dir = root.join("crates/telepatch-live");
    // The package has two binaries, and its table names one.
    let want = Site {
        dir: dir.clone(),
        manifest: dir.join("Cargo.toml"),
        package: "telepatch-live".to_string(),
        bin: "live-site".to_string(),
    };
    for start in [
        dir.clone(),
        dir.join("src/bin"),
        root.clone(),
        root.join("crates/tp"),
    ] {
        let found = checked(find(&FindRequest { dir: start.clone() }));
        assert_eq!(found, Ok(want.clone()), "started in {}", start.display());
    }
    // A directory that is not written from the root: cargo starts a test in
    // its package's directory, which is in no site, so the answer is the
    // repo's one site.
    for start in [".", "../tp/src", "../telepatch-live/src"] {
        let found = checked(find(&FindRequest { dir: start.into() }));
        assert_eq!(found, Ok(want.clone()), "started in {start}");
    }
}

#[test]
fn the_request_and_the_site_are_json() {
    let req: FindRequest = serde_json::from_str(r#"{"dir": "/srv/site"}"#).unwrap();
    assert_eq!(
        req,
        FindRequest {
            dir: "/srv/site".into()
        }
    );
    assert_eq!(
        serde_json::to_value(&req).unwrap(),
        serde_json::json!({"dir": "/srv/site"})
    );
    // A field the request does not have is refused, not dropped.
    assert!(serde_json::from_str::<FindRequest>(r#"{"dir": "/srv/site", "bin": "x"}"#).is_err());
    assert!(serde_json::from_str::<FindRequest>("{}").is_err());

    let site = Site {
        dir: "/srv/site".into(),
        manifest: "/srv/site/Cargo.toml".into(),
        package: "site".to_string(),
        bin: "its-binary".to_string(),
    };
    let json = serde_json::json!({
        "dir": "/srv/site",
        "manifest": "/srv/site/Cargo.toml",
        "package": "site",
        "bin": "its-binary",
    });
    assert_eq!(serde_json::to_value(&site).unwrap(), json);
    assert_eq!(serde_json::from_value::<Site>(json).unwrap(), site);
}

#[test]
fn a_failure_is_json_with_its_kind_its_line_its_reason_and_its_next_step() {
    let l = Layout::new();
    l.dir("empty");
    let e = failure(l.find("empty"), SiteErrorKind::NoProject);
    let json = serde_json::to_value(&e).unwrap();
    let mut fields: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort();
    assert_eq!(fields, ["kind", "next", "reason", "text"]);
    assert_eq!(json["kind"], "no_project");
    assert_eq!(json["text"], e.text.as_str());
    assert_eq!(json["reason"], e.reason.as_str());
    assert_eq!(json["next"], e.next.as_str());
}
