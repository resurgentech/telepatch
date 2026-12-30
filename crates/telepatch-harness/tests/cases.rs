//! The case-file runner, `harness-compare`: it reads a site's case file,
//! refuses what is missing before any machine is up, and hands the picked
//! cases to the crate's runner, each as a comparison.
//!
//! Each test has a start directory of its own under its sandbox: a small git
//! repository as the Ansible source, a case file, the files its cases name,
//! and a stub site. The tests that bring a machine up run the runner's
//! function of its inputs in a child process whose PATH starts with the
//! start directory, where a stub machine provider is at the default place,
//! `tests/machine-provider`, beside a stub `ssh` and a stub
//! `ansible-playbook`. Every stub appends its call to one `order` file.
//! The tests that are refused before a machine, or that have no provider,
//! call the same function in this process.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use support::{
    CHILD_DIR, ChildTest, ansible_stub, calls, machine_provider, seeding_ssh, site_run_log,
    site_stub, write_log,
};
use telepatch::testing::{Sandbox, sandbox};
use telepatch_harness::{Providers, cases};

/// The built case-file runner.
const BINARY: &str = env!("CARGO_BIN_EXE_harness-compare");

const LABEL: &str = "20261223t150946z";
const STATE: &str = "== packages ==\nbash amd64\n== pip ==\n";
const VERSIONS: &str = "== packages ==\nbash amd64 5.2\n";

/// The line only the site's machine holds in the tests that write one down.
const ZSH: &str = "zsh amd64";

/// The differences file of the case `web`: one entry, scoped to the
/// distro the case names.
const DIFFERENCES: &str = r#"[
  {
    "why": "the site installs zsh",
    "distros": ["ubuntu2404"],
    "adds": [{"section": "pip", "line": "zsh amd64"}]
  }
]
"#;

/// The pre-seed script of the case `web`. No test runs it: the stub
/// `ssh` keeps what it was sent.
const PRE_SEED: &str = "mkdir -p /etc/example\n";

/// The `ssh` call of a pre-seed, and the two of a capture.
const PRE_SEED_CALL: &str = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s --]";
const VERSIONS_CALL: &str =
    "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --versions]";

/// The play name of the case `web`, and the playbook the harness writes
/// for it with the roles `web` and `db`.
const PLAY: &str = "The roles of the web case";
const WRITTEN: &str = "---\n\
    # Written by the test harness: the playbook of one case, for one run.\n\
    - name: \"The roles of the web case\"\n  hosts: all\n  become: true\n  roles:\n    \
    - \"web\"\n    - \"db\"\n";

/// A commit no test repository has.
const NO_SUCH_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// The usage line, for a runner started as `harness-compare`.
const USAGE: &str = "usage: harness-compare --cases <file> \
    (--list | --site <binary> --ansible <checkout> [<name>...])";

/// The rule a case name keeps, as a refusal says it.
const NAME_RULE: &str =
    "a case name is lowercase letters, digits, _ and -, starting with a letter or a digit";

/// `git` in `repo`, with a fixed identity and no configuration but the
/// repository's own; its stdout.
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

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap()
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// A test's start directory and the one commit of its Ansible source.
struct Bed {
    sb: Sandbox,
    commit: String,
}

impl Bed {
    /// The start directory.
    fn d(&self) -> &Path {
        self.sb.path()
    }

    /// The case file of the tests, `cases.json` in the start directory.
    fn file(&self) -> PathBuf {
        self.d().join("cases.json")
    }

    /// Writes the case file with this bed's commit and `cases`.
    fn write_cases(&self, cases: &[Value]) {
        self.write_file(&json!({"ansible_commit": self.commit, "cases": cases}));
    }

    /// Writes `value` as the case file.
    fn write_file(&self, value: &Value) {
        std::fs::write(self.file(), serde_json::to_string_pretty(value).unwrap()).unwrap();
    }

    /// The directory of `case` in the run of these tests.
    fn case_dir(&self, case: &str) -> PathBuf {
        self.d().join("target/harness").join(LABEL).join(case)
    }

    /// The stub machine provider's place: the runner's default.
    fn provider(&self) -> PathBuf {
        self.d().join("tests/machine-provider")
    }
}

/// A start directory with everything the two cases of [`web`] and [`db`]
/// name: the Ansible source `checkout` with one commit, the vars file, the
/// pre-seed and the differences file of `web`, and the stub site `site`,
/// whose runs change nothing. It has no machine provider, no `ssh` and no
/// `ansible-playbook`, and no case file yet.
fn bed() -> Bed {
    let sb = sandbox();
    let d = sb.path();
    let repo = d.join("checkout");
    put(&repo, "inventories/group_vars/all", "pkg: example\n");
    put(
        &repo,
        "playbooks/site.yml",
        "- name: Site\n  hosts: all\n  roles:\n    - db\n",
    );
    put(&repo, "roles/web/tasks/main.yml", "[]\n");
    put(&repo, "roles/db/tasks/main.yml", "[]\n");
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["add", "--all"]);
    git(&repo, &["commit", "--quiet", "--message", "the one commit"]);
    let commit = git(&repo, &["rev-parse", "HEAD"]);
    put(d, "vars/web.toml", "pkg = \"example\"\n");
    put(d, "pre-seed/web.sh", PRE_SEED);
    put(d, "differences/web.json", DIFFERENCES);
    site_stub(d);
    write_log(&d.join("next.jsonl"), &site_run_log(0, 0));
    Bed { sb, commit }
}

/// The stubs of a run that brings machines up, in the start directory: the
/// machine provider at the default place, an `ssh` that answers a pre-seed
/// and the captures, and an `ansible-playbook`. The machines hold
/// `states`, in the order they are brought up.
fn stubs(b: &Bed, states: &[&str]) {
    let d = b.d();
    machine_provider(&b.provider(), &d.join("order"));
    seeding_ssh(d, &b.provider());
    ansible_stub(d);
    for (i, state) in states.iter().enumerate() {
        std::fs::write(d.join(format!("state{}", i + 1)), state).unwrap();
    }
    std::fs::write(d.join("versions"), VERSIONS).unwrap();
}

