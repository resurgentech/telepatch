//! The playbooks `local_user` and `local_user_nologin`: `as_user` in a run
//! with `--local`. They are for a run of the site binary on a machine, the
//! only place a real second user exists: the ops below run in the login
//! shell of [`USER`], and the twin names a user whose login shell is
//! `nologin`, which the transport refuses.

use telepatch::{Host, Playbook, PlaybookFuture, TraceError, sh};

use super::vars::Vars;

/// The names of the two playbooks.
pub const NAME: &str = "local_user";
pub const NOLOGIN_NAME: &str = "local_user_nologin";

/// The account `local_user` names. It is on the machine before the run,
/// with a home directory and a login shell.
pub const USER: &str = "tpuser";

/// The account `local_user_nologin` names. It is on the machine before the
/// run, with `/usr/sbin/nologin` as its shell.
pub const NOLOGIN_USER: &str = "tpnologin";

/// The playbook `local_user`. It reads no vars.
pub fn playbook() -> Playbook<Vars> {
    Playbook::new(NAME, entry)
}

/// The playbook `local_user_nologin`. It reads no vars.
pub fn nologin_playbook() -> Playbook<Vars> {
    Playbook::new(NOLOGIN_NAME, nologin_entry)
}

fn entry(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move { local_user(&h, USER).await })
}

fn nologin_entry(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move { local_user(&h, NOLOGIN_USER).await })
}

/// In `user`'s login shell: a file op (a capturing op, so the undo
/// directories of that user are prepared) and a line that says who the
/// shell is. Both land in `~user`.
async fn local_user(h: &Host<Vars>, user: &str) -> Result<(), TraceError> {
    let u = h.as_user(user);
    u.file("~/file-marker").content("written by the file op\n");
    // HACK(test): records `id -un` in the user's own shell, which no primitive reads (a case must see who the shell is, not who the op names)
    sh!(u, "id -un > \"$HOME/marker\"");
    Ok(())
}
