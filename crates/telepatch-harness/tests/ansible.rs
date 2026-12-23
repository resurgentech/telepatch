//! The Ansible side of a comparison: the inventory written for one machine,
//! the `ansible-playbook` run started in the Ansible directory, and the
//! changed count read from its recap. The runs go to a stub
//! `ansible-playbook` first on the PATH of a child process; it logs its
//! arguments, directory and environment and prints a play and a recap.

mod support;

use std::path::{Path, PathBuf};

use serde_json::json;
use support::{CHILD_DIR, ChildTest, ansible_stub, calls};
use telepatch_harness::{Ansible, Machine, ansible};

const HOST: &str = "web-20261223t150946z";

fn machine(options: &[&str]) -> Machine {
    Machine::new(
        "bot@192.0.2.10",
        options.iter().map(|o| o.to_string()).collect(),
    )
    .unwrap()
}

fn child_dir() -> Option<PathBuf> {
    std::env::var_os(CHILD_DIR).map(PathBuf::from)
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap()
}

/// Runs the ignored test `test` in a child whose PATH starts with `dir` (or,
/// with `only`, is `dir` alone), and asserts it passed.
fn in_child(dir: &Path, test: &str, only: bool) {
    let mut ch = if only {
        ChildTest::start(
            dir,
            test,
            &[(CHILD_DIR, dir.as_os_str()), ("PATH", dir.as_os_str())],
            None,
        )
    } else {
        ChildTest::start(dir, test, &[(CHILD_DIR, dir.as_os_str())], Some(dir))
    };
    let st = ch.wait("the child test to finish");
    let out = ch.output();
    assert!(st.success(), "{test} failed in the child:\n{out}");
    assert!(
        out.contains("1 passed"),
        "{test} did not run in the child:\n{out}"
    );
}

/// The stub, the Ansible directory `src` and the case directory `case`.
fn bed() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    ansible_stub(d.path());
    std::fs::create_dir_all(d.path().join("src")).unwrap();
    std::fs::create_dir_all(d.path().join("case")).unwrap();
    d
}

// ---- the inventory ----

#[test]
fn the_inventory_names_the_machine_and_reaches_it_with_its_options() {
    let head = format!(
        "# Written by the test harness: the inventory of one machine, for one run.\n\
         all:\n  hosts:\n    {HOST}:\n      ansible_host: 192.0.2.10\n      ansible_user: bot\n      \
         ansible_become: true\n      ansible_python_interpreter: /usr/bin/python3\n"
    );
    assert_eq!(ansible::inventory(HOST, &machine(&[])), head);
    assert_eq!(
        ansible::inventory(HOST, &machine(&["IdentitiesOnly=yes"])),
        format!("{head}      ansible_ssh_common_args: \"-o IdentitiesOnly=yes\"\n")
    );
    assert_eq!(
        ansible::inventory(
            HOST,
            &machine(&[
                "ProxyCommand=ssh -W %h:%p bot@192.0.2.1",
                "IdentityFile=/path/to/your/test-key"
            ])
        ),
        format!(
            "{head}      ansible_ssh_common_args: \"-o \\\"ProxyCommand=ssh -W %h:%p bot@192.0.2.1\\\" \
             -o IdentityFile=/path/to/your/test-key\"\n"
        )
    );
}

// ---- the extra vars ----

#[test]
fn extra_vars_that_are_not_an_object_are_refused() {
    for v in [json!(["a"]), json!("pkg=example"), json!(null)] {
        let e = Ansible::new("/nowhere", "site.yml", v.clone()).unwrap_err();
        assert_eq!(
            e.to_string(),
            format!("the extra vars of site.yml are not a JSON object: {v}")
        );
    }
    assert!(Ansible::new("/nowhere", "site.yml", json!({})).is_ok());
}

// ---- the recap ----

#[test]
fn changed_is_read_from_the_hosts_line_of_the_recap() {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("ansible1.log");
    std::fs::write(
        &log,
        format!(
            "PLAY [all] *****\n\nTASK [x] *****\nchanged: [{HOST}]\nok: [{HOST}0] changed=7\n\n\
             PLAY RECAP *****\n{HOST}0                 : ok=1    changed=9    unreachable=0\n\
             {HOST}                 : ok=3    changed=2    unreachable=0    failed=0\n\n"
        ),
    )
    .unwrap();
    assert_eq!(ansible::recap_changed(&log, HOST).unwrap(), 2);
    assert_eq!(
        ansible::recap_changed(&log, &format!("{HOST}0")).unwrap(),
        9
    );
    let e = ansible::recap_changed(&log, "other").unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("{}: the PLAY RECAP has no line for other", log.display())
    );

    std::fs::write(&log, format!("PLAY RECAP *****\n{HOST} : ok=3\n")).unwrap();
    let e = ansible::recap_changed(&log, HOST).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!(
            "{}: the PLAY RECAP line for {HOST} has no changed=<n>: \"{HOST} : ok=3\"",
            log.display()
        )
    );
}

