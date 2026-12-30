//! The playbook runner library: `cli::run_with_args` and `testing::plan_for`.

use std::path::PathBuf;

use serde::Deserialize;
use telepatch::cli::run_with_args;
use telepatch::transport::local::LocalTransport;
use telepatch::transport::ssh::SshTransport;
use telepatch::{Host, Playbook, PlaybookFuture, TraceError, role, sh};

#[derive(Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
struct Vars {
    dir: PathBuf,
    greeting: String,
}

#[role]
async fn greet(h: &Host<Vars>) -> Result<(), TraceError> {
    let f = h.vars.dir.join("greeting").to_str().unwrap().to_string();
    h.file(&f).content(format!("{}\n", h.vars.greeting));
    sh!(h, "echo hi");
    if h.in_group("web") {
        let w = h.vars.dir.join("web").to_str().unwrap().to_string();
        h.file(&w).content("in web\n");
    }
    Ok(())
}

fn entry(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move { greet(&h).await })
}

fn pbs() -> Vec<Playbook<Vars>> {
    vec![Playbook::new("greet", entry)]
}

fn args(a: &[&str]) -> Vec<String> {
    std::iter::once("pb")
        .chain(a.iter().copied())
        .map(String::from)
        .collect()
}

fn go(a: &[&str]) -> (String, i32) {
    let sb = telepatch::testing::sandbox();
    run_with_args(
        &args(a),
        &pbs(),
        || LocalTransport::new().uid(0).sandboxed(&sb),
        SshTransport::new,
    )
}

fn vars_file(d: &std::path::Path, body: &str) -> String {
    let p = d.join("vars.toml");
    std::fs::write(&p, body).unwrap();
    p.to_str().unwrap().to_string()
}

#[test]
fn list_prints_names() {
    let (out, code) = go(&["list"]);
    assert_eq!((out.as_str(), code), ("greet\n", 0));
}

/// `plan --shell` prints the working view: the windows, the op ids, the
/// keys and the shell.
#[test]
fn plan_distro_snapshot() {
    let d = tempfile::tempdir().unwrap();
    let v = vars_file(d.path(), "dir = \"/srv\"\ngreeting = \"hello\"\n");
    let (out, code) = go(&[
        "plan",
        "greet",
        "--distro",
        "ubuntu2404",
        "--vars",
        &v,
        "--shell",
    ]);
    assert_eq!(code, 0, "{out}");
    insta::assert_snapshot!("cli_plan_ubuntu2404", out);
}

