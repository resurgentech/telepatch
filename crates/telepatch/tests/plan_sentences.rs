//! The plan's sentences: the text `telepatch::testing::plan_sentences`
//! renders for a playbook. The system, one line for each op after the
//! merges with its role, its subject and a verb, the reboot barriers in
//! their places, the `sh!` warnings and a count line. No window, op id, key
//! or script is in it: those stay in the text `telepatch::testing::plan`
//! returns.

use std::rc::Rc;

use askama::Template;
use telepatch::facts::os::Os;
use telepatch::plan::{Count, Line, Sentences, count_line};
use telepatch::testing::{FakeExecutor, FixtureHost, plan_sentences, sentences_with};
use telepatch::{Host, Playbook, PlaybookFuture, Secret, TraceError, role, sh};

type Run = fn(Host<()>) -> PlaybookFuture;

/// The value no text may hold.
const VALUE: &str = "plan-sentences-secret-value";

fn ubuntu() -> FixtureHost<()> {
    let os = Os::fixture("ubuntu2404").expect("the ubuntu2404 fixture");
    FixtureHost::new("ubuntu2404", os, Rc::new(()))
}

fn text(run: Run) -> String {
    plan_sentences(&Playbook::new("pb", run), &ubuntu())
}

fn data(run: Run) -> Sentences {
    sentences_with(&Playbook::new("pb", run), &ubuntu(), FakeExecutor::new())
}

// The page's example: one role that installs two packages.

#[role]
async fn tmux(h: &Host<()>) -> Result<(), TraceError> {
    h.pkg(["tmux", "tmuxp"]);
    Ok(())
}

fn dev_desktop(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move { tmux(&h).await })
}

#[test]
fn the_page_example_is_held_byte_for_byte() {
    assert_eq!(
        text(dev_desktop),
        "ubuntu 24.04\n  tmux   pkg tmux, tmuxp   install\n\n1 package install. No host contacted.\n"
    );
}

// Three roles that install packages, with other work between them.

#[role]
async fn base(h: &Host<()>) -> Result<(), TraceError> {
    h.pkg(["curl", "git"]);
    h.file("/etc/motd").content("hi\n");
    Ok(())
}

#[role]
async fn web(h: &Host<()>) -> Result<(), TraceError> {
    h.pkg(["nginx", "curl"]);
    let conf = h.file("/etc/nginx/conf.d/site.conf").content("server {}\n");
    h.svc("nginx").enabled().started().restart_on(&conf);
    Ok(())
}

#[role]
async fn monitoring(h: &Host<()>) -> Result<(), TraceError> {
    h.pkg(["prometheus-node-exporter"]);
    Ok(())
}

fn three_roles(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        base(&h).await?;
        web(&h).await?;
        monitoring(&h).await
    })
}

#[test]
fn a_package_op_merged_from_three_roles_is_one_line_that_names_the_three() {
    let t = text(three_roles);
    let pkg: Vec<&str> = t.lines().filter(|l| l.contains("   pkg ")).collect();
    assert_eq!(pkg.len(), 1, "{t}");
    assert!(
        pkg[0].starts_with(
            "  base, web, monitoring   pkg curl, git, nginx, prometheus-node-exporter"
        ),
        "{t}"
    );
    assert!(pkg[0].ends_with("   install"), "{t}");
    insta::assert_snapshot!(t);
}

// A restart that runs only when a file changes.

#[role]
async fn docker(h: &Host<()>) -> Result<(), TraceError> {
    let daemon = h.file("/etc/docker/daemon.json").content("{}\n");
    h.svc("docker").enabled().started().restart_on(&daemon);
    Ok(())
}

fn guarded_restart(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move { docker(&h).await })
}

#[test]
fn a_guarded_restart_says_what_it_waits_for() {
    let t = text(guarded_restart);
    let restart: Vec<&str> = t.lines().filter(|l| l.contains("   restart")).collect();
    assert_eq!(restart.len(), 1, "{t}");
    assert!(
        restart[0].ends_with("   restart if file /etc/docker/daemon.json changes"),
        "{t}"
    );
    // The state wants of the same unit are their own line, with no guard.
    assert!(t.lines().any(|l| l.ends_with("   enable, start")), "{t}");
    insta::assert_snapshot!(t);
}

