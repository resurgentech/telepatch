//! The case `machine_undo_fs`: inverse capture, fetches and the cache
//! commands on a second filesystem, which the engine finds by its real walk
//! of a machine's devices. One machine, in this order:
//!
//! 1. The setup, one script run as root: a 64 MiB ext4 image mounted on a
//!    loop device at `/srv/tpfs`, the file and the two directories the
//!    playbook changes and removes, and the three files it fetches, under
//!    `/var/lib/tp-fetch`. The script prints the three files' sums, and each
//!    is held to the playbook's own before any run, so a wrong byte fails
//!    here and not as a fetch that does not verify.
//! 2. Run 1 of the fixture site's playbook `undo_fs`. The host ends changed
//!    and the three fetches are downloads. The playbook's last op wrote what
//!    the run held mid-run into a file on the machine, and the case reads
//!    it: two backups under `/srv/tpfs/.telepatch/tmp/<run>/undo/root/` with
//!    a link to each in the stage, one plain directory in the stage for the
//!    target on the stage's own filesystem, and no `/.telepatch` on the root
//!    filesystem; the two downloads as cache entries on `/srv/tpfs` with a
//!    link to each in the stage and no file there, the third in the main
//!    cache with its owner marker. After the run the stage and the `tmp` on
//!    `/srv/tpfs` are gone, and each target holds what the playbook says.
//! 3. Run 2, at least two seconds later. The listing op is unguarded and
//!    changes on every run, so this is not a run that changed nothing: it
//!    exits 0, the listing op alone changed, and every other op ended
//!    unchanged. The three fetches are cache hits, no fetch directory was
//!    made, and each of the two cache items on `/srv/tpfs` has a later mtime
//!    than after run 1: a hit touches the item it uses.
//! 4. The site binary's cache commands against the machine. `cache usage`
//!    lists both cache directories with a size, the main one not zero.
//!    `cache purge` without `--yes` says what it would remove and removes
//!    nothing. `cache purge --yes` empties both caches and removes the owner
//!    markers, and leaves the fetched files and a stand-in for a dead run's
//!    undo data under `/srv/tpfs/.telepatch/tmp` alone. `cache usage` then
//!    shows no cache directory with a size above zero.
//!
//! A run is read from its events. What is read as text is what no event
//! carries: the listing file the playbook's last op wrote on the machine
//! ([`check_mid_undo`], [`check_mid_fetch`]), what the cache commands
//! printed, which write no run log ([`check_usage`], [`check_dry_purge`],
//! [`check_usage_zero`]), and what the setup printed ([`check_setup`]).
//!
//! The caches and the `.telepatch` directories are root's alone. As the
//! login user a test of a path under them cannot tell a path that is not
//! there from one it may not see, so every read of them goes through
//! `sudo`, and `sudo` itself is tried first ([`as_root`]).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use telepatch::event::Event;
use telepatch::report::{FetchState, Outcome};
use telepatch_harness::{Case, CaseResult, Context, Machine, Providers, Site, SiteRun};
use telepatch_live::site::undo_fs::{
    BLOB_SUM, BLOB_URL, MAIN_SUM, MAIN_URL, MID_LISTING, NAME, PKG_SUM, PKG_URL,
};

use super::{Checked, Checks, Op, case, check_changed, expect, files, ops, sh};

/// The three files the playbook fetches: the URL and the sum of each.
const SERVED: [(&str, &str); 3] = [
    (BLOB_URL, BLOB_SUM),
    (PKG_URL, PKG_SUM),
    (MAIN_URL, MAIN_SUM),
];
/// The sums of the two whose targets are on `/srv/tpfs`: their cache is
/// there.
const ON_TPFS: [&str; 2] = [BLOB_SUM, PKG_SUM];
/// The size of the third, whose target is on the root filesystem: 256 KiB,
/// so that `cache usage`, which prints one decimal of MB, shows a size that
/// is not zero for the main cache.
const MAIN_BYTES: u32 = 262_144;

/// The cache of the second filesystem, its owner markers and its working
/// directory.
const TPFS_CACHE: &str = "/srv/tpfs/.telepatch/cache/sha256";
const TPFS_OWNERS: &str = "/srv/tpfs/.telepatch/cache/owners";
const TPFS_TMP: &str = "/srv/tpfs/.telepatch/tmp";
/// The main cache and its owner markers.
const MAIN_CACHE: &str = "/var/cache/telepatch/sha256";
const MAIN_OWNERS: &str = "/var/cache/telepatch/owners";
/// Where a run's stage is, `<STAGE>/<run>`.
const STAGE: &str = "/var/tmp/telepatch";

/// How the description of the playbook's last op starts: the op that lists
/// what the run holds mid-run.
const LISTING_OP: &str = "sh ( for d in /srv/tpfs/.telepatch/tmp/";

/// A stand-in for the undo data of a run that died: a real run's own `tmp`
/// is gone when it ends, so the case makes this one, as root, to see that a
/// purge leaves `tmp` alone while it holds anything.
const DEAD_RUN: &str = "/srv/tpfs/.telepatch/tmp/tp-dead-run/undo/root";
/// What the stand-in's one file holds.
const DEAD_DATA: &str = "tp dead run data";

/// The package the playbook unpacks, as base64: a tgz of
/// `pkg-1.0/{README,bin/tool}` with fixed bytes. The setup decodes it on the
/// machine and the case holds its sum there to `PKG_SUM`.
const PKG_TGZ_BASE64: &str = "H4sIAAAAAAAAA+3VSwrCMBSFYceuIhtQ00eSsWCHTtxB1frAR0uN+7cVC7Yo4iBR8f8myexeOOSk2K0HwVCOeg7JilHqela654O7NjrsCeVyqcb5ZNNSCB+jvlFxy3+WjCfTxM2MOlQdx8/zD7v5Gx1V+Us367T9ef62EKvMLjaizNLlIet/eh/41bz/+fbo7A94v/+Niuh/L+7zt3m+dzHjZf9L1c4/kHGo6H8f6swpfQAAAAAAAAAAAAD4fRfw7WVeACgAAA==";

/// What starts every command that reads as root: when `sudo` is refused the
/// command prints this and ends, so a check finds `(sudo failed)` and not
/// the `absent` or the empty answer a refused read would give.
const SUDO_FIRST: &str = "sudo -n true 2>/dev/null || { echo '(sudo failed)'; exit 0; }; ";

/// The first line of both problem lists when the listing has no run id.
const NO_RUN_LINE: &str = "no `run <id>` line";

/// One read of the machine: what is read, the stdout wanted, and the
/// command.
type Read = (String, String, String);

pub fn cases() -> Vec<Case> {
    vec![case("undo_fs", undo_fs)]
}

fn undo_fs(cx: &mut Context<'_>, machine: &Machine, site: &Site) -> CaseResult {
    // the host's name in a run's closing object and in the cache commands'
    // output is what --host was given
    let host = machine.dest();
    let dir = cx.dir().to_path_buf();

    let out = machine.run_script(setup_script().as_bytes(), &[])?;
    let kept = dir.join("setup.out");
    let printed = [out.stdout.as_slice(), out.stderr.as_slice()].concat();
    std::fs::write(&kept, printed).map_err(|e| format!("cannot write {}: {e}", kept.display()))?;
    for l in String::from_utf8_lossy(&out.stdout).lines() {
        cx.say(&format!("setup: {l}"));
    }
    let mut checks = Checks::new("setup");
    checks.add(cx, check_setup(&out, &kept));
    checks.end()?;

    let run = site.run(cx, NAME, machine, &[])?;
    let kept = dir.join("mid-run1.txt");
    let mut checks = Checks::new("run 1");
    checks.add(cx, check_changed(&run, host));
    checks.add(cx, check_fetches(&run, FetchState::Fetched));
    let mid = listing(cx, &mut checks, machine, &kept);
    checks.add(cx, check_mid_undo(&mid, &kept));
    checks.add(cx, check_mid_fetch(&mid, Found::Download, &kept));
    for (label, want, cmd) in after_run_1() {
        checks.add(cx, expect(machine, &label, &want, &cmd));
    }
    checks.add(
        cx,
        stage_of(&mid).and_then(|stage| {
            expect(
                machine,
                &format!("after the run {stage}"),
                "absent",
                &stage_cmd(&stage),
            )
        }),
    );
    checks.end()?;

    // the mtime of each cache item on the second filesystem: run 1 made the
    // items, so this is the time of the download
    let before = ON_TPFS.map(|sum| mtime(machine, sum));
    for (sum, at) in ON_TPFS.iter().zip(&before) {
        cx.say(&format!(
            "after run 1: the mtime of {TPFS_CACHE}/{sum} is {at}"
        ));
    }
    // an mtime is read in whole seconds: two seconds, so that run 2's touch
    // cannot land in the second of run 1's download, however short the runs
    std::thread::sleep(Duration::from_secs(2));

    let run = site.run(cx, NAME, machine, &[])?;
    let kept = dir.join("mid-run2.txt");
    let mut checks = Checks::new("run 2");
    checks.add(cx, check_settled(&run));
    checks.add(cx, check_fetches(&run, FetchState::Cached));
    let mid = listing(cx, &mut checks, machine, &kept);
    checks.add(cx, check_mid_fetch(&mid, Found::Hit, &kept));
    checks.add(
        cx,
        expect(
            machine,
            "after run 2 /srv/tpfs/.telepatch holds",
            "cache",
            &as_root("sudo -n ls /srv/tpfs/.telepatch"),
        ),
    );
    for (sum, at) in ON_TPFS.iter().zip(&before) {
        checks.add(cx, check_touched(sum, at, &mtime(machine, sum)));
    }
    checks.end()?;

    let mut checks = Checks::new("cache usage");
    for (label, want, cmd) in before_the_cache_commands() {
        checks.add(cx, expect(machine, &label, &want, &cmd));
    }
    let usage = cache_cmd(
        site.binary(),
        &dir,
        cx.providers(),
        machine,
        "cache-usage1",
        &["usage"],
    )?;
    say_printed(cx, &usage);
    checks.add(cx, check_exit(&usage));
    checks.add(cx, check_usage(&usage, host));
    checks.end()?;

    let mut checks = Checks::new("cache purge");
    let dry = cache_cmd(
        site.binary(),
        &dir,
        cx.providers(),
        machine,
        "cache-purge-dry",
        &["purge"],
    )?;
    say_printed(cx, &dry);
    checks.add(cx, check_dry_purge(&dry));
    for (label, want, cmd) in after_dry_purge() {
        checks.add(cx, expect(machine, &label, &want, &cmd));
    }
    checks.end()?;

    let mut checks = Checks::new("cache purge --yes");
    checks.add(cx, make_dead_run(machine));
    let (label, want, cmd) = dead_run_read("is there before the purge");
    checks.add(cx, expect(machine, &label, &want, &cmd));
    let purge = cache_cmd(
        site.binary(),
        &dir,
        cx.providers(),
        machine,
        "cache-purge",
        &["purge", "--yes"],
    )?;
    say_printed(cx, &purge);
    checks.add(cx, check_exit(&purge));
    for (label, want, cmd) in after_purge() {
        checks.add(cx, expect(machine, &label, &want, &cmd));
    }
    let usage = cache_cmd(
        site.binary(),
        &dir,
        cx.providers(),
        machine,
        "cache-usage2",
        &["usage"],
    )?;
    say_printed(cx, &usage);
    checks.add(cx, check_exit(&usage));
    checks.add(cx, check_usage_zero(&usage, host));
    checks.end()
}

/// Where the setup put the file the playbook fetches as `url`.
fn served(url: &str) -> &str {
    url.strip_prefix("file://").unwrap_or(url)
}