/// Without `--shell` the command prints the plan's sentences: the text
/// `testing::plan_sentences` renders for the same playbook, vars and distro.
#[test]
fn plan_prints_the_sentences_and_no_window_op_id_or_script() {
    let d = tempfile::tempdir().unwrap();
    let v = vars_file(d.path(), "dir = \"/srv\"\ngreeting = \"hello\"\n");
    let (out, code) = go(&["plan", "greet", "--distro", "ubuntu2404", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    let host = telepatch::testing::FixtureHost::new(
        "ubuntu2404",
        telepatch::facts::os::Os::fixture("ubuntu2404").unwrap(),
        std::rc::Rc::new(Vars {
            dir: "/srv".into(),
            greeting: "hello".into(),
        }),
    );
    assert_eq!(out, telepatch::testing::plan_sentences(&pbs()[0], &host));
    assert!(out.starts_with("ubuntu 24.04\n"), "{out}");
    assert!(
        out.ends_with("\n1 file, 1 command. No host contacted.\n"),
        "{out}"
    );
    assert!(!out.contains("note:"), "{out}");
    for l in out.lines() {
        assert!(!l.starts_with("window "), "a window: {l:?}\n{out}");
        assert!(!l.starts_with("  #"), "an op id: {l:?}\n{out}");
        assert!(!l.starts_with("      | "), "a line of script: {l:?}\n{out}");
    }
    insta::assert_snapshot!("cli_plan_ubuntu2404_sentences", out);
}

/// `plan --help` says what the command prints, what `--shell` prints
/// instead and what `--json` does.
#[test]
fn plan_help_says_what_each_face_prints() {
    let (out, code) = go(&["plan", "--help"]);
    assert_eq!(code, 0, "{out}");
    // The help is wrapped: read it as one line.
    let help = out.split_whitespace().collect::<Vec<_>>().join(" ");
    for want in [
        "one line for each op",
        "No host is contacted",
        "--shell",
        "the windows, each op with its id",
        "the shell that would be sent",
        "--json",
        "one JSON object per op",
        "--distro",
        "--vars",
    ] {
        assert!(help.contains(want), "the help lacks {want:?}:\n{out}");
    }
}

/// `--shell` with `--json` is a usage error: the JSON holds no script.
#[test]
fn plan_shell_with_json_is_a_usage_error() {
    for flags in [["--shell", "--json"], ["--json", "--shell"]] {
        let mut a = vec!["plan", "greet", "--distro", "ubuntu2404"];
        a.extend(flags);
        let (out, code) = go(&a);
        assert_eq!(code, 2, "{out}");
        assert_eq!(out.lines().count(), 1, "{out}");
        let v: serde_json::Value = serde_json::from_str(out.trim_end())
            .unwrap_or_else(|e| panic!("not one JSON object: {e}\n{out}"));
        assert_eq!(v["ev"], "error", "{out}");
        assert_eq!(v["exit"], 2, "{out}");
        let message = v["message"].as_str().unwrap();
        assert!(
            message.contains("--shell") && message.contains("--json"),
            "{out}"
        );
    }
}

#[test]
fn plan_for_matches_cli_and_is_deterministic() {
    let vars = Vars {
        dir: "/srv".into(),
        greeting: "hello".into(),
    };
    let a = telepatch::testing::plan_for("fedora44", &pbs()[0], vars.clone());
    let b = telepatch::testing::plan_for("fedora44", &pbs()[0], vars);
    assert_eq!(a, b);
    assert!(a.starts_with("host fedora44 (os: RedHat/Fedora 44)"), "{a}");
}

#[test]
fn plan_for_knows_all_downstream_distros() {
    for d in [
        "debian12",
        "debian13",
        "ubuntu2404",
        "ubuntu2604",
        "fedora43",
        "fedora44",
        "rockylinux9",
        "rockylinux10",
        "almalinux9",
        "almalinux10",
        "amazonlinux2023",
        "arch",
        "omarchy",
        "pop-os",
        "omarchy-host",
    ] {
        let s = telepatch::testing::plan_for(d, &pbs()[0], Vars::default());
        assert!(s.starts_with(&format!("host {d} ")), "{d}: {s}");
    }
}

#[test]
fn unknown_distro_lists_fixtures() {
    let (out, code) = go(&["plan", "greet", "--distro", "nope"]);
    assert_eq!(code, 2);
    assert!(
        out.contains("unknown distro `nope`") && out.contains("ubuntu2404"),
        "{out}"
    );
}

#[test]
fn unknown_playbook_lists_names() {
    let (out, code) = go(&["plan", "nope", "--distro", "arch"]);
    assert_eq!(code, 2);
    assert_eq!(out, "unknown playbook `nope`; available: greet\n");
}

#[test]
fn bad_toml_is_a_clear_error() {
    let d = tempfile::tempdir().unwrap();
    let v = vars_file(d.path(), "dir = \n");
    let (out, code) = go(&["plan", "greet", "--distro", "arch", "--vars", &v]);
    assert_eq!(code, 2);
    assert!(
        out.starts_with(&format!("cannot parse vars file {v}:")),
        "{out}"
    );
    let v = vars_file(d.path(), "dir = \"/x\"\ngreeting = \"a\"\nbogus = 1\n");
    let (out, code) = go(&["plan", "greet", "--distro", "arch", "--vars", &v]);
    assert_eq!(code, 2);
    assert!(out.contains("bogus"), "{out}");
    let (out, code) = go(&[
        "plan",
        "greet",
        "--distro",
        "arch",
        "--vars",
        "/no/such.toml",
    ]);
    assert_eq!(code, 2);
    assert!(
        out.starts_with("cannot read vars file /no/such.toml"),
        "{out}"
    );
}

#[test]
fn plan_without_distro_reads_local_os() {
    let d = tempfile::tempdir().unwrap();
    let v = vars_file(d.path(), "dir = \"/srv\"\ngreeting = \"hello\"\n");
    // The plan's sentences: the system line is this machine's and says so,
    // and no `note:` line is printed.
    let (out, code) = go(&["plan", "greet", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    let os_release = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .unwrap();
    let os = telepatch::facts::os::Os::parse(&os_release).unwrap();
    assert_eq!(
        out.lines().next().unwrap(),
        format!("{} (this machine)", telepatch::plan::system_line(&os)),
        "{out}"
    );
    assert!(!out.contains("note:"), "{out}");
    assert!(
        out.ends_with("\n1 file, 1 command. No host contacted.\n"),
        "{out}"
    );
    // With a distro named, the line is the distro's alone.
    let (named, code) = go(&["plan", "greet", "--vars", &v, "--distro", "ubuntu2404"]);
    assert_eq!(code, 0, "{named}");
    assert_eq!(named.lines().next().unwrap(), "ubuntu 24.04", "{named}");
    // The working view keeps its note.
    let (out, code) = go(&["plan", "greet", "--vars", &v, "--shell"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.starts_with("note: local plan; facts assumed absent (no probes)\nhost local "),
        "{out}"
    );
}

#[test]
fn clap_error_is_exit_2() {
    let (out, code) = go(&["frobnicate"]);
    assert_eq!(code, 2);
    assert!(out.contains("frobnicate"), "{out}");
}

#[test]
fn run_local_twice() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("out");
    std::fs::create_dir(&dir).unwrap();
    let v = vars_file(
        d.path(),
        &format!("dir = {:?}\ngreeting = \"hello\"\n", dir.to_str().unwrap()),
    );
    let log = d.path().join("log.jsonl");
    let (out, code) = go(&[
        "run",
        "greet",
        "--local",
        "--vars",
        &v,
        "--log",
        log.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("HOST") && out.contains("changed"), "{out}");
    assert_eq!(
        std::fs::read_to_string(dir.join("greeting")).unwrap(),
        "hello\n"
    );
    assert!(std::fs::metadata(&log).unwrap().len() > 0);
    let (out, code) = go(&["run", "greet", "--local", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn run_requires_local() {
    let (out, code) = go(&["run", "greet"]);
    assert_eq!(code, 2);
    assert!(out.contains("--local"), "{out}");
}

// ---- run --host over a stub ssh ----

/// Write an executable via a child `sh` (no write fd in this process, so
/// no ETXTBSY from a sibling thread's fork).
fn write_exe(p: &std::path::Path, body: &str) {
    use std::io::Write;
    let mut c = std::process::Command::new("sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod 755 \"$1\"")
        .arg("sh")
        .arg(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin
        .take()
        .unwrap()
        .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
        .unwrap();
    assert!(c.wait().unwrap().success());
}

/// The stub from `tests/executor_ssh.rs`, minus the channel capture, plus
/// one line per invocation in `argv` (its whole command line).
const SSH: &str = r#"
d="$TP_STUB_DIR"
printf '%s\n' "$*" >> "$d/argv"
master=; cp=; ctl=
while [ $# -gt 0 ]; do
  case "$1" in
    -T) shift ;;
    -N) master=1; shift ;;
    -i) shift 2 ;;
    -O) ctl="$2"; shift 2 ;;
    -o) case "$2" in ControlPath=*) [ -n "$cp" ] || cp="${2#ControlPath=}" ;; esac; shift 2 ;;
    -*) echo "stub ssh: unknown flag $1" >&2; exit 2 ;;
    *) break ;;
  esac
done
shift
if [ -n "$ctl" ]; then
  [ "$ctl" = exit ] || exit 2
  [ -e "$cp.pid" ] && kill $(cat "$cp.pid") 2>/dev/null
  rm -f "$cp" "$cp.pid"
  exit 0
fi
if [ -n "$master" ]; then
  echo $$ > "$cp.pid"
  : > "$cp"
  exec sleep 100000
fi
[ -e "$cp" ] || { echo "stub ssh: no master at $cp" >&2; exit 255; }
exec bash -c "exec $*"
"#;

/// A fake `id` that reports uid 0, so the channel needs no sudo.
const ID: &str = r#"
if [ "$1" = -u ]; then echo 0; exit 0; fi
exec /usr/bin/id "$@"
"#;

struct Stub {
    dir: tempfile::TempDir,
}

impl Stub {
    fn new() -> Stub {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        write_exe(&dir.path().join("ssh"), SSH);
        write_exe(&bin.join("id"), ID);
        Stub { dir }
    }

    fn transport(&self) -> SshTransport {
        let path = format!(
            "{}:{}",
            self.dir.path().join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        SshTransport::new()
            .ssh(&self.dir.path().join("ssh").display().to_string())
            .env("TP_STUB_DIR", &self.dir.path().display().to_string())
            .env("PATH", &path)
    }

    fn argv(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("argv"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }
}

fn go_ssh(stub: &Stub, a: &[&str]) -> (String, i32) {
    let sb = telepatch::testing::sandbox();
    run_with_args(
        &args(a),
        &pbs(),
        || LocalTransport::new().uid(0).sandboxed(&sb),
        || stub.transport().sandboxed(&sb),
    )
}

fn host_vars(d: &std::path::Path) -> String {
    let dir = d.join("out");
    std::fs::create_dir_all(&dir).unwrap();
    vars_file(
        d,
        &format!("dir = {:?}\ngreeting = \"hello\"\n", dir.to_str().unwrap()),
    )
}

#[test]
fn run_needs_exactly_one_target() {
    let (out, code) = go(&["run", "greet"]);
    assert_eq!(code, 2);
    assert!(out.contains("--local") && out.contains("--host"), "{out}");
    let (out, code) = go(&["run", "greet", "--local", "--host", "a@b"]);
    assert_eq!(code, 2);
    assert!(out.contains("cannot be used with"), "{out}");
}

#[test]
fn ssh_flags_need_host_and_option_needs_equals() {
    let (out, code) = go(&["run", "greet", "--local", "--ssh-key", "/k"]);
    assert_eq!(code, 2);
    assert!(out.contains("--local"), "{out}");
    let (out, code) = go(&["run", "greet", "--local", "--ssh-option", "A=b"]);
    assert_eq!(code, 2);
    assert!(out.contains("--local"), "{out}");
    let (out, code) = go(&["run", "greet", "--host", "a@b", "--ssh-option", "nope"]);
    assert_eq!(code, 2);
    assert!(out.contains("K=V"), "{out}");
}

#[test]
fn run_two_hosts_over_ssh() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let stub = Stub::new();
    let (out, code) = go_ssh(
        &stub,
        &[
            "run", "greet", "--host", "bot@one", "--host", "bot@two", "--vars", &v,
        ],
    );
    assert_eq!(code, 0, "{out}");
    let rows: Vec<&str> = out
        .lines()
        .filter(|l| {
            ["bot@one", "bot@two"]
                .iter()
                .any(|h| l.split_whitespace().take(2).eq([*h, "changed"]))
        })
        .collect();
    assert_eq!(rows.len(), 2, "{out}");
    assert!(out.contains("HOST"), "{out}");
    assert_eq!(
        std::fs::read_to_string(d.path().join("out/greeting")).unwrap(),
        "hello\n"
    );
    let argv = stub.argv();
    for h in ["bot@one", "bot@two"] {
        assert!(
            argv.iter().any(|l| l.split(' ').any(|w| w == h)),
            "{h}: {argv:?}"
        );
    }
}

#[test]
fn ssh_key_and_options_reach_every_host() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let stub = Stub::new();
    let (out, code) = go_ssh(
        &stub,
        &[
            "run",
            "greet",
            "--host",
            "bot@one",
            "--host",
            "bot@two",
            "--ssh-key",
            "/keys/id_x",
            "--ssh-option",
            "Port=2222",
            "--ssh-option",
            "ConnectTimeout=7",
            "--vars",
            &v,
        ],
    );
    assert_eq!(code, 0, "{out}");
    let argv = stub.argv();
    for h in ["bot@one", "bot@two"] {
        let lines: Vec<&String> = argv
            .iter()
            .filter(|l| l.split(' ').any(|w| w == h))
            .collect();
        assert!(!lines.is_empty(), "{h}: {argv:?}");
        for l in lines {
            for want in [
                "-i /keys/id_x",
                "-o IdentitiesOnly=yes",
                "-o Port=2222",
                "-o ConnectTimeout=7",
            ] {
                assert!(l.contains(want), "{h}: `{want}` not in `{l}`");
            }
        }
    }
}

// ---- vars per role (four layers) through `--vars` ----

mod sectioned {
    use super::*;
    use telepatch::cli::run_with_args;

    #[derive(Deserialize, serde::Serialize, Clone)]
    #[serde(deny_unknown_fields, default)]
    struct Hello {
        greeting: String,
        who: Vec<String>,
    }
    impl Default for Hello {
        fn default() -> Self {
            Hello {
                greeting: "hi".into(),
                who: vec!["root".into()],
            }
        }
    }

    #[derive(Deserialize, serde::Serialize, Default, Clone)]
    #[serde(deny_unknown_fields, default)]
    struct Vars {
        hello: Hello,
    }

    #[role]
    async fn hello(h: &Host<Vars>) -> Result<(), TraceError> {
        h.file("/tmp/g").content(format!(
            "{} {}\n",
            h.vars.hello.greeting,
            h.vars.hello.who.join(",")
        ));
        Ok(())
    }

    fn entry(h: Host<Vars>) -> PlaybookFuture {
        Box::pin(async move { hello(&h).await })
    }

    /// Defaults for the playbook `hello`: `who = ["x"]`, greeting "def".
    fn def_x() -> Vars {
        Vars {
            hello: Hello {
                greeting: "def".into(),
                who: vec!["x".into()],
            },
        }
    }

    /// Defaults for `hello2`: `who = ["y"]`, the role's own greeting.
    fn def_y() -> Vars {
        Vars {
            hello: Hello {
                who: vec!["y".into()],
                ..Hello::default()
            },
        }
    }

    fn go_with(pbs: &[Playbook<Vars>], a: &[&str]) -> (String, i32) {
        let sb = telepatch::testing::sandbox();
        run_with_args(
            &args(a),
            pbs,
            || LocalTransport::new().uid(0).sandboxed(&sb),
            SshTransport::new,
        )
    }

    fn go(defaults: Option<fn() -> Vars>, a: &[&str]) -> (String, i32) {
        let pb = Playbook::new("hello", entry);
        let pb = match defaults {
            Some(f) => pb.defaults(f),
            None => pb,
        };
        go_with(&[pb], a)
    }

    #[test]
    fn layers_reach_the_plan() {
        let d = tempfile::tempdir().unwrap();
        let v = vars_file(d.path(), "who = [\"a\"]\n[hello]\ngreeting = \"yo\"\n");
        let (out, code) = go(
            Some(def_x),
            &["plan", "hello", "--distro", "arch", "--vars", &v, "--shell"],
        );
        assert_eq!(code, 0, "{out}");
        // the plan's script carries the file body base64: "yo a\n"
        assert!(out.contains("eW8gYQo="), "{out}");
        // no file: the playbook defaults, then the role's own
        let (out, code) = go(
            Some(def_x),
            &["plan", "hello", "--distro", "arch", "--shell"],
        );
        assert_eq!(code, 0, "{out}");
        // "def x\n": the playbook's greeting and who
        assert!(out.contains("ZGVmIHgK"), "{out}");
    }

    #[test]
    fn errors_name_file_and_line_and_exit_2() {
        let d = tempfile::tempdir().unwrap();
        for (body, line, what) in [
            ("\n\nnope = 1\n", 3, "nope"),
            ("[hello]\nwho = [\"a\"]\nnope = 1\n", 3, "nope"),
            ("\n[hello]\ngreeting = 5\n", 3, "invalid type"),
        ] {
            let v = vars_file(d.path(), body);
            let (out, code) = go(None, &["plan", "hello", "--distro", "arch", "--vars", &v]);
            assert_eq!(code, 2, "{out}");
            assert!(
                out.starts_with(&format!("{v}:{line}:")) && out.contains(what),
                "{out}"
            );
            let (out, code) = go(None, &["run", "hello", "--local", "--vars", &v]);
            assert_eq!(code, 2, "{out}");
            assert!(out.starts_with(&format!("{v}:{line}:")), "{out}");
        }
    }

    #[test]
    fn two_playbooks_in_one_binary_plan_with_their_own_defaults() {
        let pbs = [
            Playbook::new("hello", entry).defaults(def_x),
            Playbook::new("hello2", entry).defaults(def_y),
        ];
        let plan = |name: &str| go_with(&pbs, &["plan", name, "--distro", "arch", "--shell"]);
        let (a, ca) = plan("hello");
        let (b, cb) = plan("hello2");
        assert_eq!((ca, cb), (0, 0), "{a}{b}");
        assert!(a.contains("ZGVmIHgK"), "{a}"); // "def x\n"
        assert!(b.contains("aGkgeQo="), "{b}"); // "hi y\n"
    }

    /// A default that will not serialize (a `None` inside an array) fails at
    /// load, naming the playbook, for `plan` and `run` alike.
    #[test]
    fn an_unserializable_default_fails_at_load_naming_the_playbook() {
        #[derive(Deserialize, serde::Serialize, Default, Clone)]
        #[serde(default)]
        struct Bad {
            xs: Vec<Option<u32>>,
        }
        fn bad() -> Bad {
            Bad { xs: vec![None] }
        }
        fn e(_h: Host<Bad>) -> PlaybookFuture {
            Box::pin(async { Ok(()) })
        }
        let pbs = [Playbook::new("bad", e).defaults(bad)];
        for a in [
            &["plan", "bad", "--distro", "arch"][..],
            &["run", "bad", "--local"][..],
        ] {
            let sb = telepatch::testing::sandbox();
            let (out, code) = run_with_args(
                &args(a),
                &pbs,
                || LocalTransport::new().uid(0).sandboxed(&sb),
                SshTransport::new,
            );
            assert_eq!(code, 2, "{out}");
            assert!(out.starts_with("playbook bad defaults: "), "{out}");
        }
    }
}

/// No snapshot body carries a `<hex>-<pid>` run id (`<nanos hex>-<pid>`):
/// a per-process value in a plan fails the second process, and this finds
/// it in every snapshot, not only the ones that run twice.
#[test]
fn no_snapshot_carries_a_run_id() {
    fn walk(d: &std::path::Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "snap") {
                out.push(p);
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut snaps = Vec::new();
    walk(&root.join("snapshots"), &mut snaps);
    walk(&root.join("adversarial/snapshots"), &mut snaps);
    assert!(snaps.len() > 50, "found only {} snapshots", snaps.len());
    // 11+ hex digits, a dash, a pid, bounded by non-word characters.
    let is_hex = |c: char| c.is_ascii_hexdigit();
    let mut hits = Vec::new();
    for p in &snaps {
        let text = std::fs::read_to_string(p).unwrap();
        // The body is after the second `---` of the header.
        let body = text.splitn(3, "---").nth(2).unwrap_or(&text);
        for tok in body.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
            if let Some((h, pid)) = tok.split_once('-')
                && h.len() >= 11
                && h.chars().all(is_hex)
                && !pid.is_empty()
                && pid.chars().all(|c| c.is_ascii_digit())
            {
                hits.push(format!("{}: {tok}", p.display()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "run ids in snapshots:\n{}",
        hits.join("\n")
    );
}

// ---- run --check ----

/// The stream of a check, which `--shell` prints: the `[prepare]` and
/// `[coverage]` lines of each host.
#[test]
fn check_applies_nothing_on_any_host_and_exits_2() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let stub = Stub::new();
    let (out, code) = go_ssh(
        &stub,
        &[
            "run", "greet", "--host", "bot@one", "--host", "bot@two", "--vars", &v, "--check",
            "--diff", "--shell",
        ],
    );
    assert_eq!(code, 2, "{out}");
    for h in ["bot@one", "bot@two"] {
        assert!(
            out.contains(&format!("== {h} [prepare] file "))
                && out.contains("greeting: will create"),
            "{h}: {out}"
        );
        assert!(
            out.contains(&format!(
                "== {h} [coverage] greet: 2 ops, 1 reversible, 1 sh without undo =="
            )),
            "{h}: {out}"
        );
    }
    assert!(!d.path().join("out/greeting").exists(), "{out}");
    // The sh! is the one `greet` op prepare cannot make "no change".
    assert!(out.contains("sh echo hi: will run"), "{out}");
}

#[test]
fn diff_alone_is_a_usage_error_and_check_takes_no_target_changes() {
    let (out, code) = go(&["run", "greet", "--local", "--diff"]);
    assert_eq!(code, 2);
    assert!(out.contains("--check"), "{out}");
    let (out, code) = go(&["run", "greet", "--check"]);
    assert_eq!(code, 2);
    assert!(out.contains("--local") && out.contains("--host"), "{out}");
}

// ---- run --inventory / --limit ----

fn inventory_file(d: &std::path::Path, body: &str) -> String {
    let p = d.join("inventory.toml");
    std::fs::write(&p, body).unwrap();
    p.to_str().unwrap().to_string()
}

/// Two hosts, `bot@one` in group `web` (and so in group `all` by the
/// host's own `groups`), each with its own output directory.
fn two_host_inventory(d: &std::path::Path) -> String {
    let (one, two) = (d.join("one"), d.join("two"));
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    inventory_file(
        d,
        &format!(
            "[groups.web]\nhosts = [\"bot@one\"]\nvars = {{ greeting = \"from web\" }}\n\
             [groups.db]\nhosts = [\"bot@two\"]\n\
             [hosts.\"bot@one\"]\nvars = {{ dir = {one:?} }}\n\
             [hosts.\"bot@two\"]\nvars = {{ dir = {two:?} }}\n",
            one = one.to_str().unwrap(),
            two = two.to_str().unwrap(),
        ),
    )
}

fn read(d: &std::path::Path, rel: &str) -> Option<String> {
    std::fs::read_to_string(d.join(rel)).ok()
}

#[test]
fn run_inventory_gives_each_host_its_vars_and_groups() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    // the vars file is the lowest layer: greeting for hosts the group does not set.
    let v = vars_file(d.path(), "greeting = \"base\"\ndir = \"/unused\"\n");
    let stub = Stub::new();
    let (out, code) = go_ssh(&stub, &["run", "greet", "--inventory", &inv, "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        read(d.path(), "one/greeting").as_deref(),
        Some("from web\n")
    );
    assert_eq!(read(d.path(), "two/greeting").as_deref(), Some("base\n"));
    // in_group: only the host in `web` got the file
    assert_eq!(read(d.path(), "one/web").as_deref(), Some("in web\n"));
    assert_eq!(read(d.path(), "two/web"), None);
    // the inventory's host name is the ssh destination and the report name
    for h in ["bot@one", "bot@two"] {
        assert!(
            out.lines().any(|l| l.split_whitespace().next() == Some(h)),
            "{h}: {out}"
        );
        assert!(
            stub.argv().iter().any(|l| l.split(' ').any(|w| w == h)),
            "{h}"
        );
    }
}

#[test]
fn limit_takes_a_group_a_host_or_a_list() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    let v = vars_file(d.path(), "greeting = \"base\"\ndir = \"/unused\"\n");
    for (limit, one, two) in [
        ("web", true, false),
        ("db", false, true),
        ("bot@two", false, true),
        ("web,bot@two", true, true),
    ] {
        let out_dirs = ["one/greeting", "two/greeting"];
        for f in out_dirs {
            let _ = std::fs::remove_file(d.path().join(f));
        }
        let stub = Stub::new();
        let (out, code) = go_ssh(
            &stub,
            &[
                "run",
                "greet",
                "--inventory",
                &inv,
                "--vars",
                &v,
                "--limit",
                limit,
            ],
        );
        assert_eq!(code, 0, "{limit}: {out}");
        assert_eq!(
            read(d.path(), "one/greeting").is_some(),
            one,
            "{limit}: {out}"
        );
        assert_eq!(
            read(d.path(), "two/greeting").is_some(),
            two,
            "{limit}: {out}"
        );
    }
}

#[test]
fn unknown_limit_name_is_a_usage_error_and_runs_nothing() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    let v = vars_file(d.path(), "greeting = \"base\"\ndir = \"/unused\"\n");
    let stub = Stub::new();
    let (out, code) = go_ssh(
        &stub,
        &[
            "run",
            "greet",
            "--inventory",
            &inv,
            "--vars",
            &v,
            "--limit",
            "wbe",
        ],
    );
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("unknown --limit name `wbe`") && out.contains("groups: web, db"),
        "{out}"
    );
    assert!(stub.argv().is_empty());
    assert_eq!(read(d.path(), "one/greeting"), None);
}

#[test]
fn inventory_is_exclusive_with_host_and_local_and_limit_needs_it() {
    let (out, code) = go(&["run", "greet", "--inventory", "i.toml", "--host", "a@b"]);
    assert_eq!(code, 2);
    assert!(out.contains("cannot be used with"), "{out}");
    let (out, code) = go(&["run", "greet", "--inventory", "i.toml", "--local"]);
    assert_eq!(code, 2);
    assert!(out.contains("cannot be used with"), "{out}");
    let (out, code) = go(&["run", "greet", "--local", "--limit", "web"]);
    assert_eq!(code, 2);
    assert!(out.contains("--inventory"), "{out}");
}

#[test]
fn host_still_runs_one_off_without_an_inventory() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let stub = Stub::new();
    let (out, code) = go_ssh(&stub, &["run", "greet", "--host", "bot@one", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    // not in any group
    assert_eq!(read(d.path(), "out/web"), None);
}

#[test]
fn inventory_errors_name_file_and_line_and_stop_before_any_host() {
    let d = tempfile::tempdir().unwrap();
    let v = vars_file(d.path(), "greeting = \"base\"\ndir = \"/unused\"\n");
    let stub = Stub::new();
    // an unknown vars key in a group the --limit leaves out is still caught
    let inv = inventory_file(
        d.path(),
        "[groups.a]\nhosts = [\"bot@one\"]\n[groups.b]\nhosts = [\"bot@two\"]\nvars = { nope = 1 }\n",
    );
    let (out, code) = go_ssh(
        &stub,
        &[
            "run",
            "greet",
            "--inventory",
            &inv,
            "--vars",
            &v,
            "--limit",
            "a",
        ],
    );
    assert_eq!(code, 2, "{out}");
    assert!(
        out.starts_with(&format!("{inv}:5: unknown key `nope`")),
        "{out}"
    );
    assert!(stub.argv().is_empty());
    let (out, code) = go_ssh(&stub, &["run", "greet", "--inventory", "/no/such/inv.toml"]);
    assert_eq!(code, 2);
    assert!(
        out.starts_with("cannot read inventory /no/such/inv.toml"),
        "{out}"
    );
}

#[test]
fn check_works_over_an_inventory() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    let v = vars_file(d.path(), "greeting = \"base\"\ndir = \"/unused\"\n");
    let stub = Stub::new();
    let (out, code) = go_ssh(
        &stub,
        &[
            "run",
            "greet",
            "--inventory",
            &inv,
            "--vars",
            &v,
            "--check",
            "--limit",
            "db",
        ],
    );
    assert_eq!(code, 2, "{out}");
    assert_eq!(read(d.path(), "two/greeting"), None);
}

// ---- run --reboot ----

#[test]
fn reboot_takes_auto_or_never_and_a_bad_value_is_a_usage_error() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("out");
    std::fs::create_dir(&dir).unwrap();
    let v = vars_file(
        d.path(),
        &format!("dir = {:?}\ngreeting = \"hello\"\n", dir.to_str().unwrap()),
    );
    for value in ["auto", "never"] {
        let (out, code) = go(&["run", "greet", "--local", "--vars", &v, "--reboot", value]);
        assert_eq!(code, 0, "--reboot {value}: {out}");
    }
    let (out, code) = go(&["run", "greet", "--local", "--vars", &v, "--reboot", "maybe"]);
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("--reboot") && out.contains("auto") && out.contains("never"),
        "{out}"
    );
    // A check never reboots: the two together are a usage error.
    let (out, code) = go(&["run", "greet", "--local", "--check", "--reboot", "auto"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("--reboot") && out.contains("--check"), "{out}");
}

// ---- cache usage / cache purge ----
//
// Every host is its own sandbox: the main cache is `<sb>/cache`, so the
// registry is `<sb>/caches` and its owner markers are `<sb>/owners`; `<sb>/fs`
// is the one filesystem root (`TP_FS_ROOTS`), `<sb>/fsX` a root that has no
// cache but holds a dead run's undo data.

mod cache {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::Path;
    use telepatch::testing::Sandbox;

    pub fn sandbox_() -> Sandbox {
        telepatch::testing::sandbox()
    }

    pub fn hexn(n: u64) -> String {
        format!("{n:064x}")
    }

    /// A file of `len` bytes (sparse), named `name`, in `dir`.
    pub fn put(dir: &Path, name: &str, len: u64) {
        std::fs::create_dir_all(dir).unwrap();
        let f = std::fs::File::create(dir.join(name)).unwrap();
        f.set_len(len).unwrap();
    }

    /// An owner marker `<owners>/<dir_name>/<sum>` (one byte, so a size
    /// test sees it even where an empty directory has no size).
    pub fn mark(owners: &Path, dir_name: &str, sum: &str) {
        put(&owners.join(dir_name), sum, 1);
    }

    pub fn owners(sb: &Sandbox) -> PathBuf {
        sb.path().join("owners")
    }

    pub fn fs_owners(sb: &Sandbox) -> PathBuf {
        sb.fs.join(".telepatch/cache/owners")
    }

    /// `du -sbc` over the paths that exist: what the report must say.
    pub fn du(paths: &[&Path]) -> u64 {
        let ex: Vec<&Path> = paths.iter().copied().filter(|p| p.exists()).collect();
        let o = std::process::Command::new("du")
            .arg("-sbc")
            .arg("--")
            .args(&ex)
            .output()
            .unwrap();
        String::from_utf8(o.stdout)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }

    pub fn main_bytes(sb: &Sandbox) -> u64 {
        du(&[&sb.cache, &owners(sb)])
    }
    pub fn fs_bytes(sb: &Sandbox) -> u64 {
        du(&[&fs_cache(sb), &fs_owners(sb)])
    }
    pub fn working_bytes(sb: &Sandbox) -> u64 {
        du(&[
            &sb.stage,
            &sb.fs.join(".telepatch/tmp"),
            &sb.path().join("fsX/.telepatch/tmp"),
        ])
    }

    pub fn human(b: u64) -> String {
        telepatch::report::human_bytes(b)
    }

    pub fn registry(sb: &Sandbox, dirs: &[&Path]) {
        let s: String = dirs.iter().map(|d| format!("{}\n", d.display())).collect();
        std::fs::write(sb.path().join("caches"), s).unwrap();
    }

    pub fn fs_cache(sb: &Sandbox) -> PathBuf {
        sb.fs.join(".telepatch/cache/sha256")
    }

    /// Every path under `root`: directories, files with their bytes and
    /// links with their target.
    pub fn tree(root: &Path) -> BTreeMap<String, String> {
        fn walk(root: &Path, d: &Path, out: &mut BTreeMap<String, String>) {
            for e in std::fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                let rel = p.strip_prefix(root).unwrap().display().to_string();
                let m = std::fs::symlink_metadata(&p).unwrap();
                if m.file_type().is_symlink() {
                    out.insert(
                        rel,
                        format!("l:{}", std::fs::read_link(&p).unwrap().display()),
                    );
                } else if m.is_dir() {
                    out.insert(rel, "d".into());
                    walk(root, &p, out);
                } else {
                    let b = std::fs::read(&p).unwrap();
                    out.insert(rel, format!("f:{}:{:x}", b.len(), md5ish(&b)));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    fn md5ish(b: &[u8]) -> u64 {
        b.iter().fold(1469598103934665603u64, |h, x| {
            (h ^ *x as u64).wrapping_mul(1099511628211)
        })
    }

    pub fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// `a` with each stub host (in the order it is built) in its own sandbox.
    pub fn go_hosts(stub: &Stub, sbs: &[Sandbox], a: &[&str]) -> (String, i32) {
        let n = std::cell::Cell::new(0usize);
        run_with_args(
            &args(a),
            &pbs(),
            || LocalTransport::new().uid(0).sandboxed(&sbs[0]),
            || {
                let i = n.get();
                n.set(i + 1);
                stub.transport().sandboxed(&sbs[i])
            },
        )
    }

    pub fn go_local(sb: &Sandbox, a: &[&str]) -> (String, i32) {
        run_with_args(
            &args(a),
            &pbs(),
            || LocalTransport::new().uid(0).sandboxed(sb),
            SshTransport::new,
        )
    }

    /// Host one: a main cache with two items and markers, a filesystem cache
    /// with one item and a marker, both registered; the stage holds a dead
    /// run whose undo data is on `fsX`, a root with no cache.
    pub fn seed_one(sb: &Sandbox) {
        put(&sb.cache, &hexn(1), 1_572_864);
        put(&sb.cache, &hexn(2), 1000);
        mark(&owners(sb), "site", &hexn(1));
        mark(&owners(sb), "site", &hexn(2));
        mark(&owners(sb), "web", &hexn(2));
        put(&fs_cache(sb), &hexn(3), 2_097_152);
        mark(&fs_owners(sb), "site", &hexn(3));
        registry(sb, &[&sb.cache, &fs_cache(sb)]);
        put(&sb.fs.join(".telepatch/tmp/run1/undo/root/1"), "saved", 10);
        put(
            &sb.path().join("fsX/.telepatch/tmp/dead/undo/root/1"),
            "u",
            4096,
        );
        put(&sb.stage.join("dead"), "fsroots", 0);
        std::fs::write(
            sb.stage.join("dead/fsroots"),
            format!("{}\n{}\n", sb.path().join("fsX").display(), sb.fs.display()),
        )
        .unwrap();
    }

    /// Host two: one item in the main cache, no registry.
    pub fn seed_two(sb: &Sandbox) {
        put(&sb.cache, &hexn(4), 500);
    }
}
use cache::*;
use std::path::Path;
use telepatch::event::{Event, read_log};
use telepatch::testing::Sandbox;

#[test]
fn cache_usage_over_two_stub_hosts_as_a_disk_space_report() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    let sbs = [sandbox_(), sandbox_()];
    seed_one(&sbs[0]);
    seed_two(&sbs[1]);
    let before = (tree(sbs[0].path()), tree(sbs[1].path()));
    let stub = Stub::new();
    let (out, code) = go_hosts(&stub, &sbs, &["cache", "usage", "--inventory", &inv]);
    println!("--- cache usage ---\n{out}");
    assert_eq!(code, 0, "{out}");
    let (m0, f0, w0) = (
        main_bytes(&sbs[0]),
        fs_bytes(&sbs[0]),
        working_bytes(&sbs[0]),
    );
    let (m1, w1) = (main_bytes(&sbs[1]), working_bytes(&sbs[1]));
    assert!(m0 > du(&[&sbs[0].cache]), "markers are counted: {m0}");
    assert!(
        w0 > du(&[&sbs[0].stage, &sbs[0].fs.join(".telepatch/tmp")]),
        "fsX's tmp is counted: {w0}"
    );
    let want = format!(
        "host bot@one\n  {}: {}\n  {}: {}\n  working: {}\n  host total: {}\n\n\
         host bot@two\n  {}: {}\n  working: {}\n  host total: {}\n\n\
         inventory total: 2 hosts, {}\n",
        sbs[0].cache.display(),
        human(m0),
        fs_cache(&sbs[0]).display(),
        human(f0),
        human(w0),
        human(m0 + f0 + w0),
        sbs[1].cache.display(),
        human(m1),
        human(w1),
        human(m1 + w1),
        human(m0 + f0 + w0 + m1 + w1),
    );
    assert_eq!(out, want);
    // Read-only: nothing on either host changed.
    assert_eq!(before, (tree(sbs[0].path()), tree(sbs[1].path())));
}

#[test]
fn cache_usage_json_has_exactly_the_documented_keys_in_bytes() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    let sbs = [sandbox_(), sandbox_()];
    seed_one(&sbs[0]);
    seed_two(&sbs[1]);
    let stub = Stub::new();
    let (out, code) = go_hosts(
        &stub,
        &sbs,
        &["cache", "usage", "--inventory", &inv, "--json"],
    );
    println!("--- cache usage --json ---\n{out}");
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    let keys =
        |v: &serde_json::Value| -> Vec<String> { v.as_object().unwrap().keys().cloned().collect() };
    assert_eq!(keys(&v), ["hosts", "total_bytes"]);
    let hosts = v["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 2);
    for h in hosts {
        assert_eq!(keys(h), ["caches", "host", "total_bytes", "working_bytes"]);
    }
    let (m0, f0, w0) = (
        main_bytes(&sbs[0]),
        fs_bytes(&sbs[0]),
        working_bytes(&sbs[0]),
    );
    let (m1, w1) = (main_bytes(&sbs[1]), working_bytes(&sbs[1]));
    assert_eq!(hosts[0]["host"], "bot@one");
    let c = hosts[0]["caches"].as_array().unwrap();
    assert_eq!(c.len(), 2);
    assert_eq!(keys(&c[0]), ["bytes", "dir"]);
    assert_eq!(c[0]["dir"], sbs[0].cache.display().to_string());
    assert_eq!(c[0]["bytes"], m0);
    assert_eq!(c[1]["dir"], fs_cache(&sbs[0]).display().to_string());
    assert_eq!(c[1]["bytes"], f0);
    assert_eq!(hosts[0]["working_bytes"], w0);
    assert_eq!(hosts[0]["total_bytes"], m0 + f0 + w0);
    assert_eq!(hosts[1]["caches"].as_array().unwrap().len(), 1);
    assert_eq!(hosts[1]["total_bytes"], m1 + w1);
    assert_eq!(v["total_bytes"], m0 + f0 + w0 + m1 + w1);
}

#[test]
fn cache_usage_unreachable_host_is_exit_1_listed_and_has_an_error_in_json() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    let sbs = [sandbox_(), sandbox_()];
    seed_one(&sbs[0]);
    let stub = Stub::new();
    let go = |extra: &[&str]| {
        let n = std::cell::Cell::new(0usize);
        let mut a = vec!["cache", "usage", "--inventory", &inv];
        a.extend(extra);
        run_with_args(&args(&a), &pbs(), LocalTransport::new, || {
            let i = n.get();
            n.set(i + 1);
            if i == 1 {
                SshTransport::new().ssh("/no/such/ssh")
            } else {
                stub.transport().sandboxed(&sbs[0])
            }
        })
    };
    let (out, code) = go(&[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("host bot@one\n"), "{out}");
    assert!(out.contains("inventory total: 1 host, "), "{out}");
    let failed: Vec<&str> = out.lines().filter(|l| l.contains("bot@two")).collect();
    assert!(
        failed.iter().any(|l| l.contains("failed")),
        "bot@two not listed as failed:\n{out}"
    );
    let (out, code) = go(&["--json"]);
    assert_eq!(code, 1, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let h = &v["hosts"][1];
    assert_eq!(h["host"], "bot@two");
    assert!(h["error"].as_str().is_some_and(|e| !e.is_empty()), "{out}");
    assert_eq!(h["total_bytes"], 0);
    assert!(v["hosts"][0].get("error").is_none(), "{out}");
}

#[test]
fn cache_usage_counts_a_dead_runs_undo_data_on_an_uncached_filesystem_once() {
    let sb = sandbox_();
    seed_one(&sb);
    let (out, code) = go_local(&sb, &["cache", "usage", "--local", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    // fsroots names `fsX` and `fs` (already a cached root): each once.
    assert_eq!(v["hosts"][0]["working_bytes"], working_bytes(&sb), "{out}");
    let without = du(&[&sb.stage, &sb.fs.join(".telepatch/tmp")]);
    assert!(
        working_bytes(&sb) >= without + 4096,
        "fsX's data (4096 bytes) is part of it"
    );
}

#[test]
fn cache_purge_without_yes_lists_directories_and_sizes_and_changes_nothing() {
    let sb = sandbox_();
    seed_one(&sb);
    let before = tree(sb.path());
    let (out, code) = go_local(&sb, &["cache", "purge", "--local"]);
    println!("--- cache purge (no --yes) ---\n{out}");
    assert_eq!(code, 0, "{out}");
    let want = format!(
        "cache purge: nothing changed; add --yes to remove\n\n\
         host local\n  {}: would remove {}\n  {}: would remove {}\n  host total: would remove {}\n\n\
         would remove {} on 1 ok host(s)\n",
        sb.cache.display(),
        human(main_bytes(&sb)),
        fs_cache(&sb).display(),
        human(fs_bytes(&sb)),
        human(main_bytes(&sb) + fs_bytes(&sb)),
        human(main_bytes(&sb) + fs_bytes(&sb)),
    );
    assert_eq!(out, want);
    assert_eq!(before, tree(sb.path()));
}

#[test]
fn cache_purge_owner_without_yes_counts_the_items_it_would_delete() {
    let sb = sandbox_();
    seed_one(&sb);
    let before = tree(sb.path());
    let (out, code) = go_local(&sb, &["cache", "purge", "--local", "--owner", "site"]);
    println!("--- cache purge --owner site (no --yes) ---\n{out}");
    assert_eq!(code, 0, "{out}");
    // site alone owns item 1 (1.5 MB) and item 3 (2.0 MB); item 2 has web too.
    assert!(
        out.contains(&format!(
            "{}: would delete 1 item, 1.5 MB",
            sb.cache.display()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "{}: would delete 1 item, 2.0 MB",
            fs_cache(&sb).display()
        )),
        "{out}"
    );
    assert!(out.contains("--yes"), "{out}");
    assert_eq!(before, tree(sb.path()));
}

#[test]
fn cache_purge_yes_empties_caches_and_owners_and_leaves_what_is_not_theirs() {
    let sb = sandbox_();
    seed_one(&sb);
    // Legacy files of the build that kept a record, and its locks.
    std::fs::write(sb.cache.join(".telepatch-usage"), "v1\n").unwrap();
    std::fs::write(sb.cache.join(".telepatch-usage.lock"), "").unwrap();
    std::fs::write(fs_cache(&sb).join(".telepatch-usage.tmp.1"), "").unwrap();
    std::fs::write(sb.path().join(".lock"), "").unwrap();
    std::fs::write(sb.path().join(".caches.lock"), "").unwrap();
    // A file of someone else's, a hex name that is a directory, a link, an
    // upper-case name and a short one.
    put(&sb.cache, "notes.txt", 7);
    put(&sb.cache, &format!("{:064X}", 0xabcu64), 7);
    put(&sb.cache, &hexn(9)[1..], 7);
    std::fs::create_dir_all(sb.cache.join(hexn(8))).unwrap();
    put(&sb.cache.join(hexn(8)), "inner", 3);
    std::fs::write(sb.path().join("outside"), "keep me").unwrap();
    std::os::unix::fs::symlink(sb.path().join("outside"), sb.cache.join(hexn(7))).unwrap();
    // Not registered: a cache-shaped directory of another root, a hex file in
    // the stage, and a dead registry line.
    let other = sb.path().join("other/.telepatch/cache/sha256");
    put(&other, &hexn(5), 11);
    mark(
        &sb.path().join("other/.telepatch/cache/owners"),
        "site",
        &hexn(5),
    );
    put(&sb.stage, &hexn(6), 12);
    let reg = format!(
        "{}\n{}\n{}/gone/.telepatch/cache/sha256\n",
        sb.cache.display(),
        fs_cache(&sb).display(),
        sb.path().display()
    );
    std::fs::write(sb.path().join("caches"), &reg).unwrap();
    let keep = |sb: &Sandbox| {
        [
            tree(&sb.path().join("other")),
            tree(&sb.stage),
            tree(&sb.fs.join(".telepatch/tmp")),
            tree(&sb.path().join("fsX")),
        ]
    };
    let kept = keep(&sb);
    let (out, code) = go_local(&sb, &["cache", "purge", "--local", "--yes"]);
    println!("--- cache purge --yes ---\n{out}");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("removed 2 items"), "{out}");
    assert_eq!(keep(&sb), kept, "{out}");
    let mut left = vec![
        hexn(7),
        hexn(8),
        "notes.txt".to_string(),
        format!("{:064X}", 0xabcu64),
        hexn(9)[1..].to_string(),
    ];
    left.sort();
    assert_eq!(names(&sb.cache), left, "legacy files and 2 items are gone");
    assert_eq!(
        std::fs::read_to_string(sb.path().join("outside")).unwrap(),
        "keep me"
    );
    assert_eq!(
        std::fs::read_to_string(sb.cache.join(hexn(8)).join("inner"))
            .unwrap()
            .len(),
        3
    );
    assert!(!owners(&sb).exists(), "the owners tree is gone");
    assert!(!sb.path().join(".lock").exists() && !sb.path().join(".caches.lock").exists());
    // The filesystem cache is gone, `.telepatch` stays because of `tmp`.
    assert!(!sb.fs.join(".telepatch/cache").exists(), "{out}");
    assert!(sb.fs.join(".telepatch/tmp/run1/undo/root/1/saved").exists());
    // The registry is left as it is: dead lines are skipped.
    assert_eq!(
        std::fs::read_to_string(sb.path().join("caches")).unwrap(),
        reg
    );
    // Usage afterwards: only directories and working data.
    let (out, code) = go_local(&sb, &["cache", "usage", "--local", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        v["hosts"][0]["caches"].as_array().unwrap().len(),
        1,
        "{out}"
    );
}

#[test]
fn cache_purge_removes_the_whole_empty_telepatch_tree_but_not_a_used_one() {
    let sb = sandbox_();
    seed_one(&sb);
    std::fs::remove_dir_all(sb.fs.join(".telepatch/tmp")).unwrap();
    let (out, code) = go_local(&sb, &["cache", "purge", "--local", "--yes"]);
    assert_eq!(code, 0, "{out}");
    assert!(!sb.fs.join(".telepatch").exists(), "{out}");
    assert!(sb.fs.exists());
    assert_eq!(names(&sb.cache), Vec::<String>::new());
    // A cache with a file of someone else's keeps its directories.
    seed_one(&sb);
    put(&fs_cache(&sb), "README", 4);
    let (out, code) = go_local(&sb, &["cache", "purge", "--local", "--yes"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(names(&fs_cache(&sb)), ["README"]);
}

#[test]
fn cache_purge_refuses_a_registry_line_outside_the_sandbox() {
    let sb = sandbox_();
    seed_one(&sb);
    // A cache-shaped directory in a tempdir of its own: only `tp_sbx` stops
    // it. Its item and its markers must be byte-identical afterwards.
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = elsewhere.path().join(".telepatch/cache/sha256");
    put(&outside, &hexn(20), 100);
    mark(
        &elsewhere.path().join(".telepatch/cache/owners"),
        "site",
        &hexn(20),
    );
    registry(&sb, &[&sb.cache, &fs_cache(&sb), &outside]);
    let before = tree(elsewhere.path());
    let (out, code) = go_local(&sb, &["cache", "purge", "--local", "--yes"]);
    assert!(out.contains("sandbox: refusing"), "{out}");
    assert!(out.contains(&outside.display().to_string()), "{out}");
    assert_eq!(code, 0, "{out}");
    assert_eq!(tree(elsewhere.path()), before, "{out}");
    assert_eq!(names(&sb.cache), Vec::<String>::new());
    // Usage and the owner form refuse it too.
    for a in [
        &["cache", "usage", "--local"][..],
        &["cache", "purge", "--local", "--yes", "--owner", "site"][..],
    ] {
        let (out, _) = go_local(&sb, a);
        assert!(out.contains("sandbox: refusing"), "{a:?}: {out}");
        assert_eq!(tree(elsewhere.path()), before, "{a:?}: {out}");
    }
}

#[test]
fn cache_purge_ignores_registry_lines_that_are_not_cache_directories() {
    let sb = sandbox_();
    put(&sb.cache, &hexn(1), 5);
    put(&sb.stage, &hexn(2), 5);
    put(&sb.path().join("etc"), &hexn(3), 5);
    registry(
        &sb,
        &[
            &sb.cache,
            &sb.stage,
            &sb.path().join("etc"),
            Path::new("relative/dir"),
        ],
    );
    let before = (tree(&sb.stage), tree(&sb.path().join("etc")));
    for a in [
        &["cache", "purge", "--local", "--yes"][..],
        &["cache", "purge", "--local", "--yes", "--owner", "site"][..],
    ] {
        let (out, code) = go_local(&sb, a);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("not a telepatch cache directory"), "{out}");
        assert_eq!((tree(&sb.stage), tree(&sb.path().join("etc"))), before);
    }
    assert_eq!(names(&sb.cache), Vec::<String>::new());
}

#[test]
fn cache_purge_does_not_need_flock_on_the_host() {
    let sb = sandbox_();
    seed_one(&sb);
    let farm = sb.path().join("farm");
    std::fs::create_dir_all(&farm).unwrap();
    for e in std::fs::read_dir("/usr/bin").unwrap().flatten() {
        if e.file_name() != "flock" {
            let _ = std::os::unix::fs::symlink(e.path(), farm.join(e.file_name()));
        }
    }
    let path = farm.display().to_string();
    let probe = std::process::Command::new("bash")
        .args(["-c", "command -v flock"])
        .env("PATH", &path)
        .status()
        .unwrap();
    assert!(!probe.success(), "flock is still on the test PATH");
    let (out, code) = run_with_args(
        &args(&["cache", "purge", "--local", "--yes"]),
        &pbs(),
        || {
            LocalTransport::new()
                .uid(0)
                .sandboxed(&sb)
                .env("PATH", &path)
        },
        SshTransport::new,
    );
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("flock"), "{out}");
    assert_eq!(names(&sb.cache), Vec::<String>::new());
    assert!(!owners(&sb).exists());
}

#[test]
fn cache_purge_owner_deletes_only_items_that_owner_alone_had() {
    let sb = sandbox_();
    for n in 1..=5 {
        put(&sb.cache, &hexn(n), 100 * n);
    }
    // 1 site; 2 site+web; 3 web; 4 no owner; 5 not marked at all.
    mark(&owners(&sb), "site", &hexn(1));
    mark(&owners(&sb), "site", &hexn(2));
    mark(&owners(&sb), "web", &hexn(2));
    mark(&owners(&sb), "web", &hexn(3));
    registry(&sb, &[&sb.cache]);
    let (out, code) = go_local(
        &sb,
        &["cache", "purge", "--local", "--yes", "--owner", "site"],
    );
    println!("--- cache purge --yes --owner site ---\n{out}");
    assert_eq!(code, 0, "{out}");
    assert_eq!(names(&sb.cache), [hexn(2), hexn(3), hexn(4), hexn(5)]);
    assert_eq!(
        names(&owners(&sb)),
        ["web"],
        "site's directory is empty and gone"
    );
    assert_eq!(names(&owners(&sb).join("web")), [hexn(2), hexn(3)]);
    // The registry is not touched by the owner form.
    assert_eq!(
        std::fs::read_to_string(sb.path().join("caches")).unwrap(),
        format!("{}\n", sb.cache.display())
    );
    // The last owner leaving deletes the item.
    let (out, code) = go_local(
        &sb,
        &["cache", "purge", "--local", "--yes", "--owner", "web"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(names(&sb.cache), [hexn(4), hexn(5)]);
    assert!(names(&owners(&sb)).is_empty());
}

#[test]
fn cache_purge_owner_with_a_slash_removes_only_its_encoded_directory() {
    let sb = sandbox_();
    for n in 1..=4 {
        put(&sb.cache, &hexn(n), 100);
    }
    put(&fs_cache(&sb), &hexn(5), 100);
    let o = owners(&sb);
    // dev_base: 1 alone; 2 with rust. rust: 2, 3. The owner named
    // `container%2Fdev_base` (directory `container%252Fdev_base`): 4.
    mark(&o, "container%2Fdev_base", &hexn(1));
    mark(&o, "container%2Fdev_base", &hexn(2));
    mark(&o, "container%2Frust", &hexn(2));
    mark(&o, "container%2Frust", &hexn(3));
    mark(&o, "container%252Fdev_base", &hexn(4));
    mark(&fs_owners(&sb), "container%2Fdev_base", &hexn(5));
    registry(&sb, &[&sb.cache, &fs_cache(&sb)]);
    let (out, code) = go_local(
        &sb,
        &[
            "cache",
            "purge",
            "--local",
            "--yes",
            "--owner",
            "container/dev_base",
        ],
    );
    println!("--- cache purge --yes --owner container/dev_base ---\n{out}");
    assert_eq!(code, 0, "{out}");
    assert_eq!(names(&sb.cache), [hexn(2), hexn(3), hexn(4)]);
    assert_eq!(names(&fs_cache(&sb)), Vec::<String>::new());
    assert_eq!(names(&o), ["container%252Fdev_base", "container%2Frust"]);
    assert_eq!(names(&o.join("container%2Frust")), [hexn(2), hexn(3)]);
    assert_eq!(names(&o.join("container%252Fdev_base")), [hexn(4)]);
    assert!(!fs_owners(&sb).join("container%2Fdev_base").exists());
}

#[test]
fn cache_purge_owner_removes_a_marker_link_only_and_leaves_stray_names() {
    let sb = sandbox_();
    put(&sb.cache, &hexn(1), 10);
    put(&sb.cache, &hexn(2), 10);
    std::fs::write(sb.path().join("outside"), "keep me").unwrap();
    let od = owners(&sb).join("site");
    std::fs::create_dir_all(&od).unwrap();
    // 1's marker is a link; 2 is a link (not a regular file) with a marker.
    std::os::unix::fs::symlink(sb.path().join("outside"), od.join(hexn(1))).unwrap();
    mark(&owners(&sb), "site", &hexn(2));
    std::fs::remove_file(sb.cache.join(hexn(2))).unwrap();
    std::os::unix::fs::symlink(sb.path().join("outside"), sb.cache.join(hexn(2))).unwrap();
    put(&od, "README", 1);
    put(&od, &hexn(3)[1..], 1);
    registry(&sb, &[&sb.cache]);
    let (out, code) = go_local(
        &sb,
        &["cache", "purge", "--local", "--yes", "--owner", "site"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        names(&sb.cache),
        [hexn(2)],
        "the link item stays: only regular files go"
    );
    assert_eq!(
        std::fs::read_to_string(sb.path().join("outside")).unwrap(),
        "keep me"
    );
    assert_eq!(names(&od), [hexn(3)[1..].to_string(), "README".to_string()]);
}

#[test]
fn cache_serial_1_takes_one_host_at_a_time_in_order() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    let events = |serial: bool| -> Vec<String> {
        let sbs = [sandbox_(), sandbox_()];
        seed_one(&sbs[0]);
        seed_two(&sbs[1]);
        let log = d.path().join("log.jsonl");
        let mut a = vec![
            "cache",
            "usage",
            "--inventory",
            &inv,
            "--log",
            log.to_str().unwrap(),
        ];
        if serial {
            a.extend(["--serial", "1"]);
        }
        let stub = Stub::new();
        let (out, code) = go_hosts(&stub, &sbs, &a);
        assert_eq!(code, 0, "{out}");
        read_log(&log)
            .unwrap_or_else(|e| panic!("{e}"))
            .iter()
            .filter_map(|e| match e {
                Event::HostOpen { host } | Event::HostStatus { host, .. } => {
                    Some(format!("{} {host}", e.name()))
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        events(true),
        [
            "host_open bot@one",
            "host_status bot@one",
            "host_open bot@two",
            "host_status bot@two"
        ]
    );
    // Without it both hosts are opened before either is done.
    let all = events(false);
    assert_eq!(all[0], "host_open bot@one");
    assert_eq!(all[1], "host_open bot@two");
    let (out, code) = go(&["cache", "usage", "--local", "--serial", "0"]);
    assert_eq!(code, 2, "{out}");
}

#[test]
fn cache_limit_narrows_the_inventory_and_unknown_names_are_usage_errors() {
    let d = tempfile::tempdir().unwrap();
    let inv = two_host_inventory(d.path());
    let sbs = [sandbox_(), sandbox_()];
    seed_one(&sbs[0]);
    seed_two(&sbs[1]);
    for (limit, one, two) in [
        ("web", true, false),
        ("db", false, true),
        ("web,bot@two", true, true),
    ] {
        let stub = Stub::new();
        let (out, code) = go_hosts(
            &stub,
            &sbs,
            &["cache", "usage", "--inventory", &inv, "--limit", limit],
        );
        assert_eq!(code, 0, "{limit}: {out}");
        assert_eq!(out.contains("bot@one"), one, "{limit}: {out}");
        assert_eq!(out.contains("bot@two"), two, "{limit}: {out}");
        let argv = stub.argv();
        assert_eq!(
            argv.iter().any(|l| l.split(' ').any(|w| w == "bot@two")),
            two,
            "{limit}: {argv:?}"
        );
    }
    let stub = Stub::new();
    let (out, code) = go_hosts(
        &stub,
        &sbs,
        &["cache", "usage", "--inventory", &inv, "--limit", "wbe"],
    );
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("unknown --limit name `wbe`"), "{out}");
    assert!(stub.argv().is_empty());
}

#[test]
fn cache_targets_are_exclusive_like_run_and_purge_needs_a_valid_owner() {
    for a in [
        &["cache", "usage"][..],
        &["cache", "usage", "--local", "--host", "a@b"][..],
        &["cache", "usage", "--inventory", "i.toml", "--local"][..],
        &["cache", "purge", "--inventory", "i.toml", "--host", "a@b"][..],
        &["cache", "usage", "--local", "--limit", "web"][..],
        &["cache", "usage", "--local", "--ssh-option", "X=1"][..],
        &["cache", "purge", "--local", "--owner", "a,b"][..],
        &["cache", "usage", "--local", "--owner", "a"][..],
    ] {
        let (out, code) = go(a);
        assert_eq!(code, 2, "{a:?}: {out}");
    }
}

#[test]
fn an_unknown_only_role_exits_2_and_never_contacts_the_host() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let stub = Stub::new();
    let (out, code) = go_ssh(
        &stub,
        &[
            "run", "greet", "--host", "bot@one", "--vars", &v, "--only", "nosuch",
        ],
    );
    assert_eq!(code, 2, "{out}");
    assert!(
        out.contains("--only: no role named nosuch in this binary; roles: "),
        "{out}"
    );
    assert!(out.contains("greet"), "{out}");
    assert!(
        stub.argv().is_empty(),
        "the stub ssh was run: {:?}",
        stub.argv()
    );
}

#[test]
fn max_fail_alone_is_a_usage_error_before_anything_opens() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let stub = Stub::new();
    let (out, code) = go_ssh(
        &stub,
        &[
            "run",
            "greet",
            "--host",
            "bot@one",
            "--vars",
            &v,
            "--max-fail",
            "1",
        ],
    );
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("--max-fail needs --serial"), "{out}");
    assert!(stub.argv().is_empty(), "{:?}", stub.argv());
    let (out, code) = go_ssh(
        &stub,
        &[
            "run",
            "greet",
            "--host",
            "bot@one",
            "--vars",
            &v,
            "--serial",
            "1",
            "--max-fail",
            "1",
        ],
    );
    assert_eq!(code, 0, "{out}");
}

// ---- run --json ----

/// A playbook whose one op fails.
fn broken(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move {
        sh!(h, "echo about to fail; exit 3");
        Ok(())
    })
}

/// A playbook with one file and no command, so a second run changes nothing.
fn settled(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move {
        let f = h.vars.dir.join("greeting").to_str().unwrap().to_string();
        h.file(&f).content(format!("{}\n", h.vars.greeting));
        Ok(())
    })
}

/// A playbook that panics while it is traced.
fn panics(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move {
        if !h.vars.greeting.is_empty() {
            panic!("the playbook panicked on purpose");
        }
        Ok(())
    })
}

fn json_pbs() -> Vec<Playbook<Vars>> {
    vec![
        Playbook::new("greet", entry),
        Playbook::new("broken", broken),
        Playbook::new("settled", settled),
        Playbook::new("panics", panics),
    ]
}

fn go_json(a: &[&str]) -> (String, i32) {
    let sb = telepatch::testing::sandbox();
    run_with_args(
        &args(a),
        &json_pbs(),
        || LocalTransport::new().uid(0).sandboxed(&sb),
        SshTransport::new,
    )
}

/// Every line of `out` as an event; there is at least one, and no line is
/// anything else, blank lines included.
fn events_of(out: &str) -> Vec<Event> {
    assert!(out.ends_with('\n'), "stdout does not end a line: {out:?}");
    out.lines()
        .map(|l| {
            serde_json::from_str::<Event>(l)
                .unwrap_or_else(|e| panic!("not an event: {l:?}: {e}\n{out}"))
        })
        .collect()
}

/// The `exit` of the last object, which must close the output.
fn last_exit(evs: &[Event]) -> i32 {
    match evs.last() {
        Some(Event::Run { exit, .. } | Event::Check { exit, .. } | Event::Error { exit, .. }) => {
            *exit
        }
        other => panic!("the last line is not a closing object: {other:?}"),
    }
}

#[test]
fn run_json_prints_only_events_with_the_run_object_last_and_the_log_gets_the_same() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let log = d.path().join("log.jsonl");
    let (out, code) = go_json(&[
        "run",
        "greet",
        "--local",
        "--vars",
        &v,
        "--json",
        "--log",
        log.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{out}");
    let evs = events_of(&out);
    assert_eq!(last_exit(&evs), code, "{out}");
    assert!(matches!(evs.last(), Some(Event::Run { .. })), "{out}");
    for name in [
        "host_open",
        "op_start",
        "output",
        "op_result",
        "host_status",
    ] {
        assert!(evs.iter().any(|e| e.name() == name), "no {name}: {out}");
    }
    assert_eq!(std::fs::read_to_string(&log).unwrap(), out);
    assert_eq!(
        std::fs::read_to_string(d.path().join("out/greeting")).unwrap(),
        "hello\n"
    );
}

#[test]
fn run_json_exit_is_the_last_objects_exit_for_a_failed_apply() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let (out, code) = go_json(&["run", "broken", "--local", "--vars", &v, "--json"]);
    assert_eq!(code, 1, "{out}");
    let evs = events_of(&out);
    assert_eq!(last_exit(&evs), 1, "{out}");
    let Some(Event::Run { hosts, .. }) = evs.last() else {
        panic!("{out}")
    };
    assert_eq!(hosts[0].status.label(), "failed", "{out}");
}

#[test]
fn run_json_check_ends_with_the_check_object_with_and_without_diff() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    for extra in [&[][..], &["--diff"][..]] {
        let mut a = vec!["run", "greet", "--local", "--vars", &v, "--check", "--json"];
        a.extend_from_slice(extra);
        let (out, code) = go_json(&a);
        assert_eq!(code, 2, "{extra:?}: {out}");
        let evs = events_of(&out);
        assert_eq!(last_exit(&evs), 2, "{extra:?}: {out}");
        assert!(matches!(evs.last(), Some(Event::Check { .. })), "{out}");
        assert!(evs.iter().any(|e| e.name() == "host_check"), "{out}");
    }
    assert!(!d.path().join("out/greeting").exists());
    // Nothing left to change: the check exits 0 and says so last.
    let (out, code) = go_json(&["run", "settled", "--local", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    let (out, code) = go_json(&[
        "run", "settled", "--local", "--vars", &v, "--check", "--json",
    ]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(last_exit(&events_of(&out)), 0, "{out}");
}

#[test]
fn run_json_usage_error_is_one_error_object_with_the_text_faces_message() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let bad = vars_file(&d.path().join("out"), "dir = \n");
    let cases: [&[&str]; 5] = [
        &["run", "nosuch", "--local", "--vars", &v],
        &["run", "greet", "--local", "--vars", &bad],
        &["run", "greet", "--local", "--vars", &v, "--max-fail", "1"],
        &["run", "greet", "--local", "--vars", &v, "--only", "nosuch"],
        &["run", "greet", "--local", "--vars", &v, "--limit", "web"],
    ];
    for a in cases {
        let (text, text_code) = go_json(a);
        assert_eq!(text_code, 2, "{a:?}: {text}");
        let mut j = a.to_vec();
        j.push("--json");
        let (out, code) = go_json(&j);
        assert_eq!(code, 2, "{a:?}: {out}");
        let evs = events_of(&out);
        assert_eq!(evs.len(), 1, "{a:?}: {out}");
        assert_eq!(
            evs[0],
            Event::Error {
                exit: 2,
                message: text.strip_suffix('\n').unwrap().to_string(),
            },
            "{a:?}"
        );
        assert!(
            out.starts_with(r#"{"ev":"error","exit":2,"message":"#),
            "{out}"
        );
    }
}

#[test]
fn run_json_a_panicking_playbook_still_ends_with_the_run_object() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let (out, code) = go_json(&["run", "panics", "--local", "--vars", &v, "--json"]);
    assert_eq!(code, 1, "{out}");
    let evs = events_of(&out);
    assert_eq!(last_exit(&evs), 1, "{out}");
    let Some(Event::Run { hosts, .. }) = evs.last() else {
        panic!("{out}")
    };
    assert_eq!(hosts[0].status.label(), "error", "{out}");
}

/// `run --shell` prints the stream, each op under its header, and then the
/// table, and no object.
#[test]
fn run_shell_prints_the_op_headers_and_the_table_and_no_object() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let (out, code) = go_json(&["run", "greet", "--local", "--vars", &v, "--shell"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("== local [greet]") && out.contains("\nHOST"),
        "{out}"
    );
    assert!(!out.lines().any(|l| l.starts_with('{')), "{out}");
}

/// The face is the flag's alone: no engine source asks whether stdout is a
/// terminal.
#[test]
fn the_engine_never_asks_whether_stdout_is_a_terminal() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut dirs = vec![src];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let t = std::fs::read_to_string(&p).unwrap();
                for word in ["IsTerminal", "is_terminal", "isatty"] {
                    assert!(!t.contains(word), "{} names {word}", p.display());
                }
            }
        }
    }
}

// ---- run and run --check: the lines, and --shell for the stream ----

use std::cell::RefCell;
use std::rc::Rc;
use telepatch::executor::{
    CheckOpts, Face, HostSpec, RunControls, RunOpts, Stdout, Target, run_with,
};

/// What the library prints for the playbook `name` of [`json_pbs`] on this
/// machine, with the vars [`host_vars`] writes for `d`: what its stdout got
/// with `face`, a blank line, and the block that ends that face, which is
/// `Report::closing` after the lines and `Report::render` after the stream.
/// With it, the exit code.
fn library_prints(name: &str, d: &Path, face: Face, check: Option<CheckOpts>) -> (String, i32) {
    let sb = telepatch::testing::sandbox();
    let pbs = json_pbs();
    let pb = pbs.iter().find(|p| p.name == name).unwrap();
    let out = Rc::new(RefCell::new(String::new()));
    let report = run_with(
        pb,
        vec![HostSpec {
            groups: Vec::new(),
            name: "local".into(),
            target: Target::Local(LocalTransport::new().uid(0).sandboxed(&sb)),
            vars: Vars {
                dir: d.join("out"),
                greeting: "hello".into(),
            },
        }],
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            face,
            ..Default::default()
        },
        check,
        RunControls::default(),
    );
    let ends = if face == Face::Lines {
        report.closing()
    } else {
        report.render()
    };
    let text = format!("{}\n{ends}", out.borrow());
    (text, report.exit_code())
}

