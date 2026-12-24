//! The site's vars: one section for each playbook that reads any. A vars
//! file is layered per section by `telepatch::vars`: the section's table,
//! then a top-level key of the same name, then the playbook's own defaults,
//! then the section's `Default` below. An unknown key is an error that names
//! the file and the line.

use serde::{Deserialize, Serialize};

/// What the playbook `services` reads. A case changes one of the two
/// between runs, and one file on the machine changes with it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServicesVars {
    /// The `Description=` line of the probe unit `tp-probe.service`: the
    /// only part of the unit file a var sets, so changing it changes the
    /// unit's content and nothing else.
    pub probe_description: String,
    /// The body of `/etc/tp-probe.conf`.
    pub probe_conf: String,
}

impl Default for ServicesVars {
    fn default() -> Self {
        ServicesVars {
            probe_description: "telepatch probe (role default)".to_string(),
            probe_conf: "probe=1\n".to_string(),
        }
    }
}

/// What the playbook `reboot` reads: the bodies of its two files. A changed
/// `marked` is a fresh mark, and a changed `after` shows whether the op
/// after the barrier ran.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct RebootVars {
    /// The body of `/etc/tp-reboot-marked`, the file op marked
    /// `.needs_reboot()`.
    pub marked: String,
    /// The body of `/etc/tp-reboot-after`, the file op after the barrier.
    pub after: String,
}

impl Default for RebootVars {
    fn default() -> Self {
        RebootVars {
            marked: "marked=1\n".to_string(),
            after: "after=1\n".to_string(),
        }
    }
}

/// The site's vars. `undo_fs`, `local_user` and `local_user_nologin` read
/// none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Vars {
    pub services: ServicesVars,
    pub reboot: RebootVars,
}
