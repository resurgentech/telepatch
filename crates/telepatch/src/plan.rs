//! Plan rendering: the readable form of a trace, used by snapshot tests and
//! later by `tp plan`.

use std::fmt::Write;

use crate::engine::{Member, Split, Window, WindowKind};
use crate::event::Event;
use crate::facts::os::Os;
use crate::key::Key;
use crate::trace::{Node, OpNode, Site, Trace, sh_sites};

fn keys(set: &std::collections::BTreeSet<Key>) -> String {
    let v: Vec<String> = set.iter().map(|k| k.to_string()).collect();
    format!("[{}]", v.join(", "))
}

/// The names of the reboot-marked members of a merged op, when only some
/// of its members are marked (`None` for an unmerged op, or one whose
/// members are all marked or none: the plain `needs_reboot` text).
fn marked_members(members: &[Member]) -> Option<Vec<String>> {
    let marked = members.iter().filter(|m| m.needs_reboot).count();
    if marked == 0 || marked == members.len() {
        return None;
    }
    let names: Vec<String> = members
        .iter()
        .filter(|m| m.needs_reboot)
        .flat_map(|m| m.pkg_names.iter().cloned())
        .collect();
    (!names.is_empty()).then_some(names)
}

fn op_line(out: &mut String, id: usize, op: &OpNode, members: &[Member], os: &Os) {
    let _ = write!(
        out,
        "  #{id} {} as {} reads {} writes {}",
        op.spec.kind(),
        op.run_as,
        keys(&op.reads),
        keys(&op.writes)
    );
    if let Some(g) = &op.guard {
        let _ = write!(out, " when {g}");
    }
    if op.at_end {
        out.push_str(" at_end");
    }
    if op.allow_fail {
        out.push_str(" allow_fail");
    }
    if op.needs_reboot {
        out.push_str(" needs_reboot");
        // A merged op ORs its members' marks, but only the marked members
        // that changed mark the host (T163): name them when not all are.
        if let Some(names) = marked_members(members) {
            let _ = write!(out, " [{}]", names.join(", "));
        }
    }
    if op.retry > 0 {
        let _ = write!(out, " retry {}", op.retry);
    }
    if let Some(d) = op.timeout {
        let _ = write!(out, " timeout {}", crate::trace::fmt_duration(d));
    }
    if !op.post.is_empty() {
        let p: Vec<String> = op.post.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let _ = write!(out, " post [{}]", p.join(", "));
    }
    out.push('\n');
    for a in &op.allowed {
        let _ = writeln!(out, "      {a}");
    }
    // `script` is the redacted form: a secret is `<secret>`, not its value.
    for line in op.spec.script(os).lines() {
        let _ = writeln!(out, "      | {line}");
    }
}

/// The header line that names the shell helpers' version once (T126), for a
/// plan with a capturing op (one whose script starts with the guard line);
/// nothing otherwise. The helper text itself is not in a plan.
fn helpers_line<'a>(out: &mut String, ops: impl IntoIterator<Item = &'a OpNode>, os: &Os) {
    let guard = crate::ops::undo::guard_line();
    if ops
        .into_iter()
        .any(|o| o.spec.script(os).starts_with(&guard))
    {
        let h = crate::ops::undo::helpers_hash();
        let _ = writeln!(out, "shell helpers: undo {}", &h[..8]);
    }
}

/// The warning line for one `sh!` site.
pub fn sh_warning(site: &Site) -> String {
    format!("warning: sh! in a role body at {site}")
}

/// The plan's closing block: a blank line, then one warning per `sh!` site.
/// Empty when there is none.
fn sh_warnings(out: &mut String, sites: &[Site]) {
    if sites.is_empty() {
        return;
    }
    out.push('\n');
    for s in sites {
        let _ = writeln!(out, "{}", sh_warning(s));
    }
}

/// The host's OS as the plan's header names it: `Debian/Ubuntu 24.04`.
fn os_label(os: &Os) -> String {
    format!("{:?}/{:?} {}", os.family, os.distro, os.version)
}

/// Render one host's trace: header, then per role each node in order.
pub fn render_host(name: &str, os: &Os, trace: &Trace) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "host {name} (os: {})", os_label(os));
    let _ = writeln!(out, "blocking reads: {}", trace.blocking_reads());
    helpers_line(
        &mut out,
        trace.nodes.iter().filter_map(|n| match n {
            Node::Op(op) => Some(op),
            _ => None,
        }),
        os,
    );
    let mut stack: Vec<&str> = Vec::new();
    let mut headed = false;
    for (i, node) in trace.nodes.iter().enumerate() {
        if let Node::RoleBegin(n) = node {
            stack.push(n);
            let _ = writeln!(out, "\nrole {}", stack.join(" > "));
            headed = true;
            continue;
        }
        if let Node::RoleEnd(_) = node {
            stack.pop();
            headed = !stack.is_empty();
            continue;
        }
        if !headed {
            out.push_str("\nrole (none)\n");
            headed = true;
        }
        match node {
            Node::Op(op) => op_line(&mut out, i, op, &[], os),
            Node::FactRead { key, value, source } => {
                let _ = writeln!(out, "  #{i} fact {key} = {value} ({source:?})");
            }
            Node::Barrier => {
                let _ = writeln!(out, "  #{i} barrier");
            }
            Node::Reboot { .. } => {
                let _ = writeln!(out, "  #{i} reboot if pending");
            }
            Node::RoleBegin(_) | Node::RoleEnd(_) => unreachable!(),
        }
    }
    sh_warnings(&mut out, &trace.sh_sites());
    out
}