/// The words of a line, for a line whose columns are padded.
fn words(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

/// No line of `out` is of the stream or of the events: no op header or
/// `[prepare]` header, no result arrow, no `[coverage]` line, no object,
/// no op id and no window number.
fn assert_no_line_of_the_stream(out: &str) {
    for l in out.lines() {
        assert!(!l.starts_with("== "), "a header: {l:?}\n{out}");
        assert!(!l.starts_with("-> "), "a result arrow: {l:?}\n{out}");
        assert!(!l.starts_with('{'), "an object: {l:?}\n{out}");
        assert!(!l.contains("[coverage]"), "coverage: {l:?}\n{out}");
        let b = l.as_bytes();
        assert!(
            !b.windows(2).any(|w| w[0] == b'#' && w[1].is_ascii_digit()),
            "an op id: {l:?}\n{out}"
        );
        assert!(
            !l.match_indices("window ")
                .any(|(i, m)| l[i + m.len()..].starts_with(|c: char| c.is_ascii_digit())),
            "a window number: {l:?}\n{out}"
        );
    }
}

/// The path of the file the playbooks write, as a line names it.
fn greeting_path(d: &Path) -> String {
    d.join("out/greeting").to_str().unwrap().to_string()
}

/// The library's default face is the stream: a caller that sets none gets
/// the text `run --shell` prints.
#[test]
fn the_librarys_default_face_is_the_stream() {
    assert_eq!(RunOpts::default().face, Face::Text);
}

/// `run` prints one line as each op ends, with its host, its role, its
/// subject and its result, then a blank line and the table: the text the
/// library writes with `Face::Lines`, and `Report::closing` after it.
#[test]
fn run_prints_one_line_as_each_op_ends_and_then_the_table() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let path = greeting_path(d.path());
    let (out, code) = go_json(&["run", "greet", "--local", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello\n");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        words(lines[0]),
        ["local", "greet", "file", path.as_str(), "changed"],
        "{out}"
    );
    assert_eq!(
        words(lines[1]),
        ["local", "greet", "sh", "echo", "hi", "changed"],
        "{out}"
    );
    assert_eq!(lines[2], "", "{out}");
    assert_eq!(
        words(lines[3]),
        [
            "HOST", "STATUS", "OK", "CHANGED", "FAILED", "NOT", "RUN", "DETAIL"
        ],
        "{out}"
    );
    assert_eq!(
        words(lines[4]),
        ["local", "changed", "0", "2", "0", "0"],
        "{out}"
    );
    // an op that succeeded prints none of its output, and the closing block
    // repeats nothing prepare found
    assert!(!out.contains("local | hi"), "{out}");
    assert!(!out.contains("will create"), "{out}");
    assert!(
        out.contains("\nlocal: warning: sh! in a role body at "),
        "{out}"
    );
    assert_no_line_of_the_stream(&out);
    // the same machine again, through the library: the same bytes
    std::fs::remove_file(&path).unwrap();
    let (want, want_code) = library_prints("greet", d.path(), Face::Lines, None);
    assert_eq!(want_code, 0, "{want}");
    assert_eq!(out, want);
    // a second run: the file is as wanted
    let (out, code) = go_json(&["run", "greet", "--local", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        words(lines[0]),
        ["local", "greet", "file", path.as_str(), "ok"],
        "{out}"
    );
    assert_eq!(
        words(lines[4]),
        ["local", "changed", "1", "1", "0", "0"],
        "{out}"
    );
}

/// The op that fails a host is followed by the tail of its output and by
/// where the host stopped, and the exit code is 1 as it was.
#[test]
fn run_prints_a_failed_op_with_the_tail_of_its_output_and_exits_1() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let (out, code) = go_json(&["run", "broken", "--local", "--vars", &v]);
    assert_eq!(code, 1, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("local  "), "{out}");
    assert!(lines[0].ends_with("   FAILED rc=3"), "{out}");
    assert_eq!(lines[1], "local | about to fail", "{out}");
    assert_eq!(lines[2], "", "{out}");
    assert!(lines[3].starts_with("local stopped in "), "{out}");
    assert!(out.contains("\nHOST "), "{out}");
    assert_no_line_of_the_stream(&out);
    let (want, want_code) = library_prints("broken", d.path(), Face::Lines, None);
    assert_eq!(want_code, 1, "{want}");
    assert_eq!(out, want);
}

/// `run --check` prints one line for each op with what would happen, then
/// a blank line and the count; `--diff` puts a file's diff under its line.
/// Nothing is applied, and the exit codes are the ones a check has always
/// had.
#[test]
fn run_check_prints_one_line_for_each_op_with_what_would_happen_and_then_the_count() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let path = greeting_path(d.path());
    for diff in [false, true] {
        let mut a = vec!["run", "greet", "--local", "--vars", &v, "--check"];
        if diff {
            a.push("--diff");
        }
        let (out, code) = go_json(&a);
        assert_eq!(code, 2, "{out}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            words(lines[0]),
            ["local", "greet", "file", path.as_str(), "will", "create"],
            "{out}"
        );
        let sh = lines
            .iter()
            .position(|l| words(l) == ["local", "greet", "sh", "echo", "hi", "will", "run"])
            .unwrap_or_else(|| panic!("no line for the sh!: {out}"));
        // between the two lines, the file's diff and nothing else
        let between = &lines[1..sh];
        assert_eq!(between.is_empty(), !diff, "{out}");
        assert!(between.iter().all(|l| l.starts_with("local | ")), "{out}");
        assert_eq!(between.contains(&"local | +hello"), diff, "{out}");
        assert_eq!(
            &lines[sh + 1..],
            ["", "[prepare] 2 will change, 0 ok"],
            "{out}"
        );
        assert_no_line_of_the_stream(&out);
        let (want, want_code) =
            library_prints("greet", d.path(), Face::Lines, Some(CheckOpts { diff }));
        assert_eq!(want_code, 2, "{want}");
        assert_eq!(out, want);
    }
    assert!(!d.path().join("out/greeting").exists());
    // nothing left to change: every line says ok, and the check exits 0
    let (out, code) = go_json(&["run", "settled", "--local", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    let (out, code) = go_json(&["run", "settled", "--local", "--vars", &v, "--check"]);
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(words(lines[0]).last(), Some(&"ok"), "{out}");
    assert_eq!(&lines[1..], ["", "[prepare] 0 will change, 1 ok"], "{out}");
}

/// `run --shell` prints, byte for byte, what `run` printed before the lines
/// were its text: the stream the library writes with its default face, a
/// blank line and `Report::render`. For a check, with and without the diff,
/// for a first apply and for a failed one, with the exit code of each.
#[test]
fn run_shell_prints_the_librarys_stream_and_its_report_byte_for_byte() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    for diff in [false, true] {
        let mut a = vec![
            "run", "greet", "--local", "--vars", &v, "--shell", "--check",
        ];
        if diff {
            a.push("--diff");
        }
        let (out, code) = go_json(&a);
        assert_eq!(code, 2, "{out}");
        assert!(out.contains("== local [prepare] file "), "{out}");
        assert!(out.contains("== local [coverage] greet: 2 ops, "), "{out}");
        assert_eq!(out.contains("local | +hello"), diff, "{out}");
        let (want, want_code) =
            library_prints("greet", d.path(), Face::Text, Some(CheckOpts { diff }));
        assert_eq!(want_code, 2, "{want}");
        assert_eq!(out, want);
    }
    assert!(!d.path().join("out/greeting").exists());
    // a first apply, and the same again through the library
    let (out, code) = go_json(&["run", "greet", "--shell", "--local", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("== local [greet] #"), "{out}");
    assert!(out.contains("\nlocal | hi\n-> changed\n"), "{out}");
    assert!(out.contains("\n\nHOST "), "{out}");
    std::fs::remove_file(greeting_path(d.path())).unwrap();
    let (want, want_code) = library_prints("greet", d.path(), Face::Text, None);
    assert_eq!(want_code, 0, "{want}");
    assert_eq!(out, want);
    // a failed apply
    let (out, code) = go_json(&["run", "broken", "--local", "--vars", &v, "--shell"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("\n-> FAILED rc=3\n"), "{out}");
    let (want, want_code) = library_prints("broken", d.path(), Face::Text, None);
    assert_eq!(want_code, 1, "{want}");
    assert_eq!(out, want);
}

/// `--shell` with `--json` is a usage error, for an apply and for a check:
/// one `error` object, exit 2, and nothing is opened.
#[test]
fn run_shell_with_json_is_a_usage_error() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    for flags in [
        &["--shell", "--json"][..],
        &["--json", "--shell"][..],
        &["--check", "--shell", "--json"][..],
    ] {
        let log = d.path().join("log.jsonl");
        let mut a = vec!["run", "greet", "--local", "--vars", &v];
        a.extend(["--log", log.to_str().unwrap()]);
        a.extend(flags);
        let (out, code) = go_json(&a);
        assert_eq!(code, 2, "{flags:?}: {out}");
        let evs = events_of(&out);
        assert_eq!(evs.len(), 1, "{flags:?}: {out}");
        let Event::Error { exit, message } = &evs[0] else {
            panic!("{flags:?}: not an error object: {out}")
        };
        assert_eq!(*exit, 2, "{out}");
        assert!(
            message.contains("--shell") && message.contains("--json"),
            "{out}"
        );
        assert!(!log.exists(), "{flags:?}: the log was opened");
        assert!(!d.path().join("out/greeting").exists(), "{flags:?}");
    }
}

/// `run --help` says what the command prints, what it prints with
/// `--check`, what `--shell` prints instead and what `--json` does.
#[test]
fn run_help_says_what_each_face_prints() {
    let (out, code) = go(&["run", "--help"]);
    assert_eq!(code, 0, "{out}");
    // The help is wrapped: read it as one line.
    let help = out.split_whitespace().collect::<Vec<_>>().join(" ");
    for want in [
        "one line as each op ends",
        "its host, its role, its subject and its result",
        "the status table",
        "--check",
        "each line says what would happen",
        "--diff",
        "--shell",
        "Print the engine's stream instead",
        "each op's header with its id",
        "every line an op prints",
        "--json",
        "Print each event as one line of JSON",
    ] {
        assert!(help.contains(want), "the help lacks {want:?}:\n{out}");
    }
}

// ---- plan --json ----

const PLAN_HASH: &str = "$6$plan-json-marker$not-a-real-hash";

/// Two roles split by a read of what the first wrote, then an op outside
/// any role.
fn two_windows(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move {
        let f = |n: &str| h.vars.dir.join(n).to_str().unwrap().to_string();
        {
            let _r = h.role_enter("first");
            h.file(&f("one")).content("one\n");
            sh!(h, "echo one; echo and more");
        }
        let _ = h.exists(&f("one")).await;
        {
            let _r = h.role_enter("second");
            h.file(&f("two")).content("two\n");
        }
        h.file(&f("three")).content("three\n");
        Ok(())
    })
}

/// A user whose password hash is a secret.
fn secret_user(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move {
        h.user("tpdev")
            .password_hash(&telepatch::Secret::literal(PLAN_HASH));
        Ok(())
    })
}

