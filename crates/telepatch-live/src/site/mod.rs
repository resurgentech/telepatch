//! The fixture site: the playbooks a case runs on a whole machine. They are
//! made of engine primitives only, with no role, and the binary `live-site`
//! puts them behind the engine's command line.
//!
//! - [`services`]: three probe units, a drop-in and a conf file; one unit
//!   held enabled and started, with a restart and a reload that are guarded,
//!   one disabled and stopped, and one masked.
//! - [`reboot`]: a file whose op is marked `.needs_reboot()`, the reboot
//!   barrier, and a file after it.
//! - [`undo_fs`]: files changed and removed on a second filesystem, three
//!   `file://` fetches, and a last op that lists what the run holds
//!   mid-run.
//! - [`local_user`]: `local_user` and `local_user_nologin`, a file op and a
//!   line of shell in another user's login shell, for `run --local` on the
//!   machine itself.
//!
//! [`Vars`] holds what `services` and `reboot` read; the other three read
//! none. [`binary`] is where a case finds the built site binary.

pub mod local_user;
pub mod reboot;
pub mod services;
pub mod undo_fs;

mod binary;
mod vars;

use telepatch::Playbook;

pub use binary::{SITE_ENV, binary};
pub use vars::{RebootVars, ServicesVars, Vars};

/// Every playbook of the site, in the order `live-site list` prints them.
pub fn playbooks() -> Vec<Playbook<Vars>> {
    vec![
        services::playbook(),
        reboot::playbook(),
        undo_fs::playbook(),
        local_user::playbook(),
        local_user::nologin_playbook(),
    ]
}
