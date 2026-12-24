//! The playbook `reboot`: a reboot mark and the barrier that acts on it.
//! Its mark needs no cleanup: it lives in `/run/telepatch`, a tmpfs the
//! boot empties.

use telepatch::{Host, Playbook, PlaybookFuture, TraceError};

use super::vars::{RebootVars, Vars};

/// The playbook's name.
pub const NAME: &str = "reboot";

/// The file the playbook writes before the barrier, its op marked
/// `.needs_reboot()`.
pub const MARKED: &str = "/etc/tp-reboot-marked";
/// The file the playbook writes after the barrier.
pub const AFTER: &str = "/etc/tp-reboot-after";

/// The playbook, with its own defaults.
pub fn playbook() -> Playbook<Vars> {
    Playbook::new(NAME, entry).defaults(defaults)
}

/// The playbook's own bodies for its two files. `vars/reboot.toml` repeats
/// them.
fn defaults() -> Vars {
    Vars {
        reboot: RebootVars {
            marked: "marked=1\n".to_string(),
            after: "after=1\n".to_string(),
        },
        ..Vars::default()
    }
}

fn entry(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move { reboot(&h).await })
}

/// No role: a file op marked `.needs_reboot()`, the barrier, a file op
/// after it. A run makes a fresh mark when `reboot.marked` has changed, and
/// `reboot.after` landing on the machine shows the barrier was crossed.
async fn reboot(h: &Host<Vars>) -> Result<(), TraceError> {
    h.file(MARKED)
        .content(h.vars.reboot.marked.as_str())
        .needs_reboot();
    h.reboot().if_pending();
    h.file(AFTER).content(h.vars.reboot.after.as_str());
    Ok(())
}
