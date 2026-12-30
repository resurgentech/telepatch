//! The run log's events: one [`Event`] per line of the `--log` file.
//!
//! Each line is one event as compact JSON, its tag `ev` first and then its
//! fields in the order declared here. The names, fields and JSON types are
//! the ones the log has always had, since scripts outside the engine count
//! `"ev":"reboot"` and `"ev":"daemon_reload"` and read `op_start` with
//! `jq`; only the per-host check is now `host_check`, and the version
//! change of a package from another source is now `will_update`, since
//! `will_change` is an op of a check that would change. A field that can be
//! unknown is `null`; the one key a line may leave out is
//! `reboot_pending.role`, absent at the end of a run. An apply ends with
//! one [`Event::Run`] and a check with one [`Event::Check`], the whole
//! result, with no `host`. `run --json` prints the same lines on stdout,
//! and a usage error there as one [`Event::Error`], also with no `host`.
//! `plan --json` prints one [`Event::PlanOp`] per op, one
//! [`Event::PlanReboot`] per reboot barrier in its place, and ends with one
//! [`Event::Plan`], which has its `exit` first and then its `host`.
//! [`read_log`] reads a log back; a line that is
//! not an event, or that has a key its event does not, fails with its file
//! and line.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::report::{FetchState, Outcome, RebootCause, RebootItem};

/// The strings of a closed set: `fn <method>(self) -> &'static str` on an
/// existing fieldless enum, and serde through those strings, so each value
/// has one spelling for the stream, the report and the log.
macro_rules! words {
    ($ty:ident, $(#[$m:meta])* fn $method:ident { $($v:ident => $s:literal),+ $(,)? }) => {
        impl $ty {
            $(#[$m])*
            pub fn $method(self) -> &'static str {
                match self {
                    $($ty::$v => $s),+
                }
            }
        }

        impl serde::Serialize for $ty {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.$method())
            }
        }

        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<$ty, D::Error> {
                let s = <String as serde::Deserialize>::deserialize(d)?;
                match s.as_str() {
                    $($s => Ok($ty::$v),)+
                    _ => Err(serde::de::Error::unknown_variant(&s, &[$($s),+])),
                }
            }
        }
    };
}
pub(crate) use words;

/// How a host ended, as `host_status` writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostState {
    Ok,
    Changed,
    Failed,
    Blocked,
    Error,
    /// Never started (`--max-fail`).
    Skipped,
    RebootPending,
}

words!(HostState,
    /// The word of the status table and the event.
    fn label {
        Ok => "ok",
        Changed => "changed",
        Failed => "failed",
        Blocked => "blocked",
        Error => "error",
        Skipped => "skipped",
        RebootPending => "reboot pending",
    }
);

/// Why a window was sent, as `window` writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    NonMutating,
    ImplicitBarrier,
    Final,
    AtEnd,
}

words!(WindowKind,
    /// The event's word.
    fn label {
        NonMutating => "non-mutating",
        ImplicitBarrier => "implicit barrier",
        Final => "final",
        AtEnd => "at end",
    }
);

impl From<crate::engine::WindowKind> for WindowKind {
    fn from(k: crate::engine::WindowKind) -> WindowKind {
        match k {
            crate::engine::WindowKind::NonMutating => WindowKind::NonMutating,
            crate::engine::WindowKind::ImplicitBarrier => WindowKind::ImplicitBarrier,
            crate::engine::WindowKind::Final => WindowKind::Final,
            crate::engine::WindowKind::AtEnd => WindowKind::AtEnd,
        }
    }
}

/// Where a `reboot_pending` was found: at a barrier, or at the end of the
/// run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebootAt {
    Barrier,
    End,
}

words!(RebootAt,
    /// The event's word.
    fn label {
        Barrier => "barrier",
        End => "end",
    }
);

