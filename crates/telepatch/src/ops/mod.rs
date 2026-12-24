//! Primitive op templates: `distro_repos`, `pkg`, `file`, `fetch`, `git`, `group`, `user`, `repo`, `svc`, `timezone`, `kernel_args`, `unit`, `sh`. Each module holds the op's
//! spec (data, so the optimizer can merge it), its builder methods on [`Host`], and the
//! script body it renders. [`crate::trailer`] wraps bodies for execution.
//!
//! [`Host`]: crate::Host

pub(crate) mod content;
pub mod distro_repos;
pub mod fetch;
pub mod file;
pub mod git;
pub mod group;
pub mod kernel_args;
pub mod pkg;
pub mod repo;
pub mod shell;
pub mod svc;
pub mod timezone;
pub mod undo;
pub mod unit;
pub mod user;
pub mod wait;
