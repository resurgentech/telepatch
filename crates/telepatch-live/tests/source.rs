//! What no source file of this crate may hold. A case gets its container
//! from its context and its `docker` from the run's Docker, so none starts
//! `docker` itself, reads a Docker variable set by hand, or takes a lock
//! against another case. The runner is built on one machine and started on
//! another, so no path of the build machine is compiled into it. A case
//! leaves the runner's environment as it found it, so nothing under `src`
//! sets or removes a variable of the process: what a child needs goes on
//! that child's command. Each word below is built from pieces, so this file
//! does not hold it.

use std::path::{Path, PathBuf};

/// Every `.rs` file under `dir`.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `file:line` for every line of a `.rs` file under `<crate>/<sub>` that
/// holds `word`.
fn lines_with(sub: &str, word: &str) -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join(sub), &mut files);
    assert!(!files.is_empty(), "no source file under {sub}");
    let mut hits = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        for (i, line) in text.lines().enumerate() {
            if line.contains(word) {
                let shown = f.strip_prefix(root).unwrap().display();
                hits.push(format!("{shown}:{}", i + 1));
            }
        }
    }
    hits
}

#[test]
fn no_file_starts_docker_itself_names_a_docker_variable_set_by_hand_or_takes_the_old_lock() {
    let docker = ["Command::new(", "\"docker\"", ")"].concat();
    let variable = ["TP_DOCKER", "_VM"].concat();
    let lock = ["SER", "IAL"].concat();
    for word in [docker, variable, lock] {
        for sub in ["src", "tests"] {
            let hits = lines_with(sub, &word);
            assert!(hits.is_empty(), "{word} is in {hits:?}");
        }
    }
}

#[test]
fn nothing_in_the_runner_sets_or_removes_a_variable_of_its_own_process() {
    for word in [["set", "_var"].concat(), ["remove", "_var"].concat()] {
        let hits = lines_with("src", &word);
        assert!(hits.is_empty(), "{word} is in {hits:?}");
    }
}

#[test]
fn no_path_of_the_build_machine_is_compiled_into_the_runner() {
    let word = ["CARGO", "MANIFEST", "DIR"].join("_");
    let hits = lines_with("src", &word);
    assert!(hits.is_empty(), "{word} is in {hits:?}");
}
