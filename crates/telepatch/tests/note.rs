//! The design note is the contract: it states the decided API, says what
//! is built and what is designed, and keeps the removed forms only in its
//! "Removed" list.

use std::path::PathBuf;

/// Tokens of the API that the decided design removed. Each may appear in
/// the note only inside the section with `id="removed"`.
const FORBIDDEN: &[&str] = &[
    "tpl!",
    "h.pip(",
    "h.script(",
    "h.cargo(",
    "h.mise(",
    "h.rustup(",
    "h.yum(",
    "ScriptSpec",
    "secret(\"",
];

/// One heading per entry of the 2026-11-05 design review, in its order.
const DECIDED_HEADINGS: &[&str] = &[
    "No shell in a role body",
    "Policy errors",
    "Author-defined resources",
    "Service state",
    "Restart and reload carry a guard",
    "Change triggers",
    "Unit files and drop-ins",
    "Reboot",
    "One pkg, every source chained",
    "Package removal",
    "Package from a file or URL",
    "cargo and rustup options",
    "Fetch and unpack",
    "Controller-side files and commands",
    "Git checkout",
    "Templates",
    "Vars per role",
    "Secrets",
    "The telepatch-openbao crate",
    "Facts and assertions",
    "Dry run with diffs",
    "Inventory",
    "Run controls",
    "Line edits",
    "User accounts",
    "Held, and out",
];