#[test]
fn a_log_with_no_recap_is_an_error_naming_it() {
    let d = tempfile::tempdir().unwrap();
    let log = d.path().join("ansible1.log");
    std::fs::write(&log, format!("PLAY [all] *****\nok: [{HOST}]\n")).unwrap();
    let e = ansible::recap_changed(&log, HOST).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("{} has no PLAY RECAP", log.display())
    );
    let missing = d.path().join("ansible9.log");
    let e = ansible::recap_changed(&missing, HOST)
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with(&format!("cannot read {}: ", missing.display())),
        "{e}"
    );
}

// ---- the run ----

#[test]
#[ignore = "a child process of a_run_is_ansible_playbook_in_its_directory_with_the_inventory_and_the_extra_vars"]
fn child_run() {
    let Some(d) = child_dir() else {
        return;
    };
    let (src, case) = (d.join("src"), d.join("case"));
    let a = Ansible::new(
        &src,
        "playbooks/site.yml",
        json!({"note": "two words", "pkg": "example", "users": ["bot", "root"]}),
    )
    .unwrap();
    std::fs::write(d.join("changed1"), "4").unwrap();
    let m = machine(&["IdentitiesOnly=yes"]);
    let r = a.run_in(&case, HOST, &m).unwrap();
    let inventory = case.join("inventory.yml");
    assert_eq!(
        calls(&d.join("ansible-playbook")),
        vec![format!(
            "[--inventory][{}][playbooks/site.yml][--extra-vars]\
             [{{\"note\":\"two words\",\"pkg\":\"example\",\"users\":[\"bot\",\"root\"]}}]",
            inventory.display()
        )]
    );
    assert_eq!(
        read(&d, "ansible.pwd"),
        format!("{}\n", std::fs::canonicalize(&src).unwrap().display())
    );
    assert_eq!(
        read(&d, "ansible.roles"),
        format!("{}\n", src.join("roles").display())
    );
    assert_eq!(
        read(&d, "ansible.stdin"),
        "",
        "ansible-playbook gets no stdin"
    );
    assert_eq!(read(&d, "ansible.inventory"), ansible::inventory(HOST, &m));
    assert_eq!(read(&case, "inventory.yml"), ansible::inventory(HOST, &m));
    assert_eq!(r.log(), case.join("ansible1.log"));
    assert_eq!(r.changed(), 4);
    let log = read(&case, "ansible1.log");
    assert!(log.contains(&format!("ok: [{HOST}]")), "{log}");
    assert!(log.contains("[WARNING]: a warning on stderr"), "{log}");
    assert!(log.contains("PLAY RECAP"), "{log}");

    // the second run gets the next log; its count is its own
    let r = a.run_in(&case, HOST, &m).unwrap();
    assert_eq!(r.log(), case.join("ansible2.log"));
    assert_eq!(r.changed(), 0);
    assert_eq!(calls(&d.join("ansible-playbook")).len(), 2);
}

#[test]
fn a_run_is_ansible_playbook_in_its_directory_with_the_inventory_and_the_extra_vars() {
    let d = bed();
    in_child(d.path(), "child_run", false);
}

#[test]
#[ignore = "a child process of a_failed_run_is_an_error_naming_the_log_with_its_fatal_lines"]
fn child_failed_run() {
    let Some(d) = child_dir() else {
        return;
    };
    let (src, case) = (d.join("src"), d.join("case"));
    std::fs::write(d.join("ansible.fail"), "").unwrap();
    let a = Ansible::new(&src, "site.yml", json!({})).unwrap();
    let e = a.run_in(&case, HOST, &machine(&[])).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!(
            "ansible-playbook site.yml exited 2; its log is {}:\n  \
             fatal: [{HOST}]: FAILED! => {{\"msg\": \"No package matching example is available\"}}",
            case.join("ansible1.log").display()
        )
    );

    // exit 0 with no recap: the count is unknown, so it is an error too
    std::fs::remove_file(d.join("ansible.fail")).unwrap();
    std::fs::write(d.join("ansible.norecap"), "").unwrap();
    let e = a.run_in(&case, HOST, &machine(&[])).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("{} has no PLAY RECAP", case.join("ansible2.log").display())
    );
}

#[test]
fn a_failed_run_is_an_error_naming_the_log_with_its_fatal_lines() {
    let d = bed();
    in_child(d.path(), "child_failed_run", false);
}

#[test]
#[ignore = "a child process of an_ansible_playbook_that_cannot_be_started_is_an_error"]
fn child_no_ansible() {
    let Some(d) = child_dir() else {
        return;
    };
    let src = d.join("src");
    let a = Ansible::new(&src, "site.yml", json!({})).unwrap();
    let e = a
        .run_in(&d.join("case"), HOST, &machine(&[]))
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with(&format!(
            "cannot start ansible-playbook (from PATH) in {}: ",
            src.display()
        )),
        "{e}"
    );
    assert!(!e.contains('\n'), "{e}");
}

#[test]
fn an_ansible_playbook_that_cannot_be_started_is_an_error() {
    let d = tempfile::tempdir().unwrap();
    let empty = d.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(empty.join("src")).unwrap();
    std::fs::create_dir_all(empty.join("case")).unwrap();
    in_child(&empty, "child_no_ansible", true);
}
