//! Live: the `fetch` value and `.from(..)` / `.unpack(..).strip(1)` on
//! ubuntu:24.04 and rockylinux/rockylinux:10, plain containers with no init,
//! through the executor over `docker exec`. Run with `just test-live fetch_`.
//!
//! No network beyond what the distro's manager needs to install `python3`
//! (and `curl` where the image has none): the files are served by
//! `python3 -m http.server` on 127.0.0.1 inside the container, written
//! there by the test (a plain file and a tar.gz with one top directory).
//!
//! * run 1 downloads both through the real `curl` (prepare says `fetched,
//!   sha256 ok`), places the file with mode 0640, unpacks the archive with
//!   `strip(1)` into a directory that held an older tree, caches both by
//!   sha256, and leaves nothing in `/tmp` or `/var/tmp/telepatch`;
//! * the server is then stopped, so run 2 can only succeed without any
//!   network call: it is `CHANGED 0`, prepare says `cached` for both, and
//!   the server's log still holds run 1's two requests;
//! * a checksum that is not the file's blocks the host before apply, with
//!   the mismatch named and no cache entry for it (run between the two, with
//!   the server still up).
//!
//! And the `binary_release` pkg source (`fetch_*_binary_release`): a
//! tarball with a JSON checksum and a single binary with a sidecar, served
//! the same way (see [`fetch_binary_release_from_a_local_server`]).
//!
//! And a host with no `curl`, `wget` or `cmp` (`fetch_*_after_the_op_that_installs_curl`):
//! a `pkg` op installing `curl`, then a `.from` and a binary release in the
//! same window; the window splits after the pkg op (see
//! [`fetch_after_the_op_that_installs_curl`]).
//!
//! And a host with `wget` and no `curl` from the start
//! (`fetch_*_wget_only`): GNU wget on Ubuntu; on Rocky, EPEL's
//! `wget2` (the `wget2-wget` shim is not in Rocky 10 or EPEL 10, so the
//! setup points `wget` at `wget2`). wget2's libwget leaves
//! `/tmp/.wget-hsts_lck_<uid>` and `/tmp/.wget-hpkp_lck_<uid>` whenever
//! it opens those databases, and it accepted `-q -O - --`, so the engine
//! line stays that form. The Rocky `wget` is a wrapper that adds
//! `--no-local-db` (GNU wget has no such flag and leaves no lock files).
//! A `.from` with a sha256 and a binary release with `Latest::text` and
//! `Sum::json` through that `wget` alone (see [`fetch_with_wget_only`]).

use std::cell::RefCell;
use std::process::Stdio;
use std::rc::Rc;

use telepatch::executor::{HostSpec, RunOpts, Stdout, Target, run};
use telepatch::ops::pkg::{BinaryRelease, Latest, Sum};
use telepatch::report::{FetchState, HostStatus, Report};
use telepatch::{Host, Playbook, PlaybookFuture};
use telepatch_harness::{Case, Context};

use super::{Container, case};

const PORT: u16 = 8765;

#[derive(Clone)]
struct V {
    install: Vec<String>,
    plain_sum: String,
    tgz_sum: String,
}

fn pb_install(h: Host<V>) -> PlaybookFuture {
    Box::pin(async move {
        h.pkg(h.vars.install.clone());
        Ok(())
    })
}

fn pb_fetch(h: Host<V>) -> PlaybookFuture {
    Box::pin(async move {
        let plain = h
            .fetch(format!("http://127.0.0.1:{PORT}/plain.txt"))
            .sha256(&h.vars.plain_sum);
        h.file("/etc/tp-fetch.txt").from(&plain).mode(0o640);
        let tgz = h
            .fetch(format!("http://127.0.0.1:{PORT}/dataset.tgz"))
            .sha256(&h.vars.tgz_sum);
        h.file("/srv/dataset").unpack(tgz).strip(1);
        Ok(())
    })
}

fn pb_bad(h: Host<V>) -> PlaybookFuture {
    Box::pin(async move {
        // a sum that is not the file's; the file exists on the server
        let bad = h
            .fetch(format!("http://127.0.0.1:{PORT}/plain.txt"))
            .sha256("0".repeat(64));
        h.file("/etc/tp-bad.txt").from(bad);
        Ok(())
    })
}

fn go(
    ctr: &Container,
    name: &'static str,
    v: &V,
    f: fn(Host<V>) -> PlaybookFuture,
) -> (Report, String) {
    let pb = Playbook::new(name, f);
    let out = Rc::new(RefCell::new(String::new()));
    let r = run(
        &pb,
        vec![HostSpec {
            groups: Vec::new(),
            name: "c".into(),
            target: Target::Docker(ctr.transport().container("c", &ctr.name)),
            vars: v.clone(),
        }],
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
    );
    let text = out.borrow().clone();
    println!("{text}\n{}", r.render());
    (r, text)
}

/// `docker exec <ctr> sh -c <script>`: (rc, stdout).
fn exec(ctr: &Container, script: &str) -> (i32, String) {
    let o = ctr
        .docker()
        .args(["exec", &ctr.name, "sh", "-c", script])
        .stdin(Stdio::null())
        .output()
        .expect("docker exec");
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).trim().to_string(),
    )
}

