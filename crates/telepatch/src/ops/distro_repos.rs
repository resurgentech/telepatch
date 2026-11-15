//! `distro_repos()`: the distro's own apt sources. Root only; Debian and
//! Ubuntu only.
//!
//! * `.source_packages()`: every stanza of the distro's own deb822 file
//!   (`/etc/apt/sources.list.d/ubuntu.sources` on Ubuntu,
//!   `/etc/apt/sources.list.d/debian.sources` on Debian) whose `Types:`
//!   lacks `deb-src` gains it (`Types: deb` becomes `Types: deb deb-src`).
//!   Nothing else in the file changes, byte for byte: comments, field order,
//!   the other stanzas, a CRLF line end, a missing final newline. No other
//!   file is read or changed, so third-party `.sources` files (the `repo`
//!   op's) are never touched: a repository that publishes no sources would
//!   make `apt-get update` fail.
//!
//! The edit is one `sed -E` over the file: a `Types:` line (the field name
//! in any case) with no `deb-src` word gets ` deb-src` in place of its
//! trailing blanks, before a CR. Settled when the rendering is
//! byte-identical (compared by `sha256sum`, as `repo` does).
//!
//! A host without the file fails the op with `telepatch: distro_repos: no
//! <path> (one-line sources.list layout is not supported)`: the legacy
//! `/etc/apt/sources.list` layout is not handled.
//!
//! The file is rewritten through a temp file in its directory with its mode
//! and owner (`--reference`), after the original is backed up with
//! [`crate::ops::undo`]'s `tp_save` (T107, as `repo`): the result is a
//! `repo`-kind trailer whose `backup` is that directory. The op writes
//! `file:<path>`, so the next apt op runs `apt-get update`.
//!
//! The family and the distro are checked at trace time from `h.os`: any
//! other family is a trace error naming the family, and any other Debian
//! family distro (Pop!_OS keeps its sources in `system.sources`, which this
//! step has not seen recorded) a trace error naming the distro.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;

use crate::facts::os::{Distro, Family};
use crate::host::{Host, OpHandle, TraceError};
use crate::key::{Key, Value};
use crate::ops::undo::guard_line;
use crate::sh::quote;
use crate::trace::{OpSpec, Principal};

/// The name of the `Key::Repo` this op writes: it keeps the op in order
/// with the distro `pkg` ops around it, as a `repo` op does.
const KEY_NAME: &str = "distro_repos";

/// The `sed -E` program: a `Types:` line without a `deb-src` word gets one.
const SED: &str = "/^[Tt][Yy][Pp][Ee][Ss]:/{/[[:blank:]:]deb-src([[:blank:]]|\\r?$)/!s/[[:blank:]]*(\\r?)$/ deb-src\\1/}";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DistroReposSpec {
    /// The distro's deb822 file; `None` until `.source_packages()`.
    path: Option<String>,
}

impl DistroReposSpec {
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    pub fn default_writes(&self) -> BTreeSet<Key> {
        match &self.path {
            None => BTreeSet::new(),
            Some(p) => BTreeSet::from([Key::file(p), Key::repo(KEY_NAME)]),
        }
    }

    pub fn default_post(&self) -> BTreeMap<Key, Value> {
        self.default_writes()
            .into_iter()
            .map(|k| (k, Value::Exists(true)))
            .collect()
    }

