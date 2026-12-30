//! The Ansible side of a comparison: the inventory written for one machine,
//! the `ansible-playbook` run started in the Ansible directory, and the
//! changed count read from its recap. The runs go to a stub
//! `ansible-playbook` first on the PATH of a child process; it logs its
//! arguments, directory and environment and prints a play and a recap.
//!
//! The Ansible side from a commit is tested on a small repository each test
//! makes with `git` under its sandbox: two commits and a work tree that is
//! neither. The export, the written playbook and the inventory are read back
//! from the case's directory and from what a stub `ansible-playbook` kept.

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use support::{
    CHILD_DIR, ChildTest, ansible_stub, calls, capture_ssh, machine_provider, site_run_log,
    site_stub, write_log,
};
use telepatch_harness::ansible::Playbook;
use telepatch_harness::{Ansible, Case, Comparison, Machine, Providers, Site, ansible, run_with};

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

// ---- the Ansible side from a commit ----

/// The export's place in a case's directory.
const EXPORT: &str = "ansible-src";

/// The playbook the harness writes into the export from a list of roles.
const WRITTEN_PLAYBOOK: &str = "harness-playbook.yml";

/// The inventory's name in the directory of the export that the case names.
const INVENTORY: &str = "harness-inventory.yml";

/// The play name of these tests: it holds a colon and two quotes.
const PLAY: &str = "web: the \"roles\" of a case";

/// The playbook the harness writes for [`PLAY`] with the roles `web` and `db`.
const WRITTEN: &str = "---\n\
    # Written by the test harness: the playbook of one case, for one run.\n\
    - name: \"web: the \\\"roles\\\" of a case\"\n  hosts: all\n  become: true\n  roles:\n    \
    - \"web\"\n    - \"db\"\n";

const GROUP_VARS: &str = "pkg: example\n";
const SITE_YML: &str = "- name: Site\n  hosts: all\n  roles:\n    - web\n";
const WEB_TASKS: &str =
    "- name: Say which commit this is\n  ansible.builtin.debug:\n    msg: first\n";

/// A commit no test repository has.
const NO_SUCH_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

const LABEL: &str = "20261223t150946z";
const CASE: &str = "compare_web";

/// `git` in `repo`, with a fixed identity and no configuration but the
/// repository's own, so it does the same on any machine; its stdout. It
/// takes no lock it can do without, so a `status` does not rewrite the index.
fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=A Test"])
        .args(["-c", "user.email=test@example.invalid"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end()
        .to_string()
}

fn put(dir: &Path, file: &str, text: &str) {
    let p = dir.join(file);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// The files of the test repository's first commit, with their text.
fn first_commit() -> BTreeMap<String, String> {
    [
        ("inventories/group_vars/all", GROUP_VARS),
        ("playbooks/site.yml", SITE_YML),
        ("roles/db/tasks/main.yml", "[]\n"),
        ("roles/web/tasks/main.yml", WEB_TASKS),
    ]
    .into_iter()
    .map(|(file, text)| (file.to_string(), text.to_string()))
    .collect()
}

/// A test's own repository and its two commits.
struct Source {
    repo: PathBuf,
    first: String,
    second: String,
}

/// A small repository at `<dir>/checkout`. Its first commit is
/// [`first_commit`]. Its second, the head, changes the playbook and a role
/// and adds a role. Its work tree is neither: the playbook is changed again
/// and not staged, the role is changed again and staged, the group vars are
/// deleted and one file is in no commit.
fn source(dir: &Path) -> Source {
    let repo = dir.join("checkout");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    for (file, text) in first_commit() {
        put(&repo, &file, &text);
    }
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "--message", "first"]);
    let first = git(&repo, &["rev-parse", "HEAD"]);

    put(&repo, "playbooks/site.yml", "# the second commit's\n");
    put(&repo, "roles/web/tasks/main.yml", "# the second commit's\n");
    put(&repo, "roles/later/tasks/main.yml", "[]\n");
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "--message", "second"]);
    let second = git(&repo, &["rev-parse", "HEAD"]);

    put(&repo, "playbooks/site.yml", "# the work tree's\n");
    put(&repo, "roles/web/tasks/main.yml", "# staged\n");
    git(&repo, &["add", "roles/web/tasks/main.yml"]);
    std::fs::remove_file(repo.join("inventories/group_vars/all")).unwrap();
    put(&repo, "in-no-commit.txt", "in the work tree only\n");
    Source {
        repo,
        first,
        second,
    }
}

