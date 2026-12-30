//! The README, the design note and the justfile name the live runner: the
//! binary, the one recipe that starts it, how its cases are named, what a
//! machine case asks for and holds, and the fixture site the recipes build
//! static and put beside it.

use std::path::Path;

fn tracked(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn the_note_names_the_runner_the_recipe_and_how_the_cases_are_named() {
    let note = tracked("docs/execution-model.html");
    let from = note.find(r#"id="harness""#).unwrap();
    let harness = &note[from..];
    let harness = &harness[..harness.find("</section>").unwrap()];
    for want in [
        "<h3>The live runner</h3>",
        "<code>crates/telepatch-live</code>",
        "<code>live</code>",
        "<code>just test-live [name]</code>",
        "<code>docker_&lt;name&gt;</code>",
        "<code>machine_&lt;name&gt;</code>",
        "<code>tmp/live/live machine_</code>",
        "<code>live --list</code>",
        "<code>tests/cases.txt</code>",
        "<code>tmp/live/live docker_</code>",
        "<code>&lt;case dir&gt;/os-release/&lt;distro&gt;</code>",
        "<code>docker_openbao_v1_and_v2_from_a_dev_server</code>",
        "<code>bao</code>",
        "<code>--read-openbao</code>",
        "<code>live-site</code>",
        "<code>TP_LIVE_SITE</code>",
        "<code>live-site plan &lt;playbook&gt; --distro ubuntu2404</code>",
        "<code>local_user_nologin</code>",
        "<code>vars/services.toml</code>",
    ] {
        assert!(harness.contains(want), "the note lacks {want:?}");
    }
    for old in ["os", "openbao"] {
        let gone = format!("test-live-{old}");
        assert!(!note.contains(&gone), "the note still names {gone}");
    }
}

/// The paragraph of the note that starts with `start`, up to its end.
fn paragraph<'a>(note: &'a str, start: &str) -> &'a str {
    let from = note
        .find(start)
        .unwrap_or_else(|| panic!("the note has no paragraph that starts {start:?}"));
    let para = &note[from..];
    &para[..para.find("</p>").unwrap()]
}

#[test]
fn the_note_says_what_a_machine_case_asks_for_and_how_it_reads_a_run() {
    let note = tracked("docs/execution-model.html");
    let para = paragraph(
        &note,
        "<p>A case that runs on a whole machine is <code>machine_&lt;name&gt;</code>.",
    );
    for want in [
        "<code>tests/machine-provider</code>",
        "one Ubuntu 24.04 machine with 1 GiB of memory",
        "<code>live-site</code>",
        "<code>TP_LIVE_SITE</code>",
        "<code>Site::run</code>",
        "the engine's event type",
        "<code>run&lt;N&gt;.jsonl</code>",
        "<code>op_start</code> and <code>op_result</code>",
        "<code>run&lt;N&gt;.out</code>, only for what no event carries",
        "nothing is read from a checkout",
        "no gate starts a machine",
        "<code>tmp/live/live machine_</code>",
    ] {
        assert!(para.contains(want), "the paragraph lacks {want:?}: {para}");
    }
}

#[test]
fn the_note_says_what_each_machine_case_holds() {
    let note = tracked("docs/execution-model.html");
    let para = paragraph(&note, "<p><code>machine_services</code> runs ");
    for want in [
        "<code>services</code> five times",
        "<code>tp-probe.service</code>",
        "<code>tp-probe-off.service</code>",
        "<code>tp-probe-masked.service</code>",
        "<code>!started(</code>",
        "one <code>daemon_reload</code> event",
        "no <code>daemon_reload</code> event",
        "the same main PID",
    ] {
        assert!(para.contains(want), "the paragraph lacks {want:?}: {para}");
    }
}

#[test]
fn the_note_says_what_the_reboot_case_holds() {
    let note = tracked("docs/execution-model.html");
    let para = paragraph(&note, "<p><code>machine_reboot</code> runs ");
    for want in [
        "<code>reboot</code> five times",
        "the machine's boot id over ssh",
        "one <code>reboot</code> event",
        "<code>--reboot never</code>",
        "<code>reboot pending at barrier</code>",
        "one <code>reboot_pending</code> event",
        "<code>/run/telepatch/reboot-pending</code>",
        "<code>/etc/tp-reboot-marked</code>",
        "<code>after=2</code>",
        "reads nothing from what a run printed",
    ] {
        assert!(para.contains(want), "the paragraph lacks {want:?}: {para}");
    }
}