// An op marked `.needs_reboot()` and the playbook's reboot barrier.

#[role]
async fn kernel(h: &Host<()>) -> Result<(), TraceError> {
    h.pkg(["linux-generic"]).needs_reboot();
    Ok(())
}

#[role]
async fn tools(h: &Host<()>) -> Result<(), TraceError> {
    h.pkg(["bpftrace"]);
    Ok(())
}

fn reboot_between(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        kernel(&h).await?;
        h.reboot().if_pending();
        tools(&h).await
    })
}

#[test]
fn a_reboot_mark_is_said_and_a_barrier_is_its_own_line_that_is_not_counted() {
    let t = text(reboot_between);
    let lines: Vec<&str> = t.lines().collect();
    let barrier = lines
        .iter()
        .position(|l| *l == "  reboot if pending")
        .unwrap_or_else(|| panic!("no barrier line:\n{t}"));
    assert!(
        lines[barrier - 1].ends_with("   install, needs reboot"),
        "{t}"
    );
    assert!(lines[barrier + 1].contains("pkg bpftrace"), "{t}");
    assert!(lines[barrier + 1].ends_with("   install"), "{t}");
    assert_eq!(
        lines.last().copied(),
        Some("2 package installs. No host contacted."),
        "{t}"
    );
    insta::assert_snapshot!(t);
}

// The same op for two users.

#[role]
async fn toolchain(h: &Host<()>) -> Result<(), TraceError> {
    h.as_user("alice").pkg(["stable"]).rustup();
    h.as_user("bob").pkg(["stable"]).rustup();
    Ok(())
}

fn two_users(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move { toolchain(&h).await })
}

#[test]
fn two_ops_that_differ_only_in_their_user_are_two_different_lines() {
    let t = text(two_users);
    let ops: Vec<&str> = t.lines().filter(|l| l.contains("pkg[rustup]")).collect();
    assert_eq!(ops.len(), 2, "{t}");
    assert_ne!(ops[0], ops[1], "{t}");
    assert!(ops[0].contains("pkg[rustup] stable as alice"), "{t}");
    assert!(ops[1].contains("pkg[rustup] stable as bob"), "{t}");
    insta::assert_snapshot!(t);
}

// A secret: a password hash, and a file whose template formats a secret.

#[derive(Template, Clone)]
#[template(source = "token={{ token }}\n", ext = "txt")]
struct Conf {
    token: Secret,
}

#[role]
async fn accounts(h: &Host<()>) -> Result<(), TraceError> {
    h.user("tpdev").password_hash(&Secret::literal(VALUE));
    h.file("/etc/telegraf/telegraf.conf").content(Conf {
        token: Secret::literal(VALUE),
    });
    Ok(())
}

fn with_secrets(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move { accounts(&h).await })
}

#[test]
fn a_secret_is_shown_as_a_secret_and_never_as_its_value() {
    let t = text(with_secrets);
    assert!(!t.contains(VALUE), "{t}");
    assert!(t.contains("user tpdev <secret>"), "{t}");
    assert!(
        t.contains("file /etc/telegraf/telegraf.conf (secret)"),
        "{t}"
    );
    insta::assert_snapshot!(t);
}

// A shell command in a role body, and the warning it brings.

#[role]
async fn build(h: &Host<()>) -> Result<(), TraceError> {
    sh!(h, "make -C /srv/build");
    Ok(())
}

fn with_sh(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move { build(&h).await })
}

#[test]
fn an_sh_op_is_a_command_and_its_warning_stands_before_the_count_line() {
    let t = text(with_sh);
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[1], "  build   sh make -C /srv/build   run", "{t}");
    assert_eq!(lines[2], "", "{t}");
    assert!(
        lines[3].starts_with("warning: sh! in a role body at ")
            && lines[3].contains("plan_sentences.rs:"),
        "{t}"
    );
    assert_eq!(lines[4], "", "{t}");
    assert_eq!(lines[5], "1 command. No host contacted.", "{t}");
    assert_eq!(lines.len(), 6, "{t}");
    insta::assert_snapshot!(t);
}