/// The enum of the events, each a struct variant tagged by its `ev` name,
/// and [`Event::SHAPES`] from the same tokens, so the list of names and
/// fields cannot drift from the type.
macro_rules! events {
    ($(
        $(#[$vm:meta])*
        $name:literal => $variant:ident {
            $( $(#[$fm:meta])* $field:ident : $ty:ty ),* $(,)?
        }
    )*) => {
        /// One line of the run log.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "ev", deny_unknown_fields)]
        pub enum Event {
            $(
                $(#[$vm])*
                #[serde(rename = $name)]
                $variant { $( $(#[$fm])* $field : $ty ),* },
            )*
        }

        impl Event {
            /// Every event's `ev` name and its fields, in declaration order.
            pub const SHAPES: &'static [(&'static str, &'static [&'static str])] = &[
                $( ($name, &[$(stringify!($field)),*]), )*
            ];

            /// The `ev` name.
            pub fn name(&self) -> &'static str {
                match self {
                    $( Event::$variant { .. } => $name, )*
                }
            }
        }
    };
}

events! {
    /// A host's run (or cache command) began.
    "host_open" => HostOpen { host: String }

    /// How a host ended. `detail` is empty for `ok` and `changed`.
    "host_status" => HostStatus { host: String, status: HostState, detail: String }

    /// A shell did not end within its bound at close and its local process
    /// was killed. `shell` is `root`, `login <user>`, `killer` or `cache`.
    "shell_close_killed" => ShellCloseKilled { host: String, shell: String, argv0: String }

    /// A stale login shell was reopened: the rule that made it stale and
    /// the op after which it did.
    "login_reopened" => LoginReopened { host: String, user: String, rule: String, after: usize }

    /// A window was split because no downloader was on the host.
    "window_split" => WindowSplit {
        host: String,
        window: usize,
        after: usize,
        tool: String,
        consumer: usize,
    }

    /// Prepare found something to create or change: a file, a unit, an
    /// `sh` that will run, and the like.
    "will_create" => WillCreate {
        host: String,
        window: usize,
        kind: String,
        name: String,
        detail: Option<String>,
    }

    /// `--check --diff`: the unified diff of a file that will change.
    "file_diff" => FileDiff { host: String, window: usize, path: String, diff: String }

    /// An attempt of an op with retries left failed.
    "op_retry" => OpRetry {
        host: String,
        id: usize,
        attempt: u32,
        of: u32,
        why: String,
        wait_s: u64,
    }

    /// An op began. `role` is its roles joined with `, ` (`(no role)`
    /// outside any); `desc` is the sentence its stream header carries.
    "op_start" => OpStart { host: String, id: usize, role: String, desc: String }

    /// One read of an op's output, as it came.
    "output" => Output { host: String, id: usize, data: String }

    /// A systemd daemon-reload ran: inside the svc op `op`, or at the end of
    /// the window (`op` null).
    "daemon_reload" => DaemonReload {
        host: String,
        window: usize,
        rc: i32,
        reason: String,
        op: Option<usize>,
    }

    /// An op ended.
    "op_result" => OpResult {
        host: String,
        id: usize,
        rc: i32,
        changed: bool,
        outcome: Outcome,
    }

    /// The root shell made the undo directories a login shell's ops need.
    "undo_prepare" => UndoPrepare { host: String, user: String, paths: usize }

    /// `--check`: one op that would change, as its line of the check says it
    /// ([`crate::report::CheckLine`]). `role` and `op` are the line's role
    /// and subject, the ones the plan's sentences give the op, and `verb`
    /// its words: `will install`, `will change (mode 0644 -> 0600)`.
    /// `window` and `id` are the ones `plan_op`, `op_start` and
    /// `op_result` carry. An op the check found as wanted, or did not
    /// check, has no such line. A host's are written together, in the order
    /// of its lines, when its check ends, before its `host_check`.
    "will_change" => WillChange {
        host: String,
        window: usize,
        id: usize,
        role: String,
        op: String,
        verb: String,
    }

    /// `--check`: one host's counts and coverage. `will_ops` and `ok_ops`
    /// are the numbers of the stream's `[prepare]` summary line, which
    /// count a merged op once for each of its members. `stopped`,
    /// `may_mark` and `host_marked` are null unless the check stopped.
    "host_check" => HostCheck {
        host: String,
        pending: usize,
        ops: usize,
        unchecked: usize,
        will_ops: usize,
        ok_ops: usize,
        coverage: Vec<String>,
        stopped: Option<String>,
        may_mark: Option<Vec<String>>,
        host_marked: Option<Vec<String>>,
    }

    /// The fact reads that ended a window, each as `query = answer`.
    "facts" => Facts { host: String, window: usize, probes: usize, answers: Vec<String> }

    /// A window was sent: its number, why, and its op ids.
    "window" => Window { host: String, n: usize, kind: WindowKind, ops: Vec<usize> }

    /// Prepare: the packages a window's distro manager will install.
    "will_install" => WillInstall {
        host: String,
        window: usize,
        manager: String,
        names: Vec<String>,
    }

    /// Prepare: the packages that will be removed.
    "will_remove" => WillRemove { host: String, names: Vec<String> }

    /// Prepare: a download, from the cache or fetched. `sha256` is null for
    /// an unverified fetch.
    "fetch" => Fetch {
        host: String,
        window: usize,
        url: String,
        sha256: Option<String>,
        state: FetchState,
    }

    /// Prepare: a package of a non-distro source that will change version.
    /// `installed` is null when it is absent.
    "will_update" => WillUpdate {
        host: String,
        window: usize,
        source: String,
        user: String,
        name: String,
        installed: Option<String>,
        wanted: String,
    }

    /// A removal op removed these packages.
    "pkg_removed" => PkgRemoved { host: String, id: usize, names: Vec<String> }

    /// The host needs a reboot: at a barrier (with the barrier's `role`), or
    /// at the end of the run (no `role` key, `barrier_site` null). `cause`
    /// is why the host cannot reboot itself, null when it can.
    "reboot_pending" => RebootPending {
        host: String,
        at: RebootAt,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        barrier_site: Option<String>,
        cause: Option<RebootCause>,
        items: Vec<RebootItem>,
    }

    /// The run stopped at a barrier it cannot cross.
    "reboot_stopped" => RebootStopped {
        host: String,
        role: String,
        barrier_site: Option<String>,
        cause: RebootCause,
        items: Vec<RebootItem>,
    }

    /// The host rebooted at a barrier and came back with a new boot id.
    /// `items` are the subjects it rebooted for.
    "reboot" => Reboot {
        host: String,
        down_s: u64,
        old_boot_id: String,
        new_boot_id: String,
        items: Vec<String>,
    }

    /// `plan --json`: one op of the plan, in the order the run sends them.
    /// `role`, `op` and `verb` are the op's line of the plan's sentences
    /// ([`crate::plan::Line`]): its role, its subject and its verb as the
    /// text prints them, a guard and a reboot mark after the verb. `window`,
    /// `id` and `desc` join the line to a run: the window and id the run's
    /// `window` and `op_start` give the op, and `role` and `desc` are the
    /// ones its `op_start` carries.
    "plan_op" => PlanOp {
        host: String,
        window: usize,
        id: usize,
        role: String,
        desc: String,
        op: String,
        verb: String,
    }

    /// `plan --json`: a reboot barrier, in its place among the `plan_op`
    /// lines. `window` is the number of the last window before it, 0
    /// before the first.
    "plan_reboot" => PlanReboot { host: String, window: usize }

    /// `plan --json`: the last line. `os` is the words of the text's system
    /// line (`ubuntu 24.04`). `local` is true when the plan is of this
    /// machine, its facts assumed absent: the text's system line then ends
    /// ` (this machine)`, which `os` does not hold. `blocking_reads` is
    /// the working view's. `counts` is the terms of the text's count line in
    /// order, empty for a plan with no op, and `warnings` its `warning:`
    /// lines.
    "plan" => Plan {
        exit: i32,
        host: String,
        os: String,
        blocking_reads: usize,
        local: bool,
        counts: Vec<crate::plan::Count>,
        warnings: Vec<String>,
    }

    /// The last line of an apply: the exit code
    /// [`Report::exit_code`](crate::report::Report::exit_code) gives, and
    /// each host's result in the order the hosts were given.
    "run" => Run { exit: i32, hosts: Vec<RunHost> }

    /// The last line of a check: the exit code, the numbers of the hosts'
    /// count lines summed, and each host's own
    /// ([`crate::report::LineCounts`]). They count the lines of the check,
    /// so `will_change` is the number of `will_change` lines above it and a
    /// merged op is 1. The exit code follows what prepare found, not these.
    "check" => Check {
        exit: i32,
        will_change: usize,
        ok: usize,
        blocked: usize,
        not_checked: usize,
        hosts: Vec<CheckHost>,
    }

    /// `run --json` and `plan --json`: a usage error found after the
    /// arguments parse, or a plan that panicked, the only line printed.
    /// `exit` is 2 from a site, and 2 or 1 from `tp`, which prints the
    /// object for a failure of its own: 2 when there is no one site to
    /// start or to build, 1 when the failure is cargo's.
    "error" => Error { exit: i32, message: String }
}

/// One host of [`Event::Run`]: its status, the status table's counts, and
/// the detail its `host_status` line carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunHost {
    pub name: String,
    pub status: HostState,
    pub ok: usize,
    pub changed: usize,
    pub failed: usize,
    pub not_run: usize,
    pub detail: String,
}

/// One host of [`Event::Check`]: its status, the numbers of its count
/// line ([`crate::report::LineCounts`]: its lines that say an op will
/// change, that say `ok`, 1 when the host did not succeed, and its lines
/// that say `not checked`), and the detail its `host_status` line carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckHost {
    pub name: String,
    pub status: HostState,
    pub will_change: usize,
    pub ok: usize,
    pub blocked: usize,
    pub not_checked: usize,
    pub detail: String,
}

impl Event {
    /// The event as one log line: compact JSON, `ev` first, no newline.
    pub fn line(&self) -> String {
        serde_json::to_string(self).expect("an event always serializes")
    }
}

/// A log that could not be read back.
#[derive(Debug)]
pub enum LogError {
    /// The file could not be read.
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    /// Line `line` (1-based) is not an event.
    Line {
        path: PathBuf,
        line: usize,
        error: serde_json::Error,
    },
}

impl std::fmt::Display for LogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogError::Read { path, error } => write!(f, "cannot read {}: {error}", path.display()),
            LogError::Line { path, line, error } => write!(f, "{}:{line}: {error}", path.display()),
        }
    }
}

impl std::error::Error for LogError {}

/// Every line of the log at `path` as an [`Event`], in order.
pub fn read_log(path: impl AsRef<Path>) -> Result<Vec<Event>, LogError> {
    let path = path.as_ref();
    let text = std::fs::read_to_string(path).map_err(|error| LogError::Read {
        path: path.to_path_buf(),
        error,
    })?;
    text.lines()
        .enumerate()
        .map(|(i, l)| {
            serde_json::from_str(l).map_err(|error| LogError::Line {
                path: path.to_path_buf(),
                line: i + 1,
                error,
            })
        })
        .collect()
}
