//! The os case of the built runner, started against stubs: a stub Docker
//! provider, a stub bake file beside the start directory, and a stub
//! `docker` whose containers hold an os-release text for each image. The
//! engine's shell in such a container is a local bash in which
//! `cat /etc/os-release` prints that text, so the case runs to its end and
//! no daemon is reached. With `TP_OS_FIXTURES` naming a directory the case
//! writes what each image holds there and then compares as always, and
//! `just os-fixtures` is one such start: the first test reads the recipe and
//! starts the runner with its words.

mod support;

use std::path::{Path, PathBuf};

use support::{Ran, calls, docker_provider, recipe, run_env, start, stub};
use telepatch::facts::os::{FIXTURES, READ_COMMAND};

const CASE: &str = "docker_os_matches_fixture_for_every_upstream_image";
const VARIABLE: &str = "TP_OS_FIXTURES";
/// The stub bake file's distros and their images, in its order.
const IMAGES: [(&str, &str); 3] = [
    ("ubuntu2404", "ubuntu:24.04"),
    ("almalinux9", "almalinux:9"),
    ("arch", "archlinux:latest"),
];
/// The relative directory the recipe names.
const FIXTURES_DIR: &str = "crates/telepatch/tests/fixtures/os-release";
/// What the stage's fixtures directory holds before a run: a file no image
/// stands for, and one that is behind its image.
const HAND_KEPT: &str = "ID=pop\nVERSION_ID=\"24.04\"\n";
const BEHIND: &str = "ID=almalinux\nVERSION_ID=\"0.1\"\n";

/// The fixture the engine has compiled in for `distro`.
fn engines(distro: &str) -> &'static str {
    FIXTURES
        .iter()
        .find(|(n, _)| *n == distro)
        .map(|(_, text)| *text)
        .unwrap_or_else(|| panic!("the engine has no fixture {distro}"))
}

