//! The runner's cases are a committed list: `tests/cases.txt` holds every
//! name, in the order `live --list` prints them: the Docker cases, then the
//! machine cases. A case that is added, lost or renamed fails here, and
//! listing starts no case, no `docker` and no provider.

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
fn the_list_has_49_names_and_the_openbao_and_services_cases_are_two_of_them() {
    let names: Vec<&str> = CASES.lines().collect();
    assert_eq!(names.len(), 49, "{names:#?}");
    assert!(names.contains(&"docker_openbao_v1_and_v2_from_a_dev_server"));
    assert!(names.contains(&"machine_services"));
}

#[test]
fn every_name_in_the_list_is_there_once_and_says_what_the_case_needs() {
    let names: Vec<&str> = CASES.lines().collect();
    for (i, n) in names.iter().enumerate() {
        assert!(
            n.starts_with("docker_") || n.starts_with("machine_"),
            "{n} starts with neither docker_ nor machine_"
        );
        assert!(!names[..i].contains(n), "{n} is in the list twice");
    }
}

#[test]
fn the_docker_cases_come_first_and_the_machine_cases_after_them() {
    let names: Vec<&str> = CASES.lines().collect();
    let first_machine = names
        .iter()
        .position(|n| n.starts_with("machine_"))
        .expect("the list has a machine case");
    let late: Vec<&&str> = names[first_machine..]
        .iter()
        .filter(|n| !n.starts_with("machine_"))
        .collect();
    assert!(late.is_empty(), "after the first machine case: {late:?}");
}
