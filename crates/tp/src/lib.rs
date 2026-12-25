//! telepatch tooling as a library, so the Ansible loader can be reused by
//! `tp classify` and `tp import`.

pub mod ansible;
pub mod capture;
pub mod check_understanding;
pub mod classify;
pub mod compare;
pub mod import;
pub mod matching;
pub mod site;
