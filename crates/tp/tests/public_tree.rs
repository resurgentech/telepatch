//! The public tree carries no workstation path and no private word (T192).
//!
//! Over every tracked file (`git ls-files -z` at the repo root): no file may
//! hold a workstation path (a home directory's `repos`, in its `~`, `$HOME`
//! or `/home/<user>` form), and none may hold any word of
//! `TP_PRIVATE_WORDS` (space-separated, case-insensitive, from the
//! environment; just fills it from the gitignored `.env`). With that unset
//! the test checks the paths only and says so. No file is excepted: the
//! patterns below are built from pieces so this file does not match itself.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn tracked_files(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
        .expect("git ls-files");
    assert!(out.status.success(), "git ls-files: {out:?}");
    out.stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Every `(line number, line)` of `text` that holds a workstation path.
fn workstation_paths(text: &str) -> Vec<(usize, String)> {
    let repos = ["/", "repos"].concat();
    let tilde = ["~", &repos].concat();
    let home = ["$", "HOME", &repos].concat();
    let home_braced = ["${", "HOME}", &repos].concat();
    let home_dir = ["/", "home/"].concat();
    let mut hits = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut hit = line.contains(&tilde) || line.contains(&home) || line.contains(&home_braced);
        // a home dir: one path segment between it and repos
        let mut rest = line;
        while !hit {
            let Some(at) = rest.find(&home_dir) else {
                break;
            };
            let after = &rest[at + home_dir.len()..];
            let seg_end = after.find('/').unwrap_or(after.len());
            let seg = &after[..seg_end];
            if !seg.is_empty()
                && !seg.contains(char::is_whitespace)
                && after[seg_end..].starts_with(&repos)
            {
                hit = true;
            }
            rest = &rest[at + home_dir.len()..];
        }
        if hit {
            hits.push((i + 1, line.to_string()));
        }
    }
    hits
}

#[test]
fn the_path_check_sees_each_form() {
    let r = ["/", "repos"].concat();
    for line in [
        format!("cd ~{r}/x"),
        format!("$HOME{r}/x"),
        format!("${{HOME}}{r}/x"),
        format!("/home/someone{r}/x"),
    ] {
        assert_eq!(workstation_paths(&line).len(), 1, "{line}");
    }
    for line in ["/home/someone/src", "/srv/repos", "a/home/ x/repos"] {
        assert!(workstation_paths(line).is_empty(), "{line}");
    }
}

#[test]
fn no_tracked_file_holds_a_workstation_path_or_a_private_word() {
    let root = repo_root();
    let words: Vec<String> = std::env::var("TP_PRIVATE_WORDS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() {
        println!("public_tree: TP_PRIVATE_WORDS is not set: checked workstation paths only");
    } else {
        println!(
            "public_tree: checked workstation paths and {} private words",
            words.len()
        );
    }
    let mut bad = Vec::new();
    for f in tracked_files(&root) {
        let Ok(bytes) = std::fs::read(root.join(&f)) else {
            continue; // a tracked file deleted in the work tree
        };
        let text = String::from_utf8_lossy(&bytes);
        for (n, line) in workstation_paths(&text) {
            bad.push(format!("{f}:{n}: workstation path: {}", line.trim()));
        }
        for (i, line) in text.lines().enumerate() {
            let low = line.to_lowercase();
            for w in &words {
                if low.contains(w.as_str()) {
                    bad.push(format!(
                        "{f}:{}: private word #{}",
                        i + 1,
                        words.iter().position(|x| x == w).unwrap() + 1
                    ));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} hits in tracked files:\n{}",
        bad.len(),
        bad.join("\n")
    );
}
