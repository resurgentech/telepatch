//! Live: the `os` fact on every upstream image. Each image the bake file
//! names is started on the run's daemon, `os` is read through the engine's
//! Docker transport, and it must equal the engine's own fixture for that
//! distro (`telepatch::facts::os::FIXTURES`). The images come from
//! `../docker_images/docker-bake.hcl`, found from the directory the runner
//! was started in. What each image holds as its os-release is written to
//! `<case dir>/os-release/<distro>`. Needs the network to pull. Run with
//! `just test-live os_`.
//!
//! With `TP_OS_FIXTURES` naming a directory, each image's text is written
//! there too, as `<distro>`, before anything is compared. That is how the
//! engine's fixtures are refreshed: `just os-fixtures` is one start of this
//! case with the variable naming the fixtures in the checkout. The comparison
//! is the same as in any run, against the fixtures compiled into the runner,
//! so a run that changed one fails on that distro until the runner is built
//! again. The case reads the variable and sets nothing.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use telepatch::facts::os::{Os, READ_COMMAND};
use telepatch::trace::Principal;
use telepatch::transport::{Transport, read_os};
use telepatch_harness::{Case, Context};

use super::{Container, block_on, case, fixture};

/// The upstream bake file, from the directory the runner was started in.
const BAKE: &str = "../docker_images/docker-bake.hcl";

/// Names a directory that each image's os-release text is written to as
/// well: the engine's fixtures, when they are refreshed.
const FIXTURES_DIR: &str = "TP_OS_FIXTURES";

/// The directory [`FIXTURES_DIR`] names, taken from `start` when it is
/// relative. None when the variable is unset or empty.
fn fixtures_dir(start: &Path) -> Option<PathBuf> {
    let named = std::env::var_os(FIXTURES_DIR).filter(|v| !v.is_empty())?;
    Some(start.join(named))
}

/// (distro, image) for every distro in the bake file at `bake`. Parsed when
/// the case runs.
fn distros(bake: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(bake).unwrap_or_else(|e| panic!("{}: {e}", bake.display()));
    let mut out = vec![];
    for line in text.lines() {
        let Some((name, rest)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix("{ root = \"") else {
            continue;
        };
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        {
            continue;
        }
        let Some((image, _)) = rest.split_once('"') else {
            continue;
        };
        out.push((name.to_string(), image.to_string()));
    }
    out
}

/// What the container holds as its os-release: the text the engine's own
/// read command prints there.
fn os_release_text(c: &Container) -> Result<String, String> {
    let o = c
        .docker()
        .args(["exec", &c.name, "sh", "-c", READ_COMMAND])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("docker exec: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "reading its os-release: {}: {}",
            o.status,
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Read `os` in `c` through the docker transport.
async fn read_through_docker(c: &Container) -> Result<Os, String> {
    let t = c.transport();
    let mut s = t.open(&c.name, &Principal::Root, 1).await;
    if s.got.is_empty() {
        return Err(format!("no shell: {:?}", s.limit));
    }
    let mut sh = s.got.remove(0);
    let r = read_os(&mut sh).await;
    sh.close().await;
    r
}

fn os_matches_fixture_for_every_upstream_image(cx: &mut Context) {
    let start = std::env::current_dir().expect("the directory the runner was started in");
    // A fixtures directory is one that is there: a path that names none is
    // refused before a container starts, and nothing is made in its place.
    let fixtures = fixtures_dir(&start);
    if let Some(dir) = &fixtures {
        assert!(
            dir.is_dir(),
            "{FIXTURES_DIR} names {}, which is not a directory",
            dir.display()
        );
    }
    let texts = cx.dir().join("os-release");
    std::fs::create_dir_all(&texts).unwrap_or_else(|e| panic!("{}: {e}", texts.display()));
    // A container comes from the case's context, so the images are started
    // one after another, and each one's os-release text is written as it
    // comes up: to the case's directory, and to the fixtures directory when
    // one is named. The reads through the transport then run together.
    let started: Vec<(String, String, Result<Container, String>)> = distros(&start.join(BAKE))
        .into_iter()
        .map(|(distro, image)| {
            let c = Container::try_start(cx, &image)
                .map_err(|e| e.to_string())
                .and_then(|c| {
                    let text = os_release_text(&c)?;
                    for dir in std::iter::once(&texts).chain(&fixtures) {
                        let file = dir.join(&distro);
                        std::fs::write(&file, &text)
                            .map_err(|e| format!("{}: {e}", file.display()))?;
                    }
                    Ok(c)
                });
            (distro, image, c)
        })
        .collect();
    let local = tokio::task::LocalSet::new();
    let bad: Vec<String> = block_on(local.run_until(async {
        let tasks: Vec<_> = started
            .into_iter()
            .map(|(distro, image, c)| {
                tokio::task::spawn_local(async move {
                    let want = fixture(&distro);
                    let got = match &c {
                        Ok(c) => read_through_docker(c).await,
                        Err(e) => Err(e.clone()),
                    };
                    match got {
                        Ok(os) if os == want => None,
                        Ok(os) => Some(format!("{distro} ({image}): got {os:?}, want {want:?}")),
                        Err(e) => Some(format!("{distro} ({image}): {e}")),
                    }
                })
            })
            .collect();
        let mut bad = vec![];
        for t in tasks {
            bad.extend(t.await.unwrap());
        }
        bad
    }));
    assert!(bad.is_empty(), "mismatches:\n{}", bad.join("\n"));
}

/// The case of this file.
pub fn cases() -> Vec<Case> {
    vec![case(
        "os_matches_fixture_for_every_upstream_image",
        os_matches_fixture_for_every_upstream_image,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bake_file_lists_thirteen_distros() {
        // cargo starts a test in its package's directory, two below the
        // root of the repo, where a run of the cases is started
        let found = distros(&Path::new("../..").join(BAKE));
        assert_eq!(found.len(), 13, "{found:?}");
    }
}