/// The setup, a script for the machine's root: the second filesystem, the
/// three targets, all there before the run (the file the content op backs
/// up, the directory on the image and the one under `/var/tmp`), the three
/// files to fetch, and the directory the third is fetched into, which must
/// be there for its op. It ends by printing the sum of each file to fetch,
/// as `sha256sum` does, and the device of each of the two filesystems.
fn setup_script() -> String {
    let [blob, pkg, main] = SERVED.map(|(url, _)| served(url));
    format!(
        "set -e\n\
         truncate -s 64M /var/lib/tp-undo.img\n\
         mkfs.ext4 -q -F /var/lib/tp-undo.img\n\
         mkdir -p /srv/tpfs\n\
         mount -o loop /var/lib/tp-undo.img /srv/tpfs\n\
         printf 'old bytes\\n' > /srv/tpfs/tp-undo-file\n\
         mkdir -p /srv/tpfs/tp-undo-gone/sub /var/tmp/tp-undo-fs/gone/sub\n\
         printf 'x\\n' > /srv/tpfs/tp-undo-gone/sub/f\n\
         printf 'y\\n' > /var/tmp/tp-undo-fs/gone/sub/f\n\
         mkdir -p /var/lib/tp-fetch /opt/tp-undo-fs\n\
         printf 'tp fetch bytes\\n' > {blob}\n\
         head -c {MAIN_BYTES} /dev/zero | tr '\\0' m > {main}\n\
         printf '%s' '{PKG_TGZ_BASE64}' | base64 -d > {pkg}\n\
         sha256sum {blob} {pkg} {main}\n\
         echo \"device $(stat -c %d /srv/tpfs) on /srv/tpfs, $(stat -c %d /var/tmp) on /var/tmp\"\n"
    )
}

/// The setup exited 0 and printed, for each file the playbook fetches, the
/// sum the playbook holds it to. What it printed is in `kept`.
fn check_setup(out: &Output, kept: &Path) -> Checked {
    let printed = String::from_utf8_lossy(&out.stdout);
    let mut problems = Vec::new();
    if !out.status.success() {
        problems.push(format!("the script failed ({})", out.status));
    }
    for (url, sum) in SERVED {
        let path = served(url);
        let tail = format!("  {path}");
        match printed.lines().find_map(|l| l.strip_suffix(tail.as_str())) {
            Some(found) if found == sum => {}
            Some(found) => problems.push(format!("{path} has the sum {found}, wanted {sum}")),
            None => problems.push(format!("no sum of {path} was printed")),
        }
    }
    none_of(
        "the setup exited 0, and each of the three files to fetch has the sum the playbook holds it to",
        &problems,
        "what the setup printed",
        kept,
    )
}

/// `cmd` with `sudo` tried first ([`SUDO_FIRST`]).
fn as_root(cmd: &str) -> String {
    format!("{SUDO_FIRST}{cmd}")
}

/// The command that prints `present` or `absent` for `path`, tested as root
/// with `flag` (`-e`, `-d`).
fn present_cmd(flag: &str, path: &str) -> String {
    as_root(&format!(
        "if sudo -n test {flag} {path}; then echo present; else echo absent; fi"
    ))
}

/// The command that prints `present` when a run's stage is still there, as
/// anything at all, a dangling link among them.
fn stage_cmd(stage: &str) -> String {
    as_root(&format!(
        "if sudo -n test -e {stage} || sudo -n test -L {stage}; then echo present; else echo absent; fi"
    ))
}

/// The command that prints every lock and usage record under either cache's
/// parent: there is none, the engine keeps neither.
fn locks_cmd() -> String {
    as_root(
        "sudo -n find /var/cache/telepatch /srv/tpfs/.telepatch \\( -name '.telepatch-usage*' -o -name .lock -o -name .caches.lock \\) -print 2>/dev/null; true",
    )
}

fn read(label: impl Into<String>, want: impl Into<String>, cmd: impl Into<String>) -> Read {
    (label.into(), want.into(), cmd.into())
}

/// The first 12 characters of a sum, for a label.
fn short(sum: &str) -> &str {
    &sum[..sum.len().min(12)]
}

/// What is left after run 1. `/srv/tpfs/.telepatch` holds the cache and
/// nothing else, its `tmp` gone with the run, and the cache holds the two
/// downloads; the main cache holds the third and neither of those; and each
/// target holds what the playbook says.
fn after_run_1() -> Vec<Read> {
    let mut on_tpfs = ON_TPFS;
    on_tpfs.sort_unstable();
    let mut reads = vec![
        read(
            format!("after the run {TPFS_TMP}"),
            "absent",
            present_cmd("-e", TPFS_TMP),
        ),
        read(
            "after the run /srv/tpfs/.telepatch holds",
            "cache",
            as_root("sudo -n ls /srv/tpfs/.telepatch"),
        ),
        read(
            "after the run the cache on /srv/tpfs holds",
            on_tpfs.join(" "),
            as_root(&format!(
                "sudo -n ls {TPFS_CACHE} | sort | tr '\\n' ' ' | sed 's/ $//'"
            )),
        ),
        read(
            "the cache entries on /srv/tpfs are root's, mode 644",
            "644 root",
            as_root(&format!(
                "sudo -n sh -c 'for f in {TPFS_CACHE}/*; do stat -c \"%a %U\" \"$f\"; done' | sort -u"
            )),
        ),
    ];
    for sum in ON_TPFS {
        reads.push(read(
            format!(
                "the main cache's entry for {}.., a file of /srv/tpfs",
                short(sum)
            ),
            "absent",
            present_cmd("-e", &format!("{MAIN_CACHE}/{sum}")),
        ));
    }
    reads.extend([
        read(
            format!(
                "the main cache's entry for {}.., the root filesystem's file",
                short(MAIN_SUM)
            ),
            "present",
            present_cmd("-e", &format!("{MAIN_CACHE}/{MAIN_SUM}")),
        ),
        read(
            "the main cache holds",
            MAIN_SUM,
            as_root(&format!("sudo -n ls {MAIN_CACHE}")),
        ),
        read(
            "the main cache's entry is root's, mode 644",
            "644 root",
            as_root(&format!("sudo -n stat -c '%a %U' {MAIN_CACHE}/{MAIN_SUM}")),
        ),
        read(
            "after the run /opt/tp-undo-fs/main.bin, its size and its sum",
            format!("{MAIN_BYTES} {MAIN_SUM}"),
            "echo \"$(stat -c %s /opt/tp-undo-fs/main.bin) $(sha256sum < /opt/tp-undo-fs/main.bin | cut -d' ' -f1)\"",
        ),
        read(
            "after the run /srv/tpfs/tp-fetch-blob.txt",
            "tp fetch bytes",
            "cat /srv/tpfs/tp-fetch-blob.txt",
        ),
        read(
            "after the run /srv/tpfs/tp-fetch-tree/README",
            "tp fetch readme",
            "cat /srv/tpfs/tp-fetch-tree/README",
        ),
        read(
            "the second filesystem has a device of its own",
            "different",
            "[ \"$(stat -c %d /srv/tpfs)\" != \"$(stat -c %d /var/tmp)\" ] && echo different || echo same",
        ),
        read(
            "after the run /.telepatch",
            "absent",
            "[ -e /.telepatch ] && echo present || echo absent",
        ),
        read(
            "after the run /srv/tpfs/tp-undo-file",
            "new bytes",
            "cat /srv/tpfs/tp-undo-file",
        ),
        read(
            "after the run /srv/tpfs/tp-undo-gone",
            "absent",
            "[ -e /srv/tpfs/tp-undo-gone ] && echo present || echo absent",
        ),
        read(
            "after the run /var/tmp/tp-undo-fs/gone",
            "absent",
            "[ -e /var/tmp/tp-undo-fs/gone ] && echo present || echo absent",
        ),
    ]);
    reads
}

/// Before the cache commands: beside each cache, the playbook's owner
/// marker for each item it fetched, and no lock or usage record.
fn before_the_cache_commands() -> Vec<Read> {
    let mut reads: Vec<Read> = ON_TPFS
        .iter()
        .map(|sum| {
            read(
                format!("the owner marker {TPFS_OWNERS}/{NAME}/{}..", short(sum)),
                "present",
                present_cmd("-e", &format!("{TPFS_OWNERS}/{NAME}/{sum}")),
            )
        })
        .collect();
    reads.push(read(
        format!(
            "the owner marker {MAIN_OWNERS}/{NAME}/{}..",
            short(MAIN_SUM)
        ),
        "present",
        present_cmd("-e", &format!("{MAIN_OWNERS}/{NAME}/{MAIN_SUM}")),
    ));
    reads.push(read(
        "the locks and usage records under /var/cache/telepatch and /srv/tpfs/.telepatch (none)",
        "",
        locks_cmd(),
    ));
    reads
}

/// After `cache purge` without `--yes`: both caches hold what they held.
fn after_dry_purge() -> Vec<Read> {
    vec![
        read(
            "after a purge without --yes, the items in the cache on /srv/tpfs",
            "2",
            as_root(&format!("sudo -n ls {TPFS_CACHE} | wc -l")),
        ),
        read(
            "after a purge without --yes, the items in the main cache",
            "1",
            as_root(&format!("sudo -n ls {MAIN_CACHE} | wc -l")),
        ),
    ]
}

/// Makes the stand-in for a dead run's undo data, as root: the directory
/// [`DEAD_RUN`] and in it the file `keep`, which holds [`DEAD_DATA`]. The
/// command gives the same result when it runs twice.
fn make_dead_run(machine: &Machine) -> Checked {
    let cmd = format!(
        "sudo -n mkdir -p {DEAD_RUN} && printf '%s\\n' '{DEAD_DATA}' | sudo -n tee {DEAD_RUN}/keep >/dev/null"
    );
    match sh(machine, &cmd) {
        Ok(_) => Ok(format!(
            "a stand-in for a dead run's undo data is made, {DEAD_RUN}/keep"
        )),
        Err(e) => Err(format!(
            "wanted a stand-in for a dead run's undo data at {DEAD_RUN}/keep; {e}"
        )),
    }
}

/// The read of the stand-in's file; `when` ends the label.
fn dead_run_read(when: &str) -> Read {
    read(
        format!("the stand-in for a dead run's undo data {when}"),
        DEAD_DATA,
        as_root(&format!("sudo -n cat {DEAD_RUN}/keep")),
    )
}

/// After `cache purge --yes`: both caches hold no file and the owner
/// markers are gone; the fetched files themselves, the stand-in and the
/// `tmp` that holds it are as they were; and there is still no lock.
fn after_purge() -> Vec<Read> {
    vec![
        read(
            format!("after cache purge --yes, the files in {TPFS_CACHE}"),
            "0",
            as_root(&format!(
                "sudo -n find {TPFS_CACHE} -type f 2>/dev/null | wc -l"
            )),
        ),
        read(
            format!("after cache purge --yes {TPFS_OWNERS}"),
            "absent",
            present_cmd("-e", TPFS_OWNERS),
        ),
        read(
            format!("after cache purge --yes, the files in {MAIN_CACHE}"),
            "0",
            as_root(&format!(
                "sudo -n find {MAIN_CACHE} -type f 2>/dev/null | wc -l"
            )),
        ),
        read(
            format!(
                "after cache purge --yes the main cache's entry {}..",
                short(MAIN_SUM)
            ),
            "absent",
            present_cmd("-e", &format!("{MAIN_CACHE}/{MAIN_SUM}")),
        ),
        read(
            format!("after cache purge --yes {MAIN_OWNERS}"),
            "absent",
            present_cmd("-e", MAIN_OWNERS),
        ),
        read(
            "after cache purge --yes /opt/tp-undo-fs/main.bin itself, its size",
            MAIN_BYTES.to_string(),
            "stat -c %s /opt/tp-undo-fs/main.bin",
        ),
        dead_run_read("is untouched after cache purge --yes"),
        read(
            format!("after cache purge --yes the directory {TPFS_TMP}"),
            "present",
            present_cmd("-d", TPFS_TMP),
        ),
        read(
            "after cache purge --yes the fetched file itself, /srv/tpfs/tp-fetch-blob.txt",
            "tp fetch bytes",
            "cat /srv/tpfs/tp-fetch-blob.txt",
        ),
        read(
            "after cache purge --yes, the locks and usage records under /var/cache/telepatch and /srv/tpfs/.telepatch (none)",
            "",
            locks_cmd(),
        ),
    ]
}