// A playbook that asks for nothing.

fn nothing(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        let _ = &h;
        Ok::<(), TraceError>(())
    })
}

#[test]
fn a_playbook_with_no_op_has_nothing_to_do() {
    let t = text(nothing);
    assert_eq!(t, "ubuntu 24.04\n\nNothing to do. No host contacted.\n");
    insta::assert_snapshot!(t);
}

// A role and a subject past the caps of their columns.

#[role]
async fn a_role_with_a_name_past_the_cap(h: &Host<()>) -> Result<(), TraceError> {
    h.group("builders");
    Ok(())
}

#[role]
async fn short(h: &Host<()>) -> Result<(), TraceError> {
    h.file("/etc/a/path/that/is/longer/than/the/cap/of/the/subject/column.conf")
        .content("x\n");
    h.group("ops");
    Ok(())
}

fn past_the_caps(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        a_role_with_a_name_past_the_cap(&h).await?;
        short(&h).await
    })
}

#[test]
fn a_role_or_a_subject_past_its_cap_does_not_widen_its_column() {
    let t = text(past_the_caps);
    let has = |line: &str| assert!(t.lines().any(|l| l == line), "no line {line:?} in:\n{t}");
    has("  a_role_with_a_name_past_the_cap   group builders   create");
    has(
        "  short   file /etc/a/path/that/is/longer/than/the/cap/of/the/subject/column.conf   write",
    );
    has("  short   group ops        create");
    insta::assert_snapshot!(t);
}

// A larger plan: the roles above as one site.

fn site(h: Host<()>) -> PlaybookFuture {
    Box::pin(async move {
        base(&h).await?;
        web(&h).await?;
        monitoring(&h).await?;
        h.reboot().if_pending();
        tools(&h).await?;
        toolchain(&h).await?;
        build(&h).await
    })
}

#[test]
fn a_larger_plan_reads_as_the_run_would_go() {
    insta::assert_snapshot!(text(site));
}

/// The parts another face is built from: the system line's words, the
/// lines in order with the barrier in its place, and the count terms.
#[test]
fn the_text_is_made_of_parts_a_caller_can_reach() {
    let s = data(site);
    assert_eq!(s.system, "ubuntu 24.04");
    assert_eq!(s.render(), text(site));
    assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);

    let barrier = s
        .lines
        .iter()
        .position(|l| matches!(l, Line::Reboot { .. }))
        .expect("a barrier line");
    let subject_at = |i: usize| match &s.lines[i] {
        Line::Op { subject, .. } => subject.clone(),
        Line::Reboot { .. } => panic!("line {i} is a barrier"),
    };
    assert!(barrier > 0 && barrier + 1 < s.lines.len());
    assert_eq!(subject_at(barrier + 1), "pkg bpftrace");
    let before: Vec<String> = (0..barrier).map(subject_at).collect();
    assert!(
        before.contains(&"svc nginx.service".to_string()),
        "{before:?}"
    );

    let ops = s
        .lines
        .iter()
        .filter(|l| matches!(l, Line::Op { .. }))
        .count();
    let counts = s.counts();
    assert_eq!(counts.iter().map(|c| c.n).sum::<usize>(), ops);
    assert_eq!(counts[0].what, "package install");
    assert_eq!(counts[0].n, 4, "{counts:?}");
    let terms: Vec<String> = counts
        .iter()
        .map(|c| format!("{} {}{}", c.n, c.what, if c.n == 1 { "" } else { "s" }))
        .collect();
    assert_eq!(
        s.count_line(),
        format!("{}. No host contacted.", terms.join(", "))
    );
    assert!(s.render().ends_with(&format!("\n{}\n", s.count_line())));
}

const ALL: &[(&str, Run)] = &[
    ("dev_desktop", dev_desktop),
    ("three_roles", three_roles),
    ("guarded_restart", guarded_restart),
    ("reboot_between", reboot_between),
    ("two_users", two_users),
    ("with_secrets", with_secrets),
    ("with_sh", with_sh),
    ("nothing", nothing),
    ("past_the_caps", past_the_caps),
    ("site", site),
];

