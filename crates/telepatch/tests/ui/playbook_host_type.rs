#[telepatch::playbook]
fn owned(h: telepatch::Host<()>) {
    h.pkg(["tmux"]);
}
#[telepatch::playbook]
fn no_vars(h: &telepatch::Host) {
    h.pkg(["tmux"]);
}
fn main() {}