#[test]
fn the_note_says_what_the_undo_fs_case_holds() {
    let note = tracked("docs/execution-model.html");
    let para = paragraph(&note, "<p><code>machine_undo_fs</code> holds ");
    for want in [
        "a 64 MiB ext4 image mounted on a loop device at <code>/srv/tpfs</code>",
        "holds each to the playbook's own before any run",
        "<code>fetched, sha256 ok</code>",
        "<code>/srv/tpfs/.telepatch/tmp/&lt;run&gt;/undo/root/</code>",
        "no <code>/.telepatch</code> on the root filesystem",
        "the third in the main cache with its owner marker",
        "the listing op alone changed and every other op ended unchanged",
        "say <code>cached</code>",
        "a later mtime than after the first run",
        "<code>Machine::site_args()</code>",
        "They write no run log",
        "<code>cache purge</code> without <code>--yes</code>",
        "<code>cache purge --yes</code>",
        "a stand-in for a dead run's undo data",
        "<code>0.0 MB</code>",
        "a refused <code>sudo</code> is a failed check",
    ] {
        assert!(para.contains(want), "the paragraph lacks {want:?}: {para}");
    }
}

#[test]
fn the_note_says_what_the_local_user_case_holds() {
    let note = tracked("docs/execution-model.html");
    let para = paragraph(&note, "<p><code>machine_local_user</code> holds ");
    for want in [
        "<code>as_user</code> in a run with <code>--local</code>",
        "no run of it goes from the runner to the machine",
        "<code>tpuser</code> with <code>/bin/bash</code>",
        "<code>tpnologin</code> with <code>/usr/sbin/nologin</code>",
        "<code>/usr/local/bin/live-site</code> with <code>Machine::put</code>",
        "asks it to <code>list</code>",
        "under <code>sudo -n</code>, where the caller is root",
        "again as the machine's login user",
        "both ops changed",
        "<code>~tpuser/marker</code> holds <code>tpuser</code>",
        "what <code>id -un</code> printed in the user's own shell",
        "both files are the user's",
        "<code>sudo -n -iu tpnologin bash refused on this machine</code>",
        "in the detail the closing object carries",
        "neither file in <code>~tpnologin</code>",
        "<code>--log /tmp/local-user-run&lt;X&gt;.jsonl</code>",
        "<code>SiteRun::read</code>",
        "The host's name is the one the closing object gives",
        "reads nothing from what a run printed",
    ] {
        assert!(para.contains(want), "the paragraph lacks {want:?}: {para}");
    }
}

#[test]
fn the_note_says_live_bin_copies_the_fixture_site_beside_the_live_runner() {
    let note = tracked("docs/execution-model.html");
    let from = note.find("<p><code>just live-bin</code> builds").unwrap();
    let para = &note[from..];
    let para = &para[..para.find("</p>").unwrap()];
    for want in [
        "<code>live</code> and <code>live-site</code>",
        "all five are static",
    ] {
        assert!(para.contains(want), "the paragraph lacks {want:?}: {para}");
    }
}

#[test]
fn the_notes_openbao_entry_names_the_case_that_is_its_live_proof() {
    let note = tracked("docs/execution-model.html");
    let from = note.find(r#"id="d-openbao-crate""#).unwrap();
    let entry = &note[from..];
    let entry = &entry[..entry.find("</section>").unwrap()];
    let want = "<code>docker_openbao_v1_and_v2_from_a_dev_server</code>";
    assert!(entry.contains(want), "the entry lacks {want:?}");
    let old = ["One live", " test"].concat();
    assert!(!entry.contains(&old), "the entry still says {old:?}");
}

#[test]
fn the_readme_names_the_runner_the_recipe_and_how_the_cases_are_named() {
    let readme = tracked("README.md");
    for want in [
        "just test-live",
        "`live`",
        "crates/telepatch-live",
        "`docker_`",
        "tests/docker-provider",
        "`machine_`",
        "just test-live machine_",
        "FAIL <case>: no machine provider at",
        "the live runner: the engine's tests that need a real Docker daemon or a machine",
    ] {
        assert!(readme.contains(want), "the README lacks {want:?}");
    }
    for old in ["os", "pkg", "ssh"] {
        let gone = format!("test-live-{old}");
        assert!(!readme.contains(&gone), "the README still names {gone}");
    }
}

#[test]
fn the_justfile_has_one_recipe_for_the_runner_and_both_recipes_put_the_static_site_beside_it() {
    let justfile = tracked("justfile");
    let recipes: Vec<&str> = justfile
        .lines()
        .filter(|l| l.starts_with("test-live"))
        .collect();
    assert_eq!(
        recipes,
        ["test-live *name:"],
        "the recipes that start with test-live"
    );
    for want in [
        concat!(
            "    cargo build -q -p telepatch-live --bin live\n",
            "    cargo build -q --release --target x86_64-unknown-linux-musl -p telepatch-live --bin live-site\n",
            "    install -m 755 target/x86_64-unknown-linux-musl/release/live-site target/debug/live-site\n",
            "    target/debug/live \"$@\"\n",
        ),
        "-p telepatch-live --bin live --bin live-site\n",
        "for f in harness-proof harness-compare examples/proof-site live live-site; do",
    ] {
        assert!(justfile.contains(want), "the justfile lacks {want:?}");
    }
    for old in [
        ["-p telepatch --test", " live"].concat(),
        ["-p telepatch-openbao --test", " live"].concat(),
        ["test-live", "-openbao"].concat(),
    ] {
        assert!(!justfile.contains(&old), "the justfile still has {old}");
    }
}