/// Every file under `dir` but those of its `.git`, by its path from `dir`,
/// with its text.
fn files(dir: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, at: &Path, into: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(at).unwrap() {
            let p = entry.unwrap().path();
            if p == root.join(".git") {
                continue;
            }
            if p.is_dir() {
                walk(root, &p, into);
            } else {
                into.insert(
                    p.strip_prefix(root).unwrap().display().to_string(),
                    std::fs::read_to_string(&p).unwrap(),
                );
            }
        }
    }
    let mut into = BTreeMap::new();
    walk(dir, dir, &mut into);
    into
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// What an export must leave as it was in a checkout: what `git status`
/// says, the head and its branch, every ref, the index as git lists it and
/// byte for byte, every file of the work tree, and the names in `.git`.
#[derive(Debug, PartialEq)]
struct Checkout {
    status: String,
    head: String,
    branch: String,
    refs: String,
    staged: String,
    index: Vec<u8>,
    files: BTreeMap<String, String>,
    git_dir: Vec<String>,
}

fn checkout_state(repo: &Path) -> Checkout {
    Checkout {
        status: git(repo, &["status", "--porcelain=v1", "--untracked-files=all"]),
        head: git(repo, &["rev-parse", "HEAD"]),
        branch: git(repo, &["symbolic-ref", "HEAD"]),
        refs: git(repo, &["for-each-ref"]),
        staged: git(repo, &["ls-files", "--stage"]),
        index: std::fs::read(repo.join(".git/index")).unwrap(),
        files: files(repo),
        git_dir: names(&repo.join(".git")),
    }
}

/// The `ansible-playbook` of the tests from a commit, at
/// `<dir>/ansible-playbook`. It takes the call the harness makes,
/// `--inventory <file> <playbook> --extra-vars <json>`, and logs it as
/// [`ansible_stub`]'s does: the arguments to `<dir>/ansible-playbook.calls`,
/// `ansible` to `<dir>/order`, its directory to `<dir>/ansible.pwd`, its
/// `ANSIBLE_ROLES_PATH` to `<dir>/ansible.roles` and the inventory to
/// `<dir>/ansible.inventory`. It also keeps what it could read at that moment
/// from where it was started: the playbook as `<dir>/ansible.playbook`, and
/// the names in the `group_vars` beside the inventory as
/// `<dir>/ansible.group_vars`. Then it prints a play and a recap that
/// changed nothing.
fn export_stub(dir: &Path) {
    let d = dir.display();
    telepatch::testing::write_exe(
        &dir.join("ansible-playbook"),
        &format!(
            r#"#!/bin/sh
d='{d}'
for a in "$@"; do printf '[%s]' "$a"; done >> "$d/ansible-playbook.calls"
printf '\n' >> "$d/ansible-playbook.calls"
echo ansible >> "$d/order"
pwd >> "$d/ansible.pwd"
printf '%s\n' "${{ANSIBLE_ROLES_PATH-unset}}" >> "$d/ansible.roles"
inv=$2
cat "$inv" > "$d/ansible.inventory"
cat "$3" > "$d/ansible.playbook"
ls "$(dirname "$inv")/group_vars" > "$d/ansible.group_vars" 2> /dev/null
host=$(sed -n '4s/^ *\(.*\):$/\1/p' "$inv")
printf '\nPLAY [all] *****\n\nok: [%s]\n' "$host"
printf '\nPLAY RECAP *****\n%s : ok=1    changed=0    unreachable=0    failed=0\n' "$host"
exit 0
"#
        ),
    );
}

/// The Ansible side of `commit` of `repo` with the roles `web` and `db` in
/// the play [`PLAY`], its inventory in `inventories`.
fn with_roles(repo: &Path, commit: &str) -> Ansible {
    Ansible::at_commit(
        repo,
        commit,
        Playbook::Roles {
            play: PLAY.to_string(),
            roles: vec!["web".to_string(), "db".to_string()],
        },
        "inventories",
        json!({"pkg": "example"}),
    )
    .unwrap()
}

/// The Ansible side of `commit` of `repo` with the playbook at `playbook`,
/// its inventory in `inventory_dir`.
fn with_playbook(repo: &Path, commit: &str, playbook: &str, inventory_dir: &str) -> Ansible {
    Ansible::at_commit(
        repo,
        commit,
        Playbook::File(playbook.to_string()),
        inventory_dir,
        json!({}),
    )
    .unwrap()
}