/// The mtime of the cache item `sum` on the second filesystem, in seconds;
/// when it cannot be read, the reason, which [`check_touched`] refuses.
fn mtime(machine: &Machine, sum: &str) -> String {
    sh(machine, &format!("sudo -n stat -c %Y {TPFS_CACHE}/{sum}"))
        .unwrap_or_else(|e| format!("(failed: {e})"))
}

/// Reads the listing the playbook's last op wrote, as root, keeps it in the
/// case's directory at `keep` and prints it among the case's lines. A
/// listing that cannot be read is a failed check of `checks`, and is then
/// empty.
fn listing(cx: &mut Context<'_>, checks: &mut Checks, machine: &Machine, keep: &Path) -> String {
    let read = sh(machine, &format!("sudo -n cat {MID_LISTING}"))
        .map_err(|e| format!("wanted the mid-run listing {MID_LISTING}; {e}"))
        .and_then(|text| match std::fs::write(keep, &text) {
            Ok(()) => Ok(text),
            Err(e) => Err(format!("cannot write {}: {e}", keep.display())),
        });
    match read {
        Ok(text) => {
            cx.say(&format!(
                "the mid-run listing {MID_LISTING}, kept in {}:",
                keep.display()
            ));
            for l in text.lines() {
                cx.say(&format!("     | {l}"));
            }
            text
        }
        Err(why) => {
            checks.add(cx, Err(why));
            String::new()
        }
    }
}

/// The run id of a listing: what follows `run` on the first line that
/// starts with that word; none when it has no such line, or the line names
/// nothing.
fn mid_run(listing: &str) -> Option<&str> {
    listing
        .lines()
        .find_map(|l| l.strip_prefix("run "))
        .filter(|run| !run.is_empty())
}

/// The rest of each line of `text` whose first word is `tag`.
fn tagged<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    text.lines()
        .filter_map(|l| l.strip_prefix(tag)?.strip_prefix(' '))
        .collect()
}

/// `text` has the line `line`, whole.
fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l == line)
}

/// A name that is safe in a command and names one directory: letters,
/// digits and `-`, which is what the engine makes a run id of.
fn plain_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The stage of the run a listing is of, `/var/tmp/telepatch/<run>`, for
/// the check that it is gone. A listing with no run id leaves that check
/// with nothing to name, which is a failure and not a pass; a run id that
/// is not a plain name goes into no command.
fn stage_of(listing: &str) -> Result<String, String> {
    let why = match mid_run(listing) {
        Some(run) if plain_name(run) => return Ok(format!("{STAGE}/{run}")),
        Some(run) => format!("the listing's run id {run:?} is not a plain name"),
        None => "the listing has no run id".to_string(),
    };
    Err(format!(
        "wanted the run's stage, {STAGE}/<run>, to be gone; {why}, so it was not looked for"
    ))
}

/// One line for each way the undo part of a listing is not what a first
/// run leaves mid-run; none when it is. Two `backup` lines under
/// `/srv/tpfs/.telepatch/tmp/<run>/undo/root/<id>/`, each with a `link`
/// line from `/var/tmp/telepatch/<run>/undo/root/<id>` to it; one
/// `stagedir` line, for the target on the stage's own filesystem, which is
/// a plain directory in the stage and no link; and `root-telepatch absent`.
fn mid_undo_problems(listing: &str) -> Vec<String> {
    let Some(run) = mid_run(listing) else {
        return vec![NO_RUN_LINE.to_string()];
    };
    let mut p = Vec::new();
    let backups = tagged(listing, "backup");
    let links = tagged(listing, "link");
    let stagedirs = tagged(listing, "stagedir");
    for (n, word, want) in [
        (backups.len(), "backup", 2),
        (links.len(), "link", 2),
        (stagedirs.len(), "stagedir", 1),
    ] {
        if n != want {
            p.push(format!("{n} {word} lines, wanted {want}"));
        }
    }
    let on_fs = format!("{TPFS_TMP}/{run}/undo/root/");
    let in_stage = format!("{STAGE}/{run}/undo/root/");
    for &b in &backups {
        if !(b.starts_with(on_fs.as_str()) && b.ends_with('/')) {
            p.push(format!("the backup {b:?} is not under {on_fs}<id>/"));
        }
        let whole = b.strip_suffix('/').unwrap_or(b);
        let id = whole.rsplit('/').next().unwrap_or(whole);
        if !has_line(listing, &format!("link {in_stage}{id} -> {whole}")) {
            p.push(format!("the backup {b} has no stage link to it"));
        }
    }
    for &l in &links {
        let mut words = l.splitn(3, ' ');
        let from = words.next().unwrap_or_default();
        let to = words.nth(1).unwrap_or_default();
        if !from.starts_with(in_stage.as_str()) {
            p.push(format!(
                "the link {from:?} is not under the stage's undo/root"
            ));
        }
        if !has_line(listing, &format!("backup {to}/")) {
            p.push(format!(
                "the link {from} points at {to:?}, which is not a listed backup"
            ));
        }
    }
    if !stagedirs.iter().any(|d| d.starts_with(in_stage.as_str())) {
        p.push("no plain stage directory for the /var/tmp target".to_string());
    }
    if !has_line(listing, "root-telepatch absent") {
        p.push("the root filesystem has a /.telepatch (or the line is missing)".to_string());
    }
    p
}

/// How a run got its fetches, which says what its listing must show of the
/// run's fetch directory on the second filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    /// Downloaded: the directory is there, and empty.
    Download,
    /// In the cache: nothing was downloaded, so no directory was made.
    Hit,
}

/// One line for each way the fetch part of a listing is not what a run
/// leaves mid-run; none when it is. Each of the two files whose target is
/// on `/srv/tpfs` has a `fetchcache` line under the cache there and a
/// `fetchlink` line from `/var/tmp/telepatch/<run>/f-<sum>` to it. The
/// third, whose target is on the root filesystem, has a `maincache` line
/// and a `mainowner` line and no link in the stage, so there are two
/// `fetchlink` lines. The stage holds no regular file (`stagefile`; the
/// `fsroots` index is not listed). The run's fetch directory on `/srv/tpfs`
/// holds nothing (`fetchtmp`), and is there after a download and not after
/// a hit.
fn mid_fetch_problems(listing: &str, how: Found) -> Vec<String> {
    let Some(run) = mid_run(listing) else {
        return vec![NO_RUN_LINE.to_string()];
    };
    let mut p = Vec::new();
    let links = tagged(listing, "fetchlink").len();
    if links != 2 {
        p.push(format!("{links} fetchlink lines, wanted 2"));
    }
    if !has_line(listing, &format!("maincache {MAIN_CACHE}/{MAIN_SUM}")) {
        p.push(format!("no main cache entry {MAIN_SUM} in {MAIN_CACHE}"));
    }
    if !has_line(
        listing,
        &format!("mainowner {MAIN_OWNERS}/{NAME}/{MAIN_SUM}"),
    ) {
        p.push(format!(
            "no owner marker for {MAIN_SUM} beside the main cache"
        ));
    }
    for sum in ON_TPFS {
        if !has_line(listing, &format!("fetchcache {TPFS_CACHE}/{sum}")) {
            p.push(format!("no cache entry {sum} in {TPFS_CACHE}"));
        }
        let link = format!("fetchlink {STAGE}/{run}/f-{sum} -> {TPFS_CACHE}/{sum}");
        if !has_line(listing, &link) {
            p.push(format!(
                "no stage link f-{sum} to the cache entry on /srv/tpfs"
            ));
        }
    }
    let files = tagged(listing, "stagefile").len();
    if files != 0 {
        p.push(format!(
            "{files} regular files in the stage, wanted only links"
        ));
    }
    let left = tagged(listing, "fetchtmp").len();
    if left != 0 {
        p.push(format!(
            "{left} files left in the run's fetch directory on /srv/tpfs"
        ));
    }
    match how {
        Found::Download if !has_line(listing, "fetchdir present") => p.push(format!(
            "no fetch directory under {TPFS_TMP}/{run} (the download was not staged there)"
        )),
        Found::Hit if !has_line(listing, "fetchdir absent") => {
            p.push(format!("a cache hit made {TPFS_TMP}/{run}/fetch"));
        }
        _ => {}
    }
    p
}

/// `held` when `problems` is empty; otherwise what was wanted, each problem
/// found, and the file that holds `what` (`the listing`, `its output`).
fn none_of(held: &str, problems: &[String], what: &str, kept: &Path) -> Checked {
    if problems.is_empty() {
        return Ok(held.to_string());
    }
    Err(format!(
        "wanted: {held}; found: {}; {what} is in {}",
        problems.join("; "),
        kept.display()
    ))
}

/// Run 1's listing, kept at `kept`, shows the backups on the target's own
/// filesystem ([`mid_undo_problems`]).
fn check_mid_undo(listing: &str, kept: &Path) -> Checked {
    none_of(
        "mid-run: two backups under /srv/tpfs/.telepatch/tmp/<run>/undo/root/<id>/, a stage link to each, one plain stage directory, and no /.telepatch on the root filesystem",
        &mid_undo_problems(listing),
        "the listing",
        kept,
    )
}

/// A run's listing, kept at `kept`, shows the fetches where a download, or
/// a hit, leaves them ([`mid_fetch_problems`]).
fn check_mid_fetch(listing: &str, how: Found, kept: &Path) -> Checked {
    let held = match how {
        Found::Download => {
            "mid-run: both downloads are cache entries under /srv/tpfs/.telepatch/cache/sha256 with a stage link to each and no file in the stage, the third is in the main cache with its owner marker, and no fetch file is left"
        }
        Found::Hit => {
            "mid-run: a stage link to each cache entry on /srv/tpfs, the third in the main cache with its owner marker, and no fetch directory made"
        }
    };
    none_of(held, &mid_fetch_problems(listing, how), "the listing", kept)
}

/// The run has one `fetch` event for each of the three files the playbook
/// fetches and no other, and each says `want`: `Fetched` for a download
/// that verified, `Cached` for a hit.
fn check_fetches(run: &SiteRun, want: FetchState) -> Checked {
    let found: Vec<(&str, FetchState)> = run
        .events()
        .iter()
        .filter_map(|e| match e {
            Event::Fetch { url, state, .. } => Some((url.as_str(), *state)),
            _ => None,
        })
        .collect();
    let mut problems = Vec::new();
    for (url, _) in SERVED {
        let states: Vec<FetchState> = found
            .iter()
            .filter(|(u, _)| *u == url)
            .map(|(_, state)| *state)
            .collect();
        match states.as_slice() {
            [state] if *state == want => {}
            [state] => problems.push(format!("{url} is {:?}", state.words())),
            [] => problems.push(format!("no fetch event of {url}")),
            more => problems.push(format!("{} fetch events of {url}", more.len())),
        }
    }
    for (url, _) in &found {
        if !SERVED.iter().any(|(u, _)| u == url) {
            problems.push(format!(
                "a fetch event of {url}, which the playbook does not fetch"
            ));
        }
    }
    if problems.is_empty() {
        return Ok(format!(
            "the three fetches each have one fetch event, and it says {:?}",
            want.words()
        ));
    }
    Err(format!(
        "wanted one fetch event for each of the three files, each {:?}; found: {}; {}",
        want.words(),
        problems.join("; "),
        files(run)
    ))
}

