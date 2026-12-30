#[telepatch::role]
fn tmux(h: &telepatch::Host) -> bool {
    h.pkg(["tmux"]);
    true
}
fn main() {}