/// A sandbox with a test repository and an empty case directory `case`.
fn commit_bed() -> (telepatch::testing::Sandbox, Source, PathBuf) {
    let sb = telepatch::testing::sandbox();
    let s = source(sb.path());
    let case = sb.path().join("case");
    std::fs::create_dir_all(&case).unwrap();
    (sb, s, case)
}

#[test]
fn the_export_is_the_commit_and_the_checkout_is_left_as_it_was() {
    let (_sb, s, case) = commit_bed();
    let before = checkout_state(&s.repo);
    // the head is the second commit, and the work tree is neither
    assert_eq!(before.head, s.second);
    assert_ne!(before.files, first_commit());
    assert!(!before.status.is_empty());

    let a = with_playbook(&s.repo, &s.first, "playbooks/site.yml", "inventories");
    a.prepare(&case).unwrap();

    let export = case.join(EXPORT);
    assert_eq!(files(&export), first_commit());
    assert!(!export.join(".git").exists(), "the export is no checkout");
    assert_eq!(names(&case), vec![EXPORT.to_string()]);
    assert_eq!(checkout_state(&s.repo), before);
}

#[test]
fn a_commit_the_checkout_does_not_have_is_refused_naming_both() {
    let (sb, s, case) = commit_bed();
    // a tree of the checkout is not a commit of it
    let tree = git(&s.repo, &["rev-parse", &format!("{}^{{tree}}", s.first)]);
    for commit in [NO_SUCH_COMMIT, "no-such-branch", tree.as_str()] {
        let e = with_roles(&s.repo, commit).prepare(&case).unwrap_err();
        assert_eq!(
            e.to_string(),
            format!(
                "the Ansible checkout {} does not have the commit {commit} (nothing is fetched)",
                s.repo.display()
            )
        );
    }
    // a directory that is not there, and one that is no checkout
    let missing = sb.path().join("no-such-checkout");
    let e = with_roles(&missing, &s.first).prepare(&case).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("no Ansible directory at {}", missing.display())
    );
    let plain = sb.path().join("plain");
    put(&plain, ".git", "not a git directory\n");
    let e = with_roles(&plain, &s.first)
        .prepare(&case)
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with(&format!(
            "the Ansible directory {} is not a git checkout; git said: ",
            plain.display()
        )),
        "{e}"
    );
    assert!(!e.contains('\n'), "{e}");
    assert!(names(&case).is_empty(), "nothing was exported");
}

fn comparison(d: &Path, ansible: Ansible) -> Comparison {
    Comparison {
        ansible,
        site: Site::new(d.join("site")),
        site_playbook: "web".to_string(),
        site_args: Vec::new(),
        memory_gib: 1,
        disk_gib: None,
        users: Vec::new(),
        pre_seed: None,
        differences: None,
        distro: None,
    }
}

/// Runs the comparison as the one case of a run started in `d`, with the
/// stub provider at `<d>/provider`; the exit code and what the runner printed.
fn run_comparison(d: &Path, c: Comparison) -> (u8, String) {
    let cases = [Case::new(CASE, move |cx| {
        c.run(cx)?;
        Ok(())
    })];
    let providers = Providers::resolve(d, Some(d.join("provider").as_os_str()), None);
    let mut out = Vec::new();
    let code = run_with(
        &cases,
        &["comparison".to_string()],
        d,
        &providers,
        LABEL,
        &mut out,
    );
    (code, String::from_utf8(out).unwrap())
}

fn case_dir(d: &Path) -> PathBuf {
    d.join("target/harness").join(LABEL).join(CASE)
}

#[test]
fn a_comparison_refuses_a_commit_the_checkout_does_not_have_before_any_machine_is_up() {
    let (sb, s, _case) = commit_bed();
    let d = sb.path();
    machine_provider(&d.join("provider"), &d.join("order"));
    site_stub(d);
    let before = checkout_state(&s.repo);
    let (code, out) = run_comparison(d, comparison(d, with_roles(&s.repo, NO_SUCH_COMMIT)));
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "FAIL {CASE}: the Ansible checkout {} does not have the commit {NO_SUCH_COMMIT} \
             (nothing is fetched)\n",
            s.repo.display()
        )),
        "{out}"
    );
    // the provider was never called: not for its check, and for no machine
    assert!(calls(&d.join("provider")).is_empty());
    assert!(!d.join("order").exists());
    assert!(!case_dir(d).join(EXPORT).exists());
    assert_eq!(checkout_state(&s.repo), before);
}

