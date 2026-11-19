//! Two unguarded ops on one subject that set one attribute to different
//! values are a trace error. The subject is a path (`file` and `unit`,
//! drop-ins included), a unit key (`svc`; `docker` and `docker.service` are
//! one) or a package name of one source (`pkg`). Ops that set equal values,
//! or different attributes, are fine: a role called twice with the same
//! vars stays legal, and line edits compose, so they are not checked. A
//! pair where either op carries a guard (`.when(..)`) is not checked.
//!
//! Checked over the whole host trace, all windows. The error sits at the
//! later op and names both call sites and both role chains.

use crate::host::TraceError;
use crate::ops::file::FileKind;
use crate::ops::pkg::{Source, Wanted};
use crate::ops::{content::Content, file::FileSpec};
use crate::trace::{Node, NodeId, OpSpec, Trace};

/// What one op wants of one attribute.
#[derive(Clone, Copy)]
enum Value<'a> {
    Text(&'static str),
    Owned(&'a str),
    Mode(u32),
    Body(&'a Content),
}

impl Value<'_> {
    fn same(&self, o: &Value<'_>) -> bool {
        match (self, o) {
            (Value::Text(a), Value::Text(b)) => a == b,
            (Value::Owned(a), Value::Owned(b)) => a == b,
            (Value::Mode(a), Value::Mode(b)) => a == b,
            (Value::Body(a), Value::Body(b)) => a == b,
            _ => false,
        }
    }

    fn show(&self) -> String {
        match self {
            Value::Text(t) => (*t).to_string(),
            Value::Owned(o) => format!("{o:?}"),
            Value::Mode(m) => format!("{m:04o}"),
            Value::Body(_) => "other content".to_string(),
        }
    }
}

type Wants<'a> = Vec<(&'static str, Value<'a>)>;

fn file_wants(f: &FileSpec) -> Wants<'_> {
    let mut w: Wants<'_> = Vec::new();
    match f.kind {
        FileKind::Absent => w.push(("state", Value::Text("absent"))),
        FileKind::Dir => w.push(("state", Value::Text("a directory"))),
        FileKind::File => {
            if f.content.is_some() || !f.lines.is_empty() || f.src.is_some() || f.local.is_some() {
                w.push(("state", Value::Text("a file")));
            }
        }
    }
    if let Some(c) = &f.content {
        w.push(("content", Value::Body(c)));
    }
    ownership(&mut w, f.mode, f.owner.as_deref());
    w
}

fn ownership<'a>(w: &mut Wants<'a>, mode: Option<u32>, owner: Option<&'a str>) {
    if let Some(m) = mode {
        w.push(("mode", Value::Mode(m)));
    }
    if let Some(o) = owner {
        let (user, group) = o.split_once(':').map_or((o, ""), |(u, g)| (u, g));
        if !user.is_empty() {
            w.push(("owner", Value::Owned(user)));
        }
        if !group.is_empty() {
            w.push(("group", Value::Owned(group)));
        }
    }
}

/// The subject and wants of an op, or `None` when it is not checked.
fn wants_of(spec: &OpSpec) -> Vec<(String, Wants<'_>)> {
    match spec {
        OpSpec::File(f) => vec![(format!("file {}", f.path), file_wants(f))],
        OpSpec::Unit(u) => {
            let mut w: Wants<'_> = Vec::new();
            if u.absent {
                w.push(("state", Value::Text("absent")));
            } else if u.content.is_some() {
                w.push(("state", Value::Text("a file")));
            }
            if let Some(c) = &u.content {
                w.push(("content", Value::Body(c)));
            }
            ownership(&mut w, u.mode, None);
            vec![(format!("file {}", u.path()), w)]
        }
        OpSpec::Svc(s) => {
            let mut w: Wants<'_> = Vec::new();
            for (on, name) in [
                (s.enabled, "enabled"),
                (s.disabled, "disabled"),
                (s.masked, "masked"),
            ] {
                if on {
                    w.push(("boot", Value::Text(name)));
                    break;
                }
            }
            for (on, name) in [(s.started, "started"), (s.stopped, "stopped")] {
                if on {
                    w.push(("run", Value::Text(name)));
                    break;
                }
            }
            vec![(format!("svc {}", s.key_name()), w)]
        }
        OpSpec::Pkg(p) => {
            let src = match &p.source {
                Source::Distro(m) => format!("{m:?}"),
                Source::Pip => "pip".to_string(),
                Source::Cargo { .. } => format!("cargo ({})", p.user),
                Source::Mise => "mise".to_string(),
                // Own checks (rustup) or one installer each: not compared.
                _ => return Vec::new(),
            };
            let state = if matches!(p.wanted, Wanted::Absent) {
                "absent"
            } else {
                "installed"
            };
            p.names
                .iter()
                .map(|n| {
                    (
                        format!("pkg {n} ({src})"),
                        vec![("state", Value::Text(state))],
                    )
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

fn site_of(s: Option<crate::trace::Site>) -> String {
    s.map_or_else(|| "unknown".to_string(), |s| s.to_string())
}

fn role_of(t: &Trace, id: NodeId) -> String {
    let r = t.roles_at(id);
    if r.is_empty() {
        "no role".to_string()
    } else {
        format!("role {}", r.join(" > "))
    }
}

/// The conflicts of one host trace. Each later op is compared, per
/// attribute, with the first unguarded op that set that attribute of the
/// same subject.
pub fn errors(t: &Trace) -> Vec<TraceError> {
    // (subject, attribute) -> first op and its value.
    let mut first: Vec<(String, &'static str, NodeId, Value<'_>)> = Vec::new();
    let mut out = Vec::new();
    for (i, n) in t.nodes.iter().enumerate() {
        let Node::Op(op) = n else { continue };
        if op.guard.is_some() {
            continue;
        }
        for (subject, wants) in wants_of(&op.spec) {
            for (attr, v) in wants {
                let Some((_, _, at, prev)) = first
                    .iter()
                    .find(|(s, a, _, _)| *s == subject && *a == attr)
                else {
                    first.push((subject.clone(), attr, NodeId(i), v));
                    continue;
                };
                if prev.same(&v) {
                    continue;
                }
                let Some(Node::Op(p)) = t.nodes.get(at.0) else {
                    continue;
                };
                let mut e = TraceError::new(format!(
                    "{subject}: conflicting {attr}: {} at {} ({}) and {} at {} ({})",
                    prev.show(),
                    site_of(p.site),
                    role_of(t, *at),
                    v.show(),
                    site_of(op.site),
                    role_of(t, NodeId(i)),
                ));
                e.site = None;
                out.push(t.locate(NodeId(i), e));
            }
        }
    }
    out
}
