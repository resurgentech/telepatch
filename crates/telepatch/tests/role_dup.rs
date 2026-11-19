//! Two distinct `#[role]` definitions of one name in a binary are an error
//! at the start of every `cli` command (T177): exit 2, before any host or
//! vars file is read. One definition called twice, or monomorphized for
//! several `V`, is one entry. This binary holds a duplicate on purpose, so
//! it is its own test binary.

use telepatch::cli::run_with_args;
use telepatch::transport::local::LocalTransport;
use telepatch::transport::ssh::SshTransport;
use telepatch::{Host, Playbook, PlaybookFuture, TraceError, role, sh};

mod a {
    use super::*;
    #[role]
    pub async fn dup(h: &Host<()>) -> Result<(), TraceError> {
        sh!(h, "echo a");
        Ok(())
    }
}

mod b {
    use super::*;
    #[role]
    pub async fn dup(h: &Host<()>) -> Result<(), TraceError> {
        sh!(h, "echo b");
        Ok(())
    }
}

mod c {
    use super::*;
    #[role]
    pub async fn trip(h: &Host<()>) -> Result<(), TraceError> {
        sh!(h, "echo c");
        Ok(())
    }
}

mod d {
    use super::*;
    #[role]
    pub async fn trip(h: &Host<()>) -> Result<(), TraceError> {
        sh!(h, "echo d");
        Ok(())
    }
}

mod e {
    use super::*;
    #[role]
    pub async fn trip(h: &Host<()>) -> Result<(), TraceError> {
        sh!(h, "echo e");
        Ok(())
    }
}

#[role]
async fn generic<V>(h: &Host<V>) -> Result<(), TraceError> {
    sh!(h, "echo g");
    Ok(())
}

#[role]
async fn twice(h: &Host<()>) -> Result<(), TraceError> {
    sh!(h, "echo t");
    Ok(())
}

fn pb() -> Playbook<()> {
    fn run(h: Host<()>) -> PlaybookFuture {
        Box::pin(async move {
            a::dup(&h).await?;
            twice(&h).await?;
            twice(&h).await?;
            generic(&h).await?;
            let g: Host<u8> = Host::new(
                "x",
                telepatch::facts::os::Os::parse("ID=debian\nVERSION_ID=12\n").unwrap(),
                std::rc::Rc::new(0u8),
            );
            generic(&g).await
        })
    }
    Playbook::new("p", run)
}

fn go(a: &[&str]) -> (String, i32) {
    let v: Vec<String> = std::iter::once("tp")
        .chain(a.iter().copied())
        .map(String::from)
        .collect();
    run_with_args(&v, &[pb()], LocalTransport::new, SshTransport::new)
}

const FIRST: &str = "role dup is defined twice: ";

#[test]
fn two_definitions_of_one_name_exit_2_naming_both_modules() {
    let (out, code) = go(&["list"]);
    assert_eq!(code, 2, "{out}");
    let m = module_path!();
    assert!(out.contains(&format!("{FIRST}{m}::a, {m}::b\n")), "{out}");
}

#[test]
fn three_definitions_are_listed_sorted_in_one_message() {
    let (out, _) = go(&["list"]);
    let m = module_path!();
    assert!(
        out.contains(&format!(
            "role trip is defined twice: {m}::c, {m}::d, {m}::e\n"
        )),
        "{out}"
    );
}

#[test]
fn the_error_comes_before_any_vars_or_inventory_file_is_read() {
    for a in [
        &["plan", "p", "--vars", "/nonexistent/vars.toml"][..],
        &[
            "run",
            "p",
            "--inventory",
            "/nonexistent/inv",
            "--vars",
            "/nonexistent/v",
        ][..],
        &[
            "run",
            "p",
            "--local",
            "--vars",
            "/nonexistent/v",
            "--only",
            "nosuch",
        ][..],
        &["cache", "usage", "--host", "nosuch.invalid"][..],
    ] {
        let (out, code) = go(a);
        assert_eq!(code, 2, "{a:?}: {out}");
        assert!(out.contains(FIRST), "{a:?}: {out}");
        assert!(!out.contains("nonexistent"), "{a:?}: {out}");
    }
}

#[test]
fn one_definition_called_twice_or_for_two_vars_types_is_one_entry() {
    let n = |name: &str| {
        telepatch::role::ROLES
            .iter()
            .filter(|r| r.name == name)
            .count()
    };
    assert_eq!(n("generic"), 1);
    assert_eq!(n("twice"), 1);
    let (out, _) = go(&["list"]);
    assert!(!out.contains("role generic is defined"), "{out}");
    assert!(!out.contains("role twice is defined"), "{out}");
    let r = telepatch::roles();
    assert_eq!(r.iter().filter(|x| **x == "dup").count(), 1);
    assert_eq!(r.iter().filter(|x| **x == "generic").count(), 1);
}