#[test]
fn a_playbook_or_an_inventory_directory_the_commit_lacks_is_refused_and_no_export_is_left() {
    let (_sb, s, case) = commit_bed();
    let of = format!("the commit {} of {}", s.first, s.repo.display());
    let e = with_playbook(&s.repo, &s.first, "playbooks/other.yml", "inventories")
        .prepare(&case)
        .unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("{of} has no playbook playbooks/other.yml")
    );
    // a directory is not a playbook
    let e = with_playbook(&s.repo, &s.first, "playbooks", "inventories")
        .prepare(&case)
        .unwrap_err();
    assert_eq!(e.to_string(), format!("{of} has no playbook playbooks"));
    // the later commit and the work tree have roles/later; this commit does
    // not, and a file is not a directory
    for dir in ["inventory", "roles/later", "playbooks/site.yml"] {
        let e = with_playbook(&s.repo, &s.first, "playbooks/site.yml", dir)
            .prepare(&case)
            .unwrap_err();
        assert_eq!(
            e.to_string(),
            format!("{of} has no directory {dir}, where the inventory would be written")
        );
    }
    assert!(names(&case).is_empty(), "a refused export leaves nothing");
    // the same side made right is exported into the same case directory
    with_playbook(&s.repo, &s.first, "playbooks/site.yml", "inventories")
        .prepare(&case)
        .unwrap();
    assert_eq!(files(&case.join(EXPORT)), first_commit());
}

#[test]
fn a_play_a_role_a_path_or_a_commit_that_cannot_be_used_is_refused_when_the_side_is_made() {
    let make = |commit: &str, playbook: Playbook, inventory_dir: &str| {
        Ansible::at_commit("/nowhere", commit, playbook, inventory_dir, json!({}))
            .map(drop)
            .map_err(|e| e.to_string())
    };
    let roles = |play: &str, roles: &[&str]| Playbook::Roles {
        play: play.to_string(),
        roles: roles.iter().map(|r| r.to_string()).collect(),
    };
    let file = |path: &str| Playbook::File(path.to_string());

    // what is taken
    assert_eq!(make("main", roles(PLAY, &["web"]), "inventories"), Ok(()));
    assert_eq!(
        make(
            NO_SUCH_COMMIT,
            roles("x", &["H11_fix", "example.collection.web-2"]),
            "a/b"
        ),
        Ok(())
    );
    assert_eq!(
        make("v1.0", file("playbooks/site.yml"), "inventories"),
        Ok(())
    );

    for play in ["", "two\nlines", "a\ttab"] {
        assert_eq!(
            make("main", roles(play, &["web"]), "inventories"),
            Err(format!(
                "the play name {play:?} is refused: \
                 a play name is not empty and holds no control character"
            ))
        );
    }
    assert_eq!(
        make("main", roles("x", &[]), "inventories"),
        Err("the play \"x\" has no role".to_string())
    );
    for role in [
        "",
        "web:db",
        "we\"b",
        "two words",
        "-web",
        ".web",
        "roles/web",
        "web\n",
    ] {
        assert_eq!(
            make("main", roles("x", &["db", role]), "inventories"),
            Err(format!(
                "the role name {role:?} is refused: a role name is letters, digits, _, - and ., \
                 and starts with a letter, a digit or _"
            ))
        );
    }
    for path in [
        "",
        "/etc/site.yml",
        "../site.yml",
        "playbooks/../../site.yml",
        "./site.yml",
    ] {
        assert_eq!(
            make("main", file(path), "inventories"),
            Err(format!(
                "the playbook path {path:?} is refused: it is a path inside the export, \
                 not from / and with no . or .. in it"
            ))
        );
        assert_eq!(
            make("main", file("site.yml"), path),
            Err(format!(
                "the inventory directory {path:?} is refused: it is a path inside the export, \
                 not from / and with no . or .. in it"
            ))
        );
    }
    for commit in ["", "-rf", "--output=x", "two words", "a\nb"] {
        assert_eq!(
            make(commit, file("site.yml"), "inventories"),
            Err(format!(
                "the commit {commit:?} is refused: a commit is not empty, holds no whitespace \
                 and does not start with -"
            ))
        );
    }
    let e = Ansible::at_commit(
        "/nowhere",
        "main",
        file("site.yml"),
        "inventories",
        json!([]),
    )
    .unwrap_err();
    assert_eq!(
        e.to_string(),
        "the extra vars of site.yml are not a JSON object: []"
    );
}