fn note_html() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/execution-model.html");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The text a reader sees: tags dropped, the common entities decoded.
fn text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// The byte range of the element that carries `id="<id>"`, from its
/// opening `<` to the end of its closing tag. The element must not nest
/// another element of the same tag name.
fn element_with_id(html: &str, id: &str) -> Option<std::ops::Range<usize>> {
    let attr = format!("id=\"{id}\"");
    let at = html.find(&attr)?;
    let start = html[..at].rfind('<')?;
    let name: String = html[start + 1..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    let close = format!("</{name}>");
    let end = at + html[at..].find(&close)? + close.len();
    Some(start..end)
}

/// The note with its "Removed" section cut out, and that section alone.
fn split_removed(html: &str) -> (String, String) {
    match element_with_id(html, "removed") {
        Some(r) => (
            format!("{}{}", &html[..r.start], &html[r.end..]),
            html[r].to_string(),
        ),
        None => (html.to_string(), String::new()),
    }
}

/// The text of every `<h2>` and `<h3>` heading.
fn headings(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for level in ["h2", "h3"] {
        let open = format!("<{level}");
        let close = format!("</{level}>");
        let mut rest = html;
        while let Some(i) = rest.find(&open) {
            let after = &rest[i..];
            let Some(gt) = after.find('>') else { break };
            let Some(end) = after.find(&close) else { break };
            out.push(text(&after[gt + 1..end]).trim().to_string());
            rest = &after[end + close.len()..];
        }
    }
    out
}

#[test]
fn removed_forms_appear_only_in_the_removed_list() {
    let html = note_html();
    let (outside, removed) = split_removed(&html);
    let outside = text(&outside);
    let removed = text(&removed);
    let mut hits = Vec::new();
    for token in FORBIDDEN {
        for (n, line) in outside.lines().enumerate() {
            if line.contains(token) {
                hits.push(format!(
                    "{token:?} outside \"Removed\", text line {}: {}",
                    n + 1,
                    line.trim()
                ));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "removed API in the note:\n{}",
        hits.join("\n")
    );
    assert!(
        !removed.is_empty(),
        "the note has no section with id=\"removed\""
    );
    for token in FORBIDDEN {
        assert!(
            removed.contains(token),
            "the \"Removed\" list does not name {token:?}"
        );
    }
}

#[test]
fn every_decided_entry_has_its_heading() {
    let html = note_html();
    let found = headings(&html);
    let missing: Vec<&str> = DECIDED_HEADINGS
        .iter()
        .copied()
        .filter(|h| !found.iter().any(|f| f == h))
        .collect();
    assert!(
        missing.is_empty(),
        "decided headings missing from the note: {missing:?}"
    );
    for h in DECIDED_HEADINGS {
        let n = found.iter().filter(|f| f == h).count();
        assert_eq!(n, 1, "heading {h:?} appears {n} times");
    }
}

#[test]
fn every_primitive_row_says_built_or_designed() {
    let html = note_html();
    let r =
        element_with_id(&html, "primitives-table").expect("a table with id=\"primitives-table\"");
    let table = &html[r];
    let body = &table[table.find("<tbody>").expect("tbody")..];
    let rows: Vec<&str> = body.split("<tr>").skip(1).collect();
    assert!(rows.len() >= 10, "only {} primitive rows", rows.len());
    for row in rows {
        let name = text(row.split("</td>").next().unwrap_or(""))
            .trim()
            .to_string();
        let status = row
            .find("<td class=\"status\">")
            .map(|i| {
                let cell = &row[i..];
                text(&cell[..cell.find("</td>").unwrap_or(cell.len())])
                    .trim()
                    .to_string()
            })
            .unwrap_or_else(|| panic!("row {name:?} has no status cell"));
        assert!(
            status.starts_with("built") || status.starts_with("designed"),
            "row {name:?}: status {status:?} says neither built nor designed"
        );
    }
}

/// The text of every `<code>` element in `html`.
fn codes(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find("<code>") {
        let after = &rest[i + "<code>".len()..];
        let Some(end) = after.find("</code>") else {
            break;
        };
        out.push(text(&after[..end]).trim().to_string());
        rest = &after[end..];
    }
    out
}

/// The events table has a row for every variant of `telepatch::event::Event`
/// that names each of its fields, and no row for an event the type does not
/// have. The variants come from `Event::SHAPES`, which the type's own
/// declaration generates.
#[test]
fn the_events_table_has_every_event_and_its_fields() {
    let html = note_html();
    let r = element_with_id(&html, "events-table").expect("a table with id=\"events-table\"");
    let table = &html[r];
    let body = &table[table.find("<tbody>").expect("tbody")..];
    let mut rows: Vec<(String, Vec<String>)> = Vec::new();
    for row in body.split("<tr>").skip(1) {
        let cells: Vec<&str> = row.split("</td>").collect();
        assert!(cells.len() >= 3, "a row with fewer than three cells: {row}");
        rows.push((text(cells[0]).trim().to_string(), codes(cells[1])));
    }
    let shapes = telepatch::event::Event::SHAPES;
    for (name, fields) in shapes {
        let (_, listed) = rows
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("the events table has no row for {name}"));
        for f in fields.iter().filter(|f| **f != "host") {
            assert!(
                listed.iter().any(|c| c == f),
                "the {name} row does not name its field {f}: {listed:?}"
            );
        }
    }
    for (n, _) in &rows {
        assert!(
            shapes.iter().any(|(name, _)| name == n),
            "the events table has a row for {n}, which is not an event"
        );
    }
    assert_eq!(rows.len(), shapes.len(), "one row per event");
}

#[test]
fn the_unruled_and_held_list_is_in_one_place() {
    let html = note_html();
    let r = element_with_id(&html, "held").expect("a section with id=\"held\"");
    let held = text(&html[r]);
    for needle in [
        "mounts and filesystems",
        "firewall",
        "udev",
        "hostname and locale",
        "system upgrade",
        "package groups",
        "per-user systemd",
        ".force()",
        "--allow-destructive",
    ] {
        assert!(
            held.contains(needle),
            "the held list does not mention {needle:?}"
        );
    }
    // Source repos are built (`distro_repos`), no longer unruled.
    assert!(!held.contains("source repos"), "source repos are built");
    let t = text(&note_html());
    assert!(
        t.contains("h.distro_repos().source_packages()"),
        "no distro_repos row"
    );
    // The kernel command line is built (`kernel_args`); per-user units
    // stay held, and the source package entry says what is still held.
    assert!(!held.contains("h.kernel_args()"), "kernel_args is built");
    assert!(
        !held.contains("bootloaders"),
        "the bootloader hold is lifted"
    );
    assert!(
        held.contains("per-user systemd"),
        "per-user units stay held"
    );
    assert!(
        held.contains("package groups and fetching a source package (apt-get source)"),
        "the held list does not say what is held about source packages"
    );
    assert!(
        !held.contains("package groups and source packages"),
        "reads as the built .source_packages()"
    );
    assert!(t.contains("h.kernel_args().set("), "no kernel_args row");
    // The time zone is built (`timezone`); hostname and locale stay.
    assert!(!held.contains("time zone"), "the time zone is built");
    assert!(t.contains("h.timezone("), "no timezone row");
}

#[test]
fn the_inverse_capture_table_has_a_timezone_row() {
    let html = note_html();
    let at = html
        .find("<tr><td><code>timezone</code></td><td>the zone")
        .expect("an inverse-capture row for timezone");
    let row = text(&html[at..at + html[at..].find("</tr>").unwrap()]);
    assert!(row.contains("previous zone"), "{row}");
}

#[test]
fn the_inverse_capture_table_has_a_kernel_args_row() {
    let html = note_html();
    let at = html
        .find("<tr><td><code>kernel_args</code></td><td>the previous bytes")
        .expect("an inverse-capture row for kernel_args");
    let row = text(&html[at..at + html[at..].find("</tr>").unwrap()]);
    assert!(row.contains("update-grub"), "{row}");
}

#[test]
fn the_reboot_entry_says_a_change_already_in_effect_marks_nothing() {
    let html = note_html();
    let r = element_with_id(&html, "d-reboot").expect("the Reboot entry");
    let t = text(&html[r]);
    assert!(t.contains("already in effect; no reboot"), "{t}");
    assert!(t.contains("h.kernel_args()"), "{t}");
}

#[test]
fn a_role_takes_its_vars_as_an_argument() {
    let html = note_html();
    let r = element_with_id(&html, "d-role-vars").expect("the Vars per role entry");
    let t = text(&html[r]);
    assert!(
        t.contains("A role reads only the struct it is passed"),
        "{t}"
    );
    assert!(t.contains("&h.vars.rust_build"), "{t}");
    assert!(!t.contains("No role reads another role"), "{t}");
    // The role is written with a bare host, and a role that reads no vars
    // takes none.
    assert!(
        t.contains("rust_build(h: &Host, vars: &RustBuildVars)"),
        "{t}"
    );
    assert!(!t.contains("rust_build<V>"), "{t}");
    assert!(t.contains("A role that reads no vars takes none"), "{t}");
    assert!(t.contains("fn tmux(h: &Host)"), "{t}");
    // No role body reads the site's aggregate vars: only a playbook passes `&h.vars.<section>`.
    for line in text(&html).lines() {
        if line.contains("h.vars.") {
            assert!(
                line.contains("&h.vars.") && line.contains("await") || line.contains("passes"),
                "{line}"
            );
        }
    }
}

/// Every role the note shows is the short form: a plain `fn` under
/// `#[role]` whose host is a bare `&Host`. The playbook it shows is a plain
/// `fn` under `#[playbook]`.
#[test]
fn the_role_and_playbook_samples_are_the_short_form() {
    let html = note_html();
    let t = text(&html);
    let lines: Vec<&str> = t.lines().collect();
    let mut roles = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim() == "#[role]" {
            let sig = lines[i + 1];
            assert!(
                sig.starts_with("fn ") && sig.contains("(h: &Host") && !sig.contains("&Host<"),
                "the role under text line {}: {sig}",
                i + 1
            );
            roles.push(sig);
        }
    }
    assert_eq!(roles.len(), 4, "{roles:?}");
    // A role that cannot fail shows no result type; the one that returns an
    // error keeps it.
    for sig in &roles {
        assert_eq!(
            sig.contains("-> Result<(), TraceError>"),
            sig.starts_with("fn rust_build("),
            "{sig}"
        );
    }
    // No sample is a long-form role or playbook, and none boxes a future.
    for line in &lines {
        assert!(
            !(line.trim_start().starts_with("async fn") && line.contains("&Host")),
            "{line}"
        );
        assert!(!line.contains("Box::pin"), "{line}");
    }
    let r = element_with_id(&html, "d-reboot").expect("the Reboot entry");
    let reboot = text(&html[r]);
    let playbook = "#[playbook]\n\
                    fn gpu_host(h: &Host<Vars>) {\n    \
                    gpu_driver(h, &h.vars.gpu_driver).await;\n    \
                    kernel_update(h).await;\n    \
                    h.reboot().if_pending();\n    \
                    cuda_workloads(h, &h.vars.cuda).await;\n\
                    }";
    assert!(reboot.contains(playbook), "{reboot}");
}

/// The note says what the short form means where it first shows a role: both
/// forms compile, a missing return type is a role that returns nothing, and
/// `#[playbook]` marks the playbook.
#[test]
fn the_note_says_what_the_short_role_form_means() {
    let html = note_html();
    let r = element_with_id(&html, "role-form").expect("a paragraph with id=\"role-form\"");
    let t = text(&html[r]);
    for needle in [
        "It is written as a plain fn",
        "#[role] makes the function async",
        "With no return type a role returns nothing",
        "its body may end in an expression of any type",
        "return; leaves it early",
        "A role whose own code can fail writes -> Result<(), TraceError>",
        "No other return type is a role",
        "async fn web<V>(h: &Host<V>, vars: &WebVars) -> Result<(), TraceError>",
        "Both forms compile",
        "A role takes its vars as an argument, and takes none when it reads none",
        "A playbook is a function marked #[playbook]",
        "Playbook::new(\"site\", site)",
    ] {
        assert!(t.contains(needle), "the note does not say {needle:?}:\n{t}");
    }
}

#[test]
fn text_strips_tags_and_entities() {
    assert_eq!(
        text("<code>h.pip(</code>&lt;x&gt; &amp; <span class=\"w\">\"a\"</span>"),
        "h.pip(<x> & \"a\""
    );
}

/// Builders return an owned handle, so the note's examples bind a chain
/// in one statement, and the note says so where it describes handles.
#[test]
fn the_examples_bind_a_chain_and_handles_are_owned() {
    let html = note_html();
    let (outside, _) = split_removed(&html);
    let t = text(&outside);
    for bound in [
        "let daemon = h.file(\"/etc/docker/daemon.json\").content(",
        "let unit = h\n    .unit(\"minikube.service\")\n    .content(",
        "let toolkit = h.pkg(",
    ] {
        assert!(t.contains(bound), "the note has no example {bound:?}");
    }
    // the two-statement form a `&Self` builder forced is gone
    for split in [
        "let daemon = h.file(\"/etc/docker/daemon.json\");",
        "let unit = h.unit(\"minikube.service\");",
    ] {
        assert!(!t.contains(split), "the note still binds first: {split:?}");
    }
    let r = element_with_id(&html, "trace").expect("a section with id=\"trace\"");
    let trace = text(&html[r]);
    for needle in [
        "Every builder on every handle returns the handle, owned",
        "s.reload(); s.when(g);",
        "Fetched",
    ] {
        assert!(
            trace.contains(needle),
            "the trace section does not say {needle:?}"
        );
    }
}

/// The `#d-unit` example's svc line traces as written: state wants and a
/// guarded restart on one chain. The unit's `.content` takes bytes
/// here; the template value it shows is covered by the template tests.
#[test]
fn the_minikube_example_traces_as_written() {
    let html = note_html();
    let r = element_with_id(&html, "d-unit").expect("a section with id=\"d-unit\"");
    let unit_text = text(&html[r]);
    let line = "h.svc(\"minikube\").enabled().started().restart_on(&unit);";
    assert!(
        unit_text.contains(line),
        "the note no longer shows {line:?}"
    );

    let h = telepatch::Host::new(
        "t",
        telepatch::facts::os::Os::parse("ID=debian\nVERSION_ID=12\n").unwrap(),
        std::rc::Rc::new(()),
    );
    let unit = h
        .unit("minikube.service")
        .content("[Service]\nExecStart=/usr/local/bin/minikube start\n")
        .mode(0o600);
    h.svc("minikube").enabled().started().restart_on(&unit);
    let snap = h.snapshot();
    assert!(snap.errors.is_empty(), "{:?}", snap.errors);

    // and the note says what the chain means
    let r = element_with_id(&html, "d-restart-guard").expect("d-restart-guard");
    let guard_text = text(&html[r]);
    for needle in [
        "h.svc(\"docker\").enabled().started().restart_on(&daemon);",
        "the state wants apply on every run",
        ".when(g) guards the op the handle names when it is called",
    ] {
        assert!(
            guard_text.contains(needle),
            "d-restart-guard does not say {needle:?}"
        );
    }
    assert!(
        !text(&html).contains("an action on an op of its own"),
        "the note still says a restart must be an op of its own"
    );
}