/// `text` with another version: what an image that has moved on holds.
fn moved_on(text: &str) -> String {
    let moved: String = text
        .lines()
        .map(|l| {
            if l.starts_with("VERSION_ID=") {
                "VERSION_ID=\"99.1\"\n".to_string()
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    assert_ne!(moved, text);
    moved
}

fn read(file: &Path) -> String {
    std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A start directory with the stubs in it, and beside it the bake file and
/// what each image holds.
struct Stage {
    _tmp: tempfile::TempDir,
    /// Where the runner is started.
    start: PathBuf,
    /// The directory above it.
    top: PathBuf,
}

impl Stage {
    /// Every image holds the engine's own fixture for its distro.
    fn new() -> Stage {
        let (tmp, top) = start();
        let start = top.join("checkout");
        for dir in ["checkout", "docker_images", "images", "containers"] {
            std::fs::create_dir(top.join(dir)).unwrap();
        }
        let mut bake = String::from("variable \"REGISTRY\" { default = \"registry.example\" }\n");
        for (distro, image) in IMAGES {
            bake.push_str(&format!(
                "    {distro:<12} = {{ root = \"{image}\", base = \"b\", family = \"f\", set = \"default\" }}\n"
            ));
        }
        std::fs::write(top.join("docker_images/docker-bake.hcl"), bake).unwrap();
        // sourced by the stub's bash, never run
        std::fs::write(
            top.join("cat.sh"),
            "cat() {\n    if [ \"$1\" = /etc/os-release ]; then command cat \"$STUB_OS_RELEASE\"; else command cat \"$@\"; fi\n}\n",
        )
        .unwrap();
        let stage = Stage {
            _tmp: tmp,
            start,
            top,
        };
        for (distro, image) in IMAGES {
            stage.image_holds(image, engines(distro));
        }
        // `run` notes the image of the container it names. A plain `exec`
        // prints what that image holds, whatever it is asked to run, and
        // `exec -i`, the engine's shell, is a local bash in which
        // `cat /etc/os-release` prints it.
        let body = format!(
            r#"t='{t}'
echo "docker $1" >> '{s}/order'
case "$1" in
run)
    echo "$6" > "$t/containers/$5"
    echo 0123456789ab ;;
exec)
    if [ "$2" = -i ]; then
        STUB_OS_RELEASE="$t/images/$(cat "$t/containers/$3")" BASH_ENV="$t/cat.sh" exec bash
    fi
    cat "$t/images/$(cat "$t/containers/$2")" ;;
esac
exit 0"#,
            t = stage.top.display(),
            s = stage.start.display()
        );
        stub(&stage.start, "docker", &body);
        docker_provider(&stage.start);
        stage
    }

    /// The os-release text the containers of `image` hold from now on.
    fn image_holds(&self, image: &str, text: &str) {
        std::fs::write(self.top.join("images").join(image), text).unwrap();
    }

    /// A fixtures directory at `dir`, a path from the start directory or an
    /// absolute one: it holds [`HAND_KEPT`] as `pop-os` and [`BEHIND`] as
    /// `almalinux9`.
    fn fixtures(&self, dir: &str) -> PathBuf {
        let path = self.start.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("pop-os"), HAND_KEPT).unwrap();
        std::fs::write(path.join("almalinux9"), BEHIND).unwrap();
        path
    }

    /// Starts the runner's os case with `TP_OS_FIXTURES` as `value`, or
    /// without it.
    fn run(&self, name: &str, value: Option<&str>) -> Ran {
        match value {
            Some(v) => run_env(&self.start, &[name], &[(VARIABLE, v)]),
            None => run_env(&self.start, &[name], &[]),
        }
    }
}

/// The case's own copies of a run, `<case dir>/os-release`.
fn own_copies(r: &Ran) -> PathBuf {
    r.dir
        .join("target/harness")
        .join(r.label())
        .join(CASE)
        .join("os-release")
}

/// What `just os-fixtures` starts: the value it gives `TP_OS_FIXTURES` and
/// the runner's one argument.
fn the_recipes_start() -> (String, String) {
    let lines = recipe("os-fixtures");
    let last = lines.last().expect("a recipe with lines");
    let words: Vec<&str> = last.split_whitespace().collect();
    assert_eq!(words.len(), 3, "{last}");
    let value = words[0]
        .strip_prefix("TP_OS_FIXTURES=")
        .unwrap_or_else(|| panic!("{last}"));
    assert_eq!(words[1], "target/debug/live", "{last}");
    (value.to_string(), words[2].to_string())
}

#[test]
fn started_as_the_recipe_starts_it_the_case_writes_what_each_image_holds_into_the_fixtures_and_compares()
 {
    let (value, name) = the_recipes_start();
    assert_eq!(value, FIXTURES_DIR);
    // the recipe's one argument selects the os case and no other
    let selected: Vec<&str> = include_str!("cases.txt")
        .lines()
        .filter(|n| n.contains(&name))
        .collect();
    assert_eq!(selected, [CASE]);

    let s = Stage::new();
    let fixtures = s.fixtures(&value);
    let r = s.run(&name, Some(&value));
    // every image holds what the engine has compiled in, so the comparison
    // that follows the writing passes
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        r.out.lines().last(),
        Some("1 passed, 0 failed"),
        "{}",
        r.out
    );

    // the directory is taken from where the runner was started, and each
    // image's text is in it under its distro: one that was behind is
    // replaced, one that was missing is made
    for (distro, _) in IMAGES {
        assert_eq!(read(&fixtures.join(distro)), engines(distro), "{distro}");
    }
    // a file no image stands for is left alone, and nothing else is made
    assert_eq!(read(&fixtures.join("pop-os")), HAND_KEPT);
    assert_eq!(
        names(&fixtures),
        ["almalinux9", "arch", "pop-os", "ubuntu2404"]
    );
    // the case's own copies are written as always
    let own = own_copies(&r);
    for (distro, _) in IMAGES {
        assert_eq!(read(&own.join(distro)), engines(distro), "{distro}");
    }

    // each image was started through the context, one after another, and
    // its text read with the engine's own read command
    let docker = calls(&s.start.join("docker"));
    for (i, (_, image)) in IMAGES.iter().enumerate() {
        let name = docker[2 * i]
            .strip_prefix("[run][-d][--rm][--name][")
            .and_then(|rest| rest.strip_suffix(&format!("][{image}][sleep][infinity]")))
            .unwrap_or_else(|| panic!("{docker:#?}"));
        assert_eq!(
            docker[2 * i + 1],
            format!("[exec][{name}][sh][-c][{READ_COMMAND}]")
        );
    }
    let order = r.read_lines("order");
    assert_eq!(
        order[..8],
        [
            "check",
            "up",
            "docker run",
            "docker exec",
            "docker run",
            "docker exec",
            "docker run",
            "docker exec"
        ],
        "{order:?}"
    );
    assert_eq!(order.iter().filter(|c| *c == "docker run").count(), 3);
    assert_eq!(order.last().map(String::as_str), Some("down"));
}

