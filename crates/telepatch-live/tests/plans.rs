//! The fixture site's plans, pinned. Each of the site's five playbooks has
//! two snapshots under `tests/snapshots/`, both what the built binary
//! prints: `live-site plan <playbook> --distro ubuntu2404` is the plan's
//! sentences, and the same command with `--shell` is the working view, with
//! the windows, the op ids and the shell. Each is also what the crate's
//! library plans in this process. The two files under `vars/` hold the
//! playbooks' own defaults, so a plan with one is the plan without. Planning
//! starts no shell, no ssh and no machine.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use telepatch::Playbook;
use telepatch::facts::os::Os;
use telepatch::testing::{FixtureHost, plan_for, plan_for_playbook, plan_sentences};
use telepatch::vars::{load_file_for, load_for};
use telepatch_live::site::{self, Vars};

/// The built site binary.
const SITE: &str = env!("CARGO_BIN_EXE_live-site");
/// The distro the plans are pinned for.
const DISTRO: &str = "ubuntu2404";
/// The site's playbooks, in the order `live-site list` prints them.
const PLAYBOOKS: [&str; 5] = [
    "services",
    "reboot",
    "undo_fs",
    "local_user",
    "local_user_nologin",
];

/// What `live-site <args>` prints on stdout. It must exit 0.
fn site_prints(args: &[&str]) -> String {
    let out = Command::new(SITE)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("{SITE}: {e}"));
    assert!(
        out.status.success(),
        "live-site {args:?}: {}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// `live-site plan <name> --distro ubuntu2404 --shell`: the working view,
/// with the windows, the op lines and each op's script.
fn plan(name: &str) -> String {
    site_prints(&["plan", name, "--distro", DISTRO, "--shell"])
}

/// `live-site plan <name> --vars <file> --distro ubuntu2404 --shell`.
fn plan_with(name: &str, file: &Path) -> String {
    let file = file.to_str().unwrap();
    site_prints(&["plan", name, "--vars", file, "--distro", DISTRO, "--shell"])
}

/// `live-site plan <name> --distro ubuntu2404`: the plan's sentences.
fn sentences(name: &str) -> String {
    site_prints(&["plan", name, "--distro", DISTRO])
}

/// The library's playbook `name`.
fn playbook(name: &str) -> Playbook<Vars> {
    site::playbooks()
        .into_iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| panic!("the site has no playbook {name}"))
}

/// The crate's `vars/<name>`.
fn vars_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("vars")
        .join(name)
}

/// The plan's op lines, `  #<id> <kind> as ..`, one for each op.
fn op_lines(text: &str) -> Vec<&str> {
    text.lines().filter(|l| l.starts_with("  #")).collect()
}

/// The plan's ops: each op line with the lines under it, up to the next op
/// line.
fn ops(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.starts_with("  #") {
            out.push(String::new());
        }
        if let Some(op) = out.last_mut() {
            op.push_str(line);
            op.push('\n');
        }
    }
    out
}

/// The op lines of the ops that are not the same in the plans `a` and `b`,
/// which must hold the same number of ops.
fn changed_ops(a: &str, b: &str) -> Vec<String> {
    let (a, b) = (ops(a), ops(b));
    assert_eq!(a.len(), b.len(), "the two plans hold the same ops");
    a.iter()
        .zip(&b)
        .filter(|(x, y)| x != y)
        .map(|(x, _)| x.lines().next().unwrap().to_string())
        .collect()
}

/// Holds `live-site plan <name> --distro ubuntu2404 --shell` to
/// `tests/snapshots/plans__<name>__ubuntu2404.snap`.
fn pinned(name: &str) {
    let text = plan(name);
    insta::assert_snapshot!(format!("{name}__{DISTRO}"), text);
}

/// Holds `live-site plan <name> --distro ubuntu2404` to
/// `tests/snapshots/plans__<name>__ubuntu2404__sentences.snap`.
fn pinned_sentences(name: &str) {
    let text = sentences(name);
    insta::assert_snapshot!(format!("{name}__{DISTRO}__sentences"), text);
}

#[test]
fn the_site_lists_its_five_playbooks_in_their_order() {
    let listed = site_prints(&["list"]);
    assert_eq!(listed.lines().collect::<Vec<_>>(), PLAYBOOKS);
    let names: Vec<&str> = site::playbooks().iter().map(|p| p.name).collect();
    assert_eq!(names, PLAYBOOKS);
}

#[test]
fn the_plan_of_services_is_pinned() {
    pinned("services");
}

#[test]
fn the_plan_of_reboot_is_pinned() {
    pinned("reboot");
}

#[test]
fn the_plan_of_undo_fs_is_pinned() {
    pinned("undo_fs");
}

#[test]
fn the_plan_of_local_user_is_pinned() {
    pinned("local_user");
}

#[test]
fn the_plan_of_local_user_nologin_is_pinned() {
    pinned("local_user_nologin");
}

#[test]
fn the_sentences_of_services_are_pinned() {
    pinned_sentences("services");
}