/// The role path (nested names joined with ` > `) each node was traced in;
/// empty for nodes outside any role. Indexed by node.
pub fn node_roles(trace: &Trace) -> Vec<String> {
    let mut stack: Vec<&str> = Vec::new();
    trace
        .nodes
        .iter()
        .map(|n| match n {
            Node::RoleBegin(name) => {
                stack.push(name);
                stack.join(" > ")
            }
            Node::RoleEnd(_) => {
                let r = stack.join(" > ");
                stack.pop();
                r
            }
            _ => stack.join(" > "),
        })
        .collect()
}

fn role_name(r: &str) -> &str {
    if r.is_empty() { "(none)" } else { r }
}

fn window_kind(k: WindowKind) -> &'static str {
    match k {
        WindowKind::NonMutating => "non-mutating",
        WindowKind::ImplicitBarrier => "implicit barrier",
        WindowKind::Final => "final",
        WindowKind::AtEnd => "at end",
    }
}

/// The plan's line for a window's split candidate, printed after the
/// installing op: `  -- split after #3 (pkg curl) when the host has neither
/// curl nor wget: #5 needs a download --`.
fn split_line(s: &Split) -> String {
    format!(
        "  -- split after {} (pkg {}) when the host has neither curl nor wget: {} needs a download --",
        s.installer, s.tool, s.consumer
    )
}

/// Render the windows an executor received for one host: per window, its
/// ops in order under role headings; a merged op lists the member ops and
/// the roles they came from; a split candidate is a line after the op that
/// installs the downloader.
pub fn render_windows(name: &str, os: &Os, blocking_reads: usize, windows: &[Window]) -> String {
    render_windows_with(name, os, blocking_reads, windows, &[])
}

/// [`render_windows`] with the reboot barriers the engine crossed: each is
/// the number of the last window before it (0: before the first), and
/// prints `-- reboot if pending --` after that window.
pub fn render_windows_with(
    name: &str,
    os: &Os,
    blocking_reads: usize,
    windows: &[Window],
    reboots: &[usize],
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "host {name} (os: {})", os_label(os));
    let _ = writeln!(out, "blocking reads: {blocking_reads}");
    helpers_line(
        &mut out,
        windows.iter().flat_map(|w| w.ops.iter().map(|o| &o.node)),
        os,
    );
    let barrier = |out: &mut String, after: usize| {
        for _ in reboots.iter().filter(|n| **n == after) {
            let _ = writeln!(out, "\n-- reboot if pending --");
        }
    };
    barrier(&mut out, 0);
    for w in windows {
        let _ = writeln!(out, "\nwindow {} ({})", w.number, window_kind(w.kind));
        let mut role: Option<&str> = None;
        for (i, op) in w.ops.iter().enumerate() {
            // The role of the member whose position the op takes.
            let r = op
                .members
                .iter()
                .find(|m| m.id == op.id)
                .unwrap_or(&op.members[0])
                .role
                .as_str();
            if role != Some(r) {
                let _ = writeln!(out, "role {}", role_name(r));
                role = Some(r);
            }
            op_line(&mut out, op.id.0, &op.node, &op.members, os);
            if op.members.len() > 1 {
                let from: Vec<String> = op
                    .members
                    .iter()
                    .map(|m| format!("{} {}", role_name(&m.role), m.id))
                    .collect();
                let _ = writeln!(out, "      merged from {}", from.join(", "));
            }
            if let Some(s) = w.split.as_ref().filter(|s| s.at == i) {
                let _ = writeln!(out, "{}", split_line(s));
            }
        }
        barrier(&mut out, w.number);
    }
    sh_warnings(
        &mut out,
        &sh_sites(windows.iter().flat_map(|w| w.ops.iter().map(|o| &o.node))),
    );
    out
}

/// The plan of [`render_windows`] as events, for `plan --json`: one
/// [`Event::PlanOp`] per op in the order the windows send them, then one
/// [`Event::Plan`] with the header's OS and blocking reads and the
/// closing warnings, `local` false. No script is in them, and a secret is
/// `<secret>` as in an `op_start`. A reboot barrier and a split candidate
/// have no object.
pub fn plan_events(name: &str, os: &Os, blocking_reads: usize, windows: &[Window]) -> Vec<Event> {
    let mut evs: Vec<Event> = windows
        .iter()
        .flat_map(|w| {
            w.ops.iter().map(|op| Event::PlanOp {
                host: name.to_string(),
                window: w.number,
                id: op.id.0,
                role: crate::executor::role_label(op),
                desc: crate::executor::describe(&op.node),
            })
        })
        .collect();
    evs.push(Event::Plan {
        exit: 0,
        host: name.to_string(),
        os: os_label(os),
        blocking_reads,
        local: false,
        warnings: sh_sites(windows.iter().flat_map(|w| w.ops.iter().map(|o| &o.node)))
            .iter()
            .map(sh_warning)
            .collect(),
    });
    evs
}
