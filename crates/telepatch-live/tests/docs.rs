//! The README, the design note and the justfile name the live runner: the
//! binary, the one recipe that starts it, and how its cases are named.

use std::path::Path;

fn tracked(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn the_note_names_the_runner_the_recipe_and_how_the_cases_are_named() {
    let note = tracked("docs/execution-model.html");
    let from = note.find(r#"id="harness""#).unwrap();
    let harness = &note[from..];
    let harness = &harness[..harness.find("</section>").unwrap()];
    for want in [
        "<h3>The live runner</h3>",
        "<code>crates/telepatch-live</code>",
        "<code>live</code>",
        "<code>just test-live [name]</code>",
        "<code>docker_&lt;name&gt;</code>",
        "<code>live --list</code>",
        "<code>tests/cases.txt</code>",
        "<code>tmp/live/live docker_</code>",
        "<code>&lt;case dir&gt;/os-release/&lt;distro&gt;</code>",
        "<code>docker_openbao_v1_and_v2_from_a_dev_server</code>",
        "<code>bao</code>",
        "<code>--read-openbao</code>",
    ] {
        assert!(harness.contains(want), "the note lacks {want:?}");
    }
    for old in ["os", "openbao"] {
        let gone = format!("test-live-{old}");
        assert!(!note.contains(&gone), "the note still names {gone}");
    }
}

#[test]
fn the_notes_openbao_entry_names_the_case_that_is_its_live_proof() {
    let note = tracked("docs/execution-model.html");
    let from = note.find(r#"id="d-openbao-crate""#).unwrap();
    let entry = &note[from..];
    let entry = &entry[..entry.find("</section>").unwrap()];
    let want = "<code>docker_openbao_v1_and_v2_from_a_dev_server</code>";
    assert!(entry.contains(want), "the entry lacks {want:?}");
    let old = ["One live", " test"].concat();
    assert!(!entry.contains(&old), "the entry still says {old:?}");
}

#[test]
fn the_readme_names_the_runner_the_recipe_and_how_the_cases_are_named() {
    let readme = tracked("README.md");
    for want in [
        "just test-live",
        "`live`",
        "crates/telepatch-live",
        "`docker_`",
        "tests/docker-provider",
    ] {
        assert!(readme.contains(want), "the README lacks {want:?}");
    }
    for old in ["os", "pkg", "ssh"] {
        let gone = format!("test-live-{old}");
        assert!(!readme.contains(&gone), "the README still names {gone}");
    }
}

#[test]
fn the_justfile_has_one_recipe_for_the_runner_and_live_bin_copies_it() {
    let justfile = tracked("justfile");
    let recipes: Vec<&str> = justfile
        .lines()
        .filter(|l| l.starts_with("test-live"))
        .collect();
    assert_eq!(
        recipes,
        ["test-live *name:"],
        "the recipes that start with test-live"
    );
    for want in [
        "    cargo build -q -p telepatch-live --bin live\n    target/debug/live \"$@\"\n",
        "-p telepatch-live --bin live",
        "for f in harness-proof examples/proof-site live; do",
    ] {
        assert!(justfile.contains(want), "the justfile lacks {want:?}");
    }
    for old in [
        ["-p telepatch --test", " live"].concat(),
        ["-p telepatch-openbao --test", " live"].concat(),
        ["test-live", "-openbao"].concat(),
    ] {
        assert!(!justfile.contains(&old), "the justfile still has {old}");
    }
}