#[test]
fn the_sentences_of_reboot_are_pinned() {
    pinned_sentences("reboot");
}

#[test]
fn the_sentences_of_undo_fs_are_pinned() {
    pinned_sentences("undo_fs");
}

#[test]
fn the_sentences_of_local_user_are_pinned() {
    pinned_sentences("local_user");
}

#[test]
fn the_sentences_of_local_user_nologin_are_pinned() {
    pinned_sentences("local_user_nologin");
}

#[test]
fn the_binary_prints_the_plan_the_library_makes() {
    for name in PLAYBOOKS {
        assert_eq!(
            plan(name),
            plan_for_playbook(DISTRO, &playbook(name), None),
            "{name}"
        );
    }
}

#[test]
fn the_binary_prints_the_sentences_the_library_makes() {
    for name in PLAYBOOKS {
        let pb = playbook(name);
        let vars: Vars = load_file_for(&pb, None).unwrap();
        let os = Os::fixture(DISTRO).unwrap();
        let host = FixtureHost::new(DISTRO, os, std::rc::Rc::new(vars));
        let text = sentences(name);
        assert_eq!(text, plan_sentences(&pb, &host), "{name}");
        // The sentences hold no window, no op line and no line of script.
        assert!(text.starts_with("ubuntu 24.04\n"), "{name}:\n{text}");
        assert!(text.ends_with("No host contacted.\n"), "{name}:\n{text}");
        assert!(op_lines(&text).is_empty(), "{name}:\n{text}");
        for line in text.lines() {
            assert!(!line.starts_with("window "), "{name}: {line:?}");
            assert!(!line.starts_with("      | "), "{name}: {line:?}");
        }
    }
}

#[test]
fn a_playbooks_default_beats_the_sections_own_and_a_vars_file_beats_both() {
    let pb = playbook("services");
    let own: Vars = load_for(&pb, "v", "").unwrap();
    assert_eq!(own.services.probe_description, "telepatch services probe");
    assert_eq!(
        Vars::default().services.probe_description,
        "telepatch probe (role default)"
    );
    let from_a_file: Vars = load_for(
        &pb,
        "v",
        "[services]\nprobe_description = \"from the file\"\n",
    )
    .unwrap();
    assert_eq!(from_a_file.services.probe_description, "from the file");
    assert_eq!(from_a_file.services.probe_conf, "probe=1\n");
}

#[test]
fn services_and_reboot_supply_defaults_and_no_other_playbook_does() {
    for p in site::playbooks() {
        let has = !p.defaults_toml().unwrap().is_empty();
        assert_eq!(
            has,
            p.name == "services" || p.name == "reboot",
            "{}",
            p.name
        );
    }
}

#[test]
fn the_services_vars_file_holds_the_playbooks_own_defaults() {
    let pb = playbook("services");
    let file = vars_file("services.toml");
    let own: Vars = load_file_for(&pb, None).unwrap();
    assert_eq!(own.services.probe_description, "telepatch services probe");
    assert_eq!(own.services.probe_conf, "probe=1\n");
    let from_the_file: Vars = load_file_for(&pb, Some(&file)).unwrap();
    assert_eq!(from_the_file, own);
    assert_eq!(plan_with("services", &file), plan("services"));
}

#[test]
fn the_description_is_one_units_content_and_the_conf_is_one_files() {
    let pb = playbook("services");
    let own: Vars = load_file_for(&pb, None).unwrap();
    let before = plan_for(DISTRO, &pb, own.clone());
    let mut described = own.clone();
    described.services.probe_description = "changed".into();
    let changed = changed_ops(&before, &plan_for(DISTRO, &pb, described));
    assert_eq!(changed.len(), 1, "{changed:#?}");
    assert!(
        changed[0].contains(" unit ")
            && changed[0].contains("file:/etc/systemd/system/tp-probe.service,"),
        "{}",
        changed[0]
    );
    let mut conf = own;
    conf.services.probe_conf = "probe=2\n".into();
    let changed = changed_ops(&before, &plan_for(DISTRO, &pb, conf));
    assert_eq!(changed.len(), 1, "{changed:#?}");
    assert!(
        changed[0].contains(" file ") && changed[0].contains("file:/etc/tp-probe.conf"),
        "{}",
        changed[0]
    );
}

#[test]
fn the_reboot_vars_file_holds_the_playbooks_own_defaults() {
    let pb = playbook("reboot");
    let file = vars_file("reboot.toml");
    let own: Vars = load_file_for(&pb, None).unwrap();
    assert_eq!(own.reboot.marked, "marked=1\n");
    assert_eq!(own.reboot.after, "after=1\n");
    let from_the_file: Vars = load_file_for(&pb, Some(&file)).unwrap();
    assert_eq!(from_the_file, own);
    assert_eq!(plan_with("reboot", &file), plan("reboot"));
}

