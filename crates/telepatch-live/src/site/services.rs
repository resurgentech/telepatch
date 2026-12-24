//! The playbook `services`: service states, units, and a restart and a
//! reload that are guarded, for a machine with a running systemd. No role:
//! the units are the playbook's own, named `tp-probe*`.

use telepatch::{Host, Playbook, PlaybookFuture, TraceError};

use super::vars::{ServicesVars, Vars};

/// The playbook's name.
pub const NAME: &str = "services";

/// The playbook, with its own defaults.
pub fn playbook() -> Playbook<Vars> {
    Playbook::new(NAME, entry).defaults(defaults)
}

/// The playbook's own `Description=` for the probe unit and body for the
/// conf file: the layer above the section's own default and below a vars
/// file. `vars/services.toml` repeats them.
fn defaults() -> Vars {
    Vars {
        services: ServicesVars {
            probe_description: "telepatch services probe".to_string(),
            probe_conf: "probe=1\n".to_string(),
        },
        ..Vars::default()
    }
}

fn entry(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move { services(&h).await })
}

/// * `tp-probe.service` runs `sleep infinity`, with a drop-in. It is
///   enabled and started, and restarts when its unit file changes. It has
///   `ExecReload=/bin/true`, so the guarded reload, when
///   `/etc/tp-probe.conf` changes, has something to run. Its
///   `Description=` comes from `services.probe_description`, and the conf
///   file's body from `services.probe_conf`.
/// * `tp-probe-off.service` exists, with an `[Install]` section, so
///   "disabled" is a state of a real unit. It is disabled and stopped.
/// * `tp-probe-masked.service` has no file: `systemctl mask` links it to
///   `/dev/null`, and refuses when a file of that name is in
///   `/etc/systemd`.
async fn services(h: &Host<Vars>) -> Result<(), TraceError> {
    let desc = &h.vars.services.probe_description;
    let unit = h
        .unit("tp-probe.service")
        .content(format!(
            "[Unit]\nDescription={desc}\n\n[Service]\nExecStart=/bin/sleep infinity\nExecReload=/bin/true\n\n[Install]\nWantedBy=multi-user.target\n"
        ))
        .mode(0o644);
    h.unit("tp-probe.service")
        .drop_in("override", "[Service]\nEnvironment=TP_PROBE=1\n");
    let conf = h
        .file("/etc/tp-probe.conf")
        .content(h.vars.services.probe_conf.as_str());
    h.unit("tp-probe-off.service")
        .content("[Unit]\nDescription=telepatch services probe, off\n\n[Service]\nExecStart=/bin/sleep infinity\n\n[Install]\nWantedBy=multi-user.target\n");
    h.svc("tp-probe.service")
        .enabled()
        .started()
        .restart_on(&unit);
    h.svc("tp-probe.service").reload().when(conf.changed());
    h.svc("tp-probe-off").disabled().stopped();
    h.svc("tp-probe-masked").masked().stopped();
    Ok(())
}
