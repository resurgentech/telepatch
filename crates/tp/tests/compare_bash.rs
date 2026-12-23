//! The Rust comparison and the shell one give the same answers on real
//! captures. Each directory under `tests/fixtures/captures/` is a pair saved
//! from a container run of the dev_base playbook: `ansible.state`,
//! `telepatch.state`, `distro` (the machines' distro id), `differences.txt`
//! (the written-down differences in the shell comparison's text form),
//! `differences.json` (the same, written by hand in the JSON form) and
//! `expected/`: what the shell comparison produced on it (`exit`, `applied`,
//! `ansible.intended.state`, and `diff.lines`, the lines that differ).
//!
//! The test of the shell comparison goes when the shell comparison goes.
//!
//! `compare_proof` (ignored; `just compare-proof` runs it) does the same on
//! every pair saved under a directory given to it, the shell comparison's
//! answer being the one wanted.

mod support;

use std::path::{Path, PathBuf};

use support::{Outcome, assert_equal, bash, expected, rust, translate, try_rust, unequal};

/// Every fixture directory, by name.
fn cases() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/captures");
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .map(|e| e.expect("a directory entry").path())
        .filter(|p| p.is_dir())
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no fixture under {}", root.display());
    cases
}

fn name(case: &Path) -> String {
    case.file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned()
}

fn distro(case: &Path) -> String {
    std::fs::read_to_string(case.join("distro"))
        .expect("distro")
        .trim()
        .to_string()
}

#[test]
fn the_fixtures_cover_each_answer() {
    let answers: Vec<(String, Outcome)> = cases().iter().map(|c| (name(c), expected(c))).collect();
    let fits_and_applies = |o: &Outcome| o.exit == 0 && o.applied > 0;
    assert!(
        answers.iter().any(|(_, o)| fits_and_applies(o)),
        "{answers:?}"
    );
    assert!(answers.iter().any(|(_, o)| o.exit == 1), "{answers:?}");
}

#[test]
fn rust_gives_the_saved_answer_on_each_capture() {
    for case in cases() {
        let got = rust(
            &case,
            Some(&case.join("differences.json")),
            Some(&distro(&case)),
        );
        assert_equal(&name(&case), &expected(&case), &got);
    }
}

#[test]
fn bash_gives_the_saved_answer_on_each_capture() {
    for case in cases() {
        let got = bash(
            &case,
            Some(&case.join("differences.txt")),
            Some(&distro(&case)),
        );
        assert_equal(&name(&case), &expected(&case), &got);
    }
}

#[test]
fn the_translated_differences_give_the_hand_written_answer() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    for case in cases() {
        let text = std::fs::read_to_string(case.join("differences.txt")).expect("differences.txt");
        let translated = translate(&text).unwrap_or_else(|e| panic!("{}: {e}", name(&case)));
        assert!(
            translated.iter().all(|d| !d.why.trim().is_empty()),
            "{translated:?}"
        );
        let json = tmp.path().join(format!("{}.json", name(&case)));
        std::fs::write(
            &json,
            serde_json::to_string_pretty(&translated).expect("JSON"),
        )
        .expect("write");
        let hand = rust(
            &case,
            Some(&case.join("differences.json")),
            Some(&distro(&case)),
        );
        let got = rust(&case, Some(&json), Some(&distro(&case)));
        assert_equal(&name(&case), &hand, &got);
        assert_equal(&name(&case), &expected(&case), &got);
    }
}

#[test]
fn the_translator_takes_why_from_the_comment_block_above() {
    let text = "# telepatch also\n# installs awk\n\n+packages|awk amd64\n[rockylinux9]-packages|curl amd64\n# a second\n-pip|x\n";
    let d = translate(text).expect("translates");
    assert_eq!(d.len(), 3, "{d:?}");
    assert_eq!(d[0].why, "telepatch also installs awk");
    assert_eq!(d[0].distros, None);
    assert_eq!(d[0].adds[0].to_string(), "packages|awk amd64");
    assert_eq!(d[1].why, "telepatch also installs awk");
    assert_eq!(d[1].distros, Some(vec!["rockylinux9".to_string()]));
    assert_eq!(d[1].lacks[0].to_string(), "packages|curl amd64");
    assert_eq!(d[2].why, "a second");
    assert_eq!(
        translate("+packages|x\n").expect("translates")[0].why,
        support::NO_COMMENT
    );
    for bad in [
        "[rockylinux9+packages|x\n",
        "[]+packages|x\n",
        "[Rocky-9]+p|x\n",
        "packages|x\n",
        "+packages\n",
    ] {
        assert!(translate(bad).is_err(), "{bad:?}");
    }
}

// The proof on saved captures.

/// A capture directory's case name and distro: the name is
/// `<case>-<distro>`, the distro being `[a-z0-9]+`; a name with no such
/// suffix is the case whole, with no distro.
fn case_and_distro(name: &str) -> (String, Option<String>) {
    match name.rsplit_once('-') {
        Some((case, distro))
            if !case.is_empty()
                && !distro.is_empty()
                && distro
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) =>
        {
            (case.to_string(), Some(distro.to_string()))
        }
        _ => (name.to_string(), None),
    }
}