/// How an op ended, as a word. An op with no result says so, and so does
/// one whose result says it changed while its outcome is another.
fn ended(op: &Op) -> String {
    match op.outcome {
        Some(o) if op.changed && o != Outcome::Changed => {
            format!("{o:?}, with a result that says changed")
        }
        Some(o) => format!("{o:?}"),
        None => "with no result".to_string(),
    }
}

/// Run 2 is settled. It cannot be a run that changed nothing: the listing
/// op is unguarded, so it runs and changes on every run. What holds
/// instead: the run exited 0, the listing op (the one op whose description
/// starts [`LISTING_OP`]) is there once and changed, and every other op,
/// of which there is at least one, ended unchanged. A listing op that did
/// not change did not run, which is a fault and not a pass.
fn check_settled(run: &SiteRun) -> Checked {
    let mut problems = Vec::new();
    if run.exit() != 0 {
        problems.push(format!("exit {}, wanted 0", run.exit()));
    }
    let (mut listings, mut unchanged, mut others) = (0, 0, 0);
    for op in ops(run) {
        if op.desc.starts_with(LISTING_OP) {
            listings += 1;
            if op.outcome != Some(Outcome::Changed) {
                problems.push(format!(
                    "the listing op ended {}, wanted Changed",
                    ended(&op)
                ));
            }
        } else if op.outcome == Some(Outcome::Unchanged) && !op.changed {
            unchanged += 1;
        } else {
            others += 1;
            problems.push(format!(
                "the op {:?} ended {}, wanted Unchanged",
                op.desc,
                ended(&op)
            ));
        }
    }
    if listings != 1 {
        problems.push(format!(
            "{listings} listing ops in the run, wanted 1 (the op that lists the run's undo data did not run, or ran twice)"
        ));
    }
    if unchanged + others == 0 {
        problems.push("no other op in the run".to_string());
    }
    if problems.is_empty() {
        return Ok(format!(
            "exit 0; {unchanged} ops ended unchanged, and the mid-run listing op alone changed"
        ));
    }
    Err(format!(
        "wanted exit 0, the listing op changed and every other op unchanged; found: {}; {}",
        problems.join("; "),
        files(run)
    ))
}

