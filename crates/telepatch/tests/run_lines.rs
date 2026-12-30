//! A check and a run as one line per op, in the plan's words: what
//! `RunOpts { face: Face::Lines, .. }` writes to its stdout, and the closing
//! block `Report::closing` renders after it.
//!
//! A check's line is the host, the role and the subject the plan's sentences
//! give the op, then what a probe found: `will create`, `ok`, `not checked: ..`.
//! An apply's line is printed when an op ends, with the result. No line
//! holds a window number, an op id or a line of script; those stay in the
//! text `Face::Text` writes.
//!
//! Hosts are this machine through the local transport with the uid injected
//! as 0 (no sudo), each in a sandbox, with a fake `systemctl` first on PATH.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use askama::Template;
use telepatch::executor::{
    CheckOpts, Face, HostSpec, RunControls, RunOpts, Stdout, Target, run_with,
};
use telepatch::report::{HostStatus, Report, Verdict};
use telepatch::testing::Sandbox;
use telepatch::transport::local::LocalTransport;
use telepatch::{Host, Playbook, PlaybookFuture, Secret, TraceError, role, sh};

/// What a work directory reads as in a snapshot. A work directory's path
/// has this many characters ([`work_dir`]), so a column padded to the real
/// path lines up the same after the path is replaced.
const WORK: &str = "$WORK_DIR_OF_THIS_TEST";

/// The value no text may hold.
const VALUE: &str = "run-lines-secret-value";

/// A temp directory whose path is as long as [`WORK`], whatever the temp
/// directory of the machine is called: the columns of a line are padded to
/// the subjects, and a subject names a path under it.
fn work_dir() -> tempfile::TempDir {
    let base = std::env::temp_dir();
    let base = base.to_str().unwrap().trim_end_matches('/').to_string();
    let room = |base: &str| WORK.len().checked_sub(base.len() + "/tp".len());
    let (base, room) = match room(&base) {
        Some(n) if n >= 6 => (base, n),
        _ => ("/tmp".to_string(), room("/tmp").unwrap()),
    };
    let d = tempfile::Builder::new()
        .prefix("tp")
        .rand_bytes(room)
        .tempdir_in(&base)
        .unwrap();
    assert_eq!(d.path().to_str().unwrap().len(), WORK.len());
    d
}

fn p(h: &Host<PathBuf>, name: &str) -> String {
    h.vars.join(name).to_str().unwrap().to_string()
}

/// A `bin` directory in `d` with a fake `systemctl`. Its state is files in
/// `d`: `state` (the `is-enabled` word, `disabled` when absent) and
/// `active` (it exists: the unit runs).
fn systemctl(d: &Path) -> PathBuf {
    let bin = d.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let dd = d.display();
    telepatch::testing::write_exe(
        &bin.join("systemctl"),
        &format!(
            r#"#!/bin/bash
D={dd}
s=$(cat $D/state 2>/dev/null || echo disabled)
case "$1" in
  is-enabled) echo "$s"; case "$s" in enabled|enabled-runtime|static|alias) exit 0;; *) exit 1;; esac;;
  enable) echo enabled > $D/state;;
  is-active) if [ -e $D/active ]; then echo active; exit 0; else echo inactive; exit 3; fi;;
  show)
    case "$*" in
      *UnitFileState*)
        first=1
        for u in "${{@:5}}"; do
          if [ $first = 0 ]; then echo; fi
          first=0
          echo "Id=$u.service"
          echo "UnitFileState=$s"
          if [ -e $D/active ]; then echo ActiveState=active; else echo ActiveState=inactive; fi
          echo LoadState=loaded
        done;;
      *) echo no;;
    esac;;
  daemon-reload) :;;
  start|restart) touch $D/active;;
  stop) rm -f $D/active;;
  disable) echo disabled > $D/state;;
  *) exit 64;;
esac
"#
        ),
    );
    bin
}

/// The host `name` working in `d`: this machine in the sandbox `sb`, with
/// the fake `systemctl` of `d` and a systemd that counts as running.
fn host(name: &str, d: &Path, sb: &Sandbox) -> HostSpec<PathBuf> {
    let bin = systemctl(d);
    let booted = d.join("run-systemd-system");
    std::fs::create_dir_all(&booted).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    HostSpec {
        groups: Vec::new(),
        name: name.into(),
        target: Target::Local(
            LocalTransport::new()
                .uid(0)
                .sandboxed(sb)
                .env("PATH", &path)
                .env("TP_SVC_RUNDIR", booted.to_str().unwrap()),
        ),
        vars: d.to_path_buf(),
    }
}