/// Does `line` hold `#` and then a digit, as an op id is written?
fn has_op_id(line: &str) -> bool {
    line.as_bytes()
        .windows(2)
        .any(|w| w[0] == b'#' && w[1].is_ascii_digit())
}

#[test]
fn two_renders_are_the_same_bytes_and_no_line_is_from_the_working_view() {
    for (name, run) in ALL {
        let t = text(*run);
        assert_eq!(t, text(*run), "{name}: two renders differ");
        assert!(t.ends_with("No host contacted.\n"), "{name}:\n{t}");
        // The working view of the same playbook, for its script lines.
        let working = telepatch::testing::plan(&Playbook::new("pb", *run), &ubuntu());
        let script: Vec<&str> = working
            .lines()
            .filter_map(|l| l.strip_prefix("      | "))
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        for line in t.lines() {
            assert!(!line.contains("window "), "{name}: a window in {line:?}");
            assert!(!has_op_id(line), "{name}: an op id in {line:?}");
            for key in [
                "reads [",
                "writes [",
                "post [",
                " when ",
                "merged from",
                "| ",
            ] {
                assert!(!line.contains(key), "{name}: {key:?} in {line:?}");
            }
            assert!(
                !script.contains(&line.trim()),
                "{name}: a line of script: {line:?}"
            );
            assert_eq!(line, line.trim_end(), "{name}: trailing space in {line:?}");
        }
    }
}

/// The note's table of words has the verb and the count noun of every line
/// rendered here.
#[test]
fn the_note_has_the_words_of_every_line() {
    let path = format!(
        "{}/../../docs/execution-model.html",
        env!("CARGO_MANIFEST_DIR")
    );
    let html = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let at = html
        .find("id=\"plan-words-table\"")
        .expect("a table with id=\"plan-words-table\"");
    let table = &html[at..at + html[at..].find("</table>").expect("the table's end")];
    let codes: Vec<String> = table
        .split("<code>")
        .skip(1)
        .map(|c| {
            c.split("</code>")
                .next()
                .unwrap_or("")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
        })
        .collect();
    let mut seen = 0;
    for (name, run) in ALL {
        for line in data(*run).lines {
            let Line::Op { verb, noun, .. } = line else {
                continue;
            };
            seen += 1;
            assert!(
                table.contains(&format!("<td>{noun}</td>")),
                "{name}: the table has no count noun {noun:?}"
            );
            // Without what is said after the verb: the guard, the reboot mark.
            let base = verb.split(" if ").next().unwrap_or("");
            let base = base.strip_suffix(", needs reboot").unwrap_or(base);
            for word in base.split(", ") {
                assert!(
                    codes.iter().any(|c| c == word),
                    "{name}: the table has no verb {word:?} (of {verb:?})"
                );
            }
        }
    }
    assert!(seen >= 10, "only {seen} lines checked");
    let section = html
        .find("id=\"plan-sentences\"")
        .expect("a section with id=\"plan-sentences\"");
    assert!(section < at, "the table is in the section");
}

// The same sentences as objects: what `plan --json` prints for a playbook.

/// The objects `telepatch::testing::plan_events` gives for a playbook,
/// each read back from the line it is printed as.
fn objects(run: Run) -> Vec<serde_json::Value> {
    telepatch::testing::plan_events(&Playbook::new("pb", run), &ubuntu())
        .iter()
        .map(|e| serde_json::from_str(&e.line()).expect("a line is one JSON object"))
        .collect()
}

fn string_of(object: &serde_json::Value, key: &str) -> String {
    object[key]
        .as_str()
        .unwrap_or_else(|| panic!("no string {key:?} in {object}"))
        .to_string()
}

fn number_of(object: &serde_json::Value, key: &str) -> usize {
    object[key]
        .as_u64()
        .unwrap_or_else(|| panic!("no number {key:?} in {object}")) as usize
}

fn list_of<'a>(object: &'a serde_json::Value, key: &str) -> &'a [serde_json::Value] {
    object[key]
        .as_array()
        .unwrap_or_else(|| panic!("no list {key:?} in {object}"))
}