/// A case with every key: roles and a play name, a vars file, extra vars, a
/// user to capture, a pre-seed, a differences file and a distro.
fn web() -> Value {
    json!({
        "name": "web",
        "playbook": "web",
        "vars": "vars/web.toml",
        "ansible": {"roles": ["web", "db"], "play": PLAY},
        "inventory_dir": "inventories",
        "extra_vars": {"pkg": "example"},
        "users": ["bot"],
        "pre_seed": "pre-seed/web.sh",
        "differences": "differences/web.json",
        "distro": "ubuntu2404"
    })
}

/// A case with the required keys only, whose Ansible side is a playbook of
/// the source.
fn db() -> Value {
    json!({
        "name": "db",
        "playbook": "db",
        "ansible": {"playbook": "playbooks/site.yml"},
        "inventory_dir": "inventories"
    })
}

/// `case` with `key` set to `value`.
fn with(mut case: Value, key: &str, value: Value) -> Value {
    case[key] = value;
    case
}

/// The state of a machine that holds [`ZSH`] too.
fn with_zsh() -> String {
    format!("{STATE}{ZSH}\n")
}

/// What a run of the case-file runner printed, and its exit code.
struct Ran {
    code: u8,
    out: String,
}

impl Ran {
    /// The lines after the runner's first, `run <label>: ...`.
    fn lines(&self) -> Vec<&str> {
        self.out.lines().skip(1).collect()
    }
}

/// The case-file runner's function of its inputs, in this process: started
/// as `harness-compare` with `args` in `d`, with the providers at their
/// default places under `d`.
fn run(d: &Path, args: &[&str]) -> Ran {
    let args: Vec<String> = std::iter::once("harness-compare")
        .chain(args.iter().copied())
        .map(String::from)
        .collect();
    let providers = Providers::resolve(d, None, None);
    let mut out = Vec::new();
    let code = cases::run_with(&args, d, &providers, LABEL, &mut out);
    Ran {
        code,
        out: String::from_utf8(out).unwrap(),
    }
}

/// [`run`] with the case file, the stub site and the checkout of a [`bed`],
/// each by its path from the start directory, and then `names`.
fn compare(d: &Path, names: &[&str]) -> Ran {
    let mut args = vec![
        "--cases",
        "cases.json",
        "--site",
        "site",
        "--ansible",
        "checkout",
    ];
    args.extend_from_slice(names);
    run(d, &args)
}

fn child_dir() -> Option<PathBuf> {
    std::env::var_os(CHILD_DIR).map(PathBuf::from)
}

#[test]
#[ignore = "a child process of the case-file runner's tests"]
fn child_runs_the_case_file_runner() {
    let Some(d) = child_dir() else {
        return;
    };
    let names = read(&d, "names");
    let names: Vec<&str> = names.lines().collect();
    let r = compare(&d, &names);
    std::fs::write(d.join("runner.out"), r.out).unwrap();
    std::fs::write(d.join("runner.code"), r.code.to_string()).unwrap();
}

/// [`compare`] in a child whose PATH starts with the start directory, so
/// the `ssh` and the `ansible-playbook` a case starts are the stubs.
fn compare_in_child(d: &Path, names: &[&str]) -> Ran {
    let listed: String = names.iter().map(|n| format!("{n}\n")).collect();
    std::fs::write(d.join("names"), listed).unwrap();
    let mut ch = ChildTest::start(
        d,
        "child_runs_the_case_file_runner",
        &[(CHILD_DIR, d.as_os_str())],
        Some(d),
    );
    let st = ch.wait("the child test to finish");
    let child = ch.output();
    assert!(
        st.success() && child.contains("1 passed"),
        "the child failed:\n{child}"
    );
    Ran {
        code: read(d, "runner.code").parse().unwrap(),
        out: read(d, "runner.out"),
    }
}