/// A reboot barrier before the first op, a marked op, and a barrier
/// between it and the next.
fn barriers(h: Host<Vars>) -> PlaybookFuture {
    Box::pin(async move {
        let f = |n: &str| h.vars.dir.join(n).to_str().unwrap().to_string();
        h.reboot().if_pending();
        h.file(&f("before")).content("before\n").needs_reboot();
        h.reboot().if_pending();
        h.file(&f("after")).content("after\n");
        Ok(())
    })
}

fn plan_pbs() -> Vec<Playbook<Vars>> {
    vec![
        Playbook::new("two_windows", two_windows),
        Playbook::new("secret_user", secret_user),
        Playbook::new("barriers", barriers),
        Playbook::new("panics", panics),
    ]
}

fn go_plan(a: &[&str]) -> (String, i32) {
    let sb = telepatch::testing::sandbox();
    run_with_args(
        &args(a),
        &plan_pbs(),
        || LocalTransport::new().uid(0).sandboxed(&sb),
        SshTransport::new,
    )
}

/// (window, id) of each op line of a text plan, in order.
fn text_plan_ops(text: &str) -> Vec<(usize, usize)> {
    let mut window = 0;
    let mut v = Vec::new();
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix("window ") {
            window = rest.split(' ').next().unwrap().parse().unwrap();
        } else if let Some(rest) = l.strip_prefix("  #") {
            v.push((window, rest.split(' ').next().unwrap().parse().unwrap()));
        }
    }
    v
}