/// Run `pb` on `hosts` (name, work directory) with the lines as the face:
/// a check when `check` is set. What comes back is the report and what a
/// command would print: the lines, a blank line, the closing block.
fn lines_with(
    pb: &Playbook<PathBuf>,
    hosts: &[(&str, &Path)],
    check: Option<CheckOpts>,
    controls: RunControls,
) -> (Report, String) {
    let sbs: Vec<Sandbox> = hosts
        .iter()
        .map(|_| telepatch::testing::sandbox())
        .collect();
    let specs = hosts
        .iter()
        .zip(&sbs)
        .map(|((name, d), sb)| host(name, d, sb))
        .collect();
    let out = Rc::new(RefCell::new(String::new()));
    let report = run_with(
        pb,
        specs,
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            face: Face::Lines,
            ..Default::default()
        },
        check,
        controls,
    );
    let mut text = format!("{}\n{}", out.borrow(), report.closing());
    for ((_, d), sb) in hosts.iter().zip(&sbs) {
        text = text.replace(d.to_str().unwrap(), WORK);
        text = text.replace(sb.path().to_str().unwrap(), "$SANDBOX");
    }
    (report, site_lines(&text))
}

fn check(pb: &Playbook<PathBuf>, d: &Path, diff: bool) -> (Report, String) {
    lines_with(
        pb,
        &[("web1", d)],
        Some(CheckOpts { diff }),
        RunControls::default(),
    )
}

fn apply(pb: &Playbook<PathBuf>, d: &Path) -> (Report, String) {
    lines_with(pb, &[("web1", d)], None, RunControls::default())
}