#[test]
#[ignore = "a child process of with_roles_the_harness_writes_the_playbook_into_the_export_and_runs_it_there"]
fn child_run_from_a_commit_with_roles() {
    let Some(d) = child_dir() else {
        return;
    };
    let (repo, case) = (d.join("checkout"), d.join("case"));
    let a = with_roles(&repo, read(&d, "first").trim());
    assert_eq!(a.playbook(), WRITTEN_PLAYBOOK);
    assert_eq!(a.dir(), repo);
    let m = machine(&["IdentitiesOnly=yes"]);
    // nothing was prepared: the first run makes the export
    let r = a.run_in(&case, HOST, &m).unwrap();
    assert_eq!(r.log(), case.join("ansible1.log"));

    let export = case.join(EXPORT);
    let inventory = export.join("inventories").join(INVENTORY);
    let call = format!(
        "[--inventory][{}][{WRITTEN_PLAYBOOK}][--extra-vars][{{\"pkg\":\"example\"}}]",
        inventory.display()
    );
    assert_eq!(calls(&d.join("ansible-playbook")), vec![call.clone()]);
    // it started in the export, with the export's roles
    assert_eq!(read(&d, "ansible.pwd"), format!("{}\n", export.display()));
    assert_eq!(
        read(&d, "ansible.roles"),
        format!("{}\n", export.join("roles").display())
    );
    // the playbook it was given is the one play, a file of the export
    assert_eq!(read(&d, "ansible.playbook"), WRITTEN);
    assert_eq!(read(&export, WRITTEN_PLAYBOOK), WRITTEN);
    // the inventory it was given is a file of the export, in the directory
    // the case names, with that commit's group vars beside it
    assert!(inventory.starts_with(&export), "{}", inventory.display());
    assert!(inventory.is_file(), "{}", inventory.display());
    assert_eq!(read(&d, "ansible.inventory"), ansible::inventory(HOST, &m));
    assert_eq!(
        std::fs::read_to_string(&inventory).unwrap(),
        ansible::inventory(HOST, &m)
    );
    assert_eq!(read(&d, "ansible.group_vars"), "all\n");
    assert_eq!(read(&export, "inventories/group_vars/all"), GROUP_VARS);
    assert!(!case.join("inventory.yml").exists());
    // the roles are that commit's, not the head's and not the work tree's
    assert_eq!(read(&export, "roles/web/tasks/main.yml"), WEB_TASKS);
    assert!(!export.join("roles/later").exists());

    // the second run is in the same export, as the first one left it
    std::fs::write(export.join("left-by-the-first-run"), "").unwrap();
    let r = a.run_in(&case, HOST, &m).unwrap();
    assert_eq!(r.log(), case.join("ansible2.log"));
    assert!(export.join("left-by-the-first-run").is_file());
    assert_eq!(calls(&d.join("ansible-playbook")), vec![call.clone(), call]);
    let pwd = format!("{}\n", export.display());
    assert_eq!(read(&d, "ansible.pwd"), format!("{pwd}{pwd}"));
}

#[test]
fn with_roles_the_harness_writes_the_playbook_into_the_export_and_runs_it_there() {
    let (sb, s, _case) = commit_bed();
    let d = sb.path();
    export_stub(d);
    std::fs::write(d.join("first"), &s.first).unwrap();
    let before = checkout_state(&s.repo);
    in_child(d, "child_run_from_a_commit_with_roles", false);
    // two runs later the checkout holds nothing of them
    assert_eq!(checkout_state(&s.repo), before);
}