/// A number of seconds: digits and nothing else.
fn seconds(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Touch on use: the mtime of the cache item `sum` after run 2, a hit, is
/// later than after run 1, which downloaded it.
fn check_touched(sum: &str, before: &str, after: &str) -> Checked {
    match (seconds(before), seconds(after)) {
        (Some(b), Some(a)) if a > b => Ok(format!(
            "touch on use: the item {}.. has the mtime {b} after run 1 and {a} after run 2, which is later",
            short(sum)
        )),
        _ => Err(format!(
            "wanted the mtime of the cache item {TPFS_CACHE}/{sum} to be later after run 2 than after run 1; found {before:?} after run 1 and {after:?} after run 2"
        )),
    }
}

/// What a `cache` command of the site binary printed, stdout and stderr
/// together, and how it exited.
#[derive(Debug)]
struct Printed {
    /// The command after the binary's name, `cache purge --yes`.
    what: String,
    exit: i32,
    text: String,
    /// The file of the case's directory that holds `text`.
    path: PathBuf,
}

/// Starts `<binary> cache <args>.. --host <dest> [--ssh-option <o>]..`, with
/// stdin from `/dev/null`, both provider variables set, and stdout and
/// stderr together in `<dir>/<name>.out`. A cache command writes no run
/// log: what it printed is all there is to read. An exit that is not 0 is a
/// value, not an error.
fn cache_cmd(
    binary: &Path,
    dir: &Path,
    providers: &Providers,
    machine: &Machine,
    name: &str,
    args: &[&str],
) -> Result<Printed, String> {
    let path = dir.join(format!("{name}.out"));
    let what = format!("cache {}", args.join(" "));
    let cannot_create = |e| format!("cannot create {}: {e}", path.display());
    let out = File::create(&path).map_err(cannot_create)?;
    let err = out.try_clone().map_err(cannot_create)?;
    let mut cmd = Command::new(binary);
    cmd.arg("cache")
        .args(args)
        .args(machine.site_args())
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    providers.set_env(&mut cmd);
    let status = cmd.status().map_err(|e| {
        format!(
            "cannot start the site binary {} for {what}: {e}",
            binary.display()
        )
    })?;
    // the parent's copies of the output file close here
    drop(cmd);
    let Some(exit) = status.code() else {
        return Err(format!(
            "{} {what} was ended by a signal ({status}); what it printed is in {}",
            binary.display(),
            path.display()
        ));
    };
    let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(Printed {
        what,
        exit,
        text: String::from_utf8_lossy(&bytes).into_owned(),
        path,
    })
}

/// Prints what a cache command printed among the case's lines.
fn say_printed(cx: &mut Context<'_>, p: &Printed) {
    cx.say(&format!(
        "{} exited {}, and printed (kept in {}):",
        p.what,
        p.exit,
        p.path.display()
    ));
    for l in p.text.lines() {
        cx.say(&format!("     | {l}"));
    }
}

/// The cache command exited 0.
fn check_exit(p: &Printed) -> Checked {
    if p.exit == 0 {
        return Ok(format!("{} exited 0", p.what));
    }
    Err(format!(
        "wanted {} to exit 0; found exit {}; its output is in {}",
        p.what,
        p.exit,
        p.path.display()
    ))
}

/// A size as `cache usage` prints it: digits, a point, one digit, a space
/// and `MB` or `GB`.
fn is_size(s: &str) -> bool {
    let Some(number) = s.strip_suffix(" MB").or_else(|| s.strip_suffix(" GB")) else {
        return false;
    };
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    number
        .split_once('.')
        .is_some_and(|(whole, tenth)| digits(whole) && tenth.len() == 1 && digits(tenth))
}

/// `line` is `head` and then a size, and nothing more.
fn sized(line: &str, head: &str) -> bool {
    line.strip_prefix(head).is_some_and(is_size)
}

/// One line for each way the output of `cache usage` is not what the
/// machine must show after run 2; none when it is. The head `host <host>`;
/// a line for the cache on `/srv/tpfs` with a size; a line for the main
/// cache with a size that is not `0.0 MB` (the playbook fetches one file of
/// 256 KiB into it, and a directory that does not exist is not listed at
/// all); `  working: <size>`; `  host total: <size>`; and
/// `inventory total: 1 host, <size>`.
fn usage_problems(text: &str, host: &str) -> Vec<String> {
    let mut p = Vec::new();
    if !has_line(text, &format!("host {host}")) {
        p.push(format!("no `host {host}` line"));
    }
    for dir in [TPFS_CACHE, MAIN_CACHE] {
        let head = format!("  {dir}: ");
        match text.lines().find(|l| l.contains(head.as_str())) {
            None => p.push(format!("{dir} is not listed")),
            Some(l) if !sized(l, &head) => p.push(format!("no size on {l:?}")),
            Some(l) if dir == MAIN_CACHE && l.ends_with(" 0.0 MB") => {
                p.push(format!(
                    "{dir} shows 0.0 MB, wanted a size that is not zero"
                ));
            }
            Some(_) => {}
        }
    }
    for (head, line) in [
        ("  working: ", "working: <size>"),
        ("  host total: ", "host total: <size>"),
        (
            "inventory total: 1 host, ",
            "inventory total: 1 host, <size>",
        ),
    ] {
        if !text.lines().any(|l| sized(l, head)) {
            p.push(format!("no `{line}` line"));
        }
    }
    p
}

/// One line for each way the output of `cache usage` after
/// `cache purge --yes` is not that of empty caches; none when it is. The
/// head `host <host>`; every cache directory that is listed (a line that
/// ends `/sha256: <size>`) shows `0.0 MB`, and one the purge removed is not
/// listed, which is zero as well; and the `  working: <size>` line is
/// there.
fn usage_zero_problems(text: &str, host: &str) -> Vec<String> {
    let mut p = Vec::new();
    if !has_line(text, &format!("host {host}")) {
        p.push(format!("no `host {host}` line"));
    }
    for (dir, size) in text.lines().filter_map(listed_cache) {
        if size != "0.0 MB" {
            p.push(format!("{dir} still shows {size}, wanted 0.0 MB"));
        }
    }
    if !text.lines().any(|l| sized(l, "  working: ")) {
        p.push("no `working: <size>` line".to_string());
    }
    p
}

/// What `cache usage` printed after run 2 ([`usage_problems`]).
fn check_usage(p: &Printed, host: &str) -> Checked {
    none_of(
        &format!(
            "cache usage: host {host}, {TPFS_CACHE} with a size and {MAIN_CACHE} with a size that is not zero, a working line, a host total and an inventory total"
        ),
        &usage_problems(&p.text, host),
        "its output",
        &p.path,
    )
}

/// What `cache usage` printed after the purge ([`usage_zero_problems`]).
/// The sentence counts the cache directories still listed.
fn check_usage_zero(p: &Printed, host: &str) -> Checked {
    let listed = p.text.lines().filter(|l| listed_cache(l).is_some()).count();
    none_of(
        &format!(
            "cache usage after the purge: host {host}, each of the {listed} cache directories still listed shows 0.0 MB, and a working line"
        ),
        &usage_zero_problems(&p.text, host),
        "its output",
        &p.path,
    )
}

/// The directory and the size of a line of `cache usage` that lists a cache
/// directory: `  <dir>/sha256: <size>`.
fn listed_cache(line: &str) -> Option<(&str, &str)> {
    let (dir, size) = line.trim_start().rsplit_once(": ")?;
    (dir.ends_with("/sha256") && is_size(size)).then_some((dir, size))
}

/// `cache purge` without `--yes` exited 0, said that nothing changed and
/// how to remove, and said what it would remove from the cache on
/// `/srv/tpfs`.
fn check_dry_purge(p: &Printed) -> Checked {
    let mut problems = Vec::new();
    if p.exit != 0 {
        problems.push(format!("exit {}, wanted 0", p.exit));
    }
    if !p.text.contains("nothing changed; add --yes") {
        problems.push("it does not say `nothing changed; add --yes`".to_string());
    }
    let head = format!("  {TPFS_CACHE}: would remove ");
    if !p.text.lines().any(|l| sized(l, &head)) {
        problems.push(format!("no `{TPFS_CACHE}: would remove <size>` line"));
    }
    none_of(
        &format!(
            "cache purge without --yes exited 0, said `nothing changed; add --yes` and what it would remove from {TPFS_CACHE}"
        ),
        &problems,
        "its output",
        &p.path,
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;
    use std::rc::Rc;

    use telepatch::event::HostState;
    use telepatch::facts::os::Os;
    use telepatch::report::{CacheDir, CacheHost, CacheReport, CacheStatus};
    use telepatch::testing::{FixtureHost, plan_events, write_exe};
    use telepatch::vars::load_for;
    use telepatch_live::site::Vars;
    use telepatch_live::site::undo_fs::playbook;

    use super::super::fake::{self, HOST};
    use super::*;

    /// The run id of the listings here, shaped as the engine makes one: the
    /// time in hex and a process id.
    const RUN: &str = "18a4c2f09be7d310-4242";

    /// The ops of the playbook's plan for Ubuntu 24.04, each with the id and
    /// the description a run's `op_start` gives it.
    fn planned() -> Vec<(usize, String)> {
        let os = Os::fixture("ubuntu2404").unwrap();
        let vars: Vars = load_for(&playbook(), "vars", "").unwrap();
        let host = FixtureHost::new("ubuntu2404", os, Rc::new(vars));
        plan_events(&playbook(), &host)
            .into_iter()
            .filter_map(|e| match e {
                Event::PlanOp { id, desc, .. } => Some((id, desc)),
                _ => None,
            })
            .collect()
    }

    /// A run of every op of the plan, each ended as `end` says of its
    /// description.
    fn a_run(end: impl Fn(&str) -> Outcome) -> fake::Fake {
        let mut run = fake::run();
        for (id, desc) in planned() {
            run = run.op(id, &desc, end(&desc));
        }
        run
    }

    /// How each op of a settled run ends: the listing op changed, and no
    /// other.
    fn settled(desc: &str) -> Outcome {
        if desc.starts_with(LISTING_OP) {
            Outcome::Changed
        } else {
            Outcome::Unchanged
        }
    }

    /// The description of the plan's first op, which is not the listing op.
    fn first_op() -> String {
        planned().remove(0).1
    }

    /// The `fetch` event of one of the playbook's files.
    fn fetch(url: &str, sum: &str, state: FetchState) -> Event {
        Event::Fetch {
            host: HOST.into(),
            window: 1,
            url: url.into(),
            sha256: Some(sum.into()),
            state,
        }
    }

    /// `run` with the three files' `fetch` events, each `state`.
    fn with_fetches(run: fake::Fake, state: FetchState) -> fake::Fake {
        SERVED
            .iter()
            .fold(run, |run, (url, sum)| run.event(fetch(url, sum, state)))
    }

    /// What a script on the machine gave: an exit code and its two streams.
    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// What the setup prints when every file has the sum `sum_of` gives its
    /// path.
    fn setup_printed(sum_of: impl Fn(&str, &str) -> String) -> String {
        let mut text = String::new();
        for (url, sum) in SERVED {
            let path = served(url);
            text.push_str(&format!("{}  {path}\n", sum_of(path, sum)));
        }
        text + "device 1792 on /srv/tpfs, 64513 on /var/tmp\n"
    }

    /// The listing of run 1 as the playbook's last op writes it, line by
    /// line: the backups, the stage's links and its plain directory, the
    /// fetches, and the run id last.
    fn run_1_listing() -> Vec<String> {
        let mut lines = vec![
            format!("backup {TPFS_TMP}/{RUN}/undo/root/0/"),
            format!("backup {TPFS_TMP}/{RUN}/undo/root/1/"),
            format!("link {STAGE}/{RUN}/undo/root/0 -> {TPFS_TMP}/{RUN}/undo/root/0"),
            format!("link {STAGE}/{RUN}/undo/root/1 -> {TPFS_TMP}/{RUN}/undo/root/1"),
            format!("stagedir {STAGE}/{RUN}/undo/root/2"),
        ];
        lines.extend(fetch_lines("present"));
        lines
    }

    /// The listing of run 2: nothing was backed up, and the fetches were
    /// hits.
    fn run_2_listing() -> Vec<String> {
        fetch_lines("absent")
    }

    /// The fetch part of a listing and its last lines; `fetchdir` is
    /// `present` or `absent`.
    fn fetch_lines(fetchdir: &str) -> Vec<String> {
        vec![
            format!("fetchlink {STAGE}/{RUN}/f-{PKG_SUM} -> {TPFS_CACHE}/{PKG_SUM}"),
            format!("fetchlink {STAGE}/{RUN}/f-{BLOB_SUM} -> {TPFS_CACHE}/{BLOB_SUM}"),
            format!("fetchcache {TPFS_CACHE}/{PKG_SUM}"),
            format!("fetchcache {TPFS_CACHE}/{BLOB_SUM}"),
            format!("maincache {MAIN_CACHE}/{MAIN_SUM}"),
            format!("mainowner {MAIN_OWNERS}/undo_fs/{MAIN_SUM}"),
            format!("fetchdir {fetchdir}"),
            "root-telepatch absent".to_string(),
            format!("run {RUN}"),
        ]
    }

    /// The lines as the text `sh` gives of the file.
    fn text(lines: &[String]) -> String {
        lines.join("\n")
    }

    /// The listing without the lines that start with `start`.
    fn without(lines: &[String], start: &str) -> String {
        let kept: Vec<String> = lines
            .iter()
            .filter(|l| !l.starts_with(start))
            .cloned()
            .collect();
        assert!(kept.len() < lines.len(), "no line starts {start:?}");
        text(&kept)
    }

    /// The listing with one more line.
    fn with(lines: &[String], more: &str) -> String {
        format!("{more}\n{}", text(lines))
    }

    /// Where a case keeps a listing.
    fn kept() -> &'static Path {
        Path::new("/case/mid-run1.txt")
    }

    /// One host's caches as the engine reports them: each directory with its
    /// bytes, and the working directories' bytes.
    fn caches(host: &str, dirs: &[(&str, u64)], working: u64) -> CacheHost {
        CacheHost {
            name: host.to_string(),
            status: CacheStatus::Ok,
            dirs: dirs
                .iter()
                .map(|(path, bytes)| CacheDir {
                    path: (*path).to_string(),
                    items: 0,
                    bytes: *bytes,
                })
                .collect(),
            working,
            warnings: Vec::new(),
            removed_dirs: Vec::new(),
        }
    }

    /// The machine's caches after run 2: two small files on `/srv/tpfs`, and
    /// the 256 KiB file in the main cache.
    fn after_run_2() -> CacheReport {
        CacheReport {
            hosts: vec![caches(
                HOST,
                &[(TPFS_CACHE, 12_531), (MAIN_CACHE, 270_336)],
                4_096,
            )],
        }
    }

    /// What a cache command printed, with its exit code.
    fn printed(what: &str, exit: i32, text: &str) -> Printed {
        Printed {
            what: what.to_string(),
            exit,
            text: text.to_string(),
            path: PathBuf::from("/case/cache.out"),
        }
    }

    /// `text` without the lines that start with `start`.
    fn text_without(text: &str, start: &str) -> String {
        let kept: Vec<&str> = text.lines().filter(|l| !l.starts_with(start)).collect();
        assert!(
            kept.len() < text.lines().count(),
            "no line starts {start:?}"
        );
        kept.join("\n")
    }

    #[test]
    fn the_listing_op_is_the_last_op_of_the_playbooks_plan_and_six_others_come_before_it() {
        let ops = planned();
        let listing: Vec<usize> = ops
            .iter()
            .filter(|(_, desc)| desc.starts_with(LISTING_OP))
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(listing, [6], "{ops:?}");
        assert_eq!(ops.len(), 7, "{ops:?}");
        assert_eq!(ops.last().unwrap().0, 6, "{ops:?}");
    }

    #[test]
    fn the_setup_makes_the_second_filesystem_every_target_and_the_three_files_and_prints_their_sums()
     {
        let script = setup_script();
        assert!(script.starts_with("set -e\n"), "{script}");
        for want in [
            "truncate -s 64M /var/lib/tp-undo.img\n",
            "mkfs.ext4 -q -F /var/lib/tp-undo.img\n",
            "mount -o loop /var/lib/tp-undo.img /srv/tpfs\n",
            "printf 'old bytes\\n' > /srv/tpfs/tp-undo-file\n",
            "mkdir -p /srv/tpfs/tp-undo-gone/sub /var/tmp/tp-undo-fs/gone/sub\n",
            "mkdir -p /var/lib/tp-fetch /opt/tp-undo-fs\n",
            "printf 'tp fetch bytes\\n' > /var/lib/tp-fetch/blob.txt\n",
            "head -c 262144 /dev/zero | tr '\\0' m > /var/lib/tp-fetch/main.bin\n",
            "' | base64 -d > /var/lib/tp-fetch/pkg.tgz\n",
            "sha256sum /var/lib/tp-fetch/blob.txt /var/lib/tp-fetch/pkg.tgz /var/lib/tp-fetch/main.bin\n",
        ] {
            assert!(script.contains(want), "the setup lacks {want:?}: {script}");
        }
        // every file it serves is one the playbook fetches, from the
        // machine's own disk
        for (url, _) in SERVED {
            assert!(url.starts_with("file:///var/lib/tp-fetch/"), "{url}");
            assert_eq!(format!("file://{}", served(url)), url);
        }
        // the package is carried whole, as plain base64 in single quotes
        assert!(script.contains(&format!("printf '%s' '{PKG_TGZ_BASE64}' | base64 -d")));
        assert_eq!(PKG_TGZ_BASE64.len(), 268);
        assert_eq!(PKG_TGZ_BASE64.len() % 4, 0);
        let body = PKG_TGZ_BASE64.trim_end_matches('=');
        assert!(PKG_TGZ_BASE64.len() - body.len() <= 2);
        assert!(
            body.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/'),
            "{body}"
        );
        // a gzip stream starts 1f 8b 08, which is H4sI in base64
        assert!(body.starts_with("H4sI"), "{body}");
    }

    #[test]
    fn the_setup_passes_when_it_exits_0_and_each_file_has_the_playbooks_sum_and_is_refused_otherwise()
     {
        let kept = Path::new("/case/setup.out");
        let good = output(0, &setup_printed(|_, sum| sum.to_string()), "");
        assert_eq!(
            check_setup(&good, kept).unwrap(),
            "the setup exited 0, and each of the three files to fetch has the sum the playbook holds it to"
        );
        // the fault: one byte of the package is wrong, so its sum is another
        let other = "0".repeat(64);
        let wrong = setup_printed(|path, sum| {
            if path.ends_with("/pkg.tgz") {
                other.clone()
            } else {
                sum.to_string()
            }
        });
        assert_eq!(
            check_setup(&output(0, &wrong, ""), kept).unwrap_err(),
            format!(
                "wanted: the setup exited 0, and each of the three files to fetch has the sum the playbook holds it to; found: /var/lib/tp-fetch/pkg.tgz has the sum {other}, wanted {PKG_SUM}; what the setup printed is in /case/setup.out"
            )
        );
        // the fault: the script stopped before it printed the sums
        let e = check_setup(&output(1, "", "mount: /srv/tpfs: failed\n"), kept).unwrap_err();
        assert!(e.contains("found: the script failed (exit status: 1); no sum of /var/lib/tp-fetch/blob.txt was printed; no sum of /var/lib/tp-fetch/pkg.tgz was printed; no sum of /var/lib/tp-fetch/main.bin was printed; "), "{e}");
        // the fault: the sums are right and the script failed after them
        let e = check_setup(
            &output(2, &setup_printed(|_, sum| sum.to_string()), ""),
            kept,
        )
        .unwrap_err();
        assert!(
            e.contains("found: the script failed (exit status: 2); what the setup printed is in "),
            "{e}"
        );
    }

    #[test]
    fn a_listings_run_id_is_what_its_run_line_names() {
        assert_eq!(mid_run(&text(&run_1_listing())), Some(RUN));
        assert_eq!(mid_run("backup /x/\nrun a\nrun b"), Some("a"));
        assert_eq!(mid_run("backup /x/\nrunning"), None);
        assert_eq!(mid_run("run "), None);
        assert_eq!(mid_run(""), None);
    }

    #[test]
    fn the_stage_to_look_for_is_named_from_the_run_id_and_no_run_id_is_a_failure() {
        assert_eq!(
            stage_of(&text(&run_1_listing())).unwrap(),
            format!("/var/tmp/telepatch/{RUN}")
        );
        assert_eq!(
            stage_of("fetchdir present").unwrap_err(),
            "wanted the run's stage, /var/tmp/telepatch/<run>, to be gone; the listing has no run id, so it was not looked for"
        );
        // a run id that a shell would read goes into no command
        assert_eq!(
            stage_of("run x; reboot").unwrap_err(),
            "wanted the run's stage, /var/tmp/telepatch/<run>, to be gone; the listing's run id \"x; reboot\" is not a plain name, so it was not looked for"
        );
        assert!(stage_of("run ../..").is_err());
        assert!(stage_of("run a/b").is_err());
        assert!(stage_of("run $(id)").is_err());
    }

    #[test]
    fn run_1s_listing_passes_with_two_backups_a_link_to_each_and_one_plain_stage_directory() {
        let good = text(&run_1_listing());
        assert_eq!(mid_undo_problems(&good), Vec::<String>::new());
        assert_eq!(
            check_mid_undo(&good, kept()).unwrap(),
            "mid-run: two backups under /srv/tpfs/.telepatch/tmp/<run>/undo/root/<id>/, a stage link to each, one plain stage directory, and no /.telepatch on the root filesystem"
        );
    }

    #[test]
    fn a_listing_with_a_missing_backup_line_or_a_missing_link_is_refused() {
        // the fault: one backup is not on the second filesystem
        let bad = without(
            &run_1_listing(),
            &format!("backup {TPFS_TMP}/{RUN}/undo/root/1/"),
        );
        let problems = [
            "1 backup lines, wanted 2".to_string(),
            format!(
                "the link {STAGE}/{RUN}/undo/root/1 points at \"{TPFS_TMP}/{RUN}/undo/root/1\", which is not a listed backup"
            ),
        ];
        assert_eq!(mid_undo_problems(&bad), problems);
        assert_eq!(
            check_mid_undo(&bad, kept()).unwrap_err(),
            format!(
                "wanted: mid-run: two backups under /srv/tpfs/.telepatch/tmp/<run>/undo/root/<id>/, a stage link to each, one plain stage directory, and no /.telepatch on the root filesystem; found: {}; the listing is in /case/mid-run1.txt",
                problems.join("; ")
            )
        );
        // the fault: a backup the stage has no link to
        let bad = without(
            &run_1_listing(),
            &format!("link {STAGE}/{RUN}/undo/root/1 "),
        );
        assert_eq!(
            mid_undo_problems(&bad),
            [
                "1 link lines, wanted 2".to_string(),
                format!("the backup {TPFS_TMP}/{RUN}/undo/root/1/ has no stage link to it"),
            ]
        );
        // the fault: no backup at all, as when the undo data went nowhere
        let bad = without(&run_1_listing(), "backup ");
        let p = mid_undo_problems(&bad);
        assert_eq!(p[0], "0 backup lines, wanted 2");
        assert_eq!(p.len(), 3, "{p:?}");
    }

    #[test]
    fn a_listing_with_a_link_that_points_at_no_backup_or_a_backup_elsewhere_is_refused() {
        // the fault: the target on the stage's filesystem got a link, to
        // somewhere that is no backup, and no plain directory
        let lines: Vec<String> = run_1_listing()
            .into_iter()
            .map(|l| {
                if l.starts_with("stagedir ") {
                    format!("link {STAGE}/{RUN}/undo/root/2 -> /elsewhere")
                } else {
                    l
                }
            })
            .collect();
        assert_eq!(
            mid_undo_problems(&text(&lines)),
            [
                "3 link lines, wanted 2".to_string(),
                "0 stagedir lines, wanted 1".to_string(),
                format!(
                    "the link {STAGE}/{RUN}/undo/root/2 points at \"/elsewhere\", which is not a listed backup"
                ),
                "no plain stage directory for the /var/tmp target".to_string(),
            ]
        );
        // the fault: a backup under the stage and not on the target's own
        // filesystem
        let lines: Vec<String> = run_1_listing()
            .into_iter()
            .map(|l| l.replace(&format!("{TPFS_TMP}/{RUN}/undo/root/0"), "/var/tmp/b/0"))
            .collect();
        assert_eq!(
            mid_undo_problems(&text(&lines)),
            [format!(
                "the backup \"/var/tmp/b/0/\" is not under {TPFS_TMP}/{RUN}/undo/root/<id>/"
            )]
        );
        // the fault: a link that is not in the run's stage
        let lines: Vec<String> = run_1_listing()
            .into_iter()
            .map(|l| l.replace(&format!("link {STAGE}/{RUN}/undo/root/0 "), "link /tmp/0 "))
            .collect();
        assert_eq!(
            mid_undo_problems(&text(&lines)),
            [
                format!("the backup {TPFS_TMP}/{RUN}/undo/root/0/ has no stage link to it"),
                "the link \"/tmp/0\" is not under the stage's undo/root".to_string(),
            ]
        );
    }

    #[test]
    fn a_listing_with_a_telepatch_directory_on_the_root_filesystem_or_no_run_id_is_refused() {
        let lines: Vec<String> = run_1_listing()
            .into_iter()
            .map(|l| l.replace("root-telepatch absent", "root-telepatch PRESENT"))
            .collect();
        assert_eq!(
            mid_undo_problems(&text(&lines)),
            ["the root filesystem has a /.telepatch (or the line is missing)"]
        );
        // an empty listing, as when the last op did not run, says so and
        // nothing else
        assert_eq!(mid_undo_problems(""), ["no `run <id>` line"]);
        assert_eq!(
            mid_fetch_problems("", Found::Download),
            ["no `run <id>` line"]
        );
        let e = check_mid_undo("", kept()).unwrap_err();
        assert!(
            e.ends_with("; found: no `run <id>` line; the listing is in /case/mid-run1.txt"),
            "{e}"
        );
    }

    #[test]
    fn the_fetch_part_of_a_listing_passes_after_a_download_and_after_a_hit() {
        let first = text(&run_1_listing());
        assert_eq!(
            mid_fetch_problems(&first, Found::Download),
            Vec::<String>::new()
        );
        assert_eq!(
            check_mid_fetch(&first, Found::Download, kept()).unwrap(),
            "mid-run: both downloads are cache entries under /srv/tpfs/.telepatch/cache/sha256 with a stage link to each and no file in the stage, the third is in the main cache with its owner marker, and no fetch file is left"
        );
        let second = text(&run_2_listing());
        assert_eq!(
            mid_fetch_problems(&second, Found::Hit),
            Vec::<String>::new()
        );
        assert_eq!(
            check_mid_fetch(&second, Found::Hit, kept()).unwrap(),
            "mid-run: a stage link to each cache entry on /srv/tpfs, the third in the main cache with its owner marker, and no fetch directory made"
        );
    }

    #[test]
    fn a_fetch_directory_after_a_hit_and_none_after_a_download_are_refused() {
        // the fault: run 2 downloaded again, or made the directory for nothing
        assert_eq!(
            mid_fetch_problems(&text(&run_1_listing()), Found::Hit),
            [format!("a cache hit made {TPFS_TMP}/{RUN}/fetch")]
        );
        let e = check_mid_fetch(&text(&run_1_listing()), Found::Hit, kept()).unwrap_err();
        assert_eq!(
            e,
            format!(
                "wanted: mid-run: a stage link to each cache entry on /srv/tpfs, the third in the main cache with its owner marker, and no fetch directory made; found: a cache hit made {TPFS_TMP}/{RUN}/fetch; the listing is in /case/mid-run1.txt"
            )
        );
        // the fault: the download was not staged on the target's filesystem
        assert_eq!(
            mid_fetch_problems(&text(&run_2_listing()), Found::Download),
            [format!(
                "no fetch directory under {TPFS_TMP}/{RUN} (the download was not staged there)"
            )]
        );
    }

    #[test]
    fn a_stage_file_and_a_left_over_fetch_file_are_refused() {
        // the fault: a download landed in the stage, on the wrong filesystem
        let bad = with(&run_1_listing(), &format!("stagefile {STAGE}/{RUN}/0.part"));
        assert_eq!(
            mid_fetch_problems(&bad, Found::Download),
            ["1 regular files in the stage, wanted only links"]
        );
        // the fault: a part of a download was left behind
        let bad = with(
            &run_1_listing(),
            &format!("fetchtmp {TPFS_TMP}/{RUN}/fetch/1.part"),
        );
        assert_eq!(
            mid_fetch_problems(&bad, Found::Download),
            ["1 files left in the run's fetch directory on /srv/tpfs"]
        );
        assert!(check_mid_fetch(&bad, Found::Download, kept()).is_err());
    }

    #[test]
    fn a_fetch_with_no_stage_link_no_cache_entry_or_a_link_into_the_wrong_cache_is_refused() {
        // the fault: the stage has no link to one of the downloads
        let bad = without(
            &run_1_listing(),
            &format!("fetchlink {STAGE}/{RUN}/f-{PKG_SUM} "),
        );
        assert_eq!(
            mid_fetch_problems(&bad, Found::Download),
            [
                "1 fetchlink lines, wanted 2".to_string(),
                format!("no stage link f-{PKG_SUM} to the cache entry on /srv/tpfs"),
            ]
        );
        // the fault: a download for /srv/tpfs went to the main cache
        let lines: Vec<String> = run_1_listing()
            .into_iter()
            .map(|l| {
                l.replace(
                    &format!("-> {TPFS_CACHE}/{BLOB_SUM}"),
                    &format!("-> {MAIN_CACHE}/{BLOB_SUM}"),
                )
            })
            .collect();
        assert_eq!(
            mid_fetch_problems(&text(&lines), Found::Download),
            [format!(
                "no stage link f-{BLOB_SUM} to the cache entry on /srv/tpfs"
            )]
        );
        // the fault: the cache on /srv/tpfs lacks an entry
        let bad = without(
            &run_1_listing(),
            &format!("fetchcache {TPFS_CACHE}/{BLOB_SUM}"),
        );
        assert_eq!(
            mid_fetch_problems(&bad, Found::Download),
            [format!("no cache entry {BLOB_SUM} in {TPFS_CACHE}")]
        );
    }

    #[test]
    fn the_third_fetch_must_be_in_the_main_cache_with_its_owner_marker_and_no_stage_link() {
        let bad = without(&run_1_listing(), "maincache ");
        assert_eq!(
            mid_fetch_problems(&bad, Found::Download),
            [format!(
                "no main cache entry {MAIN_SUM} in /var/cache/telepatch/sha256"
            )]
        );
        let bad = without(&run_1_listing(), "mainowner ");
        assert_eq!(
            mid_fetch_problems(&bad, Found::Download),
            [format!(
                "no owner marker for {MAIN_SUM} beside the main cache"
            )]
        );
        // the fault: the item of the main cache has a link in the stage
        let bad = with(
            &run_1_listing(),
            &format!("fetchlink {STAGE}/{RUN}/f-{MAIN_SUM} -> {MAIN_CACHE}/{MAIN_SUM}"),
        );
        assert_eq!(
            mid_fetch_problems(&bad, Found::Download),
            ["3 fetchlink lines, wanted 2"]
        );
    }

    #[test]
    fn run_1s_fetches_are_downloads_and_run_2s_are_hits_and_a_run_that_mixes_them_is_refused() {
        let first = with_fetches(a_run(|_| Outcome::Changed), FetchState::Fetched)
            .end(0, HostState::Changed);
        assert_eq!(
            check_fetches(&first, FetchState::Fetched).unwrap(),
            "the three fetches each have one fetch event, and it says \"fetched, sha256 ok\""
        );
        let second = with_fetches(a_run(settled), FetchState::Cached).end(0, HostState::Changed);
        assert_eq!(
            check_fetches(&second, FetchState::Cached).unwrap(),
            "the three fetches each have one fetch event, and it says \"cached\""
        );
        // the fault: run 2 downloaded again
        assert_eq!(
            check_fetches(&first, FetchState::Cached).unwrap_err(),
            format!(
                "wanted one fetch event for each of the three files, each \"cached\"; found: {BLOB_URL} is \"fetched, sha256 ok\"; {PKG_URL} is \"fetched, sha256 ok\"; {MAIN_URL} is \"fetched, sha256 ok\"; log {}, output {}",
                first.log().display(),
                first.out().display()
            )
        );
        // the fault: one of run 2's three was a download
        let mixed = a_run(settled)
            .event(fetch(BLOB_URL, BLOB_SUM, FetchState::Cached))
            .event(fetch(PKG_URL, PKG_SUM, FetchState::Cached))
            .event(fetch(MAIN_URL, MAIN_SUM, FetchState::Fetched))
            .end(0, HostState::Changed);
        let e = check_fetches(&mixed, FetchState::Cached).unwrap_err();
        assert!(
            e.contains(&format!(
                "found: {MAIN_URL} is \"fetched, sha256 ok\"; log "
            )),
            "{e}"
        );
        // the fault: run 1 found a file in a cache that should be empty
        assert!(check_fetches(&second, FetchState::Fetched).is_err());
        // the fault: a download that was not verified
        let unverified = with_fetches(a_run(|_| Outcome::Changed), FetchState::Unverified)
            .end(0, HostState::Changed);
        assert!(check_fetches(&unverified, FetchState::Fetched).is_err());
    }

    #[test]
    fn a_run_with_a_fetch_event_missing_doubled_or_of_another_file_is_refused() {
        let two = a_run(settled)
            .event(fetch(BLOB_URL, BLOB_SUM, FetchState::Cached))
            .event(fetch(MAIN_URL, MAIN_SUM, FetchState::Cached))
            .end(0, HostState::Changed);
        let e = check_fetches(&two, FetchState::Cached).unwrap_err();
        assert!(
            e.contains(&format!("found: no fetch event of {PKG_URL}; log ")),
            "{e}"
        );
        let none = a_run(settled).end(0, HostState::Changed);
        let e = check_fetches(&none, FetchState::Cached).unwrap_err();
        assert!(
            e.contains(&format!("no fetch event of {BLOB_URL}; no fetch event of {PKG_URL}; no fetch event of {MAIN_URL}; ")),
            "{e}"
        );
        let doubled = with_fetches(a_run(settled), FetchState::Cached)
            .event(fetch(PKG_URL, PKG_SUM, FetchState::Cached))
            .end(0, HostState::Changed);
        let e = check_fetches(&doubled, FetchState::Cached).unwrap_err();
        assert!(
            e.contains(&format!("found: 2 fetch events of {PKG_URL}; log ")),
            "{e}"
        );
        let other = with_fetches(a_run(settled), FetchState::Cached)
            .event(fetch(
                "file:///var/lib/tp-fetch/other.bin",
                MAIN_SUM,
                FetchState::Cached,
            ))
            .end(0, HostState::Changed);
        let e = check_fetches(&other, FetchState::Cached).unwrap_err();
        assert!(
            e.contains("found: a fetch event of file:///var/lib/tp-fetch/other.bin, which the playbook does not fetch; log "),
            "{e}"
        );
    }

    #[test]
    fn run_2_passes_when_the_listing_op_alone_changed_and_every_other_op_ended_unchanged() {
        let good = a_run(settled).end(0, HostState::Changed);
        assert_eq!(
            check_settled(&good).unwrap(),
            "exit 0; 6 ops ended unchanged, and the mid-run listing op alone changed"
        );
    }

    #[test]
    fn run_2_is_refused_when_another_op_changed_failed_or_was_skipped() {
        let first = first_op();
        // the fault: an op that had nothing to do changed something
        let bad = a_run(|desc| {
            if desc == first {
                Outcome::Changed
            } else {
                settled(desc)
            }
        })
        .end(0, HostState::Changed);
        assert_eq!(
            check_settled(&bad).unwrap_err(),
            format!(
                "wanted exit 0, the listing op changed and every other op unchanged; found: the op {first:?} ended Changed, wanted Unchanged; log {}, output {}",
                bad.log().display(),
                bad.out().display()
            )
        );
        // the fault: an op failed, and so did the run
        let bad = a_run(|desc| {
            if desc == first {
                Outcome::Failed
            } else if desc.starts_with(LISTING_OP) {
                Outcome::NotRun
            } else {
                Outcome::Unchanged
            }
        })
        .end(1, HostState::Failed);
        let e = check_settled(&bad).unwrap_err();
        assert!(
            e.contains(&format!(
                "found: exit 1, wanted 0; the op {first:?} ended Failed, wanted Unchanged; the listing op ended NotRun, wanted Changed; log "
            )),
            "{e}"
        );
        // the fault: an op was skipped, which is not an op that held
        let bad = a_run(|desc| {
            if desc == first {
                Outcome::Skipped
            } else {
                settled(desc)
            }
        })
        .end(0, HostState::Changed);
        let e = check_settled(&bad).unwrap_err();
        assert!(
            e.contains(&format!(
                "found: the op {first:?} ended Skipped, wanted Unchanged; log "
            )),
            "{e}"
        );
    }

    #[test]
    fn run_2_is_refused_when_the_listing_op_did_not_change_is_missing_or_is_alone() {
        // the fault: the listing op did not run, so the listing read after
        // the run is run 1's
        let quiet = a_run(|_| Outcome::Unchanged).end(0, HostState::Ok);
        let e = check_settled(&quiet).unwrap_err();
        assert!(
            e.contains("found: the listing op ended Unchanged, wanted Changed; log "),
            "{e}"
        );
        // the fault: the run has no listing op
        let mut none = fake::run();
        for (id, desc) in planned() {
            if !desc.starts_with(LISTING_OP) {
                none = none.op(id, &desc, Outcome::Unchanged);
            }
        }
        let e = check_settled(&none.end(0, HostState::Ok)).unwrap_err();
        assert!(
            e.contains("found: 0 listing ops in the run, wanted 1 (the op that lists the run's undo data did not run, or ran twice); log "),
            "{e}"
        );
        // the fault: the listing op ran twice
        let (id, desc) = planned().pop().unwrap();
        let twice = a_run(settled).op(id, &desc, Outcome::Changed);
        let e = check_settled(&twice.end(0, HostState::Changed)).unwrap_err();
        assert!(
            e.contains("found: 2 listing ops in the run, wanted 1 "),
            "{e}"
        );
        // the fault: the listing op is the whole run
        let alone = fake::run().op(id, &desc, Outcome::Changed);
        let e = check_settled(&alone.end(0, HostState::Changed)).unwrap_err();
        assert!(e.contains("found: no other op in the run; log "), "{e}");
        // the fault: the ops are right and the process exited 1
        let e = check_settled(&a_run(settled).end(1, HostState::Changed)).unwrap_err();
        assert!(e.contains("found: exit 1, wanted 0; log "), "{e}");
    }

    #[test]
    fn a_cache_item_is_touched_when_its_mtime_after_run_2_is_later_than_after_run_1() {
        assert_eq!(
            check_touched(BLOB_SUM, "1798120801", "1798120809").unwrap(),
            "touch on use: the item 9c2355ab6d8d.. has the mtime 1798120801 after run 1 and 1798120809 after run 2, which is later"
        );
        // the fault: the hit did not touch the item
        assert_eq!(
            check_touched(BLOB_SUM, "1798120801", "1798120801").unwrap_err(),
            format!(
                "wanted the mtime of the cache item /srv/tpfs/.telepatch/cache/sha256/{BLOB_SUM} to be later after run 2 than after run 1; found \"1798120801\" after run 1 and \"1798120801\" after run 2"
            )
        );
        assert!(check_touched(BLOB_SUM, "1798120809", "1798120801").is_err());
        // a read that failed is not a time
        let failed = "(failed: `sudo -n stat` on bot@192.0.2.10 failed (exit status: 1))";
        assert!(check_touched(BLOB_SUM, failed, "1798120809").is_err());
        assert!(check_touched(BLOB_SUM, "1798120801", failed).is_err());
        assert!(check_touched(BLOB_SUM, "", "1798120809").is_err());
        assert!(check_touched(BLOB_SUM, "+1", "1798120809").is_err());
    }

    #[test]
    fn a_size_is_digits_a_point_one_digit_and_mb_or_gb() {
        for good in ["0.0 MB", "0.2 MB", "1023.9 MB", "1.0 GB", "12.5 GB"] {
            assert!(is_size(good), "{good}");
        }
        for bad in [
            "", "0.0", "0 MB", ".2 MB", "0. MB", "0.25 MB", "0.2MB", "0.2 KB", "0.2 MB ", "a.2 MB",
            "270336",
        ] {
            assert!(!is_size(bad), "{bad:?}");
        }
        assert!(sized("  working: 0.0 MB", "  working: "));
        assert!(!sized("  working: 0.0 MB and more", "  working: "));
        assert!(!sized("working: 0.0 MB", "  working: "));
    }

    #[test]
    fn cache_usage_passes_with_both_caches_listed_the_main_one_not_zero_and_the_three_totals() {
        let text = after_run_2().render_usage();
        assert_eq!(
            text,
            format!(
                "host {HOST}\n  /srv/tpfs/.telepatch/cache/sha256: 0.0 MB\n  /var/cache/telepatch/sha256: 0.2 MB\n  working: 0.0 MB\n  host total: 0.2 MB\n\ninventory total: 1 host, 0.2 MB\n"
            )
        );
        assert_eq!(usage_problems(&text, HOST), Vec::<String>::new());
        assert_eq!(
            check_usage(&printed("cache usage", 0, &text), HOST).unwrap(),
            format!(
                "cache usage: host {HOST}, /srv/tpfs/.telepatch/cache/sha256 with a size and /var/cache/telepatch/sha256 with a size that is not zero, a working line, a host total and an inventory total"
            )
        );
    }

    #[test]
    fn cache_usage_is_refused_when_a_cache_is_not_listed_or_the_main_cache_is_empty() {
        // the fault: the file for the root filesystem is not in the main
        // cache, so the directory is not there and is not listed
        let no_main = CacheReport {
            hosts: vec![caches(HOST, &[(TPFS_CACHE, 12_531)], 4_096)],
        };
        let text = no_main.render_usage();
        assert_eq!(
            usage_problems(&text, HOST),
            ["/var/cache/telepatch/sha256 is not listed"]
        );
        let p = printed("cache usage", 0, &text);
        assert_eq!(
            check_usage(&p, HOST).unwrap_err(),
            format!(
                "wanted: cache usage: host {HOST}, /srv/tpfs/.telepatch/cache/sha256 with a size and /var/cache/telepatch/sha256 with a size that is not zero, a working line, a host total and an inventory total; found: /var/cache/telepatch/sha256 is not listed; its output is in /case/cache.out"
            )
        );
        // the fault: the main cache is there and holds nothing
        let empty_main = CacheReport {
            hosts: vec![caches(
                HOST,
                &[(TPFS_CACHE, 12_531), (MAIN_CACHE, 4_096)],
                4_096,
            )],
        };
        assert_eq!(
            usage_problems(&empty_main.render_usage(), HOST),
            ["/var/cache/telepatch/sha256 shows 0.0 MB, wanted a size that is not zero"]
        );
        // the fault: the cache on the second filesystem is not listed
        let no_tpfs = CacheReport {
            hosts: vec![caches(HOST, &[(MAIN_CACHE, 270_336)], 4_096)],
        };
        assert_eq!(
            usage_problems(&no_tpfs.render_usage(), HOST),
            ["/srv/tpfs/.telepatch/cache/sha256 is not listed"]
        );
    }

    #[test]
    fn cache_usage_is_refused_without_its_host_a_size_or_one_of_its_totals() {
        let text = after_run_2().render_usage();
        // the fault: the report is of another host
        assert_eq!(
            usage_problems(&text, "bot@192.0.2.11"),
            ["no `host bot@192.0.2.11` line"]
        );
        // the fault: the host could not be read
        let failed = CacheReport {
            hosts: vec![CacheHost::failed(HOST, "sudo: a password is required")],
        };
        let p = usage_problems(&failed.render_usage(), HOST);
        assert_eq!(p.len(), 6, "{p:?}");
        assert_eq!(p[0], format!("no `host {HOST}` line"));
        // the fault: a line with no size
        let bytes = text.replace("sha256: 0.2 MB", "sha256: 270336");
        assert_eq!(
            usage_problems(&bytes, HOST),
            ["no size on \"  /var/cache/telepatch/sha256: 270336\""]
        );
        // the fault: a total is missing
        assert_eq!(
            usage_problems(&text_without(&text, "  working: "), HOST),
            ["no `working: <size>` line"]
        );
        assert_eq!(
            usage_problems(&text_without(&text, "  host total: "), HOST),
            ["no `host total: <size>` line"]
        );
        assert_eq!(
            usage_problems(&text_without(&text, "inventory total: "), HOST),
            ["no `inventory total: 1 host, <size>` line"]
        );
        // the fault: the report is of more than the one host
        let mut two = after_run_2();
        two.hosts.push(caches("bot@192.0.2.11", &[], 0));
        assert_eq!(
            usage_problems(&two.render_usage(), HOST),
            ["no `inventory total: 1 host, <size>` line"]
        );
    }

    #[test]
    fn cache_usage_after_the_purge_passes_when_every_listed_cache_shows_zero_or_none_is_listed() {
        // the cache directory on /srv/tpfs is still there, empty, and the
        // main cache's is gone; the stand-in is in the working size
        let emptied = CacheReport {
            hosts: vec![caches(HOST, &[(TPFS_CACHE, 4_096)], 8_213)],
        };
        let text = emptied.render_usage();
        assert_eq!(usage_zero_problems(&text, HOST), Vec::<String>::new());
        assert_eq!(
            check_usage_zero(&printed("cache usage", 0, &text), HOST).unwrap(),
            format!(
                "cache usage after the purge: host {HOST}, each of the 1 cache directories still listed shows 0.0 MB, and a working line"
            )
        );
        let none = CacheReport {
            hosts: vec![caches(HOST, &[], 8_213)],
        };
        let ok = check_usage_zero(&printed("cache usage", 0, &none.render_usage()), HOST);
        assert!(
            ok.unwrap()
                .contains("each of the 0 cache directories still listed"),
        );
    }

    #[test]
    fn cache_usage_after_the_purge_is_refused_when_a_cache_still_holds_something() {
        // the fault: the purge left the main cache as it was
        let text = after_run_2().render_usage();
        assert_eq!(
            usage_zero_problems(&text, HOST),
            ["/var/cache/telepatch/sha256 still shows 0.2 MB, wanted 0.0 MB"]
        );
        assert_eq!(
            check_usage_zero(&printed("cache usage", 0, &text), HOST).unwrap_err(),
            format!(
                "wanted: cache usage after the purge: host {HOST}, each of the 2 cache directories still listed shows 0.0 MB, and a working line; found: /var/cache/telepatch/sha256 still shows 0.2 MB, wanted 0.0 MB; its output is in /case/cache.out"
            )
        );
        // the fault: another host's report, or no working line
        let emptied = CacheReport {
            hosts: vec![caches(HOST, &[(TPFS_CACHE, 4_096)], 8_213)],
        };
        let text = emptied.render_usage();
        assert_eq!(
            usage_zero_problems(&text, "bot@192.0.2.11"),
            ["no `host bot@192.0.2.11` line"]
        );
        assert_eq!(
            usage_zero_problems(&text_without(&text, "  working: "), HOST),
            ["no `working: <size>` line"]
        );
    }

    #[test]
    fn a_purge_without_yes_passes_when_it_says_nothing_changed_and_what_it_would_remove() {
        let text = after_run_2().render_would_purge(None);
        assert!(
            text.starts_with("cache purge: nothing changed; add --yes to remove\n"),
            "{text}"
        );
        assert!(
            text.contains("\n  /srv/tpfs/.telepatch/cache/sha256: would remove 0.0 MB\n"),
            "{text}"
        );
        assert_eq!(
            check_dry_purge(&printed("cache purge", 0, &text)).unwrap(),
            "cache purge without --yes exited 0, said `nothing changed; add --yes` and what it would remove from /srv/tpfs/.telepatch/cache/sha256"
        );
    }

    #[test]
    fn a_purge_without_yes_is_refused_when_it_failed_removed_or_names_no_cache_on_the_second_filesystem()
     {
        let text = after_run_2().render_would_purge(None);
        // the fault: it exited 1
        assert_eq!(
            check_dry_purge(&printed("cache purge", 1, &text)).unwrap_err(),
            "wanted: cache purge without --yes exited 0, said `nothing changed; add --yes` and what it would remove from /srv/tpfs/.telepatch/cache/sha256; found: exit 1, wanted 0; its output is in /case/cache.out"
        );
        // the fault: it removed, and printed what a purge with --yes prints
        let removed = after_run_2().render_purge(None);
        let e = check_dry_purge(&printed("cache purge", 0, &removed)).unwrap_err();
        assert!(
            e.contains("found: it does not say `nothing changed; add --yes`; no `/srv/tpfs/.telepatch/cache/sha256: would remove <size>` line; its output is in "),
            "{e}"
        );
        // the fault: the cache on the second filesystem is not one it found
        let no_tpfs = CacheReport {
            hosts: vec![caches(HOST, &[(MAIN_CACHE, 270_336)], 4_096)],
        };
        let e = check_dry_purge(&printed(
            "cache purge",
            0,
            &no_tpfs.render_would_purge(None),
        ))
        .unwrap_err();
        assert!(
            e.contains("found: no `/srv/tpfs/.telepatch/cache/sha256: would remove <size>` line; "),
            "{e}"
        );
    }

    #[test]
    fn a_cache_command_that_exits_0_passes_and_another_exit_names_the_command_and_its_output() {
        assert_eq!(
            check_exit(&printed("cache purge --yes", 0, "")).unwrap(),
            "cache purge --yes exited 0"
        );
        assert_eq!(
            check_exit(&printed("cache purge --yes", 1, "")).unwrap_err(),
            "wanted cache purge --yes to exit 0; found exit 1; its output is in /case/cache.out"
        );
    }

    #[test]
    fn a_cache_command_gets_its_arguments_then_the_machine_and_its_output_is_kept_whole() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        let stub = dir.join("live-site");
        write_exe(
            &stub,
            "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]' \"$a\"; done\nprintf '\\n'\necho \"machine provider $TP_MACHINE_PROVIDER\"\necho \"docker provider $TP_DOCKER_PROVIDER\"\necho 'a line on stderr' >&2\nif read -r line; then echo 'stdin has a line'; else echo 'stdin is empty'; fi\nexit 3\n",
        );
        let machine = Machine::new(
            HOST,
            vec!["IdentitiesOnly=yes".to_string(), "Port=2222".to_string()],
        )
        .unwrap();
        let providers = Providers::resolve(&dir, None, None);
        let p = cache_cmd(
            &stub,
            &dir,
            &providers,
            &machine,
            "cache-purge",
            &["purge", "--yes"],
        )
        .unwrap();
        assert_eq!(p.what, "cache purge --yes");
        assert_eq!(p.exit, 3);
        assert_eq!(p.path, dir.join("cache-purge.out"));
        assert_eq!(
            p.text,
            format!(
                "[cache][purge][--yes][--host][{HOST}][--ssh-option][IdentitiesOnly=yes][--ssh-option][Port=2222]\nmachine provider {}\ndocker provider {}\na line on stderr\nstdin is empty\n",
                providers.machine_path().display(),
                providers.docker_path().display()
            )
        );
        assert_eq!(std::fs::read_to_string(&p.path).unwrap(), p.text);
        // a second command of the same case has a file of its own
        let usage = cache_cmd(
            &stub,
            &dir,
            &providers,
            &machine,
            "cache-usage1",
            &["usage"],
        );
        let usage = usage.unwrap();
        assert_eq!(usage.what, "cache usage");
        assert_eq!(usage.path, dir.join("cache-usage1.out"));
        assert!(
            usage
                .text
                .starts_with(&format!("[cache][usage][--host][{HOST}]")),
            "{}",
            usage.text
        );
    }

    #[test]
    fn a_site_binary_that_cannot_be_started_is_an_error_that_names_it_and_the_command() {
        let d = tempfile::tempdir().unwrap();
        let machine = Machine::new(HOST, Vec::new()).unwrap();
        let providers = Providers::resolve(d.path(), None, None);
        let e = cache_cmd(
            Path::new("/nowhere/live-site"),
            d.path(),
            &providers,
            &machine,
            "cache-usage1",
            &["usage"],
        )
        .unwrap_err();
        assert!(
            e.starts_with("cannot start the site binary /nowhere/live-site for cache usage: "),
            "{e}"
        );
    }

    #[test]
    fn every_read_of_a_root_only_path_goes_through_sudo_and_tries_sudo_first() {
        assert_eq!(
            present_cmd("-d", "/srv/tpfs/.telepatch/tmp"),
            "sudo -n true 2>/dev/null || { echo '(sudo failed)'; exit 0; }; if sudo -n test -d /srv/tpfs/.telepatch/tmp; then echo present; else echo absent; fi"
        );
        assert_eq!(
            stage_cmd("/var/tmp/telepatch/a-1"),
            "sudo -n true 2>/dev/null || { echo '(sudo failed)'; exit 0; }; if sudo -n test -e /var/tmp/telepatch/a-1 || sudo -n test -L /var/tmp/telepatch/a-1; then echo present; else echo absent; fi"
        );
        assert!(locks_cmd().starts_with(SUDO_FIRST));
        let reads = [
            after_run_1(),
            before_the_cache_commands(),
            after_dry_purge(),
            vec![dead_run_read("is there")],
            after_purge(),
        ]
        .concat();
        assert_eq!(reads.len(), 17 + 4 + 2 + 1 + 10);
        for (label, _, cmd) in &reads {
            let root_only = ["/srv/tpfs/.telepatch", "/var/cache/telepatch"]
                .iter()
                .any(|p| cmd.contains(p));
            if root_only || cmd.contains("sudo") {
                assert!(cmd.starts_with(SUDO_FIRST), "{label}: {cmd}");
                assert!(
                    cmd[SUDO_FIRST.len()..].contains("sudo -n "),
                    "{label}: {cmd}"
                );
            }
        }
    }

    #[test]
    fn the_reads_after_run_1_hold_the_cache_on_the_second_filesystem_to_its_two_sums_in_order() {
        let reads = after_run_1();
        let (_, want, cmd) = reads
            .iter()
            .find(|(label, _, _)| label == "after the run the cache on /srv/tpfs holds")
            .unwrap();
        assert_eq!(want, &format!("{PKG_SUM} {BLOB_SUM}"));
        assert!(PKG_SUM < BLOB_SUM);
        assert!(
            cmd.ends_with(
                "sudo -n ls /srv/tpfs/.telepatch/cache/sha256 | sort | tr '\\n' ' ' | sed 's/ $//'"
            ),
            "{cmd}"
        );
        // each label is of one read
        for (i, (label, _, _)) in reads.iter().enumerate() {
            assert!(
                !reads[..i].iter().any(|(l, _, _)| l == label),
                "{label} twice"
            );
        }
    }

    #[test]
    fn the_stand_in_for_a_dead_run_is_under_the_second_filesystems_tmp_and_its_name_holds_no_number()
     {
        assert!(DEAD_RUN.starts_with(&format!("{TPFS_TMP}/")));
        assert!(DEAD_RUN.ends_with("/undo/root"));
        for s in [DEAD_RUN, DEAD_DATA] {
            assert!(!s.chars().any(|c| c.is_ascii_digit()), "{s}");
        }
        let (label, want, cmd) = dead_run_read("is there before the purge");
        assert_eq!(
            label,
            "the stand-in for a dead run's undo data is there before the purge"
        );
        assert_eq!(want, "tp dead run data");
        assert!(cmd.ends_with("sudo -n cat /srv/tpfs/.telepatch/tmp/tp-dead-run/undo/root/keep"));
    }
}