/// `text` with the line number of every site in this file as `LINE`, so a
/// snapshot does not move when a test above it does.
fn site_lines(text: &str) -> String {
    const FILE: &str = "tests/run_lines.rs:";
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(FILE) {
        let after = &rest[i + FILE.len()..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        out.push_str(&rest[..i + FILE.len()]);
        out.push_str(if digits > 0 { "LINE" } else { "" });
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

/// The lines of `text` before the blank line that begins the closing block,
/// without the lines of a diff or of a failed op's output.
fn op_lines(text: &str) -> Vec<&str> {
    text.lines()
        .take_while(|l| !l.is_empty())
        .filter(|l| !l.contains(" | "))
        .collect()
}

/// Does `line` hold `#` and then a digit, as an op id is written?
fn has_op_id(line: &str) -> bool {
    line.as_bytes()
        .windows(2)
        .any(|w| w[0] == b'#' && w[1].is_ascii_digit())
}

/// Does `line` hold `window` and then a number?
fn has_window_number(line: &str) -> bool {
    line.match_indices("window ")
        .any(|(i, m)| line[i + m.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

/// No line is from the text of today: no window number, no op id, no
/// result arrow, no coverage and no line of script, and no trailing space.
fn assert_plan_words_only(text: &str) {
    for line in text.lines() {
        assert!(
            !has_window_number(line),
            "a window number in {line:?}\n{text}"
        );
        assert!(!has_op_id(line), "an op id in {line:?}\n{text}");
        assert!(
            !line.starts_with("-> "),
            "a result arrow in {line:?}\n{text}"
        );
        assert!(!line.contains("[coverage]"), "coverage in {line:?}\n{text}");
        assert!(
            !line.contains("__tp_"),
            "a line of script in {line:?}\n{text}"
        );
        assert_eq!(line, line.trim_end(), "trailing space in {line:?}\n{text}");
    }
    assert!(!text.contains(VALUE), "the secret's value:\n{text}");
}

// ---- the playbook of the check: three roles that install packages ----

#[derive(Template, Clone)]
#[template(source = "token={{ token }}\n", ext = "txt")]
struct Token {
    token: Secret,
}

#[role]
async fn base(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.pkg(["bash"]);
    h.file(&p(h, "motd")).content("welcome\n");
    h.file(&p(h, "hosts.allow")).line("sshd: ALL");
    Ok(())
}

#[role]
async fn web(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.pkg(["tp-lines-no-such-package-a"]);
    let conf = h
        .file(&p(h, "site.conf"))
        .content("server {\n  listen 443;\n}\n")
        .mode(0o600);
    h.svc("nginx").enabled().started().restart_on(&conf);
    h.file(&p(h, "old.conf")).absent();
    Ok(())
}

#[role]
async fn monitoring(h: &Host<PathBuf>) -> Result<(), TraceError> {
    let exporter = h.pkg(["tp-lines-no-such-package-b"]);
    h.group("tplines_nobody_group");
    h.file(&p(h, "token.conf")).content(Token {
        token: Secret::literal(VALUE),
    });
    sh!(h, "echo exporting");
    let made = p(h, "made-once");
    sh!(h, "echo once", creates = "{made}");
    sh!(h, "echo refreshed").when(exporter.changed());
    Ok(())
}

#[role]
async fn accounts(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.user("tplines_nobody_x");
    h.as_user("tplines_nobody_x")
        .file(&p(h, "later.conf"))
        .content("later\n");
    Ok(())
}

fn site_entry(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        base(&h).await?;
        web(&h).await?;
        monitoring(&h).await?;
        accounts(&h).await
    })
}

fn site() -> Playbook<PathBuf> {
    Playbook::new("site", site_entry)
}

/// A host the site would change: one file as wanted, one to create, one to
/// change, one to remove, and a secret file that holds another value.
fn stale(d: &Path) {
    std::fs::write(d.join("motd"), "welcome\n").unwrap();
    std::fs::write(d.join("site.conf"), "server {\n  listen 80;\n}\n").unwrap();
    std::fs::set_permissions(
        d.join("site.conf"),
        std::os::unix::fs::PermissionsExt::from_mode(0o644),
    )
    .unwrap();
    std::fs::write(d.join("old.conf"), "old\n").unwrap();
    std::fs::write(d.join("token.conf"), "token=an-older-value\n").unwrap();
}

/// What the line whose text holds `subject` ends with: its last column.
fn verdict_of<'a>(text: &'a str, subject: &str) -> &'a str {
    let line = op_lines(text)
        .into_iter()
        .find(|l| l.contains(subject))
        .unwrap_or_else(|| panic!("no line for {subject:?} in:\n{text}"));
    line.rsplit("   ").next().unwrap()
}

#[test]
fn a_check_says_one_line_for_each_op_with_what_would_happen() {
    let d = work_dir();
    stale(d.path());
    let (report, text) = check(&site(), d.path(), false);
    assert_eq!(report.exit_code(), 2, "{text}");

    // One line per op after the merges: the three roles' packages are one.
    let pkg: Vec<&str> = op_lines(&text)
        .into_iter()
        .filter(|l| l.contains("   pkg "))
        .collect();
    assert_eq!(pkg.len(), 1, "{text}");
    assert!(
        pkg[0].starts_with(
            "web1  base, web, monitoring   pkg bash, tp-lines-no-such-package-a, tp-lines-no-such-package-b   "
        ),
        "{text}"
    );
    assert!(pkg[0].ends_with("   will install"), "{text}");

    // The probe's words where it has them, the plan's verb otherwise.
    assert_eq!(verdict_of(&text, "/motd"), "ok", "{text}");
    assert_eq!(verdict_of(&text, "/hosts.allow"), "will create", "{text}");
    assert_eq!(
        verdict_of(&text, "/site.conf"),
        "will change (content, mode 0644 -> 0600)",
        "{text}"
    );
    assert_eq!(verdict_of(&text, "/old.conf"), "will remove", "{text}");
    assert_eq!(
        verdict_of(&text, "/token.conf (secret)"),
        "will change",
        "{text}"
    );
    assert_eq!(
        verdict_of(&text, "group tplines_nobody_group"),
        "will create",
        "{text}"
    );
    assert_eq!(verdict_of(&text, "sh echo exporting"), "will run", "{text}");
    let svc: Vec<&str> = op_lines(&text)
        .into_iter()
        .filter(|l| l.contains("   svc nginx.service "))
        .collect();
    assert_eq!(svc.len(), 2, "{text}");
    assert!(svc[0].ends_with("   will enable, will start"), "{text}");
    assert!(svc[1].ends_with("   will restart"), "{text}");

    // What a check cannot know, and why.
    assert_eq!(
        verdict_of(&text, "sh echo once"),
        "not checked: its own test decides at run time",
        "{text}"
    );
    assert_eq!(
        verdict_of(&text, "sh echo refreshed"),
        "not checked: runs only if pkg tp-lines-no-such-package-b changes",
        "{text}"
    );
    assert_eq!(
        verdict_of(&text, "/later.conf as tplines_nobody_x"),
        "not checked: the user does not exist yet",
        "{text}"
    );

    // The last line counts the lines above it.
    let lines = op_lines(&text);
    let will = lines.iter().filter(|l| l.contains("   will ")).count();
    let ok = lines.iter().filter(|l| l.ends_with("   ok")).count();
    let not_checked = lines
        .iter()
        .filter(|l| l.contains("   not checked: "))
        .count();
    assert_eq!(will + ok + not_checked, lines.len(), "{text}");
    assert!(
        text.ends_with(&format!(
            "\n\n[prepare] {will} will change, {ok} ok, {not_checked} not checked\n"
        )),
        "{text}"
    );
    assert!(
        !text.contains("exit "),
        "the program prints no exit line:\n{text}"
    );

    // Nothing was applied, and no line is from the working view.
    assert!(
        !d.path().join("hosts.allow").exists(),
        "a check wrote a file"
    );
    assert!(d.path().join("old.conf").exists(), "a check removed a file");
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

#[test]
fn a_check_with_the_diff_shows_each_file_under_its_line_and_none_for_a_secret() {
    let d = work_dir();
    stale(d.path());
    let (report, text) = check(&site(), d.path(), true);
    assert_eq!(report.exit_code(), 2, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    let at = |subject: &str| {
        lines
            .iter()
            .position(|l| l.starts_with("web1  ") && l.contains(subject))
            .unwrap_or_else(|| panic!("no line for {subject:?} in:\n{text}"))
    };
    // A new file: its whole content is added, under its own line.
    let new = at("/hosts.allow");
    assert_eq!(lines[new + 1], "web1 | @@ -0,0 +1 @@", "{text}");
    assert_eq!(lines[new + 2], "web1 | +sshd: ALL", "{text}");
    // A changed file: the hunk.
    let changed = at("/site.conf");
    assert!(lines[changed + 1].starts_with("web1 | @@ "), "{text}");
    assert!(
        text.contains("web1 | -  listen 80;\nweb1 | +  listen 443;\n"),
        "{text}"
    );
    // A secret file has no diff, and its value is nowhere.
    let secret = at("/token.conf (secret)");
    assert!(lines[secret].ends_with("   will change"), "{text}");
    assert!(!lines[secret + 1].starts_with("web1 | "), "{text}");
    assert!(!text.contains("an-older-value"), "{text}");
    // Without the diff the lines are the same and no hunk is there.
    let (_, plain) = check(&site(), d.path(), false);
    assert!(!plain.contains(" | "), "{plain}");
    let no_diff: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| !l.starts_with("web1 | "))
        .collect();
    assert_eq!(no_diff, plain.lines().collect::<Vec<_>>());
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

#[test]
fn one_input_rendered_twice_is_the_same_bytes() {
    let (a, b) = (work_dir(), work_dir());
    stale(a.path());
    stale(b.path());
    let (_, first) = check(&site(), a.path(), true);
    let (_, second) = check(&site(), b.path(), true);
    assert_eq!(first, second);
    let (_, again) = check(&site(), a.path(), true);
    assert_eq!(first, again);
}

/// The lines and the count are data in the report: the window and the id
/// that join a line to a plan, its role, its subject and its verdict.
#[test]
fn the_lines_of_a_check_are_data_in_the_report() {
    let d = work_dir();
    stale(d.path());
    let (report, text) = check(&site(), d.path(), false);
    let h = &report.hosts[0];
    let lines = &h.check.as_ref().unwrap().lines;
    assert_eq!(lines.len(), op_lines(&text).len(), "{text}");
    for (line, said) in lines.iter().zip(op_lines(&text)) {
        let subject = line.subject.replace(d.path().to_str().unwrap(), WORK);
        assert!(said.contains(&line.role), "{said}");
        assert!(said.contains(&subject), "{said}");
        assert!(said.ends_with(&line.verdict.words()), "{said}");
        assert!(line.window >= 1, "{line:?}");
    }
    let mut ids: Vec<usize> = lines.iter().map(|l| l.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), lines.len(), "each op once: {lines:?}");
    let count = |f: fn(&Verdict) -> bool| lines.iter().filter(|l| f(&l.verdict)).count();
    let counts = h.line_counts();
    assert_eq!(counts.will_change, count(|v| matches!(v, Verdict::Will(_))));
    assert_eq!(counts.ok, count(|v| matches!(v, Verdict::Ok)));
    assert_eq!(
        counts.not_checked,
        count(|v| matches!(v, Verdict::NotChecked(_)))
    );
    assert_eq!(counts.blocked, 0);
    // The secret file's line holds no diff, with or without the flag.
    let (with_diff, _) = check(&site(), d.path(), true);
    let lines = &with_diff.hosts[0].check.as_ref().unwrap().lines;
    let token = lines
        .iter()
        .find(|l| l.subject.ends_with("token.conf (secret)"))
        .unwrap();
    assert!(token.diff.is_none(), "{token:?}");
    assert!(lines.iter().any(|l| l.diff.is_some()), "{lines:?}");
}

// ---- an apply, and the same apply again ----

#[role]
async fn greeting(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.file(&p(h, "motd")).content("welcome\n");
    h.file(&p(h, "hosts.allow")).line("sshd: ALL");
    Ok(())
}

#[role]
async fn proxy(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.file(&p(h, "site.conf"))
        .content("server {\n  listen 443;\n}\n")
        .mode(0o600);
    h.file(&p(h, "token.conf")).content(Token {
        token: Secret::literal(VALUE),
    });
    h.svc("nginx").enabled().started();
    Ok(())
}

fn applied_entry(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        greeting(&h).await?;
        proxy(&h).await
    })
}

fn applied() -> Playbook<PathBuf> {
    Playbook::new("applied", applied_entry)
}

#[test]
fn a_first_apply_says_one_line_as_each_op_ends_and_then_the_table() {
    let d = work_dir();
    std::fs::write(d.path().join("motd"), "welcome\n").unwrap();
    let (report, text) = apply(&applied(), d.path());
    assert_eq!(report.exit_code(), 0, "{text}");
    assert_eq!(report.hosts[0].status, HostStatus::Changed, "{text}");
    let lines = op_lines(&text);
    assert_eq!(lines.len(), report.hosts[0].ops.len(), "{text}");
    assert_eq!(verdict_of(&text, "/motd"), "ok", "{text}");
    for subject in [
        "/hosts.allow",
        "/site.conf",
        "/token.conf (secret)",
        "svc nginx.service",
    ] {
        assert_eq!(verdict_of(&text, subject), "changed", "{text}");
    }
    // Prepare prints no line of its own, and an op that succeeded none of
    // its output.
    assert!(!text.contains("[prepare]"), "{text}");
    assert!(!text.contains(" | "), "{text}");
    // After a blank line the table, and no line that begins with "will".
    let closing = text.split_once("\n\n").expect("a blank line").1;
    assert!(closing.starts_with("HOST  STATUS "), "{text}");
    assert_eq!(
        closing,
        report.closing().replace(d.path().to_str().unwrap(), WORK)
    );
    assert_eq!(
        report.closing().lines().next(),
        report.table().lines().next()
    );
    assert!(text.lines().all(|l| !l.starts_with("will ")), "{text}");
    assert_eq!(
        std::fs::read_to_string(d.path().join("token.conf")).unwrap(),
        format!("token={VALUE}\n")
    );
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

#[test]
fn the_second_apply_says_ok_on_every_line_and_changes_nothing() {
    let d = work_dir();
    let (first, text) = apply(&applied(), d.path());
    assert_eq!(first.hosts[0].status, HostStatus::Changed, "{text}");
    let (report, text) = apply(&applied(), d.path());
    assert_eq!(report.hosts[0].status, HostStatus::Ok, "{text}");
    let lines = op_lines(&text);
    assert_eq!(lines.len(), 5, "{text}");
    for l in &lines {
        assert!(l.ends_with("   ok"), "{l:?}\n{text}");
    }
    assert_eq!(report.hosts[0].op_counts().changed, 0, "{text}");
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

// ---- a failing op ----

#[role]
async fn first(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.file(&p(h, "before")).content("before\n");
    sh!(h, "echo one; echo two >&2; echo boom-last; exit 3");
    h.file(&p(h, "after")).content("after\n");
    Ok(())
}

#[role]
async fn later(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.file(&p(h, "later")).content("later\n");
    Ok(())
}

fn failing_entry(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move {
        first(&h).await?;
        later(&h).await
    })
}

#[test]
fn a_failed_op_is_followed_by_its_tail_and_says_where_the_host_stopped() {
    let d = work_dir();
    let (report, text) = apply(&Playbook::new("failing", failing_entry), d.path());
    assert_eq!(report.exit_code(), 1, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    let failed = lines
        .iter()
        .position(|l| l.ends_with("   FAILED rc=3"))
        .unwrap_or_else(|| panic!("no failed line:\n{text}"));
    assert!(
        lines[failed].starts_with("web1  first   sh echo one;"),
        "{text}"
    );
    assert_eq!(
        &lines[failed + 1..failed + 8],
        [
            "web1 | one",
            "web1 | two",
            "web1 | boom-last",
            "",
            "web1 stopped in first. Earlier steps on web1 are applied.",
            "The next run probes and continues.",
            "",
        ],
        "{text}"
    );
    assert!(lines[failed + 8].starts_with("HOST  STATUS "), "{text}");
    // The op before it has its line, the ops that did not run have none.
    assert_eq!(failed, 1, "{text}");
    assert!(lines[0].ends_with("   changed"), "{text}");
    assert!(
        !text.contains("/after") && !text.contains("/later"),
        "{text}"
    );
    assert!(!text.contains("not run"), "{text}");
    assert!(text.contains("web1: skipped roles: later"), "{text}");
    assert!(d.path().join("before").exists());
    assert!(!d.path().join("after").exists());
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

// ---- a blocked host ----

#[role]
async fn asserts(h: &Host<PathBuf>) -> Result<(), TraceError> {
    h.assert(false, "the host is not what this playbook wants");
    h.file(&p(h, "never")).content("never\n");
    Ok(())
}

fn blocked_entry(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move { asserts(&h).await })
}

#[test]
fn a_blocked_host_is_never_started_and_the_closing_block_says_why() {
    let d = work_dir();
    let pb = Playbook::new("blocked", blocked_entry);
    let (report, text) = apply(&pb, d.path());
    assert_eq!(report.exit_code(), 1, "{text}");
    assert!(
        matches!(report.hosts[0].status, HostStatus::Blocked(_)),
        "{text}"
    );
    assert!(op_lines(&text).is_empty(), "{text}");
    assert!(text.starts_with("\nHOST  STATUS "), "{text}");
    assert!(
        text.contains("web1: blocked: ")
            && text.contains("the host is not what this playbook wants"),
        "{text}"
    );
    assert!(
        !d.path().join("never").exists(),
        "a blocked host was touched"
    );
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

#[test]
fn a_check_of_a_blocked_host_counts_it_and_says_why() {
    let d = work_dir();
    let pb = Playbook::new("blocked", blocked_entry);
    let (report, text) = check(&pb, d.path(), false);
    assert_eq!(report.exit_code(), 1, "{text}");
    assert!(
        text.starts_with("\n[prepare] 0 will change, 0 ok, 1 blocked\n"),
        "{text}"
    );
    assert!(
        text.contains("web1: blocked: ")
            && text.contains("the host is not what this playbook wants"),
        "{text}"
    );
    assert_eq!(report.hosts[0].line_counts().blocked, 1);
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

// ---- two hosts ----

#[test]
fn a_check_of_two_hosts_says_each_host_in_the_order_given_and_one_count_line_for_each() {
    let (a, b) = (work_dir(), work_dir());
    // The first host has everything the playbook asks for but its service.
    let (done, _) = apply(&applied(), a.path());
    assert!(done.hosts[0].status.is_success());
    std::fs::remove_file(a.path().join("active")).unwrap();
    let hosts = [("web1", a.path()), ("db-east-2", b.path())];
    let run = || {
        lines_with(
            &applied(),
            &hosts,
            Some(CheckOpts::default()),
            RunControls::default(),
        )
    };
    let (report, text) = run();
    assert_eq!(report.exit_code(), 2, "{text}");
    let lines = op_lines(&text);
    assert_eq!(lines.len(), 10, "{text}");
    // Each host's lines are together, in the order the hosts were given,
    // and the host column is as wide as the widest name.
    assert!(
        lines[..5].iter().all(|l| l.starts_with("web1       ")),
        "{text}"
    );
    assert!(
        lines[5..].iter().all(|l| l.starts_with("db-east-2  ")),
        "{text}"
    );
    assert!(
        text.ends_with(
            "\n\nweb1 [prepare] 1 will change, 4 ok\ndb-east-2 [prepare] 5 will change, 0 ok\n"
        ),
        "{text}"
    );
    // Which host answers first does not change the text.
    for _ in 0..3 {
        assert_eq!(run().1, text);
    }
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

#[test]
fn an_apply_of_two_hosts_says_the_host_on_every_line() {
    let (a, b) = (work_dir(), work_dir());
    std::fs::write(a.path().join("motd"), "welcome\n").unwrap();
    // One host at a time, so the order of the lines is the order given.
    let (report, text) = lines_with(
        &applied(),
        &[("web1", a.path()), ("db-east-2", b.path())],
        None,
        RunControls {
            serial: Some(1),
            ..Default::default()
        },
    );
    assert_eq!(report.exit_code(), 0, "{text}");
    let lines = op_lines(&text);
    assert_eq!(lines.len(), 10, "{text}");
    assert!(
        lines[..5].iter().all(|l| l.starts_with("web1       ")),
        "{text}"
    );
    assert!(
        lines[5..].iter().all(|l| l.starts_with("db-east-2  ")),
        "{text}"
    );
    assert_plan_words_only(&text);
    insta::assert_snapshot!(text);
}

// ---- what the lines leave out, and what they keep ----

#[role]
async fn docker(h: &Host<PathBuf>) -> Result<(), TraceError> {
    let daemon = h.file(&p(h, "daemon.json")).content("{}\n");
    h.svc("docker").enabled().started().restart_on(&daemon);
    sh!(h, "false").allow_fail();
    sh!(h, "echo skipped by its own test", unless = "true");
    Ok(())
}

fn docker_entry(h: Host<PathBuf>) -> PlaybookFuture {
    Box::pin(async move { docker(&h).await })
}

#[test]
fn a_skipped_op_says_its_guard_in_the_plans_words_and_holds_no_op_id() {
    let d = work_dir();
    let pb = Playbook::new("docker", docker_entry);
    let (report, text) = apply(&pb, d.path());
    assert_eq!(report.exit_code(), 0, "{text}");
    let svc: Vec<&str> = op_lines(&text)
        .into_iter()
        .filter(|l| l.contains("   svc docker.service "))
        .collect();
    assert_eq!(svc.len(), 2, "{text}");
    assert!(svc[0].ends_with("   changed"), "{text}");
    // The start started the unit, so the restart is skipped: both reasons
    // are said by subject, as the plan says a guard.
    let skipped = svc[1].rsplit("   ").next().unwrap();
    assert_eq!(
        skipped,
        format!(
            "skipped (when file {WORK}/daemon.json changes and svc docker.service is not started by this run)"
        ),
        "{text}"
    );
    assert_eq!(
        verdict_of(&text, "sh false"),
        "failed rc=1 (allowed)",
        "{text}"
    );
    assert_eq!(
        verdict_of(&text, "sh echo skipped by its own test"),
        "ok (skipped)",
        "{text}"
    );
    // An allowed failure does not stop the host and shows no tail.
    assert!(
        !text.contains(" | ") && !text.contains("stopped in"),
        "{text}"
    );
    assert_plan_words_only(&text);
    // The second run: the file is as wanted, so the restart's guard is false.
    let (_, again) = apply(&pb, d.path());
    let svc: Vec<&str> = op_lines(&again)
        .into_iter()
        .filter(|l| l.contains("   svc docker.service "))
        .collect();
    assert!(svc[0].ends_with("   ok"), "{again}");
    assert!(
        svc[1].ends_with(&format!(
            "   skipped (when file {WORK}/daemon.json changes and svc docker.service is not started by this run)"
        )),
        "{again}"
    );
    assert_plan_words_only(&again);
    // And a check of it: the restart will not run, which is ok.
    let (_, said) = check(&pb, d.path(), false);
    let svc: Vec<&str> = op_lines(&said)
        .into_iter()
        .filter(|l| l.contains("   svc docker.service "))
        .collect();
    assert_eq!(svc.len(), 2, "{said}");
    assert!(svc.iter().all(|l| l.ends_with("   ok")), "{said}");
}

#[test]
fn a_check_that_stops_at_a_read_and_only_are_still_said() {
    #[role]
    async fn early(h: &Host<PathBuf>) -> Result<(), TraceError> {
        let made = p(h, "made");
        sh!(h, "echo built > {made}");
        let there = h.exists(&made).await;
        if there {
            h.file(&p(h, "after")).content("after\n");
        }
        Ok(())
    }
    fn entry(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move {
            early(&h).await?;
            greeting(&h).await
        })
    }
    let d = work_dir();
    let pb = Playbook::new("early", entry);
    let (report, text) = check(&pb, d.path(), false);
    assert_eq!(report.exit_code(), 2, "{text}");
    assert_eq!(op_lines(&text).len(), 1, "{text}");
    assert!(
        text.contains("\n\n[prepare] 1 will change, 0 ok\n"),
        "{text}"
    );
    let last = text.trim_end().lines().last().unwrap();
    assert!(
        last.starts_with("web1: check stopped at ")
            && last.ends_with(": this read needs the changes above"),
        "{text}"
    );
    assert!(!text.contains("/after"), "traced past the read:\n{text}");

    let (_, only) = lines_with(
        &applied(),
        &[("web1", d.path())],
        Some(CheckOpts::default()),
        RunControls {
            only: vec!["greeting".into()],
            ..Default::default()
        },
    );
    assert_eq!(op_lines(&only).len(), 2, "{only}");
    assert!(
        only.contains("\nweb1: skipped by --only: proxy\n"),
        "{only}"
    );
}

#[test]
fn a_check_that_stops_at_a_reboot_barrier_says_what_may_mark_the_host() {
    #[role]
    async fn kernel(h: &Host<PathBuf>) -> Result<(), TraceError> {
        h.file(&p(h, "modules.conf"))
            .content("loop\n")
            .needs_reboot();
        h.reboot().if_pending();
        h.file(&p(h, "after")).content("after\n");
        Ok(())
    }
    fn entry(h: Host<PathBuf>) -> PlaybookFuture {
        Box::pin(async move { kernel(&h).await })
    }
    let d = work_dir();
    let (report, text) = check(&Playbook::new("kernel", entry), d.path(), false);
    assert_eq!(report.exit_code(), 2, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[..3],
        [
            &format!("web1  kernel   file {WORK}/modules.conf   will create")[..],
            "",
            "[prepare] 1 will change, 0 ok",
        ],
        "{text}"
    );
    assert_eq!(
        lines[3],
        format!(
            "web1: a reboot barrier may be pending (may mark: file {WORK}/modules.conf) and a check never reboots: nothing after it was traced or checked"
        ),
        "{text}"
    );
    assert!(
        lines[4].starts_with("web1: check stopped at ")
            && lines[4].ends_with(": reboot pending at barrier"),
        "{text}"
    );
    assert_eq!(lines.len(), 5, "{text}");
    assert_plan_words_only(&text);
}

/// The face is asked for: the default is the text of today, and the events
/// are the same whichever text is printed.
#[test]
fn the_default_face_and_the_events_do_not_change() {
    let d = work_dir();
    stale(d.path());
    let sb = telepatch::testing::sandbox();
    let logs = tempfile::tempdir().unwrap();
    let run = |face: Option<Face>, log: &str| {
        let out = Rc::new(RefCell::new(String::new()));
        let mut opts = RunOpts {
            log: Some(logs.path().join(log)),
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        };
        if let Some(f) = face {
            opts.face = f;
        }
        let report = run_with(
            &site(),
            vec![host("web1", d.path(), &sb)],
            opts,
            Some(CheckOpts { diff: true }),
            RunControls::default(),
        );
        let text = out.borrow().clone();
        (
            report,
            text,
            std::fs::read_to_string(logs.path().join(log)).unwrap(),
        )
    };
    assert_eq!(RunOpts::default().face, Face::Text);
    let (text_report, today, text_log) = run(None, "text.jsonl");
    let (lines_report, lines, lines_log) = run(Some(Face::Lines), "lines.jsonl");
    assert!(today.contains("== web1 [prepare] "), "{today}");
    assert!(today.contains("[coverage]"), "{today}");
    assert!(!lines.contains("== "), "{lines}");
    assert_eq!(text_log, lines_log, "the log does not depend on the face");
    assert_eq!(text_report.render(), lines_report.render());
    assert_eq!(
        text_report.closing_event(true),
        lines_report.closing_event(true)
    );
    // The JSON face prints the events and none of the lines.
    let (_, json, json_log) = run(Some(Face::Json), "json.jsonl");
    assert_eq!(json, json_log);
    assert!(json.lines().all(|l| l.starts_with("{\"ev\":")), "{json}");
}