#[test]
#[ignore = "a child process of with_a_playbook_path_that_file_of_the_export_is_run"]
fn child_run_from_a_commit_with_a_playbook_path() {
    let Some(d) = child_dir() else {
        return;
    };
    let (repo, case) = (d.join("checkout"), d.join("case"));
    let a = with_playbook(
        &repo,
        read(&d, "first").trim(),
        "playbooks/site.yml",
        "inventories",
    );
    assert_eq!(a.playbook(), "playbooks/site.yml");
    let m = machine(&[]);
    a.prepare(&case).unwrap();
    a.run_in(&case, HOST, &m).unwrap();

    let export = case.join(EXPORT);
    let inventory = export.join("inventories").join(INVENTORY);
    assert_eq!(
        calls(&d.join("ansible-playbook")),
        vec![format!(
            "[--inventory][{}][playbooks/site.yml][--extra-vars][{{}}]",
            inventory.display()
        )]
    );
    assert_eq!(read(&d, "ansible.pwd"), format!("{}\n", export.display()));
    // the file that was run is that commit's, and no playbook was written
    assert_eq!(read(&d, "ansible.playbook"), SITE_YML);
    assert!(!export.join(WRITTEN_PLAYBOOK).exists());
    assert_eq!(read(&d, "ansible.inventory"), ansible::inventory(HOST, &m));
    assert_eq!(read(&d, "ansible.group_vars"), "all\n");
    let mut exported = first_commit();
    exported.insert(
        format!("inventories/{INVENTORY}"),
        ansible::inventory(HOST, &m),
    );
    assert_eq!(files(&export), exported);
}

#[test]
fn with_a_playbook_path_that_file_of_the_export_is_run() {
    let (sb, s, _case) = commit_bed();
    let d = sb.path();
    export_stub(d);
    std::fs::write(d.join("first"), &s.first).unwrap();
    let before = checkout_state(&s.repo);
    in_child(d, "child_run_from_a_commit_with_a_playbook_path", false);
    assert_eq!(checkout_state(&s.repo), before);
}

#[test]
#[ignore = "a child process of a_directory_a_person_gives_is_run_as_before_and_nothing_is_written_in_it"]
fn child_run_in_a_given_directory() {
    let Some(d) = child_dir() else {
        return;
    };
    // the directory is a checkout with a work tree of its own: it is run as
    // it is, and no commit of it is exported
    let (src, case) = (d.join("checkout"), d.join("case"));
    let a = Ansible::new(&src, "playbooks/site.yml", json!({})).unwrap();
    assert_eq!(a.dir(), src);
    assert_eq!(a.playbook(), "playbooks/site.yml");
    // there is nothing to prepare, and nothing is made
    a.prepare(&case).unwrap();
    assert!(names(&case).is_empty());
    let m = machine(&[]);
    a.run_in(&case, HOST, &m).unwrap();
    let inventory = case.join("inventory.yml");
    assert_eq!(
        calls(&d.join("ansible-playbook")),
        vec![format!(
            "[--inventory][{}][playbooks/site.yml][--extra-vars][{{}}]",
            inventory.display()
        )]
    );
    assert_eq!(read(&d, "ansible.pwd"), format!("{}\n", src.display()));
    assert_eq!(
        read(&d, "ansible.roles"),
        format!("{}\n", src.join("roles").display())
    );
    assert_eq!(read(&d, "ansible.playbook"), "# the work tree's\n");
    assert_eq!(read(&case, "inventory.yml"), ansible::inventory(HOST, &m));
    assert_eq!(
        names(&case),
        vec!["ansible1.log".to_string(), "inventory.yml".to_string()]
    );
}

#[test]
fn a_directory_a_person_gives_is_run_as_before_and_nothing_is_written_in_it() {
    let (sb, s, _case) = commit_bed();
    let d = sb.path();
    export_stub(d);
    let before = checkout_state(&s.repo);
    in_child(d, "child_run_in_a_given_directory", false);
    assert_eq!(checkout_state(&s.repo), before);
}

#[test]
#[ignore = "a child process of a_comparison_from_a_commit_runs_ansible_twice_in_the_one_export_of_its_case"]
fn child_compares_from_a_commit() {
    let Some(d) = child_dir() else {
        return;
    };
    let a = with_roles(&d.join("checkout"), read(&d, "first").trim());
    let (code, out) = run_comparison(&d, comparison(&d, a));
    std::fs::write(d.join("runner.out"), out).unwrap();
    std::fs::write(d.join("runner.code"), code.to_string()).unwrap();
}

