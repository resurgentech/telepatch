//! The playbook `undo_fs`: inverse capture and fetches on a second
//! filesystem, found by the engine's real walk of the machine's devices.

use telepatch::{Host, Playbook, PlaybookFuture, TraceError, sh};

use super::vars::Vars;

/// The playbook's name.
pub const NAME: &str = "undo_fs";

/// Where the last op writes what exists mid-run, for a case to read from
/// the machine: the stage tree it lists is gone when the run ends. The
/// engine prints no `sh` output in the run log, so a file is the channel.
pub const MID_LISTING: &str = "/root/tp-undo-fs-mid.txt";

/// The files the playbook fetches. They are on the machine's root
/// filesystem before the run, and the playbook fetches them as `file://`
/// URLs, so the machine needs no network. The blob is `tp fetch bytes\n`.
/// The package is a tgz that holds `pkg-1.0/{README,bin/tool}`, with fixed
/// bytes, so its sum is fixed.
pub const BLOB_URL: &str = "file:///var/lib/tp-fetch/blob.txt";
pub const BLOB_SUM: &str = "9c2355ab6d8d2a8020c65547e567e31f80eb41eede1ce611e591d82779be5cc0";
pub const PKG_URL: &str = "file:///var/lib/tp-fetch/pkg.tgz";
pub const PKG_SUM: &str = "2d44dca14b5af2c8e4f1c784d246deacf22fb8c613641a9422696514249c0789";
/// 256 KiB of `m`: a third file, whose target `/opt/tp-undo-fs/main.bin` is
/// on the root filesystem, so it lands in the main cache,
/// `/var/cache/telepatch/sha256`, and not under `/srv/tpfs`. It is its own
/// file and not the blob again: one `(url, sum)` is one item, placed by its
/// first consumer, so the blob a second time would leave the main cache
/// empty. It is 256 KiB so that `cache usage`, which prints one decimal of
/// MB, shows a size that is not zero.
pub const MAIN_URL: &str = "file:///var/lib/tp-fetch/main.bin";
pub const MAIN_SUM: &str = "1cc327a15a79fa6b99b66669635de5befe295a05b82b30702724245c05591ad0";

/// The playbook. It reads no vars.
pub fn playbook() -> Playbook<Vars> {
    Playbook::new(NAME, entry)
}

fn entry(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move { undo_fs(&h).await })
}

/// Every target is on the machine before the run: a second filesystem, ext4
/// in a 64 MiB image mounted on a loop device at `/srv/tpfs`, with the file
/// `/srv/tpfs/tp-undo-file` (the content op backs it up) and the directory
/// `/srv/tpfs/tp-undo-gone` on it, and the directory
/// `/var/tmp/tp-undo-fs/gone` (`.absent()` moves each of the two
/// directories into an undo directory).
///
/// The first two targets are on another filesystem than `/var/tmp`, so
/// their backups go to `/srv/tpfs/.telepatch/tmp/<run>/undo/root/<id>/`,
/// with a link each in the stage. The third is on the stage's filesystem: a
/// plain directory under `/var/tmp/telepatch/<run>/undo/root/<id>/`, and no
/// `/.telepatch`.
///
/// The fetches onto the second filesystem are a `.from` and an `.unpack` of
/// two files served from `/var/lib/tp-fetch`, with the targets
/// `/srv/tpfs/tp-fetch-blob.txt` and `/srv/tpfs/tp-fetch-tree`, both new,
/// so neither has a backup. Mid-run the download is under
/// `/srv/tpfs/.telepatch/` (the cache entries there, the `fetchcache`
/// lines, and the run's `fetch` directory), and the stage holds only links
/// to it (the `fetchlink` lines) and no regular file but the `fsroots`
/// index.
///
/// The fetch into the main cache is a third `.from`, of
/// `/var/lib/tp-fetch/main.bin` into `/opt/tp-undo-fs/main.bin`, which is
/// new, in a directory that is there before the run. Its target is on the
/// stage's filesystem, so the download is the main cache's entry,
/// `/var/cache/telepatch/sha256/<sum>`, with its marker,
/// `/var/cache/telepatch/owners/undo_fs/<sum>`, and the stage holds no link
/// to it. The listing shows both (the `maincache` and `mainowner` lines).
///
/// The last op lists all of that into [`MID_LISTING`] while the run is
/// still in flight: `.at_end()` puts it after the others.
async fn undo_fs(h: &Host<Vars>) -> Result<(), TraceError> {
    h.file("/srv/tpfs/tp-undo-file").content("new bytes\n");
    h.file("/srv/tpfs/tp-undo-gone").absent();
    h.file("/var/tmp/tp-undo-fs/gone").absent();
    let blob = h.fetch(BLOB_URL).sha256(BLOB_SUM);
    h.file("/srv/tpfs/tp-fetch-blob.txt").from(&blob);
    let pkg = h.fetch(PKG_URL).sha256(PKG_SUM);
    h.file("/srv/tpfs/tp-fetch-tree").unpack(&pkg).strip(1);
    let main = h.fetch(MAIN_URL).sha256(MAIN_SUM);
    h.file("/opt/tp-undo-fs/main.bin").from(&main);
    // HACK(test): lists the run's own undo data mid-run, which no primitive reads (a case must see it before the run's cleanup)
    sh!(
        h,
        "( for d in /srv/tpfs/.telepatch/tmp/$__tp_run/undo/root/*/; do [ -d \"$d\" ] && echo \"backup $d\"; done; \
         for l in /var/tmp/telepatch/$__tp_run/undo/root/*; do \
           if [ -L \"$l\" ]; then echo \"link $l -> $(readlink \"$l\")\"; \
           elif [ -d \"$l\" ]; then echo \"stagedir $l\"; fi; done; \
         for f in /var/tmp/telepatch/$__tp_run/*; do \
           if [ -L \"$f\" ]; then echo \"fetchlink $f -> $(readlink \"$f\")\"; \
           elif [ -f \"$f\" ] && [ \"$(basename \"$f\")\" != fsroots ]; then echo \"stagefile $f\"; fi; done; \
         for f in /srv/tpfs/.telepatch/cache/sha256/*; do [ -f \"$f\" ] && echo \"fetchcache $f\"; done; \
         for f in /srv/tpfs/.telepatch/tmp/$__tp_run/fetch/*; do [ -e \"$f\" ] && echo \"fetchtmp $f\"; done; \
         for f in /var/cache/telepatch/sha256/*; do [ -f \"$f\" ] && echo \"maincache $f\"; done; \
         for f in /var/cache/telepatch/owners/undo_fs/*; do [ -e \"$f\" ] && echo \"mainowner $f\"; done; \
         if [ -d /srv/tpfs/.telepatch/tmp/$__tp_run/fetch ]; then echo 'fetchdir present'; else echo 'fetchdir absent'; fi; \
         if [ -e /.telepatch ]; then echo 'root-telepatch PRESENT'; else echo 'root-telepatch absent'; fi; \
         echo \"run $__tp_run\" ) > /root/tp-undo-fs-mid.txt"
    )
    .at_end();
    Ok(())
}
