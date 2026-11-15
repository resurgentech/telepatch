//! `timezone(tz)`: the host's time zone. Root only.
//!
//! `tz` is an IANA name (`Europe/Paris`, `Etc/GMT+5`, `UTC`). A name that is
//! not plausible is a trace error: empty, absolute, holding `..`, or any
//! character outside `[A-Za-z0-9_+-/]` (which also rules out `.`, so no zone
//! name with a dot is accepted; the IANA database has none).
//!
//! * On the host, `/usr/share/zoneinfo/<tz>` must be a file. If not the op
//!   fails with `telepatch: timezone <tz>: no zoneinfo (install tzdata)`.
//! * The probe reads the zone `/etc/localtime` links to: everything after
//!   the first `zoneinfo/` of `readlink`, whether the link is absolute
//!   (`/usr/share/zoneinfo/X`, Debian) or relative
//!   (`../usr/share/zoneinfo/X`, systemd). A `/etc/localtime` that is not
//!   such a link (a copied file, a missing file) reads as unknown, so it is
//!   never settled. Settled when the zone equals `tz`.
//! * Apply: with a running systemd (`TP_SVC_RUNDIR`, as `svc`) and a
//!   `timedatectl`, `timedatectl set-timezone <tz>`; otherwise (no systemd,
//!   or none to ask) `ln -sf /usr/share/zoneinfo/<tz> /etc/localtime`. On a
//!   Debian family host (Debian, Ubuntu, Pop!_OS) `/etc/timezone` is also
//!   written, on both paths: `timedatectl` does not write it, and tzdata and
//!   the tools that read it would otherwise disagree with the link.
//! * Writes the key `timezone` and `file:/etc/localtime`. Reads
//!   `pkg:tzdata`, so the op waits for a `pkg` op that installs it.
//! * The result carries `was`, the zone before the op (empty when unknown),
//!   the inverse data. The op saves nothing else: there is no backup.
//!
//! `TP_TZ_ROOT` is the test seam: a prefix for `/etc/localtime`,
//! `/etc/timezone` and `/usr/share/zoneinfo` (never for the link's target,
//! which stays `/usr/share/zoneinfo/<tz>`), empty in production. With
//! `TP_SANDBOX_REQUIRED=1` the op refuses a root outside `$TP_SANDBOX`.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;

use crate::facts::os::Family;
use crate::host::{Host, OpHandle, TraceError};
use crate::key::{Key, Value};
use crate::ops::undo::guard_line;
use crate::sh::quote;
use crate::trace::{OpSpec, Principal};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimezoneSpec {
    pub tz: String,
    /// The host is Debian family: `/etc/timezone` is written too.
    pub debian: bool,
}

/// Why `tz` is not a plausible IANA name, or `None` when it is.
pub fn implausible(tz: &str) -> Option<&'static str> {
    if tz.is_empty() {
        Some("is empty")
    } else if tz.starts_with('/') {
        Some("is an absolute path")
    } else if tz.split('/').any(|c| c == "..") {
        Some("holds a `..` component")
    } else if !tz
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | '/'))
    {
        Some("has characters outside [A-Za-z0-9_+-/]")
    } else {
        None
    }
}