/// The differences text of `case`: `<case>.txt` in the first of `dirs` that
/// has one.
fn differences_text(case: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|d| d.join(format!("{case}.txt")))
        .find(|f| f.is_file())
}

/// Every directory under `captures` that holds both state files, by name.
/// None is an error, one line naming `captures`.
fn pairs(captures: &Path) -> Result<Vec<PathBuf>, String> {
    let none = || {
        format!(
            "no capture pair (ansible.state and telepatch.state) under {}",
            captures.display()
        )
    };
    let entries = std::fs::read_dir(captures).map_err(|e| format!("{}: {e}", none()))?;
    let mut pairs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir() && p.join("ansible.state").is_file() && p.join("telepatch.state").is_file()
        })
        .collect();
    pairs.sort();
    if pairs.is_empty() {
        return Err(none());
    }
    Ok(pairs)
}

/// One pair compared both ways: the line to print, and whether the two
/// answers are equal. The shell comparison's answer is the one wanted. The
/// translated differences file goes under `out` as `<case>.json`.
fn prove(pair: &Path, dirs: &[PathBuf], out: &Path) -> (String, bool) {
    let (case, distro) = case_and_distro(&name(pair));
    let text = differences_text(&case, dirs);
    let with = text.as_ref().map_or_else(
        || "no differences file".to_string(),
        |t| t.display().to_string(),
    );
    let line = |equal: bool, what: &str| {
        let what = what.trim_end().replace('\n', "; ");
        let mark = if equal { "equal  " } else { "DIFFERS" };
        (format!("{mark} {}: {what} ({with})", name(pair)), equal)
    };
    let json = match &text {
        None => None,
        Some(t) => {
            let translated = std::fs::read_to_string(t)
                .map_err(|e| e.to_string())
                .and_then(|s| translate(&s));
            let translated = match translated {
                Ok(d) => d,
                Err(e) => return line(false, &format!("{}: not translated: {e}", t.display())),
            };
            let j = out.join(format!("{case}.json"));
            let body = serde_json::to_string_pretty(&translated).expect("JSON");
            if let Err(e) = std::fs::write(&j, body) {
                return line(false, &format!("{}: {e}", j.display()));
            }
            Some(j)
        }
    };
    let want = bash(pair, text.as_deref(), distro.as_deref());
    let got = match try_rust(pair, json.as_deref(), distro.as_deref()) {
        Ok(o) => o,
        Err(e) => return line(false, &format!("the Rust comparison failed: {e}")),
    };
    let why = unequal(&want, &got);
    if why.is_empty() {
        line(
            true,
            &format!(
                "exit {}, {} applied, {} changed lines",
                want.exit,
                want.applied,
                want.diff_lines.len()
            ),
        )
    } else {
        line(false, &why)
    }
}

/// Every pair under `captures` compared both ways.
fn sweep(captures: &Path, dirs: &[PathBuf], out: &Path) -> Result<Vec<(String, bool)>, String> {
    Ok(pairs(captures)?
        .iter()
        .map(|p| prove(p, dirs, out))
        .collect())
}

#[test]
fn the_case_is_the_directory_name_without_its_distro() {
    let split = |n: &str| {
        let (c, d) = case_and_distro(n);
        (c, d.as_deref().map(str::to_string))
    };
    let some = |c: &str, d: &str| (c.to_string(), Some(d.to_string()));
    assert_eq!(split("dev_base-ubuntu2404"), some("dev_base", "ubuntu2404"));
    assert_eq!(
        split("site_reboot_fix-ubuntu2404"),
        some("site_reboot_fix", "ubuntu2404")
    );
    assert_eq!(split("a-b-rockylinux10"), some("a-b", "rockylinux10"));
    assert_eq!(split("almalinux9"), ("almalinux9".to_string(), None));
    assert_eq!(split("dev_base-"), ("dev_base-".to_string(), None));
    assert_eq!(
        split("dev_base-Rocky_9"),
        ("dev_base-Rocky_9".to_string(), None)
    );
}

#[test]
fn the_differences_text_is_in_the_first_directory_that_has_one() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let dirs: Vec<PathBuf> = ["a", "b", "c"].iter().map(|d| tmp.path().join(d)).collect();
    for d in &dirs {
        std::fs::create_dir(d).expect("mkdir");
    }
    std::fs::write(dirs[1].join("dev_base.txt"), "").expect("write");
    std::fs::write(dirs[2].join("dev_base.txt"), "").expect("write");
    std::fs::write(dirs[2].join("cuda.txt"), "").expect("write");
    std::fs::create_dir(dirs[0].join("root_user.txt")).expect("mkdir");
    assert_eq!(
        differences_text("dev_base", &dirs),
        Some(dirs[1].join("dev_base.txt"))
    );
    assert_eq!(
        differences_text("cuda", &dirs),
        Some(dirs[2].join("cuda.txt"))
    );
    assert_eq!(differences_text("root_user", &dirs), None);
    assert_eq!(differences_text("site_cuda", &dirs), None);
    assert_eq!(differences_text("dev_base", &[]), None);
}

