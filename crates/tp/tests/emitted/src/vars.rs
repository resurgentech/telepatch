//! Role variables, one struct per role that reads any (a role takes its own
//! struct as an argument; the playbook passes `&h.vars.<section>`).
//! Hand-written; `tp import` does not emit it. The fields mirror
//! `inventories/group_vars/all` for the parts the corpus roles use.

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RustBuildVars {
    pub admin_users: Vec<String>,
}

impl Default for RustBuildVars {
    fn default() -> Self {
        RustBuildVars {
            admin_users: vec!["root".to_string()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RustKernelVars {
    pub admin_users: Vec<String>,
}

impl Default for RustKernelVars {
    fn default() -> Self {
        RustKernelVars {
            admin_users: vec!["root".to_string()],
        }
    }
}