/// The shell that sets `tp_r` and defines `tp_cur`, which prints the zone
/// `/etc/localtime` links to (nothing when it is not such a link).
const CUR: &str = "tp_r=\"${TP_TZ_ROOT-}\"
tp_cur() { local l; l=$(readlink -- \"$tp_r/etc/localtime\" 2>/dev/null) || return 0; case $l in */zoneinfo/*) printf '%s' \"${l#*/zoneinfo/}\";; esac; }
";

impl TimezoneSpec {
    pub fn default_writes(&self) -> BTreeSet<Key> {
        BTreeSet::from([Key::Timezone, Key::file("/etc/localtime")])
    }

    pub fn default_post(&self) -> BTreeMap<Key, Value> {
        BTreeMap::from([
            (Key::Timezone, Value::Text(self.tz.clone())),
            (Key::file("/etc/localtime"), Value::Exists(true)),
        ])
    }

    pub fn render(&self) -> String {
        let mut o = guard_line();
        o.push_str(CUR);
        o.push_str(&format!("tp_z={}\n", quote(&self.tz)));
        o.push_str(&format!("tp_deb={}\n", u8::from(self.debian)));
        o.push_str(
            "tp_set() {
  tp_sbx \"$tp_r/etc/localtime\" \"$tp_r/etc/timezone\" \"$tp_r/usr/share/zoneinfo\" || return 1
  if [ ! -f \"$tp_r/usr/share/zoneinfo/$tp_z\" ]; then
    echo \"telepatch: timezone $tp_z: no zoneinfo (install tzdata)\" >&2
    return 1
  fi
  tp_wz=$(tp_cur)
  [ \"$tp_wz\" != \"$tp_z\" ] || return 0
  if [ -d \"${TP_SVC_RUNDIR:-/run/systemd/system}\" ] && command -v timedatectl >/dev/null 2>&1; then
    timedatectl set-timezone \"$tp_z\" || return 1
  else
    ln -sf -- \"/usr/share/zoneinfo/$tp_z\" \"$tp_r/etc/localtime\" || return 1
  fi
  if [ \"$tp_deb\" = 1 ]; then printf '%s\\n' \"$tp_z\" > \"$tp_r/etc/timezone\" || return 1; fi
  changed=1
}
tp_set || rc=1
",
        );
        o
    }

    /// The probe lines: `set <tz> <was>` when the zone differs (`was` empty
    /// when `/etc/localtime` is not a link into zoneinfo).
    fn probe(&self) -> String {
        format!(
            "{CUR}tp_z={}\nif tp_sbx \"$tp_r/etc/localtime\"; then tp_w=$(tp_cur); [ \"$tp_w\" = \"$tp_z\" ] || printf 'set %s %s\\n' \"$tp_z\" \"$tp_w\"; fi\n",
            quote(&self.tz)
        )
    }
}

/// Handle for a `timezone` op.
#[derive(Clone)]
pub struct TimezoneHandle(OpHandle);

impl Deref for TimezoneHandle {
    type Target = OpHandle;
    fn deref(&self) -> &OpHandle {
        &self.0
    }
}

crate::host::op_builders!(TimezoneHandle);

impl<V> Host<V> {
    /// Set the host's time zone to the IANA name `tz`. Root only.
    #[track_caller]
    pub fn timezone(&self, tz: &str) -> TimezoneHandle {
        let spec = TimezoneSpec {
            tz: tz.to_string(),
            debian: self.os.family == Family::Debian,
        };
        let h = self.op(OpSpec::Timezone(spec));
        h.reads([Key::pkg("tzdata")]);
        if let Some(why) = implausible(tz) {
            h.record_error(TraceError::new(format!(
                "timezone({tz:?}): the name {why} (want an IANA name such as Europe/Paris)"
            )));
        }
        if let Principal::User(u) = &self.run_as().principal {
            h.record_error(TraceError::new(format!(
                "timezone({tz}) is root only: as_user({u}) cannot set the time zone"
            )));
        }
        TimezoneHandle(h)
    }
}

/// A prepare probe for the window's `timezone` ops.
pub fn probe(specs: &[&TimezoneSpec]) -> String {
    specs.iter().map(|s| s.probe()).collect()
}

/// `(tz, was)` for each `set` line [`probe`] printed; `was` is empty when
/// unknown.
pub fn findings(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .filter_map(|l| l.strip_prefix("set "))
        .map(|r| match r.split_once(' ') {
            Some((tz, was)) => (tz.to_string(), was.to_string()),
            None => (r.to_string(), String::new()),
        })
        .collect()
}

/// The prepare line's detail: `will set <tz> (was <old>)`.
pub fn will_detail(tz: &str, was: &str) -> String {
    let was = if was.is_empty() { "<unknown>" } else { was };
    format!("will set {tz} (was {was})")
}