#[test]
fn a_comparison_from_a_commit_runs_ansible_twice_in_the_one_export_of_its_case() {
    let (sb, s, _case) = commit_bed();
    let d = sb.path();
    machine_provider(&d.join("provider"), &d.join("order"));
    capture_ssh(d, &d.join("provider"));
    site_stub(d);
    export_stub(d);
    write_log(&d.join("next.jsonl"), &site_run_log(0, 0));
    for state in ["state1", "state2"] {
        std::fs::write(d.join(state), "== packages ==\nbash amd64\n== pip ==\n").unwrap();
    }
    std::fs::write(d.join("versions"), "== packages ==\nbash amd64 5.2\n").unwrap();
    std::fs::write(d.join("first"), &s.first).unwrap();
    let before = checkout_state(&s.repo);
    in_child(d, "child_compares_from_a_commit", false);

    let out = read(d, "runner.out");
    assert_eq!(read(d, "runner.code"), "0", "{out}");
    assert!(out.contains(&format!("PASS {CASE}\n")), "{out}");
    let order: Vec<String> = read(d, "order").lines().map(str::to_string).collect();
    assert_eq!(
        order,
        [
            "check",
            "up",
            "ansible",
            "ansible",
            "ssh state",
            "ssh versions",
            "down",
            "up",
            "site",
            "site",
            "ssh state",
            "ssh versions",
            "down"
        ],
        "{out}"
    );
    // both runs were in the export of the case's directory, with the
    // inventory of the case's machine inside it
    let case = case_dir(d);
    let export = case.join(EXPORT);
    let inventory = export.join("inventories").join(INVENTORY);
    let call = format!(
        "[--inventory][{}][{WRITTEN_PLAYBOOK}][--extra-vars][{{\"pkg\":\"example\"}}]",
        inventory.display()
    );
    assert_eq!(calls(&d.join("ansible-playbook")), vec![call.clone(), call]);
    let pwd = format!("{}\n", export.display());
    assert_eq!(read(d, "ansible.pwd"), format!("{pwd}{pwd}"));
    assert_eq!(read(d, "ansible.playbook"), WRITTEN);
    assert_eq!(read(d, "ansible.group_vars"), "all\n");
    let written = std::fs::read_to_string(&inventory).unwrap();
    assert!(
        written.contains(&format!("    compare-web-{LABEL}:\n")),
        "{written}"
    );
    assert!(!case.join("inventory.yml").exists());
    assert_eq!(checkout_state(&s.repo), before);
}

#[test]
#[ignore = "a child process of an_export_that_cannot_be_unpacked_is_an_error_that_leaves_nothing"]
fn child_export_with_no_tar() {
    let Some(d) = child_dir() else {
        return;
    };
    let (repo, case) = (d.join("checkout"), d.join("case"));
    let first = read(&d, "first");
    let e = with_roles(&repo, first.trim())
        .prepare(&case)
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with(&format!(
            "cannot export the commit {} of {} into {}:\n  ",
            first.trim(),
            repo.display(),
            case.join("ansible-src.new").display()
        )),
        "{e}"
    );
    assert!(e.contains("\n  tar -x (from PATH): "), "{e}");
    assert!(names(&case).is_empty(), "a failed export leaves nothing");
}

#[test]
fn an_export_that_cannot_be_unpacked_is_an_error_that_leaves_nothing() {
    let (sb, s, _case) = commit_bed();
    let d = sb.path();
    // the child's PATH is this directory alone: it holds git, and no tar
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|p| p.is_file())
        .expect("git is on PATH");
    std::os::unix::fs::symlink(git, d.join("git")).unwrap();
    std::fs::write(d.join("first"), &s.first).unwrap();
    let before = checkout_state(&s.repo);
    in_child(d, "child_export_with_no_tar", true);
    assert_eq!(checkout_state(&s.repo), before);
}

#[test]
fn the_note_says_what_the_ansible_side_can_be_made_from() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/execution-model.html");
    let note = std::fs::read_to_string(&path).unwrap();
    let from = note.find(r#"id="harness""#).unwrap();
    let harness = &note[from..];
    let harness = &harness[..harness.find("</section>").unwrap()];
    for want in [
        "<h3>What the Ansible side is made from</h3>",
        "<code>Ansible::new</code>",
        "<code>Ansible::at_commit</code>",
        "<code>Ansible::prepare</code>",
        "<code>git archive</code>",
        "<code>&lt;case dir&gt;/ansible-src</code>",
        "<code>harness-playbook.yml</code>",
        "<code>harness-inventory.yml</code>",
        "<code>&lt;case dir&gt;/inventory.yml</code>",
        "<code>Playbook::Roles</code>",
        "<code>Playbook::File</code>",
        "<code>become: true</code>",
        "does not have the commit &lt;commit&gt; (nothing is fetched)",
        "work tree, index and head",
        "the group vars beside it are read",
    ] {
        assert!(harness.contains(want), "the note lacks {want:?}");
    }
}
