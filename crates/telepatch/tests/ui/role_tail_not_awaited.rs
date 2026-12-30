#![deny(unused_must_use)]
use telepatch::{Host, role};
#[role]
fn inner(h: &Host) {
    h.pkg(["tmux"]);
}
#[role]
fn outer(h: &Host) {
    inner(h)
}
fn main() {}
