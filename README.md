# telepatch

<p align="center">
  <img src="docs/hero.svg" alt="A man with two fingers to his temple sends green waves to a retro computer whose screen reads telepatch" width="100%">
</p>

Configuration management that knows what it is going to do before it does
it.

A playbook is traced into a graph per host before anything runs. The engine
sees every op at once, so it can merge the five package installs that five
roles asked for into one call, order the rest by what they actually read and
write, and check every precondition up front. Then it streams the plan into
one persistent shell per host over a single SSH connection, every host at
once, the way an operator would type it. Nothing goes over the wire but
shell. Nothing is installed on the target.

**Status: 0.1, experimental, and already doing real work.** The engine, the
local, `docker exec` and SSH transports, the package, file and shell
primitives and the Ansible conversion tooling are built and tested. The
first production playbooks live in
[`tp_basic`](https://github.com/resurgentech/tp_basic), where every ported
role is proven equivalent to its Ansible original by building the same
machine both ways and diffing the result. See
[What exists today](#what-exists-today) for the edges.

## Why

The tools we have run a playbook the way they read it: one task at a time,
top to bottom, each task a fresh connection, a module shipped over the wire,
a Python interpreter started on the far end, a result shipped back. The tool
learns what task twelve needs when it gets to task twelve. If task twelve
cannot work on this host, you find out with eleven tasks already applied,
and the host is now in a state no playbook describes. Five roles that each
install a package each pay the package manager's full price. A slow task and
a hung task look the same until one of them ends.

telepatch keeps the vocabulary (roles, playbooks, vars, hosts) and changes
the execution model:

- **Know before you run.** The whole playbook is traced into a graph before
  a single op executes. `plan` prints what every host would get, for any
  supported distro, with no host at all. The run you see is the run you
  planned.
- **Fail early, or not at all.** Facts, package state, sudo rights and what
  each source would install are gathered per host in a prepare phase. A host
  that cannot complete the plan is never started, and the report says which
  op would have failed and why. No half-applied hosts.
- **Merge, reorder, run hosts together.** Same-kind ops across roles
  collapse into one call per host. Ops are ordered by effect, what they read
  and what they write, not by the line they were written on, so dependent
  work waits only on what it depends on. Every host runs at once.
- **No round trips.** One multiplexed SSH connection per host, one root
  shell plus one login shell per user the playbook touches, opened once. Ops
  are pipelined into them and each reports a typed result in a nonce-tagged
  trailer. No module copies, no Python on the target, no connect and
  disconnect per task.
- **Converged means idle.** A second run probes once and sends nothing. No
  task replay, no "changed" from a shell task that could not tell.
- **Live output.** Every op streams as it runs, prefixed by host, and the run
  is logged as JSONL for replay. A slow op and a hung op look different.
- **One binary, anywhere.** A playbook compiles to a static executable with
  no runtime. Copy it into a build container, onto a laptop or a jump host,
  or point it at hosts over SSH from wherever it is.

Roles are written in Rust, as ordinary async functions. That is how the
trace works and how the plan gets type-checked before it is rendered, but it
is a means, not the point. Distro dispatch is a `match`, per-user work is a
`for`, a condition is an `if`, and the same engine could sit under another
language that can record what a function asked for.

### Measured

The `dev_base` playbook from `tp_basic` (a 37-package development toolchain
plus the uv installer, and on the telepatch side mise and `just`), applied by
the original Ansible playbook and by telepatch to two fresh Ubuntu 24.04 VMs
from the same image, timed from the controller with SSH included. Both left
the VMs in an identical state, down to package versions, apart from the
declared mise additions.

| | First run | Second run | Still "changed" on the second run |
|---|---|---|---|
| Ansible | 4m36s | 6.7s | 1 task |
| telepatch | 3m57s | 1.3s | 0 ops |

The first run is apt's download either way. The second run is the model:
Ansible replays every task and still reports a change from an unguarded
installer; telepatch probes once, finds nothing to do, and returns.

## A role

```rust
use serde::Deserialize;
use std::process::ExitCode;
use telepatch::facts::os::Family;
use telepatch::{Host, Playbook, TraceError, playbook, role};

#[derive(Deserialize, Default)]
struct Vars {
    #[serde(default)]
    admin_users: Vec<String>,
}

#[role]
fn rust_build(h: &Host<Vars>) -> Result<(), TraceError> {
    match h.os.family {
        Family::Debian => h.pkg(["g++", "libssl-dev", "pkg-config", "clang", "musl-tools"]),
        Family::RedHat => h.pkg(["gcc-c++", "openssl-devel", "pkgconf-pkg-config", "clang"]),
        Family::Arch => h.pkg(["openssl", "pkgconf", "clang", "musl"]),
        Family::Other(_) => return Err(TraceError::new("unsupported distro")),
    };

    for u in h.vars.admin_users.iter().map(String::as_str).chain(["root"]) {
        let s = h.as_user(u);
        s.pkg(["stable"])
            .rustup()
            .targets(["x86_64-unknown-linux-musl"])
            .set_default()
            .latest();
        s.pkg(["cargo-deb", "cargo-generate-rpm"]).cargo();
    }
    Ok(())
}

#[playbook]
fn site(h: &Host<Vars>) -> Result<(), TraceError> {
    rust_build(h).await
}

fn main() -> ExitCode {
    telepatch::cli::main(&[Playbook::new("rust_build", site)]).run()
}
```

That is a complete playbook binary. `#[role]` and `#[playbook]` make the
two functions async, which is why the playbook awaits the role under a plain
`fn`. This role returns an error on a distro it does not know, so it writes
its `Result`; a role that cannot fail writes no return type and no closing
`Ok(())`. Nothing in the role runs when it is called: `h.pkg` and
`s.pkg(..).cargo()` append nodes to the host's trace and return handles.
Packages have a *source* (the distro manager, pip,
cargo, rustup, or a vendor install script) and a *wanted* state (present,
pinned to a version, or latest), and every source knows how to probe, install
and update, so an installer is never a bare shell line with a `creates`
guard. One call, `h.pkg(names)`, takes the source as a chained method:
`.pip()`, `.cargo()`, `.mise()`, `.rustup()`, `.yum()` or
`.installer_script(..)`. `sh!` is the escape hatch for a need no primitive meets
yet, with shell-quoted interpolation and `unless`, `creates` and
`changed_if`. The decided rule is that a role body has no shell: each `sh!`
carries a `// HACK(<primitive>)` comment and is to be reported as a warning.

The crate that holds it is a *site*, once its `Cargo.toml` says so with a
table that names its binary:

```toml
[package.metadata.telepatch]
bin = "rust_build"
```

In a site, `tp` is the command. To get it, run
`cargo install --locked --path crates/tp` in a checkout of this repo, which
leaves `tp` in cargo's bin directory. It asks cargo which project the
directory is in, has cargo build the site's binary when anything changed (a
debug build), and becomes that binary, with everything after the command's
name passed on as typed:

```
tp list                                     # playbook names
tp plan rust_build --distro rockylinux10    # what the playbook asks for, nothing applied
tp plan rust_build --distro rockylinux10 --shell   # the same plan with its windows and the shell
tp run  rust_build --local --vars v.toml    # apply to this machine
tp run  rust_build --local --vars v.toml --check   # what would change, nothing applied
tp run  rust_build --host bot@10.0.0.7 --host bot@10.0.0.8 --vars v.toml --log run.jsonl
tp -C ../other-site plan site --distro debian13   # the same, for the site in another directory
```

Cargo's progress and errors are on stderr, as cargo prints them, and stdout
is the site's alone. `tp plan --help` is the site's help. The binary cargo
builds has the same commands under its own name, and is what runs on a
machine that has neither `tp` nor cargo:

```
rust_build list
rust_build plan rust_build --distro rockylinux10
rust_build run  rust_build --local --vars v.toml
```

`tp build` leaves that binary in the form you copy: a release build by
cargo, static, for the Linux musl target of your processor, or for the one
`--target <triple>` names. It prints the binary's path on stdout and nothing
else, so the line can be handed straight on, and `--json` prints the path,
the target and the size in bytes as one object instead. `tp` reads the file
and fails unless it is static. It copies nothing: the file stays where cargo
left it.

```
scp "$(tp build)" bot@10.0.0.7:    # the site's static binary, onto a machine
tp build --json                    # {"path":"…/rust_build","target":"x86_64-unknown-linux-musl","size":…}
```

`plan` prints what the playbook asks for in sentences: the system, one line
for each op after the merges with its role, its subject and a verb, and a
count. No host is contacted:

```
$ tp plan dev_desktop --distro ubuntu2404
ubuntu 24.04
  tmux   pkg tmux, tmuxp   install

1 package install. No host contacted.
```

`plan --shell` adds the shell: it prints the engine's working view of the
same plan instead, with the windows, each op's id and its read and write
keys, and under each op the script that would be sent. `plan --json` prints
the plan as one JSON object per line.

`run` prints one line as each op ends, with its host, its role, its subject
and its result, and then the status table; an op that fails is followed by
the tail of its output. `run --check` applies nothing and prints one line
for each op with what would happen to it (`will create`, `ok`, or
`not checked` and why), then the count, and `--diff` puts each file's diff
under its line. `run --shell`, with or without `--check`, prints the engine's
stream instead: each op's header with its id, every line the op prints and
its result, and the `[prepare]` lines. `run --json` prints the events, one
JSON object per line. `run --help` says what each prints.

`plan --distro` renders against an embedded os-release fixture for any of
the fifteen supported distro releases, so you can see what a host would get
without having one; without `--distro` the plan is of the machine you are
on, and its first line says so. `run --local` applies to the machine the
binary is on, as root or through `sudo -n -H`. `run --host` applies over SSH to each destination
in parallel, with your ssh config, agent and keys, or `--ssh-key` and
`--ssh-option K=V` when you want to be explicit.

## How it runs

1. **Trace.** The playbook runs on the controller and records ops. Reads of
   state the playbook already wrote are answered from the trace; reads of
   pre-existing state cost one round trip. A read that needs a pending
   mutation's effect forces that mutation to apply first.
2. **Prepare.** Per host: gather the os, probe every package source, check
   what the plan will install or update, verify sudo for each user the
   playbook touches. A host that fails here is not touched. `run --check`
   stops after this phase and says what would change.
3. **Apply.** The per-host graph is ordered by effect (what each op reads and
   writes), same-kind ops are merged, and the windows are streamed into the
   host's shells. Each op runs in a subshell and ends with a nonce-tagged
   trailer carrying its typed result. A failure halts that host inside the
   shell itself; later roles on it are reported as not run.

Over SSH, telepatch opens one multiplexed connection per host and runs every
shell as a channel on it: a root shell through `sudo -n -H`, and a login shell
per user through `sudo -n -iu`. When the server's session limit is hit it
opens another connection rather than failing. Authentication, host keys and
proxies are the user's ssh binary's business, exactly as they are for `ssh`
itself.

The full design, including the parts not built yet, is in
[`docs/execution-model.html`](docs/execution-model.html).

## What exists today

| Area | State |
|---|---|
| Trace, resolver, engine loop, optimizer | Built, with snapshot tests and an adversarial plan suite |
| `pkg` from the distro (apt, dnf, yum, pacman, apt build-dep) | Built; merged across roles; apt cache refreshed once when stale |
| `pkg` from pip, cargo, rustup, mise and vendor installer scripts | Built, one `pkg` with the source chained; present, pinned or latest; latest resolved on the host by the source's own command |
| One `pkg` with the source chained (`.pip()`, `.cargo()`, `.rustup()`, `.mise()`, `.yum()`, `.installer_script(..)`) | Built |
| `pkg` chained `.cargo().locked()` and `.binary_release(..)`; pin and latest on the distro manager; absent and a package from a fetched file | Built: `.cargo().locked()`, `.binary_release(..)`, pin and latest on the distro manager, `.absent()` (and `.purge()` on apt), and a pinned package from a fetched file (apt or dnf) |
| `file` (content, line, line_re, dir, absent, mode, owner, validate) | Built |
| `repo` (apt deb822, dnf), `user`, `group` | Built |
| `sh!` with `unless`, `creates`, `changed_if`; `raw`; `barrier` | Built, including the warning for `sh!` in a role body |
| `as_user` | Built; a persistent login shell per user over SSH, a fresh login environment per op elsewhere |
| Facts: `os`, `exists`, `bin_exists`, `bin_version` | Built; `os` from os-release across 15 distro releases |
| Transports | Local (`bash`, `sudo -n -H bash`), `docker exec`, SSH (multiplexed, root and per-user shells) |
| CLI (`list`, `plan`, `run --local`, `run --host …`), JSONL log, static musl binaries | Built |
| Guards (`.when(op.changed())`, `.ok()`, `\|`/`&`/`!`, `.at_end()`) | Built: evaluated on the host, skipped ops, or-joined merges |
| `svc` (`.enabled()`, `.started()`) | Built; without a running systemd the enable is applied offline and the start is skipped; no `systemctl` skips the op |
| `svc` `.disabled()`, `.masked()`, `.stopped()`, guarded `.restart()` and `.reload()`; `h.unit` | Built |
| Policy errors (`.allow(Policy, reason)`), trace errors with a location | Built |
| `fetch`, `git`, `local_file`/`local_dir`/`local`, author-defined resources, `wait_for` | Built: `fetch` (checksum cache, `Unverified`, `.via_controller()`, `cache usage` and `cache purge`), `git`, the controller-side files and commands, `h.resource` with `cmd!`, `wait_for` |
| `Secret` vars and the `telepatch-openbao` crate, askama templates, vars per role | Built: vars per role, inventory host and group vars, `Secret` with `env`, `file`, `prompt` and `bao` references, the `telepatch-openbao` crate (proved against a live dev server), askama templates |
| Typed facts (`user_info`, `stat`, `pkg_installed`, `check`) and `h.assert` | Built |
| `--check`/`--diff` (exit 0, 2 or 1; with `--shell`, a coverage line), inventory and `--limit`, `--serial`/`--max-fail`/`--only`, `.retry`/`.timeout`, reboot marks and the barrier | Built |
| Inverse capture for `file`, `unit`, `repo`, `user` and `git`, and `sh` `.undo(..)`; reconnect after a reboot barrier | Built |
| Role rollback (running the undo log), reconnect after a lost connection, PTY | Designed, not built |

## Porting from Ansible

The `tp` binary and the `ansible-port` skill turn an Ansible playbook into
telepatch code in two phases, understand then port:

```
tp classify playbooks/container/rust.yml   # which Ansible patterns each task uses
tp import roles/rust_build --report        # a Rust draft with TODO(port) where the mapping is not mechanical
tp check-understanding conversion/rust.md  # lint an understanding doc: levels, dated sources, a decision
```

The skill in [`.claude/skills/ansible-port/`](.claude/skills/ansible-port/)
drives the process, with a human reviewing each level or an agent alone. It
writes down what a playbook is for, whether its method is still current, and
what the port kept, dropped and fixed, then folds that into the code's
comments and deletes the YAML. Installer tasks (`curl | sh`, rustup, `cargo
install`) become package ops with the right source, not shell lines.

A port is proved by hand in three commands: capture what the machine Ansible
ran on holds, capture what the machine the port ran on holds, and ask whether
the two match. The differences someone agreed to are a JSON file, each with
its reason, named on the command line:

```
tp capture --host admin@first.example --side ansible --out captures      # the machine Ansible ran on
tp capture --host admin@second.example --side telepatch --out captures   # the machine the port ran on
tp match captures --differences differences.json --distro ubuntu2404     # Same, or every line that is not
```

`tp match` answers `Same.`, or the same except the differences written
down, each with its reason, and exits 0. Otherwise it exits 1 and names every
line behind the answer: the lines nobody wrote down, in the shape of the
file, or a written-down difference that did not happen. It builds no machine
and runs neither side. `tp compare` is the comparison underneath, with the
raw diff. The file's format and the answers are in the design note, under
"Proving a port".

`tp_basic` is the worked example: five roles and four container playbooks
ported this way, each proven equivalent to the Ansible original on Ubuntu
and Rocky by building the image both ways and diffing the installed state,
and on a VM over SSH by the same diff against a live `ansible-playbook` run.

## Building and testing

Rust stable (pinned by `rust-toolchain.toml`), and `just`. Docker and ssh
are needed only for the live tests.

```
just test            # cargo test --workspace: the gate
just lint            # clippy with -D warnings, rustfmt check
just test-live pkg_  # the live tests whose name contains pkg_, on a Docker daemon from your provider (below)
just musl-example    # build examples/hello static for x86_64-unknown-linux-musl
```

Playbook binaries are meant to be built static and copied anywhere:
`tp_basic` bind-mounts one into a `docker build` and scp's nothing to its
VMs.

### Tests that need a machine

Some tests need a machine of their own, or a Docker daemon. They are run by
the harness in `crates/telepatch-harness`, which gets each from a
*provider*: an executable at `tests/machine-provider` or
`tests/docker-provider` in the directory you start the tests from. The
harness makes no machine. It calls the provider, runs the test, and calls the
provider again to take the machine down. `tests/` is ignored by git, so your
providers stay out of the repo. A provider can also be a link to a program
kept elsewhere: `ln -s /path/to/your/provider tests/machine-provider`.

The simplest machine provider serves one machine you made yourself: a fresh
Ubuntu 24.04 machine you reach over ssh as a user with passwordless sudo.
Copy the example and keep it executable:

```
mkdir -p tests
cp crates/telepatch-harness/machine-provider.example tests/machine-provider
chmod +x tests/machine-provider
```

Put your machine's address and key in it, in place of `bot@192.0.2.10` and
`/path/to/your/test-key`.

On a machine with libvirt, the libvirt example needs no editing. It makes a
fresh VM for each test from the public Ubuntu 24.04 cloud image, which its
first `up` downloads, and removes the VM afterwards. Every VM and volume it
names starts with `telepatch-test-`, and it writes only in its cache directory
and through libvirt. `virt-install --cloud-init`, which it calls, builds and
places its seed image on its own: it keeps it for a moment in
`virt-manager/boot` under your cache directory, may make one storage pool,
`boot-scratch`, and removes its seed volume once the VM has started. Copy it
the same way:

```
mkdir -p tests
cp crates/telepatch-harness/machine-provider.libvirt.example tests/machine-provider
chmod +x tests/machine-provider
```

The Docker example is copied the same way, for the Docker daemon your own
`docker` reaches:

```
cp crates/telepatch-harness/docker-provider.example tests/docker-provider
chmod +x tests/docker-provider
```

With a provider in place, run a test:

```
just prove-machine         # the example site installs one package twice; the second run changes nothing
just prove-comparison      # Ansible on one machine, the site on a second; they match only with the one written-down difference
just prove-compare-cases   # that comparison as a case of a case file, run by harness-compare (below)
just prove-docker          # the same playbook in an ubuntu:24.04 container, through docker exec
```

`prove-comparison` prints `tp match`'s answer on two real machines. Its
Ansible playbook also leaves one wrapper script that the site leaves out, and
that difference is written down with its reason in
`crates/telepatch-harness/proof/differences.json`. The test passes only when
the answer with that file is the same except that difference, and the answer
on the same captures without the file is not the same and names that one line.
It prints both answers. It also needs `ansible-playbook`, and a provider that
hands out a fresh machine at each call. The one-machine example hands out the
same one, so both sides land on it. `just prove-comparison` works with the
libvirt example, because each `up` is a fresh VM. `prove-compare-cases` shows
the case-file runner, `harness-compare`, on real machines: the proof lays out
a small Ansible repository of one role, a one-line pre-seed, the differences
file and a case file of one case under `target/`, starts `harness-compare` on
them, and passes only when its answer is the same except that one difference.
It needs what `prove-comparison` needs, and `git` and `tar`. `prove-docker` needs a `docker`
client and a `tests/docker-provider`, the example above or another Docker
provider. Docker comes from that provider only, never from your own `DOCKER_HOST` or
`DOCKER_CONTEXT`; whether the provider's daemon is local is the provider's
business. With none, a Docker test fails with one line,
`FAIL docker: no docker provider at …/tests/docker-provider`, and no
`docker` command is run. Likewise with no `tests/machine-provider`, a
machine test fails with one line,
`FAIL machine: no machine provider at …/tests/machine-provider`. These are
proofs, not gates: `just test` runs the same four against stubs.

What each example needs, on the machine that runs it:

- The one-machine example: a machine you made (Ubuntu 24.04, reached over ssh
  as a user with passwordless sudo), its address and a key.
- The libvirt example: an x86_64 machine with a working system libvirt
  (`qemu:///system`) that you use without a password, and its `default`
  network and `default` storage pool, both active; `virsh`, `curl`,
  `sha256sum`, `ssh` and `ssh-keygen`; `virt-install` 3.0 or later, and one of
  `xorrisofs`, `genisoimage` or `mkisofs`; and room for the image, under 1 GB,
  in your cache directory and again in the pool. Its `check` names the first
  of these that is missing.
- The Docker example: a `docker` client and a Docker daemon you reach without a
  password.

### Comparing a site with its Ansible source

`harness-compare` runs the comparisons that a site's case file names. Each
case runs an Ansible playbook, or a list of roles, on one fresh machine and
the site's playbook on a second, and asks whether the two machines hold the
same. It is a binary of `crates/telepatch-harness`. To get it, run
`cargo install --locked --path crates/telepatch-harness --bin harness-compare`
in a checkout of this repo, which leaves `harness-compare` in cargo's bin
directory.

```
harness-compare --cases <file> --site <binary> --ansible <checkout> [<name>...]   # the named cases, or all of them
harness-compare --cases <file> --list                                            # the names
```

It needs, on the machine that runs it:

- a machine provider at `tests/machine-provider` in the directory you start
  it in, one that hands out a fresh machine at each call, as the libvirt
  example does;
- `ansible-playbook`, `git`, `tar` and `ssh` on PATH;
- the site's built binary, for `--site`;
- a git checkout of the Ansible source that has the commit the case file
  names, for `--ansible`. Nothing is fetched, and the checkout is only read.

The case file is JSON:

```json
{
  "ansible_commit": "<commit>",
  "cases": [
    {
      "name": "web",
      "playbook": "web",
      "ansible": {"roles": ["web"], "play": "web"},
      "inventory_dir": "inventories",
      "vars": "vars/web.toml",
      "extra_vars": {"key": "value"},
      "users": ["bot"],
      "pre_seed": "pre-seed/web.sh",
      "differences": "differences/web.json",
      "distro": "ubuntu2404"
    }
  ]
}
```

`ansible_commit` and `cases` are required, and so are four keys of a case:
its `name`, the site's `playbook`, the `ansible` side, and `inventory_dir`,
the directory of the Ansible source whose group vars the run reads. `ansible`
is roles with a play name, as above, or `{"playbook": "<path in the source>"}`.
The rest can be left out: the site's vars file, extra vars for Ansible, the
users whose accounts are captured, a pre-seed script, the file of written-down
differences, and the distro that its scoped entries are read for. A key the
file does not know is refused. There is no key for memory: every machine is
asked for with 1 GiB. The paths in the file, and the three on the command
line, are from the directory the runner was started in.

A case gets two machines, one at a time. The pre-seed runs on both as root,
before anything else. Ansible runs twice on the first, from an export of the
commit, and the site runs twice on the second. Then the case prints the
answer in the words of `tp match`, and `PASS <name>` or `FAIL <name>: <why>`.
A case that fails does not stop the next. With names, the cases of those
whole names run in the order named.

Before any machine is up, the runner looks for everything the picked cases
need and prints one line for each thing that is not there: the case file, the
site's binary, the checkout, the commit in it, and each case's vars file,
pre-seed and differences file. It exits 0 when every case passed, 1 when a
case failed, and 2 when nothing was started: something was missing, the case
file was refused, a name is not in the file, or the command line was wrong. A
run's files are under `target/harness/`. The keys, the lines and the order of
the checks are in the design note, under "The case-file runner".

### The live tests

The engine's own tests that touch a real system are cases of one runner,
`live`, in `crates/telepatch-live`. A case's name starts with what it needs.
A `docker_` case runs in containers on the daemon your Docker provider
names, and every Docker case of a run shares that one daemon: the provider is
asked once, and the daemon is taken down when the run ends. A `machine_`
case runs on a machine of its own: it asks your machine provider for one
fresh Ubuntu 24.04 machine with 1 GiB of memory, runs playbooks of the
runner's fixture site, `live-site`, on it over ssh, and the machine is taken
down when the case ends.

```
just test-live --list     # the names
just test-live docker_    # every Docker case, one at a time
just test-live pkg_       # the cases whose name contains pkg_
just test-live machine_   # every machine case, each on a machine of its own
```

The name is matched as a substring, and with none every case runs. The
recipe builds the runner and starts it here, so the providers are
`tests/docker-provider` and `tests/machine-provider` in this directory.
With no Docker provider in place each Docker case fails with one line,
`FAIL <case>: no docker provider at …/tests/docker-provider`, and no
`docker` command is run. With no machine provider each machine case fails
the same way, `FAIL <case>: no machine provider at …/tests/machine-provider`.
These are not gates: the daemon pulls the public images the cases name, and
most cases install packages in their container, so they need the network.
The ssh cases also need `ssh` and `ssh-keygen` on your machine, the OpenBao
case needs `bao`, and the `os` case reads the image list from
`../docker_images/docker-bake.hcl`. A machine case needs `ssh` on your
machine, and a provider that hands out a fresh machine at each call, as the
libvirt example does. A run's files are under `target/harness/`.

## Layout

```
crates/telepatch           the engine: trace, resolver, optimizer, executor, prepare, shell pool, transports, ops, facts, cli
crates/telepatch/examples  hello: the smallest playbook binary
crates/telepatch-macros    sh!, cmd!, #[role] and #[playbook]
crates/telepatch-harness   the test harness: tests that get a machine or Docker from a provider; harness-compare
crates/telepatch-live      the live runner: the engine's tests that need a real Docker daemon or a machine
crates/tp                  tp: plan, run, list, cache and build for the site you are in; classify, import, check-understanding, capture, compare, match
.claude/skills/            the ansible-port skill
docs/execution-model.html  the design note; the contract for the engine, the primitives and the shell protocol
```

Playbooks and roles never live here. They are programs that depend on
`telepatch`, like `tp_basic`.

## Contributing

Issues and pull requests are welcome. The design note is the contract: a
change to the engine, a primitive or the shell protocol should match it or
change it. Keep `just test` and `just lint` green, and add a test first.

## License

MIT. See [LICENSE](LICENSE).
