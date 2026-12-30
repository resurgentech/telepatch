#[telepatch::playbook]
fn none() {}
#[telepatch::playbook]
fn two(h: &telepatch::Host<()>, n: u8) {
    let _ = (h, n);
}
fn main() {}
