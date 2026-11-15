//! `kernel_args()`: the kernel command line the bootloader passes. Root only;
//! GRUB on the Debian family (Debian, Ubuntu, Pop!_OS) only. Any other
//! family is a trace error: `kernel_args: no bootloader support for <family>
//! yet`.
//!
//! ```ignore
//! h.kernel_args().set("reboot", "efi").flag("quiet");
//! ```
//!
//! `.set(key, value)` wants the token `key=value`, `.flag(name)` the bare
//! token `name`. A key may be set more than once (`console=tty0
//! console=ttyS0`). A key is `[A-Za-z0-9_.-]+`, a value is non-empty and
//! `[A-Za-z0-9_.,:/@+%=-]+`, a flag is a key: anything else (a blank, a
//! quote, `$`, a backslash, a `=` in a key) is a trace error. Tokens are
//! written in call order.
//!
//! The op owns one file, [`FILE`], and rewrites it whole: a second
//! `kernel_args` op on one host would rewrite the first's, so it is a trace
//! error (put every argument on one op). Sorted last, the file applies after
//! `/etc/default/grub` and after Ubuntu cloud images'
//! `50-cloudimg-settings.cfg`, which sets `GRUB_CMDLINE_LINUX_DEFAULT` again
//! after the main file. It is plain POSIX sh, which `grub-mkconfig` sources:
//! it takes every token of `GRUB_CMDLINE_LINUX_DEFAULT` that is `key=...`
//! for a set key, or equal to a flag, out of the variable, then appends the
//! wanted tokens. Pathname expansion is off while it splits the variable,
//! and the variables it uses are unset after.
//!
//! * Apply: the file's content is compared byte for byte; when it differs
//!   the op needs `update-grub` (fails `telepatch: kernel_args:
//!   update-grub not found (install grub-common)` before writing anything
//!   when the host lacks it), saves the previous file (as `repo` does:
//!   `backup`; `file_created` when it was absent), writes the new one
//!   through a temp file (0644), and runs `update-grub`. A settled host
//!   changes nothing and does not run `update-grub`.
//! * The op is marked `.needs_reboot()` by construction, and so marks the
//!   host only when it changed. A change does not mark when `/proc/cmdline`
//!   already holds every wanted token and, for each set key, no value but
//!   the wanted ones ([`KernelArgsResult::reboot`] false; the result says
//!   `already in effect; no reboot`): the host already runs what the file
//!   now says. An unreadable `/proc/cmdline` marks.
//! * Probe: the file's content. Prepare says `kernel_args: will set <tokens>`.
//! * The result carries the inverse: the previous file in `backup`, or
//!   `file_created` when it was absent.
//!
//! `TP_GRUB_ROOT` is the test seam: a prefix for `/etc/default/grub.d` and
//! `/proc/cmdline`, empty in production. With `TP_SANDBOX_REQUIRED=1` the op
//! refuses a root outside `$TP_SANDBOX` before it reads or writes anything
//! (so a test never reaches the real `update-grub`).
//!
//! [`KernelArgsResult::reboot`]: crate::trailer::KernelArgsResult::reboot

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;

use crate::facts::os::Family;
use crate::host::{Host, OpHandle, TraceError};
use crate::key::{Key, Value};
use crate::ops::undo::guard_line;
use crate::sh::quote;
use crate::trace::{Node, OpSpec, Principal};

/// The file the op owns.
pub const FILE: &str = "/etc/default/grub.d/99-telepatch-kernel-args.cfg";

/// One wanted argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arg {
    /// `key=value`.
    Set(String, String),
    /// A bare token.
    Flag(String),
}

