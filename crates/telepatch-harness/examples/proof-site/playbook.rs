//! The playbook of the harness's proofs, `proof`: one role that installs one
//! package with `pkg`. The example site `proof-site` runs it over ssh, and the
//! proof runner (`src/bin/harness-proof.rs`) applies the same code to a
//! container; both include this file. `proof/ansible/site.yml` installs the
//! same package with Ansible. The proofs are for Ubuntu 24.04.

use serde::Deserialize;
use telepatch::{Host, Playbook, PlaybookFuture, TraceError, role};

/// The playbook's name.
pub const NAME: &str = "proof";

/// The one package: GNU hello. It is small, neither an Ubuntu 24.04 cloud
/// image nor the `ubuntu:24.04` image holds it, it has no Recommends, and its
/// one dependency, libc6, is in both, so Ansible and the site leave the same
/// package set.
pub const PACKAGE: &str = "hello";

/// The playbook takes no vars.
#[derive(Deserialize, Default)]
pub struct Vars {}

#[role]
async fn one_package(h: &Host<Vars>) -> Result<(), TraceError> {
    h.pkg([PACKAGE]);
    Ok(())
}

fn entry(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move { one_package(&h).await })
}

/// The playbook, `proof`.
pub fn playbook() -> Playbook<Vars> {
    Playbook::new(NAME, entry)
}