#[test]
fn each_reboot_var_is_one_files_body_on_its_side_of_the_barrier() {
    let pb = playbook("reboot");
    let own: Vars = load_file_for(&pb, None).unwrap();
    let before = plan_for(DISTRO, &pb, own.clone());
    let mut marked = own.clone();
    marked.reboot.marked = "marked=2\n".into();
    let changed = changed_ops(&before, &plan_for(DISTRO, &pb, marked));
    assert_eq!(changed.len(), 1, "{changed:#?}");
    assert!(
        changed[0].contains("file:/etc/tp-reboot-marked") && changed[0].contains("needs_reboot"),
        "{}",
        changed[0]
    );
    let mut after = own;
    after.reboot.after = "after=2\n".into();
    let changed = changed_ops(&before, &plan_for(DISTRO, &pb, after));
    assert_eq!(changed.len(), 1, "{changed:#?}");
    assert!(
        changed[0].contains("file:/etc/tp-reboot-after") && !changed[0].contains("needs_reboot"),
        "{}",
        changed[0]
    );
    // the marked file, the barrier, then the file after it
    let at = |what: &str| {
        before
            .find(what)
            .unwrap_or_else(|| panic!("no {what:?} in\n{before}"))
    };
    assert!(
        at("file:/etc/tp-reboot-marked") < at("-- reboot if pending --")
            && at("-- reboot if pending --") < at("file:/etc/tp-reboot-after"),
        "{before}"
    );
}

#[test]
fn local_user_and_its_nologin_twin_run_both_ops_in_the_users_login_shell() {
    for (name, user) in [
        ("local_user", site::local_user::USER),
        ("local_user_nologin", site::local_user::NOLOGIN_USER),
    ] {
        let text = plan(name);
        let ops = op_lines(&text);
        assert_eq!(ops.len(), 2, "{name}:\n{text}");
        assert!(
            ops[0].contains("file:~/file-marker") && ops[0].contains(&format!("login:{user}")),
            "{name}: {}",
            ops[0]
        );
        assert!(
            ops[1].contains(" sh ") && ops[1].contains(&format!("login:{user}")),
            "{name}: {}",
            ops[1]
        );
    }
    assert_eq!(site::local_user::USER, "tpuser");
    assert_eq!(site::local_user::NOLOGIN_USER, "tpnologin");
}

#[test]
fn the_listing_is_the_last_op_of_undo_fs_and_writes_the_file_a_case_reads() {
    let text = plan("undo_fs");
    let ops = op_lines(&text);
    assert_eq!(ops.len(), 7, "{text}");
    let last = ops[ops.len() - 1];
    assert!(last.contains(" sh ") && last.contains("at_end"), "{last}");
    assert_eq!(site::undo_fs::MID_LISTING, "/root/tp-undo-fs-mid.txt");
    assert!(
        text.contains(&format!(" ) > {}\n", site::undo_fs::MID_LISTING)),
        "{text}"
    );
}

/// Every file under `dir`, a path from the crate's directory.
fn files_under(dir: &str, out: &mut Vec<PathBuf>) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let entries = std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            let sub = path.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap();
            files_under(sub.to_str().unwrap(), out);
        } else {
            out.push(path);
        }
    }
}

/// The site was written from playbooks of another repo, whose lines name
/// that repo, its scripts, the playbooks' names there and the steps that
/// made them. No line of the site, its vars, its snapshots or this file
/// does. Each word is built from pieces, so this file does not hold it.
#[test]
fn no_line_of_the_site_names_another_repo_its_scripts_or_a_step() {
    let words = [
        ["tp_", "basic"].concat(),
        ["tp-", "basic"].concat(),
        ["tp_", "roles"].concat(),
        ["services", "_vm"].concat(),
        ["reboot", "_vm"].concat(),
        ["test-", "vm"].concat(),
        ["scripts", "/"].concat(),
    ];
    let mut files = Vec::new();
    for dir in ["src/site", "src/bin", "vars", "tests/snapshots"] {
        files_under(dir, &mut files);
    }
    for file in ["src/lib.rs", "tests/plans.rs"] {
        files.push(Path::new(env!("CARGO_MANIFEST_DIR")).join(file));
    }
    assert!(files.len() >= 15, "{files:#?}");
    let mut hits = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        let shown = file.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap();
        // a step's id is a capital letter and a number; a snapshot's encoded
        // file bodies can hold one by chance, so they are read for the names
        // only
        let ids = file.extension().is_some_and(|e| e != "snap");
        for (i, line) in text.lines().enumerate() {
            for word in &words {
                if line.contains(word.as_str()) {
                    hits.push(format!("{}:{}: {word}", shown.display(), i + 1));
                }
            }
            if !ids {
                continue;
            }
            for w in line.split(|c: char| !c.is_ascii_alphanumeric()) {
                let mut chars = w.chars();
                let first = chars.next().is_some_and(|c| c.is_ascii_uppercase());
                if first && w.len() > 1 && chars.all(|c| c.is_ascii_digit()) {
                    hits.push(format!("{}:{}: {w}", shown.display(), i + 1));
                }
            }
        }
    }
    assert!(hits.is_empty(), "{hits:#?}");
}