impl Arg {
    fn token(&self) -> String {
        match self {
            Arg::Set(k, v) => format!("{k}={v}"),
            Arg::Flag(f) => f.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KernelArgsSpec {
    pub args: Vec<Arg>,
}

fn key_ok(k: &str) -> bool {
    !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn value_ok(v: &str) -> bool {
    !v.is_empty()
        && v.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '.' | ',' | ':' | '/' | '@' | '+' | '%' | '=' | '-')
        })
}

impl KernelArgsSpec {
    /// The wanted tokens, in call order, without repeats.
    pub fn tokens(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for a in &self.args {
            let t = a.token();
            if !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }

    /// The set keys, in call order, without repeats.
    fn keys(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for a in &self.args {
            if let Arg::Set(k, _) = a
                && !out.contains(&k.as_str())
            {
                out.push(k);
            }
        }
        out
    }

    /// The text of [`FILE`].
    pub fn file_body(&self) -> String {
        let mut o = String::from(
            "# Managed by telepatch (kernel_args); a run rewrites it. Sorted last, so it\n\
             # applies after /etc/default/grub and 50-cloudimg-settings.cfg.\n",
        );
        let tokens = self.tokens();
        if tokens.is_empty() {
            return o;
        }
        // The patterns of the tokens to take out: `key=*` for a set key, the
        // word itself for a flag.
        let mut drop: Vec<String> = self.keys().iter().map(|k| format!("{k}=*")).collect();
        for a in &self.args {
            if let Arg::Flag(f) = a
                && !drop.contains(f)
            {
                drop.push(f.clone());
            }
        }
        o.push_str("case $- in *f*) tp_ka_f=1;; *) tp_ka_f=; set -f;; esac\n");
        o.push_str("tp_ka_new=\n");
        o.push_str("for tp_ka_t in $GRUB_CMDLINE_LINUX_DEFAULT; do\n");
        o.push_str("  case $tp_ka_t in\n");
        o.push_str(&format!("    {}) ;;\n", drop.join("|")));
        o.push_str("    *) tp_ka_new=\"${tp_ka_new:+$tp_ka_new }$tp_ka_t\" ;;\n");
        o.push_str("  esac\ndone\n");
        o.push_str(&format!(
            "GRUB_CMDLINE_LINUX_DEFAULT=\"${{tp_ka_new:+$tp_ka_new }}{}\"\n",
            tokens.join(" ")
        ));
        o.push_str("[ -n \"$tp_ka_f\" ] || set +f\n");
        o.push_str("unset tp_ka_f tp_ka_new tp_ka_t\n");
        o
    }

    pub fn default_writes(&self) -> BTreeSet<Key> {
        BTreeSet::from([Key::file(FILE)])
    }

    pub fn default_post(&self) -> BTreeMap<Key, Value> {
        BTreeMap::from([(Key::file(FILE), Value::Exists(true))])
    }

    /// The shell that defines `tp_f`, `tp_c` and `tp_want`.
    fn prelude(&self) -> String {
        format!(
            "tp_r=\"${{TP_GRUB_ROOT-}}\"\ntp_f=\"$tp_r\"{}\ntp_c=\"$tp_r/proc/cmdline\"\ntp_want={}\n",
            quote(FILE),
            quote(&self.file_body())
        )
    }

    /// `tp_eff`: succeeds when `/proc/cmdline` already holds every wanted
    /// token and, for each set key, no other value of it.
    fn eff(&self) -> String {
        let mut o = String::from(
            "tp_eff() (\n  [ -r \"$tp_c\" ] || return 1\n  tp_h=\" \"\n  set -f\n  for tp_x in $(cat -- \"$tp_c\"); do tp_h=\"$tp_h$tp_x \"; done\n",
        );
        let tokens: Vec<String> = self.tokens().iter().map(|t| quote(t)).collect();
        if !tokens.is_empty() {
            o.push_str(&format!(
                "  for tp_x in {}; do case \"$tp_h\" in *\" $tp_x \"*) ;; *) return 1;; esac; done\n",
                tokens.join(" ")
            ));
        }
        let keys = self.keys();
        if !keys.is_empty() {
            o.push_str("  for tp_x in $(cat -- \"$tp_c\"); do\n    case $tp_x in\n");
            for k in keys {
                let ok: Vec<String> = self
                    .args
                    .iter()
                    .filter_map(|a| match a {
                        Arg::Set(kk, v) if kk == k => Some(format!("{kk}={v}")),
                        _ => None,
                    })
                    .collect();
                o.push_str(&format!(
                    "      {}=*) case {} in *\" $tp_x \"*) ;; *) return 1;; esac;;\n",
                    quote(k),
                    quote(&format!(" {} ", ok.join(" ")))
                ));
            }
            o.push_str("    esac\n  done\n");
        }
        o.push_str("  return 0\n)\n");
        o
    }

    pub fn render(&self) -> String {
        let mut o = guard_line();
        o.push_str(&self.prelude());
        o.push_str(&self.eff());
        o.push_str(
            "tp_ka() {
  tp_sbx \"$tp_f\" \"$tp_c\" || return 1
  if [ -f \"$tp_f\" ] && [ \"$(cat -- \"$tp_f\"; echo x)\" = \"${tp_want}x\" ]; then return 0; fi
  if ! command -v update-grub >/dev/null 2>&1; then
    echo \"telepatch: kernel_args: update-grub not found (install grub-common)\" >&2
    return 1
  fi
  tp_was \"$tp_f\"; tp_save \"$tp_f\" || return 1
  [ -e \"$tp_f\" ] || tp_fc=1
  # The previous text, put back if update-grub fails: left in place, the new
  # file reads as settled next run and update-grub never runs again.
  if [ -f \"$tp_f\" ]; then tp_old=\"$(cat -- \"$tp_f\"; echo x)\"; else tp_old=; fi
  (umask 022; mkdir -p -- \"$(dirname -- \"$tp_f\")\") || return 1
  tp_t=$(mktemp \"$tp_f.XXXXXX\") || return 1
  if ! { printf '%s' \"$tp_want\" > \"$tp_t\" && chmod 0644 -- \"$tp_t\" && mv -f -- \"$tp_t\" \"$tp_f\"; }; then
    rm -f -- \"$tp_t\"
    return 1
  fi
  changed=1
  if tp_eff; then tp_rb=false; else tp_rb=true; fi
  update-grub >/dev/null && return 0
  echo \"telepatch: kernel_args: update-grub failed; $tp_f put back\" >&2
  if [ -n \"$tp_old\" ]; then printf '%s' \"${tp_old%x}\" > \"$tp_f\"; else rm -f -- \"$tp_f\"; fi
  changed=0; tp_fc=; tp_rb=false
  return 1
}
tp_ka || rc=1
",
        );
        o
    }

    /// The probe: `set <tokens>` when the file is absent or differs.
    fn probe(&self) -> String {
        format!(
            "{}if tp_sbx \"$tp_f\"; then if [ ! -f \"$tp_f\" ] || [ \"$(cat -- \"$tp_f\"; echo x)\" != \"${{tp_want}}x\" ]; then printf 'set %s\\n' {}; fi; fi\n",
            self.prelude(),
            quote(&self.tokens().join(" "))
        )
    }
}

/// Handle for a `kernel_args` op.
#[derive(Clone)]
pub struct KernelArgsHandle(OpHandle);

impl Deref for KernelArgsHandle {
    type Target = OpHandle;
    fn deref(&self) -> &OpHandle {
        &self.0
    }
}

crate::host::op_builders!(KernelArgsHandle);

impl KernelArgsHandle {
    fn push(&self, a: Arg) -> Self {
        self.0.edit(|op| {
            if let OpSpec::KernelArgs(s) = &mut op.spec {
                s.args.push(a);
            }
        });
        self.clone()
    }

    /// Want the token `key=value`, and no other `key=...` token.
    #[track_caller]
    pub fn set(&self, key: &str, value: &str) -> Self {
        if !key_ok(key) {
            self.0.record_error(TraceError::new(format!(
                "kernel_args().set({key:?}, ..): a key is [A-Za-z0-9_.-]+"
            )));
        } else if !value_ok(value) {
            self.0.record_error(TraceError::new(format!(
                "kernel_args().set({key:?}, {value:?}): a value is non-empty and [A-Za-z0-9_.,:/@+%=-]+ (use .flag(..) for a bare token)"
            )));
        }
        self.push(Arg::Set(key.to_string(), value.to_string()))
    }

    /// Want the bare token `name` (`quiet`, `nomodeset`).
    #[track_caller]
    pub fn flag(&self, name: &str) -> Self {
        if !key_ok(name) {
            self.0.record_error(TraceError::new(format!(
                "kernel_args().flag({name:?}): a flag is [A-Za-z0-9_.-]+"
            )));
        }
        self.push(Arg::Flag(name.to_string()))
    }
}

impl<V> Host<V> {
    /// The kernel command line. Root only; GRUB on the Debian family only.
    #[track_caller]
    pub fn kernel_args(&self) -> KernelArgsHandle {
        let earlier = self
            .snapshot()
            .nodes
            .iter()
            .any(|n| matches!(n, Node::Op(op) if matches!(op.spec, OpSpec::KernelArgs(_))));
        let h = self.op(OpSpec::KernelArgs(KernelArgsSpec::default()));
        h.reads([Key::pkg("grub-common")]);
        h.needs_reboot();
        if self.os.family != Family::Debian {
            let fam = match &self.os.family {
                Family::Debian => "debian",
                Family::RedHat => "redhat",
                Family::Arch => "arch",
                Family::Other(o) => o.as_str(),
            };
            h.record_error(TraceError::new(format!(
                "kernel_args: no bootloader support for {fam} yet"
            )));
        }
        if earlier {
            h.record_error(TraceError::new(
                "kernel_args: one op owns the drop-in file on a host; put every argument on the first kernel_args() op",
            ));
        }
        if let Principal::User(u) = &self.run_as().principal {
            h.record_error(TraceError::new(format!(
                "kernel_args is root only: as_user({u}) cannot write /etc/default/grub.d"
            )));
        }
        KernelArgsHandle(h)
    }
}

/// A prepare probe for the window's `kernel_args` ops.
pub fn probe(specs: &[&KernelArgsSpec]) -> String {
    specs.iter().map(|s| s.probe()).collect()
}

/// The tokens of each `set` line [`probe`] printed.
pub fn findings(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|l| l.strip_prefix("set "))
        .map(str::to_string)
        .collect()
}

/// The prepare line's detail: `will set <tokens>`.
pub fn will_detail(tokens: &str) -> String {
    format!("will set {tokens}")
}
