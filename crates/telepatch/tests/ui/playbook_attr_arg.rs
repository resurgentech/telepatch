#[telepatch::playbook(name = "other")]
fn site(h: &telepatch::Host<()>) {
    h.pkg(["tmux"]);
}
fn main() {}