#[test]
fn the_pairs_are_the_directories_holding_both_state_files() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let put = |dir: &str, files: &[&str]| {
        let d = tmp.path().join(dir);
        std::fs::create_dir_all(&d).expect("mkdir");
        for f in files {
            std::fs::write(d.join(f), "== packages ==\n").expect("write");
        }
    };
    put("b-ubuntu2404", &["ansible.state", "telepatch.state"]);
    put(
        "a-debian13",
        &["ansible.state", "telepatch.state", "distro"],
    );
    put("c-debian13", &["ansible.state"]);
    put("d-debian13", &["telepatch.state"]);
    put("e-debian13", &[]);
    std::fs::write(tmp.path().join("ansible.state"), "").expect("write");
    let got = pairs(tmp.path()).expect("two pairs");
    assert_eq!(
        got,
        vec![
            tmp.path().join("a-debian13"),
            tmp.path().join("b-ubuntu2404")
        ]
    );
}

#[test]
fn a_directory_with_no_pair_is_refused_in_one_line_naming_it() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let one_side = tmp.path().join("one-side");
    std::fs::create_dir_all(one_side.join("dev_base-debian13")).expect("mkdir");
    std::fs::write(one_side.join("dev_base-debian13/ansible.state"), "").expect("write");
    let empty = tmp.path().join("empty");
    std::fs::create_dir(&empty).expect("mkdir");
    for dir in [one_side, empty, tmp.path().join("missing")] {
        let e = pairs(&dir).expect_err("no pair is refused");
        assert!(e.contains(&dir.display().to_string()), "{e}");
        assert!(!e.contains('\n'), "{e:?}");
        let swept = sweep(&dir, &[], tmp.path()).expect_err("never passes on nothing");
        assert_eq!(swept, e);
    }
}

#[test]
fn the_sweep_finds_both_comparisons_equal_on_each_fixture() {
    let captures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/captures");
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let (first, out) = (tmp.path().join("first"), tmp.path().join("out"));
    std::fs::create_dir(&first).expect("mkdir");
    std::fs::create_dir(&out).expect("mkdir");
    // every fixture is a dev_base pair with the same differences text
    let text = std::fs::read(cases()[0].join("differences.txt")).expect("differences.txt");
    std::fs::write(first.join("dev_base.txt"), text).expect("write");
    let swept = sweep(&captures, &[tmp.path().join("none"), first], &out).expect("pairs");
    assert_eq!(swept.len(), cases().len(), "{swept:?}");
    for (line, equal) in &swept {
        assert!(equal, "{line}");
        assert!(!line.contains('\n'), "{line:?}");
        assert!(line.contains("dev_base-"), "{line}");
    }
    let json = std::fs::read_to_string(out.join("dev_base.json")).expect("the translated file");
    tp::compare::parse_differences(&json).expect("the translated file parses");
}

#[test]
fn a_pair_the_two_answer_differently_is_named_with_what_differs() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let pair = tmp.path().join("x-debian13");
    std::fs::create_dir(&pair).expect("mkdir");
    // not UTF-8: the shell comparison reads it, the Rust one refuses it
    std::fs::write(pair.join("ansible.state"), b"== p ==\n\xff\n").expect("write");
    std::fs::write(pair.join("telepatch.state"), "== p ==\n").expect("write");
    let (line, equal) = prove(&pair, &[], tmp.path());
    assert!(!equal, "{line}");
    assert!(line.contains("x-debian13"), "{line}");
    assert!(!line.contains('\n'), "{line:?}");
}

/// Run by `just compare-proof <captures dir> [<differences dir>...]`, which
/// sets the three variables read here.
#[test]
#[ignore = "run by `just compare-proof` on saved captures"]
fn compare_proof() {
    let var = |k: &str| {
        std::env::var(k).unwrap_or_else(|_| panic!("{k} is unset: run `just compare-proof`"))
    };
    let captures = PathBuf::from(var("TP_COMPARE_PROOF_CAPTURES"));
    let dirs: Vec<PathBuf> = var("TP_COMPARE_PROOF_DIFFERENCES")
        .split('\n')
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .collect();
    let out = PathBuf::from(var("TP_COMPARE_PROOF_OUT"));
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let swept = sweep(&captures, &dirs, &out).unwrap_or_else(|e| panic!("{e}"));
    for (line, _) in &swept {
        println!("{line}");
    }
    let differed = swept.iter().filter(|(_, equal)| !equal).count();
    println!(
        "{}: {} pairs, {} equal, {differed} differed",
        captures.display(),
        swept.len(),
        swept.len() - differed
    );
    assert_eq!(differed, 0, "{differed} pair(s) got two answers");
}
