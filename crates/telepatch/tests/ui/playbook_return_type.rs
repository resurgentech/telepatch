#[telepatch::playbook]
fn site(h: &telepatch::Host<()>) -> bool {
    h.pkg(["tmux"]);
    true
}
fn main() {}