fn fetch_from_a_local_server(cx: &mut Context, image: &str) {
    let ctr = Container::start(cx, image);
    // what the image lacks: python3 for the server, curl for the engine
    let (rc, _) = exec(&ctr, "command -v curl");
    let mut v = V {
        install: vec!["python3".into()],
        plain_sum: String::new(),
        tgz_sum: String::new(),
    };
    if rc != 0 {
        v.install.push("curl".into());
    }
    let (r, out) = go(&ctr, "install", &v, pb_install);
    assert_eq!(r.exit_code(), 0, "install:\n{out}\n{}", r.render());
    for t in ["curl", "python3", "tar", "sha256sum"] {
        let (rc, _) = exec(&ctr, &format!("command -v {t}"));
        assert_eq!(rc, 0, "{image}: {t} is on the host");
    }

    // the served files, and a server on 127.0.0.1
    let (rc, o) = exec(
        &ctr,
        "mkdir -p /srv/www/ds/pkg-1.0/bin && printf 'served by the test\\n' > /srv/www/plain.txt \
         && printf 'readme\\n' > /srv/www/ds/pkg-1.0/README && printf '#!/bin/sh\\n' > /srv/www/ds/pkg-1.0/bin/tool \
         && chmod 755 /srv/www/ds/pkg-1.0/bin/tool && tar -czf /srv/www/dataset.tgz -C /srv/www/ds pkg-1.0",
    );
    assert_eq!(rc, 0, "writing the served files: {o}");
    let (_, plain) = exec(&ctr, "sha256sum /srv/www/plain.txt | cut -d' ' -f1");
    let (_, tgz) = exec(&ctr, "sha256sum /srv/www/dataset.tgz | cut -d' ' -f1");
    v.plain_sum = plain.clone();
    v.tgz_sum = tgz.clone();
    let o = ctr
        .docker()
        .args([
            "exec",
            "-d",
            &ctr.name,
            "sh",
            "-c",
            &format!(
                "cd /srv/www && echo $$ > /srv/httpd.pid && exec python3 -m http.server {PORT} --bind 127.0.0.1 > /srv/httpd.log 2>&1"
            ),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("docker exec -d");
    assert!(o.status.success(), "starting the server");
    let (rc, o) = exec(
        &ctr,
        &format!(
            "for i in $(seq 1 50); do curl -fsS -o /dev/null http://127.0.0.1:{PORT}/plain.txt && exit 0; sleep 0.2; done; exit 1"
        ),
    );
    assert_eq!(rc, 0, "the server did not come up: {o}");
    // that readiness probe is one request; count from here
    let requests = |ctr: &Container| {
        exec(ctr, "grep -c '\"GET /' /srv/httpd.log")
            .1
            .parse::<usize>()
            .unwrap_or(0)
    };
    let before = requests(&ctr);

    // an older tree is there; /tmp and the staging dir start empty
    let (_, _) = exec(
        &ctr,
        "mkdir -p /srv/dataset/old && echo x > /srv/dataset/old/leftover && echo stale > /srv/dataset/README",
    );
    let (_, tmp_before) = exec(&ctr, "ls -A /tmp");

    // run 1
    let (r1, out1) = go(&ctr, "fetch", &v, pb_fetch);
    assert_eq!(r1.exit_code(), 0, "run 1:\n{out1}\n{}", r1.render());
    assert_eq!(r1.hosts[0].status, HostStatus::Changed, "{}", r1.render());
    for u in ["plain.txt", "dataset.tgz"] {
        let l = format!("== c [prepare] fetch http://127.0.0.1:{PORT}/{u}: fetched, sha256 ok ==");
        assert!(out1.contains(&l), "{l}\n{out1}");
    }
    assert!(
        r1.hosts[0]
            .fetches
            .iter()
            .all(|f| f.state == FetchState::Fetched),
        "{}",
        r1.render()
    );
    assert_eq!(requests(&ctr) - before, 2, "run 1 made two requests");
    let (_, body) = exec(&ctr, "cat /etc/tp-fetch.txt");
    assert_eq!(body, "served by the test");
    let (_, m) = exec(&ctr, "stat -c %a /etc/tp-fetch.txt");
    assert_eq!(m, "640");
    let (rc, _) = exec(
        &ctr,
        "test -f /srv/dataset/README && test -x /srv/dataset/bin/tool && ! test -e /srv/dataset/old && ! test -e /srv/dataset/pkg-1.0",
    );
    assert_eq!(rc, 0, "unpacked with strip(1), replacing the old tree");
    let (_, body) = exec(&ctr, "cat /srv/dataset/README");
    assert_eq!(body, "readme");
    let (_, cache) = exec(&ctr, "ls /var/cache/telepatch/sha256");
    let mut want = [plain.clone(), tgz.clone()];
    want.sort();
    assert_eq!(cache, want.join("\n"), "cached by sha256");
    let (_, stage) = exec(&ctr, "ls -A /var/tmp/telepatch 2>/dev/null");
    assert_eq!(stage, "", "the staging dir is cleaned");
    let (_, tmp_after) = exec(&ctr, "ls -A /tmp");
    assert_eq!(tmp_after, tmp_before, "nothing left in /tmp");
    let (_, near) = exec(&ctr, "ls -A /etc /srv | grep '\\.tp' || true");
    assert_eq!(
        near, "",
        "no candidate or sibling temp left beside a target"
    );

    // a wrong checksum blocks before apply, with no cache entry (the server
    // is still up: the download works and the sum is what fails)
    let (r3, out3) = go(&ctr, "bad", &v, pb_bad);
    let HostStatus::Blocked(why) = &r3.hosts[0].status else {
        panic!("{:?}\n{out3}", r3.hosts[0].status);
    };
    assert_eq!(
        why,
        &format!(
            "fetch http://127.0.0.1:{PORT}/plain.txt: sha256 mismatch: want {} got {plain} (window 1)",
            "0".repeat(64)
        )
    );
    let (rc, _) = exec(&ctr, "test -e /etc/tp-bad.txt");
    assert_ne!(rc, 0, "nothing was applied");
    let (_, cache) = exec(&ctr, "ls /var/cache/telepatch/sha256");
    assert_eq!(cache, want.join("\n"), "no entry for the wrong sum");
    let (_, stage) = exec(&ctr, "ls -A /var/tmp/telepatch 2>/dev/null");
    assert_eq!(stage, "", "the staging dir is cleaned");

    // the server goes away: run 2 can only pass with no network call
    let (rc, o) = exec(&ctr, "kill $(cat /srv/httpd.pid)");
    assert_eq!(rc, 0, "stopping the server: {o}");
    let (rc, _) = exec(
        &ctr,
        &format!(
            "sleep 1; ! curl -fsS -o /dev/null --max-time 2 http://127.0.0.1:{PORT}/plain.txt"
        ),
    );
    assert_eq!(rc, 0, "the server is down");
    let (r2, out2) = go(&ctr, "fetch", &v, pb_fetch);
    assert_eq!(r2.exit_code(), 0, "run 2:\n{out2}\n{}", r2.render());
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    for o in &r2.hosts[0].ops {
        assert!(!o.changed, "run 2 changed {}: {}", o.id, o.desc);
    }
    for u in ["plain.txt", "dataset.tgz"] {
        let l = format!("== c [prepare] fetch http://127.0.0.1:{PORT}/{u}: cached ==");
        assert!(out2.contains(&l), "{l}\n{out2}");
    }
    assert_eq!(requests(&ctr) - before, 3, "run 2 made no request");
}

/// The `binary_release` pkg source against the same kind of server: a
/// tarball (`tool-<v>.linux-<arch>.tar.gz`, top directory `tool-<v>/`
/// holding `bin/tool`, which prints `tool version <v>`) checked by a JSON
/// document in go.dev's `?mode=json` layout, with `{version}` from a
/// `VERSION` text file; and a single binary (`linux-<arch>/one`) checked by a
/// `.sha256sum` sidecar, with no `{version}`, so latest follows the
/// published checksum. Run 1 installs both, run 2 is `CHANGED 0` with no
/// download (only `VERSION` and the sidecar are read), run 3, after the
/// server publishes 1.2.4 and a new `one`, upgrades both.
#[derive(Clone)]
struct B;

fn pb_binary_release(h: Host<B>) -> PlaybookFuture {
    Box::pin(async move {
        let base = format!("http://127.0.0.1:{PORT}");
        h.pkg(["tool"])
            .binary_release(
                BinaryRelease::new()
                    .url(format!("{base}/tool-{{version}}.linux-{{arch}}.tar.gz"))
                    .sha256(Sum::json(
                        format!("{base}/releases.json"),
                        "filename",
                        "sha256",
                    ))
                    .unpack_to("/opt/tool")
                    .strip(1)
                    .bin("/opt/tool/bin/tool")
                    .version("tool --version")
                    .latest(Latest::text(format!("{base}/VERSION"))),
            )
            .latest();
        h.pkg(["one"])
            .binary_release(
                BinaryRelease::new()
                    .url(format!("{base}/linux-{{arch}}/one"))
                    .sha256(Sum::sidecar(".sha256sum"))
                    .bin("/usr/local/bin/tp-one"),
            )
            .latest();
        Ok(())
    })
}

fn go_b(ctr: &Container) -> (Report, String) {
    let pb = Playbook::new("binary_release", pb_binary_release);
    let out = Rc::new(RefCell::new(String::new()));
    let r = run(
        &pb,
        vec![HostSpec {
            groups: Vec::new(),
            name: "c".into(),
            target: Target::Docker(ctr.transport().container("c", &ctr.name)),
            vars: B,
        }],
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
    );
    let text = out.borrow().clone();
    println!("{text}\n{}", r.render());
    (r, text)
}

/// Publish tool `<v>` and a `one` printing `one <n>` on the server; the
/// sums of the tarball and of `one`.
fn publish(ctr: &Container, arch: &str, v: &str, n: u32) -> (String, String) {
    let (rc, o) = exec(
        ctr,
        &format!(
            "set -e; d=/srv/src/tool-{v}; mkdir -p $d/bin /srv/www/linux-{arch}; \
             printf '#!/bin/sh\\necho \"tool version {v}\"\\n' > $d/bin/tool; chmod 755 $d/bin/tool; \
             tar -czf /srv/www/tool-{v}.linux-{arch}.tar.gz -C /srv/src tool-{v}; \
             printf 'v{v}\\n' > /srv/www/VERSION; \
             s=$(sha256sum /srv/www/tool-{v}.linux-{arch}.tar.gz | cut -d' ' -f1); \
             printf '[\\n {{\\n  \"version\": \"tool{v}\",\\n  \"stable\": true,\\n  \"files\": [\\n   {{\\n    \"filename\": \"tool-{v}.linux-{arch}.tar.gz\",\\n    \"os\": \"linux\",\\n    \"sha256\": \"%s\",\\n    \"kind\": \"archive\"\\n   }}\\n  ]\\n }}\\n]\\n' \"$s\" > /srv/www/releases.json; \
             printf '#!/bin/sh\\necho one {n}\\n' > /srv/www/linux-{arch}/one; \
             (cd /srv/www/linux-{arch} && sha256sum one > one.sha256sum)"
        ),
    );
    assert_eq!(rc, 0, "publishing {v}: {o}");
    let (_, t) = exec(
        ctr,
        &format!("sha256sum /srv/www/tool-{v}.linux-{arch}.tar.gz | cut -d' ' -f1"),
    );
    let (_, one) = exec(
        ctr,
        &format!("sha256sum /srv/www/linux-{arch}/one | cut -d' ' -f1"),
    );
    (t, one)
}

fn fetch_binary_release_from_a_local_server(cx: &mut Context, image: &str) {
    let ctr = Container::start(cx, image);
    let (rc, _) = exec(&ctr, "command -v curl");
    let mut v = V {
        install: vec!["python3".into()],
        plain_sum: String::new(),
        tgz_sum: String::new(),
    };
    if rc != 0 {
        v.install.push("curl".into());
    }
    let (r, out) = go(&ctr, "install", &v, pb_install);
    assert_eq!(r.exit_code(), 0, "install:\n{out}\n{}", r.render());
    let (_, machine) = exec(&ctr, "uname -m");
    let arch = match machine.as_str() {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        m => panic!("no default {{arch}} for {m}"),
    }
    .to_string();
    let (t1, o1) = publish(&ctr, &arch, "1.2.3", 1);
    let o = ctr
        .docker()
        .args([
            "exec",
            "-d",
            &ctr.name,
            "sh",
            "-c",
            &format!(
                "cd /srv/www && exec python3 -m http.server {PORT} --bind 127.0.0.1 > /srv/httpd.log 2>&1"
            ),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("docker exec -d");
    assert!(o.status.success(), "starting the server");
    let (rc, o) = exec(
        &ctr,
        &format!(
            "for i in $(seq 1 50); do curl -fsS -o /dev/null http://127.0.0.1:{PORT}/VERSION && exit 0; sleep 0.2; done; exit 1"
        ),
    );
    assert_eq!(rc, 0, "the server did not come up: {o}");
    let gets = |ctr: &Container, path: &str| {
        exec(ctr, &format!("grep -c '\"GET {path} ' /srv/httpd.log"))
            .1
            .parse::<usize>()
            .unwrap_or(0)
    };
    let (_, tmp_before) = exec(&ctr, "ls -A /tmp");
    let tarball = |v: &str| format!("/tool-{v}.linux-{arch}.tar.gz");
    let one = format!("/linux-{arch}/one");

    // run 1: both installed
    let (r1, out1) = go_b(&ctr);
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "run 1:\n{out1}\n{}",
        r1.render()
    );
    for l in [
        "== c [prepare] pkg[binary_release] tool: not installed, 1.2.3 wanted; fetched, sha256 ok =="
            .to_string(),
        format!(
            "== c [prepare] pkg[binary_release] one: not installed, sha256 {} wanted; fetched, sha256 ok ==",
            &o1[..12]
        ),
    ] {
        assert!(out1.contains(&l), "{l}\n{out1}");
    }
    assert_eq!(exec(&ctr, "/opt/tool/bin/tool").1, "tool version 1.2.3");
    assert_eq!(exec(&ctr, "/usr/local/bin/tp-one").1, "one 1");
    assert_eq!(exec(&ctr, "stat -c %a /usr/local/bin/tp-one").1, "755");
    let (_, cache) = exec(&ctr, "ls /var/cache/telepatch/sha256");
    assert!(
        cache.contains(&t1) && cache.contains(&o1),
        "cached: {cache}"
    );
    assert_eq!((gets(&ctr, &tarball("1.2.3")), gets(&ctr, &one)), (1, 1));

    // run 2: settled; only VERSION and the sidecar are read
    let (r2, out2) = go_b(&ctr);
    assert_eq!(
        r2.hosts[0].status,
        HostStatus::Ok,
        "run 2:\n{out2}\n{}",
        r2.render()
    );
    for o in &r2.hosts[0].ops {
        assert!(!o.changed, "run 2 changed {}: {}", o.id, o.desc);
    }
    assert!(!out2.contains("[prepare] pkg[binary_release]"), "{out2}");
    assert_eq!(
        (gets(&ctr, &tarball("1.2.3")), gets(&ctr, &one)),
        (1, 1),
        "run 2 downloaded nothing"
    );
    assert_eq!(gets(&ctr, "/releases.json"), 1, "nor read the checksums");

    // run 3: 1.2.4 and a new `one` are published
    let (_, o2) = publish(&ctr, &arch, "1.2.4", 2);
    let (r3, out3) = go_b(&ctr);
    assert_eq!(
        r3.hosts[0].status,
        HostStatus::Changed,
        "run 3:\n{out3}\n{}",
        r3.render()
    );
    for l in [
        "== c [prepare] pkg[binary_release] tool: 1.2.3 installed, 1.2.4 wanted; fetched, sha256 ok =="
            .to_string(),
        format!(
            "== c [prepare] pkg[binary_release] one: installed, sha256 {} wanted; fetched, sha256 ok ==",
            &o2[..12]
        ),
    ] {
        assert!(out3.contains(&l), "{l}\n{out3}");
    }
    assert_eq!(exec(&ctr, "/opt/tool/bin/tool").1, "tool version 1.2.4");
    assert_eq!(exec(&ctr, "/usr/local/bin/tp-one").1, "one 2");
    let (rc, _) = exec(
        &ctr,
        "test -f /opt/tool/.telepatch-fetch && ! test -e /opt/tool/tool-1.2.4",
    );
    assert_eq!(rc, 0, "unpacked with strip(1)");

    let (_, stage) = exec(&ctr, "ls -A /var/tmp/telepatch 2>/dev/null");
    assert_eq!(stage, "", "the staging dir is cleaned");
    let (_, tmp_after) = exec(&ctr, "ls -A /tmp");
    assert_eq!(tmp_after, tmp_before, "nothing left in /tmp");
    let (_, near) = exec(&ctr, "ls -A /opt /usr/local/bin | grep '\\.tp' || true");
    assert_eq!(near, "", "no candidate or old tree left beside a target");
}

fn fetch_ubuntu_binary_release(cx: &mut Context) {
    fetch_binary_release_from_a_local_server(cx, "ubuntu:24.04");
}

fn fetch_rocky_binary_release(cx: &mut Context) {
    fetch_binary_release_from_a_local_server(cx, "rockylinux/rockylinux:10");
}

fn fetch_ubuntu_from_a_local_server(cx: &mut Context) {
    fetch_from_a_local_server(cx, "ubuntu:24.04");
}

fn fetch_rocky_from_a_local_server(cx: &mut Context) {
    fetch_from_a_local_server(cx, "rockylinux/rockylinux:10");
}

/// A host with no `curl`, `wget` or `cmp`: one window holds a `pkg`
/// op installing `curl`, then a `.from` and a binary release served from
/// the container. Prepare finds no downloader, so the window splits after
/// the pkg op: `curl` is installed as window 1, and the download and the
/// release run as window 2 with the curl just installed.
#[derive(Clone)]
struct T {
    plain_sum: String,
}

fn pb_after_curl(h: Host<T>) -> PlaybookFuture {
    Box::pin(async move {
        let base = format!("http://127.0.0.1:{PORT}");
        h.pkg(["curl"]);
        let plain = h
            .fetch(format!("{base}/plain.txt"))
            .sha256(&h.vars.plain_sum);
        h.file("/etc/tp-after-curl.txt").from(&plain);
        h.pkg(["tool"])
            .binary_release(
                BinaryRelease::new()
                    .url(format!("{base}/tool-{{version}}.linux-{{arch}}.tar.gz"))
                    .sha256(Sum::json(
                        format!("{base}/releases.json"),
                        "filename",
                        "sha256",
                    ))
                    .unpack_to("/opt/tool")
                    .strip(1)
                    .bin("/opt/tool/bin/tool")
                    .version("tool --version")
                    .latest(Latest::text(format!("{base}/VERSION"))),
            )
            .latest();
        Ok(())
    })
}

fn fetch_after_the_op_that_installs_curl(cx: &mut Context, image: &str) {
    let ctr = Container::start(cx, image);
    // python3 for the server, installed while the image's own curl (if
    // any) is still there
    let v = V {
        install: vec!["python3".into()],
        plain_sum: String::new(),
        tgz_sum: String::new(),
    };
    let (r, out) = go(&ctr, "install", &v, pb_install);
    assert_eq!(r.exit_code(), 0, "install:\n{out}\n{}", r.render());
    // then no curl, wget or cmp: the packages removed (Rocky's
    // curl-minimal provides `curl`, so it goes too, without its libcurl
    // that dnf needs), and the cmp binary deleted (diffutils is essential
    // on Ubuntu)
    let (rc, o) = exec(
        &ctr,
        "if command -v dpkg >/dev/null 2>&1; then \
           for p in curl wget; do if dpkg -s $p >/dev/null 2>&1; then dpkg --purge --force-depends $p || exit 1; fi; done; \
         else \
           for p in curl curl-minimal wget wget2 wget2-wget; do if rpm -q $p >/dev/null 2>&1; then rpm -e --nodeps $p || exit 1; fi; done; \
         fi; rm -f /usr/bin/cmp /bin/cmp",
    );
    assert_eq!(rc, 0, "removing curl, wget and cmp: {o}");
    for t in ["curl", "wget", "cmp"] {
        let (rc, _) = exec(&ctr, &format!("command -v {t}"));
        assert_ne!(rc, 0, "{image}: {t} is gone");
    }

    let (_, machine) = exec(&ctr, "uname -m");
    let arch = match machine.as_str() {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        m => panic!("no default {{arch}} for {m}"),
    }
    .to_string();
    let (rc, o) = exec(
        &ctr,
        "mkdir -p /srv/www && printf 'served by the test\\n' > /srv/www/plain.txt",
    );
    assert_eq!(rc, 0, "writing the served file: {o}");
    let (_, plain) = exec(&ctr, "sha256sum /srv/www/plain.txt | cut -d' ' -f1");
    let (t1, _) = publish(&ctr, &arch, "1.2.3", 1);
    let o = ctr
        .docker()
        .args([
            "exec",
            "-d",
            &ctr.name,
            "sh",
            "-c",
            &format!(
                "cd /srv/www && exec python3 -m http.server {PORT} --bind 127.0.0.1 > /srv/httpd.log 2>&1"
            ),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("docker exec -d");
    assert!(o.status.success(), "starting the server");
    // readiness without curl: python3's urllib
    let (rc, o) = exec(
        &ctr,
        &format!(
            "for i in $(seq 1 50); do python3 -c 'import urllib.request; urllib.request.urlopen(\"http://127.0.0.1:{PORT}/VERSION\")' 2>/dev/null && exit 0; sleep 0.2; done; exit 1"
        ),
    );
    assert_eq!(rc, 0, "the server did not come up: {o}");
    let (_, tmp_before) = exec(&ctr, "ls -A /tmp");

    let pb = Playbook::new("after_curl", pb_after_curl);
    let out = Rc::new(RefCell::new(String::new()));
    let r = run(
        &pb,
        vec![HostSpec {
            groups: Vec::new(),
            name: "c".into(),
            target: Target::Docker(ctr.transport().container("c", &ctr.name)),
            vars: T {
                plain_sum: plain.clone(),
            },
        }],
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
    );
    let out = out.borrow().clone();
    println!("{out}\n{}", r.render());
    assert_eq!(
        r.hosts[0].status,
        HostStatus::Changed,
        "{out}\n{}",
        r.render()
    );
    let split = "== c [prepare] window 1: neither curl nor wget is on the host; split after #0 (pkg curl): #1 runs in window 2 ==";
    let at = out.find(split).unwrap_or_else(|| panic!("{split}\n{out}"));
    for l in [
        format!("== c [prepare] fetch http://127.0.0.1:{PORT}/plain.txt: fetched, sha256 ok =="),
        "== c [prepare] pkg[binary_release] tool: not installed, 1.2.3 wanted; fetched, sha256 ok =="
            .to_string(),
    ] {
        let i = out.find(&l).unwrap_or_else(|| panic!("{l}\n{out}"));
        assert!(i > at, "{l} comes after the split:\n{out}");
    }
    assert!(
        r.hosts[0].fetches.iter().all(|f| f.window == 2),
        "{}",
        r.render()
    );
    assert_eq!(
        r.hosts[0]
            .ops
            .iter()
            .map(|o| (o.id, o.changed))
            .collect::<Vec<_>>(),
        [(0, true), (1, true), (2, true)],
        "{}",
        r.render()
    );
    let (rc, _) = exec(&ctr, "command -v curl");
    assert_eq!(rc, 0, "the pkg op installed curl");
    assert_eq!(
        exec(&ctr, "cat /etc/tp-after-curl.txt").1,
        "served by the test"
    );
    assert_eq!(exec(&ctr, "/opt/tool/bin/tool").1, "tool version 1.2.3");
    let (_, cache) = exec(&ctr, "ls /var/cache/telepatch/sha256");
    assert!(
        cache.contains(&plain) && cache.contains(&t1),
        "cached: {cache}"
    );
    let (_, stage) = exec(&ctr, "ls -A /var/tmp/telepatch 2>/dev/null");
    assert_eq!(stage, "", "the staging dir is cleaned");
    let (_, tmp_after) = exec(&ctr, "ls -A /tmp");
    assert_eq!(tmp_after, tmp_before, "nothing left in /tmp");
    assert!(!out.contains("command not found"), "{out}");
}

fn fetch_ubuntu_after_the_op_that_installs_curl(cx: &mut Context) {
    fetch_after_the_op_that_installs_curl(cx, "ubuntu:24.04");
}

fn fetch_rocky_after_the_op_that_installs_curl(cx: &mut Context) {
    fetch_after_the_op_that_installs_curl(cx, "rockylinux/rockylinux:10");
}

/// Rocky 10's own `wget` is GNU wget. EPEL 10 ships `wget2` as
/// `/usr/bin/wget2` and does not ship `wget2-wget` (the Fedora shim that
/// replaces `/usr/bin/wget`). The engine calls `wget`, so this points
/// `wget` at `wget2` after removing curl and any GNU wget. libcurl stays.
///
/// wget2 2.2.0 accepts `wget -q -O - --` and still creates
/// `/tmp/.wget-hsts_lck_<uid>` and `/tmp/.wget-hpkp_lck_<uid>` (libwget
/// locks those databases under `$TMPDIR` or `/tmp` and does not unlink
/// them). `--no-local-db` skips the databases. GNU wget has no such flag
/// and does not leave the files, so the shared engine line is unchanged
/// and only this wrapper adds the flag.
const ROCKY_WGET2: &str = r#"
set -e
if ! rpm -q epel-release >/dev/null 2>&1; then
  dnf install -y epel-release
fi
if ! dnf install -y wget2-wget; then
  dnf install -y wget2
fi
for p in curl curl-minimal; do
  if rpm -q "$p" >/dev/null 2>&1; then rpm -e --nodeps "$p"; fi
done
command -v wget2 >/dev/null 2>&1
if rpm -q wget >/dev/null 2>&1; then
  rpm -e --nodeps wget
fi
# replace, do not write through a symlink onto wget2 itself
rm -f /usr/bin/wget
w2=$(command -v wget2)
printf '%s\n' '#!/bin/sh' "exec $(printf '%q' "$w2") --no-local-db \"\$@\"" > /usr/bin/wget
chmod 755 /usr/bin/wget
wget --version | head -n 1 | grep -qi wget2
"#;

/// A host with `wget` and no `curl`. `wget_pkg`, when set, is
/// installed with `python3` while the image's own tools are still there;
/// `after` is a shell setup that runs next (Rocky: EPEL `wget2`). Then
/// every `curl` package is removed (keeping libcurl, which dnf needs),
/// and `command -v curl` must fail. The `.from` and the binary release
/// then run through `wget` in a single window (no split: wget was there
/// from the start), and a second run changes nothing.
fn fetch_with_wget_only(
    cx: &mut Context,
    image: &str,
    wget_pkg: Option<&str>,
    after: Option<&str>,
) {
    let ctr = Container::start(cx, image);
    let mut install = vec!["python3".to_string()];
    if let Some(pkg) = wget_pkg {
        install.push(pkg.to_string());
    }
    let v = V {
        install,
        plain_sum: String::new(),
        tgz_sum: String::new(),
    };
    let (r, out) = go(&ctr, "install", &v, pb_install);
    assert_eq!(r.exit_code(), 0, "install:\n{out}\n{}", r.render());
    if let Some(script) = after {
        let (rc, o) = exec(&ctr, script);
        assert_eq!(rc, 0, "{image}: wget setup:\n{o}");
    }
    // remove only the curl packages rpm / dpkg find; libcurl stays
    let (rc, o) = exec(
        &ctr,
        "if command -v dpkg >/dev/null 2>&1; then \
           for p in curl; do if dpkg -s $p >/dev/null 2>&1; then dpkg --purge --force-depends $p || exit 1; fi; done; \
         else \
           for p in curl curl-minimal; do if rpm -q $p >/dev/null 2>&1; then rpm -e --nodeps $p || exit 1; fi; done; \
         fi",
    );
    assert_eq!(rc, 0, "removing curl: {o}");
    let (rc, _) = exec(&ctr, "command -v curl");
    assert_ne!(rc, 0, "{image}: curl is gone");
    let (rc, o) = exec(&ctr, "command -v wget");
    assert_eq!(rc, 0, "{image}: wget is on the host: {o}");
    let (_, ver) = exec(&ctr, "wget --version | head -n 1");
    println!("{image}: {ver}");

    let (_, machine) = exec(&ctr, "uname -m");
    let arch = match machine.as_str() {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        m => panic!("no default {{arch}} for {m}"),
    }
    .to_string();
    let (rc, o) = exec(
        &ctr,
        "mkdir -p /srv/www && printf 'served by the test\\n' > /srv/www/plain.txt",
    );
    assert_eq!(rc, 0, "writing the served file: {o}");
    let (_, plain) = exec(&ctr, "sha256sum /srv/www/plain.txt | cut -d' ' -f1");
    let (t1, _) = publish(&ctr, &arch, "1.2.3", 1);
    let o = ctr
        .docker()
        .args([
            "exec",
            "-d",
            &ctr.name,
            "sh",
            "-c",
            &format!(
                "cd /srv/www && exec python3 -m http.server {PORT} --bind 127.0.0.1 > /srv/httpd.log 2>&1"
            ),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("docker exec -d");
    assert!(o.status.success(), "starting the server");
    // readiness without curl: python3's urllib
    let (rc, o) = exec(
        &ctr,
        &format!(
            "for i in $(seq 1 50); do python3 -c 'import urllib.request; urllib.request.urlopen(\"http://127.0.0.1:{PORT}/VERSION\")' 2>/dev/null && exit 0; sleep 0.2; done; exit 1"
        ),
    );
    assert_eq!(rc, 0, "the server did not come up: {o}");
    let (_, tmp_before) = exec(&ctr, "ls -A /tmp");

    let run_once = || {
        let pb = Playbook::new("wget_only", pb_wget_only);
        let out = Rc::new(RefCell::new(String::new()));
        let r = run(
            &pb,
            vec![HostSpec {
                groups: Vec::new(),
                name: "c".into(),
                target: Target::Docker(ctr.transport().container("c", &ctr.name)),
                vars: T {
                    plain_sum: plain.clone(),
                },
            }],
            RunOpts {
                stdout: Stdout::Capture(out.clone()),
                ..Default::default()
            },
        );
        let text = out.borrow().clone();
        println!("{text}\n{}", r.render());
        (r, text)
    };

    // run 1: both through wget, in one window
    let (r1, out1) = run_once();
    assert_eq!(
        r1.hosts[0].status,
        HostStatus::Changed,
        "run 1:\n{out1}\n{}",
        r1.render()
    );
    assert!(!out1.contains("neither curl nor wget"), "{out1}");
    assert!(!out1.contains("split after"), "no window split:\n{out1}");
    for l in [
        format!("== c [prepare] fetch http://127.0.0.1:{PORT}/plain.txt: fetched, sha256 ok =="),
        "== c [prepare] pkg[binary_release] tool: not installed, 1.2.3 wanted; fetched, sha256 ok =="
            .to_string(),
    ] {
        assert!(out1.contains(&l), "{l}\n{out1}");
    }
    assert!(
        r1.hosts[0].fetches.iter().all(|f| f.window == 1),
        "{}",
        r1.render()
    );
    let (rc, _) = exec(&ctr, "command -v curl");
    assert_ne!(rc, 0, "nothing brought curl back");
    assert_eq!(
        exec(&ctr, "cat /etc/tp-wget-only.txt").1,
        "served by the test"
    );
    assert_eq!(exec(&ctr, "/opt/tool/bin/tool").1, "tool version 1.2.3");
    let (_, cache) = exec(&ctr, "ls /var/cache/telepatch/sha256");
    assert!(
        cache.contains(&plain) && cache.contains(&t1),
        "cached: {cache}"
    );

    // run 2: settled
    let (r2, out2) = run_once();
    assert_eq!(
        r2.hosts[0].status,
        HostStatus::Ok,
        "run 2:\n{out2}\n{}",
        r2.render()
    );
    for o in &r2.hosts[0].ops {
        assert!(!o.changed, "run 2 changed {}: {}", o.id, o.desc);
    }

    let (_, stage) = exec(&ctr, "ls -A /var/tmp/telepatch 2>/dev/null");
    assert_eq!(stage, "", "the staging dir is cleaned");
    let (_, tmp_after) = exec(&ctr, "ls -A /tmp");
    assert_eq!(tmp_after, tmp_before, "nothing left in /tmp");
    assert!(!out1.contains("command not found"), "{out1}");
    assert!(!out2.contains("command not found"), "{out2}");
}

fn pb_wget_only(h: Host<T>) -> PlaybookFuture {
    Box::pin(async move {
        let base = format!("http://127.0.0.1:{PORT}");
        let plain = h
            .fetch(format!("{base}/plain.txt"))
            .sha256(&h.vars.plain_sum);
        h.file("/etc/tp-wget-only.txt").from(&plain);
        h.pkg(["tool"])
            .binary_release(
                BinaryRelease::new()
                    .url(format!("{base}/tool-{{version}}.linux-{{arch}}.tar.gz"))
                    .sha256(Sum::json(
                        format!("{base}/releases.json"),
                        "filename",
                        "sha256",
                    ))
                    .unpack_to("/opt/tool")
                    .strip(1)
                    .bin("/opt/tool/bin/tool")
                    .version("tool --version")
                    .latest(Latest::text(format!("{base}/VERSION"))),
            )
            .latest();
        Ok(())
    })
}

/// A `.deb` built in the container with `dpkg-deb`, served on 127.0.0.1,
/// installed by `h.pkg([name]).from(deb).pin(v)`. Run 1 installs it through
/// apt; run 2, with the server down, changes nothing and leaves the cache.
/// Nothing of the install is left in `/tmp` or the staging directory.
#[derive(Clone)]
struct DebVars {
    sum: String,
}

fn pb_deb(h: Host<DebVars>) -> PlaybookFuture {
    Box::pin(async move {
        let deb = h
            .fetch(format!(
                "http://127.0.0.1:{PORT}/telepatch-keyring_1.2.3_all.deb"
            ))
            .sha256(&h.vars.sum);
        h.pkg(["telepatch-keyring"]).from(&deb).pin("1.2.3");
        Ok(())
    })
}

fn go_deb(ctr: &Container, name: &'static str, v: &DebVars) -> (Report, String) {
    let pb = Playbook::new(name, pb_deb);
    let out = Rc::new(RefCell::new(String::new()));
    let r = run(
        &pb,
        vec![HostSpec {
            groups: Vec::new(),
            name: "c".into(),
            target: Target::Docker(ctr.transport().container("c", &ctr.name)),
            vars: v.clone(),
        }],
        RunOpts {
            stdout: Stdout::Capture(out.clone()),
            ..Default::default()
        },
    );
    let text = out.borrow().clone();
    println!("{text}\n{}", r.render());
    (r, text)
}

fn fetch_ubuntu_pkg_from_a_deb(cx: &mut Context) {
    let ctr = Container::start(cx, "ubuntu:24.04");
    let (rc, _) = exec(&ctr, "command -v curl");
    let mut install = vec!["python3".to_string()];
    if rc != 0 {
        install.push("curl".into());
    }
    let (r, out) = go(
        &ctr,
        "install",
        &V {
            install,
            plain_sum: String::new(),
            tgz_sum: String::new(),
        },
        pb_install,
    );
    assert_eq!(r.exit_code(), 0, "install:\n{out}\n{}", r.render());

    let (rc, o) = exec(
        &ctr,
        "rm -rf /srv/www && mkdir -p /srv/www/src/DEBIAN /srv/www/src/usr/share/telepatch-keyring \
         && printf 'installed\\n' > /srv/www/src/usr/share/telepatch-keyring/marker \
         && printf '%s\\n' \
            'Package: telepatch-keyring' \
            'Version: 1.2.3' \
            'Architecture: all' \
            'Maintainer: Telepatch <telepatch@example.invalid>' \
            'Description: fixture' \
            > /srv/www/src/DEBIAN/control \
         && dpkg-deb --build /srv/www/src /srv/www/telepatch-keyring_1.2.3_all.deb 2>&1",
    );
    assert_eq!(rc, 0, "dpkg-deb: {o}");
    let (rc, sum) = exec(
        &ctr,
        "sha256sum /srv/www/telepatch-keyring_1.2.3_all.deb | cut -d' ' -f1",
    );
    assert_eq!(rc, 0, "sha256: {sum}");
    assert_eq!(sum.len(), 64, "{sum}");

    let o = ctr
        .docker()
        .args([
            "exec",
            "-d",
            &ctr.name,
            "sh",
            "-c",
            &format!(
                "cd /srv/www && echo $$ > /srv/httpd.pid && exec python3 -m http.server {PORT} --bind 127.0.0.1 > /srv/httpd.log 2>&1"
            ),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("docker exec -d");
    assert!(o.status.success(), "starting the server");
    let (rc, o) = exec(
        &ctr,
        &format!(
            "for i in $(seq 1 50); do curl -fsS -o /dev/null http://127.0.0.1:{PORT}/telepatch-keyring_1.2.3_all.deb && exit 0; sleep 0.2; done; exit 1"
        ),
    );
    assert_eq!(rc, 0, "the server did not come up: {o}");

    let (_, tmp_before) = exec(&ctr, "ls -A /tmp");
    let v = DebVars { sum: sum.clone() };
    let (r1, out1) = go_deb(&ctr, "pkg-file", &v);
    assert_eq!(r1.exit_code(), 0, "run 1:\n{out1}\n{}", r1.render());
    assert_eq!(r1.hosts[0].status, HostStatus::Changed, "{}", r1.render());
    let fetched = format!(
        "== c [prepare] fetch http://127.0.0.1:{PORT}/telepatch-keyring_1.2.3_all.deb: fetched, sha256 ok =="
    );
    assert!(out1.contains(&fetched), "{fetched}\n{out1}");
    let (rc, st) = exec(
        &ctr,
        "dpkg-query -W -f='${db:Status-Status}:${Version}' telepatch-keyring",
    );
    assert_eq!(rc, 0, "{st}");
    assert_eq!(st, "installed:1.2.3");
    let (rc, body) = exec(&ctr, "cat /usr/share/telepatch-keyring/marker");
    assert_eq!((rc, body.as_str()), (0, "installed"));
    let (_, cache) = exec(&ctr, "ls /var/cache/telepatch/sha256");
    assert_eq!(cache, sum);
    let (_, stage) = exec(&ctr, "ls -A /var/tmp/telepatch 2>/dev/null");
    assert_eq!(stage, "", "the staging dir is cleaned");
    let (_, tmp_after) = exec(&ctr, "ls -A /tmp");
    assert_eq!(tmp_after, tmp_before, "nothing left in /tmp");

    let (rc, o) = exec(&ctr, "kill $(cat /srv/httpd.pid)");
    assert_eq!(rc, 0, "stopping the server: {o}");
    let (r2, out2) = go_deb(&ctr, "pkg-file", &v);
    assert_eq!(r2.exit_code(), 0, "run 2:\n{out2}\n{}", r2.render());
    assert_eq!(r2.hosts[0].status, HostStatus::Ok, "{}", r2.render());
    for o in &r2.hosts[0].ops {
        assert!(!o.changed, "run 2 changed {}: {}", o.id, o.desc);
    }
    let cached = format!(
        "== c [prepare] fetch http://127.0.0.1:{PORT}/telepatch-keyring_1.2.3_all.deb: cached =="
    );
    assert!(out2.contains(&cached), "{cached}\n{out2}");
    let (_, stage) = exec(&ctr, "ls -A /var/tmp/telepatch 2>/dev/null");
    assert_eq!(stage, "", "the staging dir is cleaned");
    let (_, tmp_after) = exec(&ctr, "ls -A /tmp");
    assert_eq!(tmp_after, tmp_before, "nothing left in /tmp");
}

fn fetch_ubuntu_wget_only(cx: &mut Context) {
    fetch_with_wget_only(cx, "ubuntu:24.04", Some("wget"), None);
}

fn fetch_rocky_wget_only(cx: &mut Context) {
    fetch_with_wget_only(cx, "rockylinux/rockylinux:10", None, Some(ROCKY_WGET2));
}

/// The cases of this file, in the order they run.
pub fn cases() -> Vec<Case> {
    vec![
        case("fetch_ubuntu_binary_release", fetch_ubuntu_binary_release),
        case("fetch_rocky_binary_release", fetch_rocky_binary_release),
        case(
            "fetch_ubuntu_from_a_local_server",
            fetch_ubuntu_from_a_local_server,
        ),
        case(
            "fetch_rocky_from_a_local_server",
            fetch_rocky_from_a_local_server,
        ),
        case(
            "fetch_ubuntu_after_the_op_that_installs_curl",
            fetch_ubuntu_after_the_op_that_installs_curl,
        ),
        case(
            "fetch_rocky_after_the_op_that_installs_curl",
            fetch_rocky_after_the_op_that_installs_curl,
        ),
        case("fetch_ubuntu_pkg_from_a_deb", fetch_ubuntu_pkg_from_a_deb),
        case("fetch_ubuntu_wget_only", fetch_ubuntu_wget_only),
        case("fetch_rocky_wget_only", fetch_rocky_wget_only),
    ]
}