    pub fn render(&self) -> String {
        let Some(path) = &self.path else {
            return "echo \"telepatch: distro_repos: no operation given (.source_packages())\" >&2\nrc=1\n"
                .to_string();
        };
        let mut o = guard_line();
        o.push_str(&format!("tp_p={}\n", quote(path)));
        o.push_str(&format!(
            "tp_render() {{ sed -E {} -- \"$1\"; }}\n",
            quote(SED)
        ));
        o.push_str(
            "tp_enable() {
  if [ ! -f \"$tp_p\" ]; then
    echo \"telepatch: distro_repos: no $tp_p (one-line sources.list layout is not supported)\" >&2
    return 1
  fi
  [ \"$(tp_render \"$tp_p\" | sha256sum | cut -d' ' -f1)\" != \"$(sha256sum < \"$tp_p\" | cut -d' ' -f1)\" ] || return 0
  tp_was \"$tp_p\"; tp_save \"$tp_p\" || return 1
  tp_t=$(mktemp \"$tp_p.XXXXXX\") || return 1
  if tp_render \"$tp_p\" > \"$tp_t\" && chmod --reference=\"$tp_p\" -- \"$tp_t\" && chown --reference=\"$tp_p\" -- \"$tp_t\" && mv -f -- \"$tp_t\" \"$tp_p\"; then
    changed=1
    return 0
  fi
  rm -f -- \"$tp_t\"
  return 1
}
tp_enable || rc=1
",
        );
        o
    }

    /// The probe lines: `enable <path>` when the file exists and a stanza
    /// lacks `deb-src`. A missing file prints nothing (the op fails when it
    /// runs).
    fn probe(&self) -> String {
        let Some(path) = &self.path else {
            return String::new();
        };
        let p = quote(path);
        format!(
            "tp_render() {{ sed -E {} -- \"$1\"; }}\nif [ -f {p} ] && [ \"$(tp_render {p} | sha256sum | cut -d' ' -f1)\" != \"$(sha256sum < {p} | cut -d' ' -f1)\" ]; then echo \"enable \"{p}; fi\n",
            quote(SED)
        )
    }
}

/// Handle for a `distro_repos` op. Carries the host's family and distro so
/// the wrong host is a trace error.
#[derive(Clone)]
pub struct DistroReposHandle(OpHandle, Family, Distro);

impl Deref for DistroReposHandle {
    type Target = OpHandle;
    fn deref(&self) -> &OpHandle {
        &self.0
    }
}

crate::host::op_builders!(DistroReposHandle);

impl DistroReposHandle {
    #[track_caller]
    fn fail(&self, msg: String) -> Self {
        self.0
            .record_error(TraceError::new(format!("distro_repos(): {msg}")));
        self.clone()
    }

    /// Turn on `deb-src` in the distro's own deb822 file. Debian and Ubuntu
    /// only.
    #[track_caller]
    pub fn source_packages(&self) -> Self {
        if self.1 != Family::Debian {
            return self.fail(format!(
                ".source_packages() needs a Debian-family host (this host is {:?}); pick per h.os",
                self.1
            ));
        }
        let file = match &self.2 {
            Distro::Ubuntu => "ubuntu.sources",
            Distro::Debian => "debian.sources",
            other => {
                return self.fail(format!(
                    ".source_packages() knows the sources file of Debian and Ubuntu only (this host is {other:?})"
                ));
            }
        };
        let path = format!("/etc/apt/sources.list.d/{file}");
        self.0.edit(|op| {
            if let OpSpec::DistroRepos(s) = &mut op.spec {
                s.path = Some(path);
            }
            op.writes = op.spec.default_writes();
            op.post = op.spec.default_post();
        });
        self.clone()
    }
}

impl<V> Host<V> {
    /// The distro's own apt sources. Root only.
    #[track_caller]
    pub fn distro_repos(&self) -> DistroReposHandle {
        let h = self.op(OpSpec::DistroRepos(DistroReposSpec::default()));
        let handle = DistroReposHandle(h, self.os.family.clone(), self.os.distro.clone());
        if let Principal::User(u) = &self.run_as().principal {
            handle.fail(format!(
                "is root only: as_user({u}) cannot write package sources"
            ));
        }
        handle
    }
}

/// A prepare probe for the window's `distro_repos` ops: prints `enable
/// <path>` for each file that exists and has a stanza without `deb-src`.
pub fn probe(specs: &[&DistroReposSpec]) -> String {
    specs.iter().map(|s| s.probe()).collect()
}

/// The paths [`probe`]'s output lists, in order, without repeats.
pub fn findings(output: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in output.lines().filter_map(|l| l.strip_prefix("enable ")) {
        if !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findings_parse_probe_output() {
        assert_eq!(
            findings("enable /a\nnoise\nenable /b\nenable /a\n"),
            ["/a", "/b"]
        );
    }
}