/// Each op's script in a text plan: its `      | ` lines joined.
fn text_plan_scripts(text: &str) -> Vec<String> {
    let mut v: Vec<Vec<&str>> = Vec::new();
    let mut open = false;
    for l in text.lines() {
        match l.strip_prefix("      | ") {
            Some(s) => {
                if !open {
                    v.push(Vec::new());
                    open = true;
                }
                v.last_mut().unwrap().push(s);
            }
            None => open = false,
        }
    }
    v.into_iter().map(|s| s.join("\n")).collect()
}

/// Every string anywhere in a JSON value.
fn json_strings(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| json_strings(x, out)),
        serde_json::Value::Object(o) => o.iter().for_each(|(k, x)| {
            out.push(k.clone());
            json_strings(x, out)
        }),
        _ => {}
    }
}

#[test]
fn plan_json_prints_one_plan_op_per_op_and_the_plan_object_last() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let base = ["plan", "two_windows", "--distro", "debian12", "--vars", &v];
    // The working view: it holds the windows, the ids and the header.
    let mut t = base.to_vec();
    t.push("--shell");
    let (text, code) = go_plan(&t);
    assert_eq!(code, 0, "{text}");
    let mut j = base.to_vec();
    j.push("--json");
    let (out, code) = go_plan(&j);
    assert_eq!(code, 0, "{out}");
    // The plan's sentences: the system line and the count line.
    let (said, code) = go_plan(&base);
    assert_eq!(code, 0, "{said}");
    let evs = events_of(&out);
    let (last, ops) = evs.split_last().unwrap();
    let mut seen = Vec::new();
    for e in ops {
        let Event::PlanOp {
            host,
            window,
            id,
            role,
            desc,
            ..
        } = e
        else {
            panic!("not a plan_op: {e:?}\n{out}");
        };
        assert_eq!(host, "debian12");
        assert!(!desc.is_empty(), "{e:?}");
        seen.push((*window, *id, role.clone()));
    }
    let ids: Vec<(usize, usize)> = seen.iter().map(|(w, i, _)| (*w, *i)).collect();
    assert_eq!(ids, text_plan_ops(&text), "{text}\n{out}");
    assert!(ids.iter().any(|(w, _)| *w > 1), "one window only: {out}");
    let roles: Vec<&str> = seen.iter().map(|(_, _, r)| r.as_str()).collect();
    for r in ["first", "second", "(no role)"] {
        assert!(roles.contains(&r), "no {r}: {out}");
    }
    let warnings: Vec<String> = text
        .lines()
        .filter(|l| l.starts_with("warning: "))
        .map(String::from)
        .collect();
    assert!(!warnings.is_empty(), "{text}");
    let header = text.lines().next().unwrap();
    let blocking: usize = text
        .lines()
        .find_map(|l| l.strip_prefix("blocking reads: "))
        .unwrap()
        .parse()
        .unwrap();
    let Event::Plan {
        exit,
        host,
        os,
        blocking_reads,
        local,
        warnings: got,
        ..
    } = last
    else {
        panic!("the last line is not the plan object: {last:?}\n{out}");
    };
    assert_eq!(*exit, 0);
    assert!(header.starts_with(&format!("host {host} (os: ")), "{out}");
    // `os` is the system line of the sentences, not the working view's.
    assert_eq!(os, "debian 12", "{out}");
    assert_eq!(said.lines().next(), Some(os.as_str()), "{said}");
    assert_eq!(*blocking_reads, blocking);
    assert!(!local);
    assert_eq!(*got, warnings);
    assert!(
        out.lines()
            .last()
            .unwrap()
            .starts_with(r#"{"ev":"plan","exit":0,"#),
        "{out}"
    );
}