#[test]
fn an_image_that_has_moved_on_is_written_to_the_fixtures_and_the_case_fails_on_that_distro() {
    let s = Stage::new();
    // an absolute path is taken as it is
    let fixtures = s.top.join("fixtures");
    s.fixtures(fixtures.to_str().unwrap());
    let moved = moved_on(engines("almalinux9"));
    s.image_holds("almalinux:9", &moved);
    let r = s.run("docker_os_", Some(fixtures.to_str().unwrap()));

    // the new text is in the fixtures directory
    assert_eq!(read(&fixtures.join("almalinux9")), moved);
    assert_eq!(read(&fixtures.join("ubuntu2404")), engines("ubuntu2404"));
    assert_eq!(read(&fixtures.join("arch")), engines("arch"));
    assert_eq!(read(&fixtures.join("pop-os")), HAND_KEPT);
    // and the comparison is the one of every run, against the fixture
    // compiled into the runner: it fails on that distro and no other
    assert_eq!(r.code, 1, "{}", r.out);
    let fail = format!("FAIL {CASE}: panicked: mismatches:");
    assert!(r.out.lines().any(|l| l == fail), "{}", r.out);
    // the line that names a distro is printed by the panic and again as the
    // case's reason
    let mut named: Vec<&str> = r.out.lines().filter(|l| l.contains("): got ")).collect();
    named.dedup();
    assert_eq!(named.len(), 1, "{}", r.out);
    assert!(
        named[0].starts_with("almalinux9 (almalinux:9): got Os {") && named[0].contains("99.1"),
        "{}",
        r.out
    );
    assert_eq!(
        r.out.lines().last(),
        Some("0 passed, 1 failed"),
        "{}",
        r.out
    );
}

#[test]
fn with_the_variable_unset_or_empty_the_case_writes_in_its_own_directory_only() {
    for value in [None, Some("")] {
        let s = Stage::new();
        // a checkout's fixtures, where the recipe would name them
        let fixtures = s.fixtures(FIXTURES_DIR);
        let moved = moved_on(engines("almalinux9"));
        s.image_holds("almalinux:9", &moved);
        let r = s.run("docker_os_", value);
        assert_eq!(r.code, 1, "{value:?}: {}", r.out);
        assert!(
            r.out.contains("\nalmalinux9 (almalinux:9): got Os {"),
            "{value:?}: {}",
            r.out
        );
        // the fixtures are as they were
        assert_eq!(names(&fixtures), ["almalinux9", "pop-os"], "{value:?}");
        assert_eq!(read(&fixtures.join("almalinux9")), BEHIND, "{value:?}");
        assert_eq!(read(&fixtures.join("pop-os")), HAND_KEPT, "{value:?}");
        // what the image holds is in the case's directory
        let own = own_copies(&r);
        assert_eq!(read(&own.join("almalinux9")), moved, "{value:?}");
        assert_eq!(
            names(&own),
            ["almalinux9", "arch", "ubuntu2404"],
            "{value:?}"
        );
        // and nothing else was made in the start directory
        assert_eq!(
            names(&s.start),
            [
                "crates",
                "docker",
                "docker.calls",
                "order",
                "runner.out",
                "target",
                "tests"
            ],
            "{value:?}"
        );
    }
}

#[test]
fn a_fixtures_directory_that_is_not_there_fails_the_case_before_any_container_and_is_not_made() {
    let s = Stage::new();
    let r = s.run("docker_os_", Some("no/such/fixtures"));
    assert_eq!(r.code, 1, "{}", r.out);
    let fail = format!(
        "FAIL {CASE}: panicked: {VARIABLE} names {}, which is not a directory",
        s.start.join("no/such/fixtures").display()
    );
    assert!(r.out.lines().any(|l| l == fail), "{}", r.out);
    assert_eq!(
        r.out.lines().last(),
        Some("0 passed, 1 failed"),
        "{}",
        r.out
    );
    // the provider's daemon was asked for, as for any Docker case, and no
    // docker was started on it
    assert!(calls(&s.start.join("docker")).is_empty(), "{}", r.out);
    assert_eq!(r.read_lines("order"), ["check", "up", "down"]);
    assert!(!s.start.join("no").exists());
}
