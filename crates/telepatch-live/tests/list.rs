//! The runner's cases are a committed list: `tests/cases.txt` holds every
//! name, in the order `live --list` prints them. A case that is added, lost
//! or renamed fails here, and listing starts no case and no `docker`.

mod support;

use support::{calls, docker_stub, run, start};

/// The committed names, one to a line.
const CASES: &str = include_str!("cases.txt");

#[test]
fn list_prints_the_committed_names_in_their_order_and_starts_nothing() {
    let (_d, p) = start();
    docker_stub(&p);
    let r = run(&p, &["--list"]);
    assert_eq!(r.code, 0, "{}", r.out);
    let printed: Vec<&str> = r.out.lines().collect();
    let committed: Vec<&str> = CASES.lines().collect();
    let missing: Vec<&str> = committed
        .iter()
        .copied()
        .filter(|n| !printed.contains(n))
        .collect();
    let unlisted: Vec<&str> = printed
        .iter()
        .copied()
        .filter(|n| !committed.contains(n))
        .collect();
    let shown = |names: &[&str]| match names {
        [] => "  (none)".to_string(),
        _ => format!("  {}", names.join("\n  ")),
    };
    assert!(
        missing.is_empty() && unlisted.is_empty(),
        "`live --list` and tests/cases.txt differ.\n{} in the list that the runner does not have:\n{}\n{} the runner has that are not in the list:\n{}",
        missing.len(),
        shown(&missing),
        unlisted.len(),
        shown(&unlisted)
    );
    assert_eq!(
        printed, committed,
        "the same names, in another order than tests/cases.txt"
    );
    assert!(calls(&p.join("docker")).is_empty(), "{}", r.out);
    assert!(!p.join("target").exists(), "listing made files");
}

#[test]
fn the_list_has_45_names_and_the_openbao_case_is_one_of_them() {
    let names: Vec<&str> = CASES.lines().collect();
    assert_eq!(names.len(), 45, "{names:#?}");
    assert!(names.contains(&"docker_openbao_v1_and_v2_from_a_dev_server"));
}

#[test]
fn every_name_in_the_list_is_there_once_and_says_what_the_case_needs() {
    let names: Vec<&str> = CASES.lines().collect();
    for (i, n) in names.iter().enumerate() {
        assert!(n.starts_with("docker_"), "{n} does not start with docker_");
        assert!(!names[..i].contains(n), "{n} is in the list twice");
    }
}
