#[telepatch::playbook]
fn site(h: &telepatch::Host<()>) -> Result<(), String> {
    h.pkg(["tmux"]);
    Ok(())
}
fn main() {}