/// The parts of a plan read from its objects alone: the system line from
/// the closing object's `os` (with ` (this machine)` when its `local` is
/// true), a line for each `plan_op` from its `role`, `op` and `verb`, a
/// barrier for each `plan_reboot`, the warnings, and the count terms from
/// `counts`. A line's count noun is not in its object, so it is empty here.
fn parts_of(objects: &[serde_json::Value]) -> (Sentences, Vec<Count>) {
    let (last, lines) = objects.split_last().expect("a closing object");
    assert_eq!(last["ev"], "plan", "the last object: {last}");
    let lines: Vec<Line> = lines
        .iter()
        .map(|o| match o["ev"].as_str() {
            Some("plan_op") => Line::Op {
                window: number_of(o, "window"),
                id: number_of(o, "id"),
                role: string_of(o, "role"),
                subject: string_of(o, "op"),
                verb: string_of(o, "verb"),
                noun: String::new(),
            },
            Some("plan_reboot") => Line::Reboot {
                window: number_of(o, "window"),
            },
            _ => panic!("neither a plan_op nor a plan_reboot: {o}"),
        })
        .collect();
    let mut system = string_of(last, "os");
    if last["local"]
        .as_bool()
        .unwrap_or_else(|| panic!("no `local` in {last}"))
    {
        system.push_str(" (this machine)");
    }
    let warnings: Vec<String> = list_of(last, "warnings")
        .iter()
        .map(|w| w.as_str().expect("a warning is a string").to_string())
        .collect();
    let counts: Vec<Count> = list_of(last, "counts")
        .iter()
        .map(|c| Count {
            what: string_of(c, "what"),
            n: number_of(c, "n"),
        })
        .collect();
    (
        Sentences {
            system,
            lines,
            warnings,
        },
        counts,
    )
}

/// The text of a plan made again from its objects: the system line, the
/// op and barrier lines, a blank line, the warnings and a blank line when
/// there are any, and the count line.
fn text_of(objects: &[serde_json::Value]) -> String {
    let (said, counts) = parts_of(objects);
    let mut lines = vec![said.system.clone()];
    lines.extend(said.text_lines());
    lines.push(String::new());
    if !said.warnings.is_empty() {
        lines.extend(said.warnings.iter().cloned());
        lines.push(String::new());
    }
    lines.push(count_line(&counts));
    lines.join("\n") + "\n"
}

#[test]
fn the_objects_make_the_text_again_for_every_playbook() {
    let (mut ops, mut barriers) = (0, 0);
    for (name, run) in ALL {
        let printed = objects(*run);
        assert_eq!(text_of(&printed), text(*run), "{name}: {printed:?}");

        // Part by part: the system line, each role, subject and verb, each
        // barrier, the warnings and the count line's terms.
        let want = data(*run);
        let (got, counts) = parts_of(&printed);
        assert_eq!(got.system, want.system, "{name}");
        assert_eq!(got.warnings, want.warnings, "{name}");
        assert_eq!(counts, want.counts(), "{name}");
        assert_eq!(count_line(&counts), want.count_line(), "{name}");
        assert_eq!(got.lines.len(), want.lines.len(), "{name}: {printed:?}");
        for (g, w) in got.lines.iter().zip(&want.lines) {
            match (g, w) {
                (
                    Line::Op {
                        window,
                        id,
                        role,
                        subject,
                        verb,
                        ..
                    },
                    Line::Op {
                        window: w_window,
                        id: w_id,
                        role: w_role,
                        subject: w_subject,
                        verb: w_verb,
                        ..
                    },
                ) => {
                    assert_eq!(
                        (window, id, role, subject, verb),
                        (w_window, w_id, w_role, w_subject, w_verb),
                        "{name}"
                    );
                    ops += 1;
                }
                (Line::Reboot { window }, Line::Reboot { window: w_window }) => {
                    assert_eq!(window, w_window, "{name}");
                    barriers += 1;
                }
                _ => panic!("{name}: {g:?} is not {w:?}"),
            }
        }
    }
    assert!(ops >= 10, "only {ops} op lines compared");
    assert!(barriers >= 2, "only {barriers} barriers compared");
}

