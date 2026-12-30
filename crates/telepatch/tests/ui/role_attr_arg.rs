#[telepatch::role(name = "other")]
fn tmux(h: &telepatch::Host) {
    h.pkg(["tmux"]);
}
fn main() {}
