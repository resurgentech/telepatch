//! What the justfile holds for the os-release fixtures and for the bash
//! harness under `scripts/harness/`, which stays for the repos that call it.
//! No recipe of this repo calls that harness's Docker guard: a Docker
//! workload here gets its daemon from the Docker provider. The guard's words
//! are built from pieces below, so this file does not hold them.

mod support;

use std::process::Command;

use support::{recipe, repo, tracked};
use telepatch::facts::os::FIXTURES;

/// The four words of the guard that no tracked file outside the bash harness
/// holds: its file, its target list, its variable and its daemon label.
fn the_guards_words() -> [String; 4] {
    [
        ["docker", "-guard"].concat(),
        ["guard", ".targets"].concat(),
        ["TP_DOCKER", "_VM"].concat(),
        ["tp-docker", "-vm"].concat(),
    ]
}

#[test]
fn os_fixtures_is_one_start_of_the_os_case_with_the_fixtures_directory_named() {
    // a build and one start: no docker call, no loop and no guard
    assert_eq!(
        recipe("os-fixtures"),
        [
            "cargo build -q -p telepatch-live --bin live",
            "TP_OS_FIXTURES=crates/telepatch/tests/fixtures/os-release target/debug/live docker_os_",
        ]
    );
    // the directory it names, from the root where just starts a recipe, is
    // the one the engine's fixtures are compiled from
    let dir = repo().join("crates/telepatch/tests/fixtures/os-release");
    for (name, text) in FIXTURES {
        let file = dir.join(name);
        let on_disk =
            std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        assert_eq!(on_disk, *text, "{name}");
    }
}

#[test]
fn harness_selftest_is_the_bash_harnesss_own_self_test_and_has_no_target_list() {
    assert_eq!(recipe("harness-selftest"), ["bash {{harness}}/selftest.sh"]);
    let justfile = tracked("justfile");
    assert!(
        justfile.contains("\nharness := \"scripts/harness\"\n"),
        "the justfile's harness is not scripts/harness"
    );
    // that script runs each harness script's own --self-test, the guard's
    // among them
    let selftest = tracked("scripts/harness/selftest.sh");
    let guard = format!("lib/{}.sh", the_guards_words()[0]);
    let scripts = selftest
        .lines()
        .find(|l| l.starts_with("for s in "))
        .expect("the loop over the harness's scripts");
    assert!(scripts.split_whitespace().any(|w| w == guard), "{scripts}");
    assert!(
        selftest.contains(r#"bash "$HERE/$s" --self-test"#),
        "selftest.sh does not start each script's --self-test"
    );
    // with no target list: the file is gone, and nothing names one
    let list = repo().join(format!("scripts/{}", the_guards_words()[1]));
    assert!(!list.exists(), "{} is still there", list.display());
    let variable = ["TP_GUARD", "_TARGETS"].concat();
    for (file, text) in [("justfile", &justfile), ("selftest.sh", &selftest)] {
        assert!(!text.contains(&variable), "{file} names {variable}");
    }
}

#[test]
fn the_justfiles_header_says_what_is_left_of_the_bash_harness() {
    let justfile = tracked("justfile");
    let header: Vec<&str> = justfile
        .lines()
        .take_while(|l| l.starts_with('#'))
        .collect();
    let header = header.join("\n");
    for want in ["scripts/harness/", "harness-selftest", "compare-proof"] {
        assert!(
            header.contains(want),
            "the header lacks {want:?}:\n{header}"
        );
    }
    for old in ["guard", "oracle", "TP_MACHINES", "exports"] {
        assert!(
            !header.contains(old),
            "the header still says {old:?}:\n{header}"
        );
    }
    // and it carries no step id: a T and a number
    let ids: Vec<&str> = header
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() > 1 && w.starts_with('T') && w[1..].chars().all(|c| c.is_ascii_digit()))
        .collect();
    assert!(ids.is_empty(), "{ids:?}");
    // the two settings the justfile exported for the guard's target list are
    // gone with it: the bash harness's self-test sets what its scripts read
    for old in ["TP_SITE_DIR", "TP_BUILD_DIR"] {
        assert!(!justfile.contains(old), "the justfile still names {old}");
    }
}

#[test]
fn outside_the_bash_harness_no_tracked_file_holds_a_word_of_the_docker_guard() {
    let root = repo();
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z"])
        .output()
        .expect("git ls-files");
    assert!(out.status.success(), "git ls-files: {out:?}");
    let files: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    assert!(
        files.iter().any(|f| f == "justfile"),
        "no justfile in {} files",
        files.len()
    );
    let mut hits = Vec::new();
    for file in files.iter().filter(|f| !f.starts_with("scripts/harness/")) {
        // a file that is removed and not yet staged is not there to read
        let Ok(bytes) = std::fs::read(root.join(file)) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for (i, line) in text.lines().enumerate() {
            for word in the_guards_words() {
                if line.contains(&word) {
                    hits.push(format!("{file}:{}: {word}", i + 1));
                }
            }
        }
    }
    assert!(hits.is_empty(), "{hits:#?}");
}