/// The keys of an object of this kind, sorted.
fn keys_of(ev: &str) -> &'static [&'static str] {
    match ev {
        "plan_op" => &["desc", "ev", "host", "id", "op", "role", "verb", "window"],
        "plan_reboot" => &["ev", "host", "window"],
        "plan" => &[
            "blocking_reads",
            "counts",
            "ev",
            "exit",
            "host",
            "local",
            "os",
            "warnings",
        ],
        other => panic!("an object of an unknown kind: {other}"),
    }
}

#[test]
fn an_object_has_the_keys_of_its_kind_and_no_script_time_or_secret() {
    for (name, run) in ALL {
        let events = || telepatch::testing::plan_events(&Playbook::new("pb", *run), &ubuntu());
        let printed: Vec<String> = events().iter().map(|e| e.line()).collect();
        let again: Vec<String> = events().iter().map(|e| e.line()).collect();
        assert_eq!(printed, again, "{name}: two plans differ");
        for line in &printed {
            assert!(!line.contains(VALUE), "{name}: the secret in {line}");
            for machinery in ["rc=$?", "tp_was", "__tp_hv", "base64", "\\n"] {
                assert!(!line.contains(machinery), "{name}: {machinery:?} in {line}");
            }
            let object: serde_json::Value = serde_json::from_str(line).unwrap();
            let map = object.as_object().expect("an object");
            let mut have: Vec<&str> = map.keys().map(String::as_str).collect();
            have.sort_unstable();
            assert_eq!(have, keys_of(&string_of(&object, "ev")), "{name}: {line}");
            assert_eq!(string_of(&object, "host"), "ubuntu2404", "{name}: {line}");
        }
        let last: serde_json::Value = serde_json::from_str(printed.last().unwrap()).unwrap();
        assert_eq!(last["exit"], 0, "{name}");
        assert_eq!(last["local"], false, "{name}");
        // The term of a count line is a noun and a number, and no more.
        for term in list_of(&last, "counts") {
            let mut have: Vec<&str> = term
                .as_object()
                .expect("a term")
                .keys()
                .map(String::as_str)
                .collect();
            have.sort_unstable();
            assert_eq!(have, ["n", "what"], "{name}: {term}");
        }
    }
    // A secret is said as the text says it.
    let secrets = objects(with_secrets);
    assert_eq!(string_of(&secrets[0], "op"), "user tpdev <secret>");
    assert_eq!(
        string_of(&secrets[1], "op"),
        "file /etc/telegraf/telegraf.conf (secret)"
    );
}

/// The lines of a plan with a marked op and a barrier, byte for byte: the
/// keys of each object in their order, the barrier between the windows it
/// parts, and the count line's one term.
const BARRIER_PLAN: [&str; 4] = [
    r#"{"ev":"plan_op","host":"ubuntu2404","window":1,"id":1,"role":"kernel","desc":"pkg apt install linux-generic","op":"pkg linux-generic","verb":"install, needs reboot"}"#,
    r#"{"ev":"plan_reboot","host":"ubuntu2404","window":1}"#,
    r#"{"ev":"plan_op","host":"ubuntu2404","window":2,"id":5,"role":"tools","desc":"pkg apt install bpftrace","op":"pkg bpftrace","verb":"install"}"#,
    r#"{"ev":"plan","exit":0,"host":"ubuntu2404","os":"ubuntu 24.04","blocking_reads":0,"local":false,"counts":[{"what":"package install","n":2}],"warnings":[]}"#,
];

#[test]
fn a_plan_with_a_barrier_is_these_lines_and_the_note_shows_them() {
    let printed: Vec<String> =
        telepatch::testing::plan_events(&Playbook::new("pb", reboot_between), &ubuntu())
            .iter()
            .map(|e| e.line())
            .collect();
    assert_eq!(printed, BARRIER_PLAN);
    let path = format!(
        "{}/../../docs/execution-model.html",
        env!("CARGO_MANIFEST_DIR")
    );
    let html = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let events = html
        .find("id=\"events\"")
        .expect("a section with id=\"events\"");
    let section = &html[events..events + html[events..].find("</section>").expect("its end")];
    assert!(
        section.contains(&BARRIER_PLAN.join("\n")),
        "the run log section does not show the lines of this plan"
    );
}