#[test]
fn plan_json_ops_are_the_windows_and_op_starts_of_a_run() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let (plan, code) = go_plan(&["plan", "two_windows", "--vars", &v, "--json"]);
    assert_eq!(code, 0, "{plan}");
    let evs = events_of(&plan);
    assert!(
        matches!(evs.last(), Some(Event::Plan { local: true, .. })),
        "{plan}"
    );
    let planned: Vec<(String, usize, usize, String, String)> = evs
        .iter()
        .filter_map(|e| match e {
            Event::PlanOp {
                host,
                window,
                id,
                role,
                desc,
                ..
            } => Some((host.clone(), *window, *id, role.clone(), desc.clone())),
            _ => None,
        })
        .collect();
    let (run, code) = go_plan(&["run", "two_windows", "--local", "--vars", &v, "--json"]);
    assert_eq!(code, 0, "{run}");
    let evs = events_of(&run);
    let mut ran = Vec::new();
    for e in &evs {
        if let Event::Window { host, n, ops, .. } = e {
            for id in ops {
                let (role, desc) = evs
                    .iter()
                    .find_map(|s| match s {
                        Event::OpStart {
                            host: h,
                            id: i,
                            role,
                            desc,
                        } if h == host && i == id => Some((role.clone(), desc.clone())),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("no op_start for {id}: {run}"));
                ran.push((host.clone(), *n, *id, role, desc));
            }
        }
    }
    assert_eq!(planned, ran, "plan:\n{plan}\nrun:\n{run}");
}