/// The calls the stubs appended to `order`, in order.
fn order(d: &Path) -> Vec<String> {
    std::fs::read_to_string(d.join("order"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Nothing was started in `b`: the provider was never called, no stub ran,
/// no run was announced and no file of a run was written.
fn assert_nothing_started(b: &Bed, r: &Ran) {
    assert!(calls(&b.provider()).is_empty(), "{}", r.out);
    assert!(!b.d().join("order").exists(), "{}", r.out);
    assert!(!b.d().join("target").exists(), "{}", r.out);
    assert!(!r.out.contains("run 2026"), "{}", r.out);
    assert!(!r.out.contains("start "), "{}", r.out);
}

/// The calls of one comparison that has a pre-seed, and of one that has none.
const SEEDED: &[&str] = &[
    "up",
    "pre-seed",
    "ansible",
    "ansible",
    "ssh state",
    "ssh versions",
    "down",
    "up",
    "pre-seed",
    "site",
    "site",
    "ssh state",
    "ssh versions",
    "down",
];
const UNSEEDED: &[&str] = &[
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
    "down",
];

/// The stub provider's calls for the two machines of `case`: each `up` asks
/// for 1 GiB, names no disk and gives the case's directory.
fn two_machines(b: &Bed, case: &str) -> Vec<String> {
    let name = format!("{}-{LABEL}", case.replace('_', "-"));
    let up = format!(
        "[up][--name][{name}][--memory-gib][1][--out][{}]",
        b.case_dir(case).display()
    );
    let down = format!("[down][--name][{name}]");
    vec![up.clone(), down.clone(), up, down]
}

// ---- a run ----

#[test]
fn a_case_with_a_pre_seed_and_roles_makes_every_call_in_order_and_says_the_answer() {
    let b = bed();
    let d = b.d();
    // the site's machine holds one more line, which the differences file
    // writes down for the distro the case names
    stubs(&b, &[STATE, &with_zsh()]);
    std::fs::write(d.join("changed1"), "5").unwrap();
    std::fs::write(d.join("changed2"), "1").unwrap();
    write_log(&d.join("next1.jsonl"), &site_run_log(0, 3));
    write_log(&d.join("next2.jsonl"), &site_run_log(0, 2));
    b.write_cases(&[web()]);
    let r = compare_in_child(d, &["web"]);
    assert_eq!(r.code, 0, "{}", r.out);

    let mut whole = vec!["check"];
    whole.extend_from_slice(SEEDED);
    assert_eq!(order(d), strings(&whole), "{}", r.out);
    assert_eq!(
        r.out.lines().next().unwrap(),
        format!(
            "run {LABEL}: 1 case, files under {}",
            d.join("target/harness").join(LABEL).display()
        )
    );
    // after the two counts, the answer's text face, indented
    assert_eq!(
        r.lines(),
        vec![
            "start web",
            "the second Ansible run changed 1",
            "the second site run changed 2",
            "  Same, except 1 difference already written down.",
            "    the site installs zsh",
            "      telepatch   pip: zsh amd64",
            "",
            "  Nothing else differs.",
            "",
            "  Versions (never change the verdict): identical.",
            "PASS web",
            "1 passed, 0 failed",
        ]
    );

    // two machines of the case's name, 1 GiB each, one after the other
    let case = b.case_dir("web");
    let mut provider = vec!["[check]".to_string()];
    provider.extend(two_machines(&b, "web"));
    assert_eq!(calls(&b.provider()), provider);
    // each machine's first ssh call is the pre-seed, with the script's own
    // bytes, and its capture adds the case's user
    let state = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s -- --users bot]";
    assert_eq!(
        calls(&d.join("ssh")),
        strings(&[
            PRE_SEED_CALL,
            state,
            VERSIONS_CALL,
            PRE_SEED_CALL,
            state,
            VERSIONS_CALL
        ])
    );
    for n in 1..=2 {
        assert_eq!(
            read(d, &format!("pre-seed.got{n}")),
            PRE_SEED,
            "machine {n}"
        );
    }
    // Ansible ran twice in the export of the commit, with the playbook the
    // harness wrote from the roles and the inventory inside the export's
    // inventory directory, and with the case's extra vars
    let export = case.join("ansible-src");
    let inventory = export.join("inventories/harness-inventory.yml");
    let ansible = format!(
        "[--inventory][{}][harness-playbook.yml][--extra-vars][{{\"pkg\":\"example\"}}]",
        inventory.display()
    );
    assert_eq!(
        calls(&d.join("ansible-playbook")),
        vec![ansible.clone(), ansible]
    );
    let pwd = format!("{}\n", export.display());
    assert_eq!(read(d, "ansible.pwd"), format!("{pwd}{pwd}"));
    assert_eq!(read(&export, "harness-playbook.yml"), WRITTEN);
    assert!(
        read(&export, "inventories/harness-inventory.yml").contains(&format!("    web-{LABEL}:\n"))
    );
    assert_eq!(
        read(&export, "inventories/group_vars/all"),
        "pkg: example\n"
    );
    // the site ran twice, with the vars file by its absolute path after --log
    assert_eq!(
        calls(&d.join("site")),
        (1..=2)
            .map(|n| format!(
                "[run][web][--host][bot@192.0.2.10][--ssh-option][IdentitiesOnly=yes]\
                 [--log][{}][--vars][{}]",
                case.join(format!("run{n}.jsonl")).display(),
                d.join("vars/web.toml").display()
            ))
            .collect::<Vec<_>>()
    );
    for side in ["ansible", "telepatch"] {
        assert!(
            case.join(format!("{side}.pre-seed.log")).is_file(),
            "{side}"
        );
        assert!(case.join(format!("{side}.state")).is_file(), "{side}");
    }
}

#[test]
fn two_cases_each_get_their_own_two_machines_one_up_at_a_time_and_check_runs_once() {
    let b = bed();
    let d = b.d();
    stubs(&b, &[STATE, &with_zsh(), STATE, STATE]);
    b.write_cases(&[web(), db()]);
    let r = compare_in_child(d, &[]);
    assert_eq!(r.code, 0, "{}", r.out);
    assert!(r.out.contains("PASS web\n"), "{}", r.out);
    assert!(r.out.contains("PASS db\n"), "{}", r.out);
    assert!(r.out.ends_with("2 passed, 0 failed\n"), "{}", r.out);
    // a case with no written-down difference says the plain answer
    assert!(
        r.out.contains("the second site run changed 0\n  Same.\n"),
        "{}",
        r.out
    );

    let mut whole = vec!["check"];
    whole.extend_from_slice(SEEDED);
    whole.extend_from_slice(UNSEEDED);
    assert_eq!(order(d), strings(&whole), "{}", r.out);
    // four ups and four downs, named from the two cases, after one check
    let mut provider = vec!["[check]".to_string()];
    provider.extend(two_machines(&b, "web"));
    provider.extend(two_machines(&b, "db"));
    let called = calls(&b.provider());
    assert_eq!(called, provider);
    // never two up at once
    let mut up = 0;
    for call in &called {
        if call.starts_with("[up]") {
            up += 1;
        } else if call.starts_with("[down]") {
            up -= 1;
        }
        assert!((0..=1).contains(&up), "{called:#?}");
    }
    assert_eq!(up, 0, "{called:#?}");

    // the second case's Ansible side is a playbook of the source, run in the
    // export of its own directory; it has no extra vars and no vars file
    let case = b.case_dir("db");
    let inventory = case.join("ansible-src/inventories/harness-inventory.yml");
    let ansible = format!(
        "[--inventory][{}][playbooks/site.yml][--extra-vars][{{}}]",
        inventory.display()
    );
    assert_eq!(
        calls(&d.join("ansible-playbook"))[2..],
        [ansible.clone(), ansible]
    );
    assert!(!case.join("ansible-src/harness-playbook.yml").exists());
    assert_eq!(
        calls(&d.join("site"))[2..],
        [1, 2].map(|n| format!(
            "[run][db][--host][bot@192.0.2.10][--ssh-option][IdentitiesOnly=yes][--log][{}]",
            case.join(format!("run{n}.jsonl")).display()
        ))
    );
    // and its captures name no user
    let state = "[-T][-o][IdentitiesOnly=yes][bot@192.0.2.10][sudo -n sh -s --]";
    assert_eq!(
        calls(&d.join("ssh"))[6..],
        strings(&[state, VERSIONS_CALL, state, VERSIONS_CALL])
    );
}

#[test]
fn a_failing_case_does_not_stop_the_next_and_the_exit_is_1() {
    let b = bed();
    let d = b.d();
    // the first case's pre-seed fails on its first machine, which is taken
    // down; the second case then gets its own two
    stubs(&b, &[STATE, STATE, STATE]);
    std::fs::write(d.join("pre-seed.fails1"), "").unwrap();
    b.write_cases(&[web(), with(db(), "pre_seed", json!("pre-seed/web.sh"))]);
    let r = compare_in_child(d, &[]);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(
        r.out.contains(&format!(
            "FAIL web: the pre-seed script {} failed on the ansible machine bot@192.0.2.10 \
             (exit status: 3); what it printed is in {}\n",
            d.join("pre-seed/web.sh").display(),
            b.case_dir("web").join("ansible.pre-seed.log").display()
        )),
        "{}",
        r.out
    );
    assert!(r.out.contains("start db\n"), "{}", r.out);
    assert!(r.out.contains("PASS db\n"), "{}", r.out);
    assert!(r.out.ends_with("1 passed, 1 failed\n"), "{}", r.out);
    let mut whole = vec!["check", "up", "pre-seed", "down"];
    whole.extend_from_slice(SEEDED);
    assert_eq!(order(d), strings(&whole), "{}", r.out);
}

#[test]
fn an_answer_that_does_not_pass_fails_its_case_with_the_answers_text() {
    let b = bed();
    let d = b.d();
    // both machines hold the same: the written-down difference did not happen
    stubs(&b, &[STATE, STATE]);
    b.write_cases(&[web()]);
    let r = compare_in_child(d, &["web"]);
    assert_eq!(r.code, 1, "{}", r.out);
    assert!(
        r.out.contains(&format!(
            "FAIL web: the comparison of the captures in {} does not pass:\n  \
             A written-down difference did not happen.\n    the site installs zsh\n",
            b.case_dir("web").display()
        )),
        "{}",
        r.out
    );
    assert!(r.out.ends_with("0 passed, 1 failed\n"), "{}", r.out);
}

#[test]
fn with_no_machine_provider_a_case_fails_with_the_runners_one_line() {
    let b = bed();
    let d = b.d();
    b.write_cases(&[web()]);
    let r = compare(d, &[]);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(
        r.lines(),
        vec![
            "start web".to_string(),
            format!(
                "FAIL web: no machine provider at {}",
                d.join("tests/machine-provider").display()
            ),
            "0 passed, 1 failed".to_string(),
        ]
    );
    assert!(calls(&d.join("site")).is_empty());
}

// ---- which cases run ----

/// The lines of `out` that start a case, without the word.
fn started(out: &str) -> Vec<&str> {
    out.lines()
        .filter_map(|l| l.strip_prefix("start "))
        .collect()
}

#[test]
fn named_cases_run_in_the_order_named_by_their_whole_names_and_none_named_runs_all() {
    // no provider: each case that is started fails with the runner's one
    // line, and nothing more runs
    let b = bed();
    let d = b.d();
    b.write_cases(&[
        db(),
        with(db(), "name", json!("web_extra")),
        web(),
        with(db(), "name", json!("last")),
    ]);
    let r = compare(d, &[]);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(started(&r.out), ["db", "web_extra", "web", "last"]);
    assert!(r.out.ends_with("0 passed, 4 failed\n"), "{}", r.out);

    // a name is a whole name: web is not web_extra, and the order is the
    // command line's, not the file's
    let r = compare(d, &["last", "web", "db"]);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(started(&r.out), ["last", "web", "db"]);
    assert!(
        r.out
            .starts_with(&format!("run {LABEL}: 3 cases, files under ")),
        "{}",
        r.out
    );
    assert!(!r.out.contains("web_extra"), "{}", r.out);
}

#[test]
fn a_name_the_file_does_not_have_is_exit_2_and_lists_the_files_names() {
    let b = bed();
    let d = b.d();
    machine_provider(&b.provider(), &d.join("order"));
    b.write_cases(&[web(), db()]);
    let r = compare(d, &["web", "we", "dbs"]);
    assert_eq!(r.code, 2, "{}", r.out);
    assert_eq!(
        r.out,
        format!(
            "the case file {} has no case \"we\", \"dbs\"; its cases are: web, db\n",
            b.file().display()
        )
    );
    // nothing ran, the case that was named rightly included
    assert_nothing_started(&b, &r);
}

#[test]
fn list_prints_the_names_in_the_files_order_and_needs_only_the_case_file() {
    let b = bed();
    let d = b.d();
    machine_provider(&b.provider(), &d.join("order"));
    b.write_cases(&[
        web(),
        db(),
        with(db(), "name", json!("a_first_by_the_alphabet")),
    ]);
    let names = "web\ndb\na_first_by_the_alphabet\n";
    let r = run(d, &["--cases", "cases.json", "--list"]);
    assert_eq!((r.code, r.out.as_str()), (0, names));
    assert_nothing_started(&b, &r);
    // a site and a checkout given with it are not looked at
    for args in [
        ["--list", "--cases", "cases.json", "--site", "no-such-site"],
        [
            "--cases",
            "cases.json",
            "--ansible",
            "no-such-checkout",
            "--list",
        ],
    ] {
        let r = run(d, &args);
        assert_eq!((r.code, r.out.as_str()), (0, names), "{args:?}");
    }
    // nor are the files its cases name
    std::fs::remove_file(d.join("vars/web.toml")).unwrap();
    let r = run(d, &["--cases", "cases.json", "--list"]);
    assert_eq!((r.code, r.out.as_str()), (0, names));
    assert_nothing_started(&b, &r);
}

#[test]
fn a_usage_error_is_exit_2_with_one_line_of_why_and_the_usage_line() {
    let b = bed();
    let d = b.d();
    machine_provider(&b.provider(), &d.join("order"));
    b.write_cases(&[web(), db()]);
    let all = [
        "--cases",
        "cases.json",
        "--site",
        "site",
        "--ansible",
        "checkout",
    ];
    let plus =
        |more: &[&'static str]| -> Vec<&'static str> { all.iter().chain(more).copied().collect() };
    for (args, why) in [
        (vec![], "--cases is missing"),
        (vec!["web"], "--cases is missing"),
        (vec!["--list"], "--cases is missing"),
        (vec!["--cases"], "--cases needs a value"),
        (vec!["--cases", "--list"], "--cases needs a value"),
        (
            vec!["--cases", "cases.json", "--site"],
            "--site needs a value",
        ),
        (plus(&["--ansible", ""]), "--ansible is given twice"),
        (vec!["--cases", ""], "--cases needs a value"),
        (vec!["--cases", "cases.json"], "--site is missing"),
        (
            vec!["--cases", "cases.json", "--ansible", "checkout"],
            "--site is missing",
        ),
        (
            vec!["--cases", "cases.json", "--site", "site"],
            "--ansible is missing",
        ),
        (plus(&["--cases", "other.json"]), "--cases is given twice"),
        (plus(&["--site", "site"]), "--site is given twice"),
        (plus(&["--ansible", "checkout"]), "--ansible is given twice"),
        (
            vec!["--cases", "cases.json", "--list", "--list"],
            "--list is given twice",
        ),
        (plus(&["--keep"]), "unknown argument \"--keep\""),
        (
            plus(&["--memory-gib", "2"]),
            "unknown argument \"--memory-gib\"",
        ),
        (
            plus(&["--cases=cases.json"]),
            "unknown argument \"--cases=cases.json\"",
        ),
        (plus(&["web", ""]), "a name is empty"),
        (
            plus(&["web", "db", "web"]),
            "the name \"web\" is given twice",
        ),
        (
            vec!["--cases", "cases.json", "--list", "web"],
            "--list takes no name: it prints every name of the file",
        ),
    ] {
        let r = run(d, &args);
        assert_eq!(r.code, 2, "{args:?}: {}", r.out);
        assert_eq!(r.out, format!("{why}\n{USAGE}\n"), "{args:?}");
        assert_nothing_started(&b, &r);
    }
}

#[test]
fn the_built_binary_is_the_same_runner_from_the_directory_it_is_started_in() {
    let b = bed();
    let d = b.d();
    b.write_cases(&[web(), db()]);
    let start = |args: &[&str]| {
        let o = Command::new(BINARY)
            .args(args)
            .current_dir(d)
            .env_remove("TP_MACHINE_PROVIDER")
            .env_remove("TP_DOCKER_PROVIDER")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        )
    };
    assert_eq!(
        start(&["--cases", "cases.json", "--list"]),
        (Some(0), "web\ndb\n".to_string())
    );
    let (code, out) = start(&[]);
    assert_eq!(code, Some(2), "{out}");
    assert_eq!(
        out,
        format!(
            "--cases is missing\n{}\n",
            USAGE.replace("harness-compare", BINARY)
        )
    );
    // a missing input is exit 2 too, by its path from that directory
    let (code, out) = start(&[
        "--cases",
        "cases.json",
        "--site",
        "no-such-site",
        "--ansible",
        "checkout",
    ]);
    assert_eq!(code, Some(2), "{out}");
    assert_eq!(
        out,
        format!("no site binary at {}\n", d.join("no-such-site").display())
    );
    // with everything there and no provider, the run is the runner's: its
    // label is from the clock, and the provider's place is under that directory
    let (code, out) = start(&[
        "--cases",
        "cases.json",
        "--site",
        "site",
        "--ansible",
        "checkout",
        "db",
    ]);
    assert_eq!(code, Some(1), "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 4, "{out}");
    let label = lines[0]
        .strip_prefix("run ")
        .and_then(|l| l.split(':').next())
        .unwrap_or_else(|| panic!("{out}"));
    assert_eq!(
        lines[0],
        format!(
            "run {label}: 1 case, files under {}",
            d.join("target/harness").join(label).display()
        )
    );
    assert_eq!(label.len(), LABEL.len(), "{out}");
    assert_eq!(
        lines[1..],
        [
            "start db".to_string(),
            format!(
                "FAIL db: no machine provider at {}",
                d.join("tests/machine-provider").display()
            ),
            "0 passed, 1 failed".to_string(),
        ]
    );
}

// ---- the case file, read strictly ----

/// The refusal of the case file `value`, as `--list` prints it: exit 2, and
/// one line that starts by naming the file. What follows that start.
fn refused(b: &Bed, value: &Value) -> String {
    b.write_file(value);
    let r = run(b.d(), &["--cases", "cases.json", "--list"]);
    assert_eq!(r.code, 2, "{value}: {}", r.out);
    let start = format!("the case file {} is refused: ", b.file().display());
    let why = r
        .out
        .strip_prefix(&start)
        .and_then(|w| w.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("{value}: {}", r.out));
    assert!(!why.contains('\n'), "{}", r.out);
    why.to_string()
}

/// [`refused`] for a file of this bed's commit and `cases`.
fn refused_cases(b: &Bed, cases: &[Value]) -> String {
    refused(b, &json!({"ansible_commit": b.commit, "cases": cases}))
}

#[test]
fn a_key_the_case_file_does_not_know_is_refused_naming_the_file_and_the_key() {
    let b = bed();
    // at the top
    let why = refused(
        &b,
        &json!({"ansible_commit": b.commit, "cases": [web()], "site": "site"}),
    );
    assert!(why.starts_with("unknown field `site`, expected "), "{why}");
    // in a case: there is no key for memory or for disk
    for key in ["memory_gib", "disk_gib", "preseed", "roles"] {
        let why = refused_cases(&b, &[db(), with(web(), key, json!(2))]);
        assert!(
            why.starts_with(&format!("unknown field `{key}`, expected one of ")),
            "{why}"
        );
        // the keys a case has are named with it
        for known in ["`name`", "`inventory_dir`", "`pre_seed`", "`distro`"] {
            assert!(why.contains(known), "{why}");
        }
    }
    // in the Ansible object
    let ansible = json!({"roles": ["web"], "play": PLAY, "tags": ["fast"]});
    let why = refused_cases(&b, &[with(web(), "ansible", ansible)]);
    assert!(
        why.starts_with("unknown field `tags`, expected one of "),
        "{why}"
    );
    for known in ["`playbook`", "`roles`", "`play`"] {
        assert!(why.contains(known), "{why}");
    }
}

#[test]
fn a_refused_case_file_stops_a_run_too_with_nothing_started() {
    let b = bed();
    let d = b.d();
    machine_provider(&b.provider(), &d.join("order"));
    b.write_cases(&[with(web(), "memory_gib", json!(2))]);
    let r = compare(d, &["web"]);
    assert_eq!(r.code, 2, "{}", r.out);
    assert!(
        r.out.starts_with(&format!(
            "the case file {} is refused: unknown field `memory_gib`, expected one of ",
            b.file().display()
        )),
        "{}",
        r.out
    );
    assert_eq!(r.out.lines().count(), 1, "{}", r.out);
    assert_nothing_started(&b, &r);
}

#[test]
fn a_file_that_is_not_the_one_object_or_lacks_a_required_key_is_refused() {
    let b = bed();
    for (text, want) in [
        ("", "EOF while parsing"),
        ("[]", "it is not a JSON object"),
        ("\"cases.json\"", "it is not a JSON object"),
        (
            "{\"ansible_commit\": \"main\", \"cases\": [[\"web\"]]}",
            "case 1 is not a JSON object",
        ),
        ("{\"cases\": []}", "missing field `ansible_commit`"),
        ("{\"ansible_commit\": \"main\"}", "missing field `cases`"),
        (
            "{\"ansible_commit\": \"main\", \"cases\": [], \"cases\": []}",
            "duplicate field `cases`",
        ),
    ] {
        std::fs::write(b.file(), text).unwrap();
        let r = run(b.d(), &["--cases", "cases.json", "--list"]);
        assert_eq!(r.code, 2, "{text}: {}", r.out);
        let start = format!("the case file {} is refused: ", b.file().display());
        assert!(
            r.out.starts_with(&start) && r.out.contains(want),
            "{text}: {}",
            r.out
        );
    }
    for key in ["name", "playbook", "ansible", "inventory_dir"] {
        let mut case = web();
        case.as_object_mut().unwrap().remove(key);
        let why = refused_cases(&b, &[case]);
        assert!(why.starts_with(&format!("missing field `{key}`")), "{why}");
    }
    // every other key of a case can be left out
    b.write_cases(&[db()]);
    let r = run(b.d(), &["--cases", "cases.json", "--list"]);
    assert_eq!((r.code, r.out.as_str()), (0, "db\n"));
}

#[test]
fn the_ansible_side_of_a_case_is_one_form_or_the_other() {
    let b = bed();
    let case = |ansible: Value| [db(), with(web(), "ansible", ansible)];
    let one_or_the_other =
        "case \"web\": ansible has a playbook and also roles or a play: it is one or the other";
    for (ansible, why) in [
        (
            json!({"playbook": "playbooks/site.yml", "roles": ["web"], "play": PLAY}),
            one_or_the_other,
        ),
        (
            json!({"playbook": "playbooks/site.yml", "roles": ["web"]}),
            one_or_the_other,
        ),
        (
            json!({"playbook": "playbooks/site.yml", "play": PLAY}),
            one_or_the_other,
        ),
        (
            json!({}),
            "case \"web\": ansible has neither a playbook nor roles with a play",
        ),
        (
            json!({"roles": ["web"]}),
            "case \"web\": ansible has roles and no play",
        ),
        (
            json!({"play": PLAY}),
            "case \"web\": ansible has a play and no roles",
        ),
        // what the Ansible side itself refuses, by the case's name
        (
            json!({"roles": [], "play": PLAY}),
            "case \"web\": the play \"The roles of the web case\" has no role",
        ),
        (
            json!({"roles": ["web", "two words"], "play": PLAY}),
            "case \"web\": the role name \"two words\" is refused: a role name is letters, \
             digits, _, - and ., and starts with a letter, a digit or _",
        ),
        (
            json!({"roles": ["web"], "play": ""}),
            "case \"web\": the play name \"\" is refused: a play name is not empty and holds \
             no control character",
        ),
        (
            json!({"playbook": "../site.yml"}),
            "case \"web\": the playbook path \"../site.yml\" is refused: it is a path inside \
             the export, not from / and with no . or .. in it",
        ),
    ] {
        assert_eq!(refused_cases(&b, &case(ansible.clone())), why, "{ansible}");
    }
    // the Ansible object is an object: neither a path nor a list stands for one
    for ansible in [
        json!("playbooks/site.yml"),
        json!(["playbooks/site.yml", null, null]),
    ] {
        assert_eq!(
            refused_cases(&b, &case(ansible)),
            "case 2: ansible is not a JSON object"
        );
    }
}

#[test]
fn a_case_name_the_runner_would_refuse_a_name_given_twice_and_no_case_are_refused() {
    let b = bed();
    assert_eq!(refused_cases(&b, &[]), "it holds no case");
    for name in ["", "Web", "web.1", "-web", "_web", "two words", "web/db"] {
        assert_eq!(
            refused_cases(&b, &[db(), with(web(), "name", json!(name))]),
            format!("case {name:?}: {NAME_RULE}")
        );
    }
    assert_eq!(
        refused_cases(&b, &[web(), db(), with(db(), "name", json!("web"))]),
        "case \"web\" is given twice"
    );
    // the names the runner takes
    b.write_cases(&[
        with(db(), "name", json!("0_a-b")),
        with(db(), "name", json!("web_2_reboot_fix")),
    ]);
    let r = run(b.d(), &["--cases", "cases.json", "--list"]);
    assert_eq!((r.code, r.out.as_str()), (0, "0_a-b\nweb_2_reboot_fix\n"));
}

#[test]
fn a_value_of_a_case_that_cannot_be_used_is_refused_naming_the_file_and_the_case() {
    let b = bed();
    for (key, value, why) in [
        (
            "extra_vars",
            json!(["pkg=example"]),
            "case \"web\": extra_vars is not a JSON object: [\"pkg=example\"]",
        ),
        (
            "extra_vars",
            json!(null),
            "case \"web\": extra_vars is not a JSON object: null",
        ),
        (
            "inventory_dir",
            json!("/etc/ansible"),
            "case \"web\": the inventory directory \"/etc/ansible\" is refused: it is a path \
             inside the export, not from / and with no . or .. in it",
        ),
        ("playbook", json!(""), "case \"web\": playbook is empty"),
    ] {
        assert_eq!(
            refused_cases(&b, &[db(), with(web(), key, value.clone())]),
            why,
            "{key}: {value}"
        );
    }
    // a value of the wrong type is serde's refusal
    for (key, value) in [
        ("users", json!("bot")),
        ("vars", json!(["vars/web.toml"])),
        ("distro", json!(2404)),
    ] {
        let why = refused_cases(&b, &[with(web(), key, value)]);
        assert!(why.starts_with("invalid type: "), "{key}: {why}");
    }
    // the commit is the file's, not a case's
    for commit in ["", "two words", "--output=x"] {
        assert_eq!(
            refused(&b, &json!({"ansible_commit": commit, "cases": [web()]})),
            format!(
                "ansible_commit: the commit {commit:?} is refused: a commit is not empty, \
                 holds no whitespace and does not start with -"
            )
        );
    }
}

// ---- what is missing is refused before any machine is up ----

/// A [`bed`] with a machine provider that must never be called, and the
/// case file of [`web`] and [`db`].
fn guarded_bed() -> Bed {
    let b = bed();
    machine_provider(&b.provider(), &b.d().join("order"));
    b.write_cases(&[web(), db()]);
    b
}

/// The run is refused with exactly `lines`, exit 2 and nothing started.
fn assert_refused(b: &Bed, r: &Ran, lines: &[String]) {
    assert_eq!(r.code, 2, "{}", r.out);
    assert_eq!(r.out.lines().collect::<Vec<_>>(), lines, "{}", r.out);
    assert_nothing_started(b, r);
}

#[test]
fn a_case_file_that_is_not_there_is_refused_by_name() {
    let b = guarded_bed();
    let d = b.d();
    let no_file = format!("no case file at {}", d.join("no-such-cases.json").display());
    let r = run(
        d,
        &[
            "--cases",
            "no-such-cases.json",
            "--site",
            "site",
            "--ansible",
            "checkout",
        ],
    );
    assert_refused(&b, &r, std::slice::from_ref(&no_file));
    let r = run(d, &["--cases", "no-such-cases.json", "--list"]);
    assert_refused(&b, &r, std::slice::from_ref(&no_file));
    // a directory is not a case file
    let r = run(d, &["--cases", "vars", "--list"]);
    assert_refused(
        &b,
        &r,
        &[format!("no case file at {}", d.join("vars").display())],
    );
    // what can be looked at without the file's cases is, in the same refusal
    let r = run(
        d,
        &[
            "--cases",
            "no-such-cases.json",
            "--site",
            "no-such-site",
            "--ansible",
            "no-such-checkout",
        ],
    );
    assert_refused(
        &b,
        &r,
        &[
            no_file,
            format!("no site binary at {}", d.join("no-such-site").display()),
            format!(
                "no Ansible directory at {}",
                d.join("no-such-checkout").display()
            ),
        ],
    );
}

#[test]
fn a_site_binary_that_is_not_there_is_refused_by_name() {
    let b = guarded_bed();
    let d = b.d();
    let r = run(
        d,
        &[
            "--cases",
            "cases.json",
            "--site",
            "no-such-site",
            "--ansible",
            "checkout",
        ],
    );
    assert_refused(
        &b,
        &r,
        &[format!(
            "no site binary at {}",
            d.join("no-such-site").display()
        )],
    );
    // a directory is not a binary, and an absolute path is taken as it is
    let vars = d.join("vars");
    let r = run(
        d,
        &[
            "--cases",
            "cases.json",
            "--site",
            vars.to_str().unwrap(),
            "--ansible",
            "checkout",
        ],
    );
    assert_refused(&b, &r, &[format!("no site binary at {}", vars.display())]);
}

#[test]
fn a_checkout_that_is_not_there_or_is_no_checkout_is_refused_by_name() {
    let b = guarded_bed();
    let d = b.d();
    let r = run(
        d,
        &[
            "--cases",
            "cases.json",
            "--site",
            "site",
            "--ansible",
            "no-such-checkout",
        ],
    );
    assert_refused(
        &b,
        &r,
        &[format!(
            "no Ansible directory at {}",
            d.join("no-such-checkout").display()
        )],
    );
    // a directory that is no git checkout
    put(&d.join("plain"), ".git", "not a git directory\n");
    let r = run(
        d,
        &[
            "--cases",
            "cases.json",
            "--site",
            "site",
            "--ansible",
            "plain",
        ],
    );
    assert_eq!(r.code, 2, "{}", r.out);
    assert!(
        r.out.starts_with(&format!(
            "the Ansible directory {} is not a git checkout; git said: ",
            d.join("plain").display()
        )),
        "{}",
        r.out
    );
    assert_eq!(r.out.lines().count(), 1, "{}", r.out);
    assert_nothing_started(&b, &r);
}

#[test]
fn a_commit_the_checkout_does_not_have_is_refused_by_name_and_nothing_is_exported() {
    let b = guarded_bed();
    let d = b.d();
    b.write_file(&json!({"ansible_commit": NO_SUCH_COMMIT, "cases": [web(), db()]}));
    let r = compare(d, &[]);
    // once, not once for each case
    assert_refused(
        &b,
        &r,
        &[format!(
            "the Ansible checkout {} does not have the commit {NO_SUCH_COMMIT} \
             (nothing is fetched)",
            d.join("checkout").display()
        )],
    );
    // a branch of the checkout is a commit of it
    b.write_file(&json!({"ansible_commit": "main", "cases": [web(), db()]}));
    let r = run(
        d,
        &[
            "--cases",
            "cases.json",
            "--site",
            "no-such-site",
            "--ansible",
            "checkout",
        ],
    );
    assert_refused(
        &b,
        &r,
        &[format!(
            "no site binary at {}",
            d.join("no-such-site").display()
        )],
    );
}

#[test]
fn a_vars_file_a_pre_seed_or_a_differences_file_that_is_not_there_is_refused_by_name_and_case() {
    for (file, line) in [
        ("vars/web.toml", "case \"web\": no vars file at "),
        ("pre-seed/web.sh", "case \"web\": no pre-seed script at "),
        (
            "differences/web.json",
            "case \"web\": no differences file at ",
        ),
    ] {
        let b = guarded_bed();
        let d = b.d();
        std::fs::remove_file(d.join(file)).unwrap();
        let want = format!("{line}{}", d.join(file).display());
        let r = compare(d, &[]);
        assert_refused(&b, &r, std::slice::from_ref(&want));
        let r = compare(d, &["db", "web"]);
        assert_refused(&b, &r, &[want]);
    }
}

#[test]
fn everything_that_is_missing_is_listed_and_not_only_the_first() {
    let b = guarded_bed();
    let d = b.d();
    for file in ["vars/web.toml", "pre-seed/web.sh", "differences/web.json"] {
        std::fs::remove_file(d.join(file)).unwrap();
    }
    b.write_file(&json!({
        "ansible_commit": NO_SUCH_COMMIT,
        "cases": [
            web(),
            with(with(db(), "vars", json!("vars/db.toml")), "pre_seed", json!(d.join("no-such.sh")))
        ]
    }));
    let r = run(
        d,
        &[
            "--cases",
            "cases.json",
            "--site",
            "no-such-site",
            "--ansible",
            "checkout",
        ],
    );
    assert_refused(
        &b,
        &r,
        &[
            format!("no site binary at {}", d.join("no-such-site").display()),
            format!(
                "the Ansible checkout {} does not have the commit {NO_SUCH_COMMIT} \
                 (nothing is fetched)",
                d.join("checkout").display()
            ),
            format!(
                "case \"web\": no vars file at {}",
                d.join("vars/web.toml").display()
            ),
            format!(
                "case \"web\": no pre-seed script at {}",
                d.join("pre-seed/web.sh").display()
            ),
            format!(
                "case \"web\": no differences file at {}",
                d.join("differences/web.json").display()
            ),
            format!(
                "case \"db\": no vars file at {}",
                d.join("vars/db.toml").display()
            ),
            // a path of the case file that is absolute is taken as it is
            format!(
                "case \"db\": no pre-seed script at {}",
                d.join("no-such.sh").display()
            ),
        ],
    );
}

#[test]
fn a_case_that_was_not_picked_is_not_checked_for_its_files() {
    // no provider: a run that passes the checks fails each case it starts
    // with the runner's one line
    let b = bed();
    let d = b.d();
    b.write_cases(&[web(), db()]);
    std::fs::remove_file(d.join("vars/web.toml")).unwrap();
    let r = compare(d, &["db"]);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(started(&r.out), ["db"]);
    assert!(!r.out.contains("vars"), "{}", r.out);
    // its keys are still read strictly, as the whole file is
    b.write_cases(&[with(web(), "memory_gib", json!(2)), db()]);
    let r = compare(d, &["db"]);
    assert_eq!(r.code, 2, "{}", r.out);
    assert!(r.out.contains("unknown field `memory_gib`"), "{}", r.out);
}

#[test]
fn a_differences_file_that_would_be_refused_is_refused_before_any_machine_is_up() {
    let b = guarded_bed();
    let d = b.d();
    put(
        d,
        "differences/web.json",
        r#"[{"why": "", "adds": [{"section": "pip", "line": "zsh amd64"}]}]"#,
    );
    let r = compare(d, &["web"]);
    assert_refused(
        &b,
        &r,
        &[
            format!(
                "case \"web\": {}: the differences file is refused:",
                d.join("differences/web.json").display()
            ),
            "  entry 1: `why` is empty: say why the difference is intended".to_string(),
        ],
    );
}