#[test]
fn plan_json_is_the_same_bytes_twice_and_holds_no_script() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let base = [
        "plan",
        "two_windows",
        "--distro",
        "ubuntu2404",
        "--vars",
        &v,
    ];
    // The working view, for the scripts no object may hold.
    let mut t = base.to_vec();
    t.push("--shell");
    let (text, _) = go_plan(&t);
    let mut j = base.to_vec();
    j.push("--json");
    let (a, code) = go_plan(&j);
    assert_eq!(code, 0, "{a}");
    let (b, _) = go_plan(&j);
    assert_eq!(a, b);
    let scripts = text_plan_scripts(&text);
    assert!(scripts.len() >= 4, "{text}");
    for line in a.lines() {
        let mut strings = Vec::new();
        json_strings(&serde_json::from_str(line).unwrap(), &mut strings);
        for s in strings {
            assert!(!s.contains('\n'), "a multi-line value: {s:?}");
            for machinery in ["rc=$?", "tp_was", "__tp_hv", "base64"] {
                assert!(!s.contains(machinery), "{machinery} in {s:?}");
            }
            for script in &scripts {
                assert!(!s.contains(script.as_str()), "a script in {s:?}");
            }
        }
    }
}

#[test]
fn plan_json_a_secret_is_secret() {
    let (out, code) = go_plan(&["plan", "secret_user", "--distro", "debian12", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(r#""desc":"user tpdev <secret>""#), "{out}");
    assert!(out.contains(r#""op":"user tpdev <secret>""#), "{out}");
    assert!(!out.contains(PLAN_HASH), "{out}");
    assert!(!out.contains("plan-json-marker"), "{out}");
}

/// The text of a plan made again from the lines `plan --json` printed:
/// the system line from the closing object's `os`, with ` (this machine)`
/// when its `local` is true; a line for each `plan_op` from its `role`,
/// `op` and `verb`; a barrier for each `plan_reboot`; the warnings; and
/// the count line from `counts`. A line's count noun is not in its
/// object, so it is empty here.
fn text_of_plan_objects(out: &str) -> String {
    use telepatch::plan::{Count, Line, Sentences, count_line};
    let string_of = |o: &serde_json::Value, key: &str| -> String {
        o[key]
            .as_str()
            .unwrap_or_else(|| panic!("no string {key:?} in {o}\n{out}"))
            .to_string()
    };
    let number_of = |o: &serde_json::Value, key: &str| -> usize {
        o[key]
            .as_u64()
            .unwrap_or_else(|| panic!("no number {key:?} in {o}\n{out}")) as usize
    };
    let objects: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l:?}: {e}")))
        .collect();
    let (last, lines) = objects.split_last().expect("a closing object");
    assert_eq!(last["ev"], "plan", "{out}");
    let lines: Vec<Line> = lines
        .iter()
        .map(|o| match o["ev"].as_str() {
            Some("plan_op") => Line::Op {
                window: number_of(o, "window"),
                id: number_of(o, "id"),
                role: string_of(o, "role"),
                subject: string_of(o, "op"),
                verb: string_of(o, "verb"),
                noun: String::new(),
            },
            Some("plan_reboot") => Line::Reboot {
                window: number_of(o, "window"),
            },
            _ => panic!("neither a plan_op nor a plan_reboot: {o}\n{out}"),
        })
        .collect();
    let mut system = string_of(last, "os");
    if last["local"]
        .as_bool()
        .unwrap_or_else(|| panic!("no `local`: {out}"))
    {
        system.push_str(" (this machine)");
    }
    let warnings: Vec<String> = last["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("no `warnings`: {out}"))
        .iter()
        .map(|w| w.as_str().expect("a warning is a string").to_string())
        .collect();
    let counts: Vec<Count> = last["counts"]
        .as_array()
        .unwrap_or_else(|| panic!("no `counts`: {out}"))
        .iter()
        .map(|c| Count {
            what: string_of(c, "what"),
            n: number_of(c, "n"),
        })
        .collect();
    let said = Sentences {
        system,
        lines,
        warnings,
    };
    let mut text = vec![said.system.clone()];
    text.extend(said.text_lines());
    text.push(String::new());
    if !said.warnings.is_empty() {
        text.extend(said.warnings.iter().cloned());
        text.push(String::new());
    }
    text.push(count_line(&counts));
    text.join("\n") + "\n"
}

/// `plan --json` gives the sentences `plan` prints, as objects: the text
/// is made again from them, for a plan of a distro and of this machine.
#[test]
fn plan_json_objects_make_the_text_of_the_plan_again() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    for name in ["two_windows", "barriers", "secret_user"] {
        for distro in [Some("debian12"), None] {
            let mut a = vec!["plan", name, "--vars", &v];
            if let Some(distro) = distro {
                a.extend(["--distro", distro]);
            }
            let (text, code) = go_plan(&a);
            assert_eq!(code, 0, "{text}");
            a.push("--json");
            let (out, code) = go_plan(&a);
            assert_eq!(code, 0, "{out}");
            assert_eq!(
                text_of_plan_objects(&out),
                text,
                "{name} {distro:?}:\n{out}"
            );
            // A plan of this machine says so in `local`, not in `os`.
            let last: serde_json::Value =
                serde_json::from_str(out.lines().last().unwrap()).unwrap();
            assert_eq!(last["local"], distro.is_none(), "{out}");
            let os = last["os"].as_str().unwrap();
            let system = text.lines().next().unwrap();
            match distro {
                Some(_) => assert_eq!(system, os, "{out}"),
                None => assert_eq!(system, format!("{os} (this machine)"), "{out}"),
            }
        }
    }
}

#[test]
fn plan_json_a_reboot_barrier_is_one_plan_reboot_in_its_place() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let base = ["plan", "barriers", "--distro", "debian12", "--vars", &v];
    let mut j = base.to_vec();
    j.push("--json");
    let (out, code) = go_plan(&j);
    assert_eq!(code, 0, "{out}");
    let objects: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l:?}: {e}")))
        .collect();
    let places: Vec<String> = objects
        .iter()
        .map(|o| match o.get("window") {
            Some(w) => format!("{} {w}", o["ev"].as_str().unwrap()),
            None => o["ev"].as_str().unwrap().to_string(),
        })
        .collect();
    assert_eq!(
        places,
        [
            "plan_reboot 0",
            "plan_op 1",
            "plan_reboot 1",
            "plan_op 2",
            "plan"
        ],
        "{out}"
    );
    // A barrier is the host and the last window before it, and no more.
    assert_eq!(
        out.lines().next(),
        Some(r#"{"ev":"plan_reboot","host":"debian12","window":0}"#)
    );
    assert_eq!(
        out.lines().nth(2),
        Some(r#"{"ev":"plan_reboot","host":"debian12","window":1}"#)
    );
    // The marked op says so after its verb, and a barrier is not counted.
    assert_eq!(objects[1]["verb"], "write, needs reboot", "{out}");
    assert_eq!(
        objects[4]["counts"],
        serde_json::json!([{"what": "file", "n": 2}]),
        "{out}"
    );
    // The working view has the two barriers in the same places.
    let mut t = base.to_vec();
    t.push("--shell");
    let (shell, code) = go_plan(&t);
    assert_eq!(code, 0, "{shell}");
    let places: Vec<String> = shell
        .lines()
        .filter_map(|l| {
            if l == "-- reboot if pending --" {
                Some("reboot".to_string())
            } else {
                l.strip_prefix("window ")
                    .map(|rest| format!("window {}", rest.split(' ').next().unwrap()))
            }
        })
        .collect();
    assert_eq!(
        places,
        ["reboot", "window 1", "reboot", "window 2"],
        "{shell}"
    );
}

/// The command prints the events `telepatch::testing::plan_events` gives
/// for the same playbook, vars and distro, one per line.
#[test]
fn plan_json_prints_the_events_the_library_gives() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let host = telepatch::testing::FixtureHost::new(
        "ubuntu2404",
        telepatch::facts::os::Os::fixture("ubuntu2404").unwrap(),
        std::rc::Rc::new(Vars {
            dir: d.path().join("out"),
            greeting: "hello".into(),
        }),
    );
    for (i, name) in ["two_windows", "secret_user", "barriers"]
        .into_iter()
        .enumerate()
    {
        let (out, code) = go_plan(&[
            "plan",
            name,
            "--distro",
            "ubuntu2404",
            "--vars",
            &v,
            "--json",
        ]);
        assert_eq!(code, 0, "{out}");
        let want: String = telepatch::testing::plan_events(&plan_pbs()[i], &host)
            .iter()
            .map(|e| format!("{}\n", e.line()))
            .collect();
        assert_eq!(out, want, "{name}");
    }
}

#[test]
fn plan_json_an_error_is_one_error_object_with_the_text_faces_message() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    let bad = vars_file(&d.path().join("out"), "dir = \n");
    let cases: [&[&str]; 4] = [
        &["plan", "nosuch", "--distro", "debian12"],
        &["plan", "two_windows", "--distro", "nosuch"],
        &[
            "plan",
            "two_windows",
            "--distro",
            "debian12",
            "--vars",
            &bad,
        ],
        &["plan", "panics", "--distro", "debian12", "--vars", &v],
    ];
    for a in cases {
        let (text, text_code) = go_plan(a);
        assert_eq!(text_code, 2, "{a:?}: {text}");
        let mut j = a.to_vec();
        j.push("--json");
        let (out, code) = go_plan(&j);
        assert_eq!(code, 2, "{a:?}: {out}");
        let evs = events_of(&out);
        assert_eq!(
            evs,
            vec![Event::Error {
                exit: 2,
                message: text.strip_suffix('\n').unwrap().to_string(),
            }],
            "{a:?}"
        );
    }
}

#[test]
fn plan_without_json_prints_no_object() {
    let d = tempfile::tempdir().unwrap();
    let v = host_vars(d.path());
    // The plan's sentences.
    let (out, code) = go_plan(&["plan", "two_windows", "--vars", &v]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.lines().next().unwrap().ends_with(" (this machine)"),
        "{out}"
    );
    assert!(out.ends_with("No host contacted.\n"), "{out}");
    assert!(!out.contains("\n      | "), "{out}");
    assert!(!out.lines().any(|l| l.starts_with('{')), "{out}");
    // The working view.
    let (out, code) = go_plan(&["plan", "two_windows", "--vars", &v, "--shell"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.starts_with("note: local plan; facts assumed absent (no probes)\nhost local "),
        "{out}"
    );
    assert!(out.contains("\n      | "), "{out}");
    assert!(!out.lines().any(|l| l.starts_with('{')), "{out}");
}
