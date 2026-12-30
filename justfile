# The tests of this repo that touch a real system are cases of the Rust
# harness (crates/telepatch-harness, crates/telepatch-live): test-live,
# os-fixtures and the prove-* recipes below. A site's comparisons of Ansible
# with its port on fresh machines are cases of that harness too (its
# case-file runner, harness-compare): the bash runner that made them is gone.
# What is left of the bash harness is the rest of scripts/harness/: the VM
# runner test-vm.sh, the libraries under lib/, the capture script
# image-state.sh and the self-test. Who still calls it:
#   - a site repo, by path: test-vm.sh for its VM cases, the Docker check
#     under lib/ at the head of its Docker tests, and lib/compare.sh with
#     image-state.sh for its container comparison;
#   - `just harness-selftest`, its own self-test;
#   - `just compare-proof`, which holds its comparison (lib/compare.sh) to
#     the Rust one;
#   - two tests of this repo: crates/tp/tests/compare_bash.rs starts
#     lib/compare.sh on saved captures, and crates/tp/tests/capture.rs holds
#     image-state.sh equal to the copy tp carries.
# No other recipe starts a script of it.
#
# Local settings (TP_SANDBOX_REPOS, TP_PRIVATE_WORDS) come from .env
# (gitignored; .env.example shows them).
set dotenv-load

harness := "scripts/harness"

# The gate.
test:
    cargo test --workspace

lint:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo fmt --all --check
    # The engine crate stays free of HTTP and TLS. ureq and rustls live in
    # telepatch-openbao only.
    ! cargo tree -p telepatch --prefix none -e normal,build | grep -E '^(ureq|rustls) '
    # tp is a launcher for a site: outside its tests it depends on no crate
    # of the engine, so it works with a site on any engine version.
    ! cargo tree -p tp --prefix none -e normal | grep -E '^telepatch'

# tp check-understanding passes the good fixture and fails the bad one.
skill-check:
    cargo run -q -p tp -- check-understanding crates/tp/tests/fixtures/understanding/good.md
    ! cargo run -q -p tp -- check-understanding crates/tp/tests/fixtures/understanding/bad.md

# Classify the container playbooks in ../ansible (prints; not a gate).
classify-corpus:
    for p in dev_base kernel_build rust latest_kernel_build; do \
        cargo run -q -p tp -- classify ../ansible/playbooks/container/$p.yml; echo; \
    done

# Not a gate. Starts cases of the live runner (crates/telepatch-live): the
# tests of this repo that touch a real system. With a name it runs the cases
# whose name contains it (`just test-live pkg_`, `just test-live docker_`),
# with none all of them, and `just test-live --list` prints the names. A case
# named docker_<name> runs in containers on the daemon of the Docker provider
# at tests/docker-provider in this directory (ignored by git). All Docker
# cases of a run share that one daemon, and with no provider each fails with
# one line that names the path. A case named machine_<name> runs the fixture
# site against a machine of its own, 1 GiB, from the machine provider at
# tests/machine-provider, and fails the same way with none. The daemon pulls the images, most cases need
# the network in their container (apt, dnf), the ssh cases need ssh and
# ssh-keygen here, the OpenBao case needs bao here, which it copies into its
# container, and the os case reads ../docker_images/docker-bake.hcl.
# It builds first and starts the built binary, never cargo run: a process
# cargo starts carries TP_SANDBOX_REQUIRED=1 (.cargo/config.toml). It also
# builds the runner's fixture site, live-site, for x86_64-unknown-linux-musl
# and copies it beside the runner, over the one a plain cargo build leaves
# there: one of its playbooks is for a run on the machine itself, so the
# binary is static. A run's files are under target/harness/.
[positional-arguments]
test-live *name:
    cargo build -q -p telepatch-live --bin live
    cargo build -q --release --target x86_64-unknown-linux-musl -p telepatch-live --bin live-site
    install -m 755 target/x86_64-unknown-linux-musl/release/live-site target/debug/live-site
    target/debug/live "$@"

# Not a gate. Refreshes crates/telepatch/tests/fixtures/os-release/<distro>
# from the upstream images: one start of the runner's os case with
# TP_OS_FIXTURES naming that directory. With it set, the case writes there what
# each image named in ../docker_images/docker-bake.hcl holds as its os-release,
# then compares as always, against the fixtures compiled into the runner: a run
# that changed a fixture ends in FAIL on that distro, and passes once the runner
# is built again. The table in crates/telepatch/src/facts/os.rs and the plan
# snapshots then follow the new files. It needs what test-live needs: the Docker
# provider and the network. omarchy's base image is stock Arch plus a pacman
# repo, so its os-release is Arch's. pop-os and omarchy-host are hand-kept and
# not touched: no image stands for them.
os-fixtures:
    cargo build -q -p telepatch-live --bin live
    TP_OS_FIXTURES=crates/telepatch/tests/fixtures/os-release target/debug/live docker_os_

# The bash harness's own self-test: the rules every script under scripts/harness
# keeps (no site or host name in it), then each script's --self-test against a
# fixture site, the Docker guard's among them, with no list of recipes to try.
# No VM, no docker, no network: stubs only.
harness-selftest:
    bash {{harness}}/selftest.sh

# Build examples/hello for musl and fail unless the binary is static; then
# smoke-test it.
musl-example:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --release --example hello --target x86_64-unknown-linux-musl -p telepatch
    bin=target/x86_64-unknown-linux-musl/release/examples/hello
    desc=$(file -b "$bin")
    echo "file: $desc"
    ldd_out=$(ldd "$bin" 2>&1 || true)
    echo "ldd:  $ldd_out"
    if echo "$desc" | grep -Eq 'statically linked|static-pie linked' \
       || echo "$ldd_out" | grep -Eq 'not a dynamic executable|statically linked'; then
        echo "static: yes"
    else
        echo "static: NO" >&2; exit 1
    fi
    "$bin" plan hello --distro ubuntu2404 | head -5

# Regenerate crates/tp/tests/emitted/src from the corpus roles (then review
# the diff; the test `checked_in_emitted_code_is_current` guards it).
import-regen:
    UPDATE_EMITTED=1 cargo test -q -p tp --test import checked_in_emitted_code_is_current

# Informative: diff what `tp import` emits for each corpus role against the
# hand port in ../tp_roles (the library's roles). Always exits 0.
import-diff:
    #!/usr/bin/env bash
    for r in dev_common src_repos kernel_build rust_build rust_kernel; do
        echo "=== $r"
        diff -u "crates/tp/tests/emitted/src/$r.rs" "../tp_roles/crates/tp-roles-base/src/$r.rs" || true
    done
    exit 0

# Not a gate. Compares every saved capture pair under <captures> both ways,
# the Rust comparison and the shell one (on a temporary copy), and fails if
# any pair gets two answers; one line per pair, then the totals. A pair is a
# directory holding ansible.state and telepatch.state; its case is its name
# without a trailing -<distro>, and its differences text is <case>.txt in the
# first <differences> directory that has one. With no pair under <captures>
# it fails naming the directory. The translated JSON files are left under
# target/compare-proof/. Paths are taken from where just was run.
[positional-arguments]
compare-proof captures *differences:
    #!/usr/bin/env bash
    set -euo pipefail
    cd {{quote(invocation_directory())}}
    abs() { case $1 in /*) printf '%s' "$1" ;; *) printf '%s/%s' "$PWD" "$1" ;; esac; }
    captures=$(abs "$1")
    shift
    differences=""
    for d in "$@"; do differences+="$(abs "$d")"$'\n'; done
    cd {{quote(justfile_directory())}}
    TP_COMPARE_PROOF_CAPTURES=$captures \
    TP_COMPARE_PROOF_DIFFERENCES=$differences \
    TP_COMPARE_PROOF_OUT=$PWD/target/compare-proof \
        cargo test -q -p tp --test compare_bash -- --ignored --exact compare_proof --nocapture

# Proofs, not gates. Each runs one case of the harness's proof runner
# (crates/telepatch-harness/src/bin/harness-proof.rs) for real, with the example
# site's one-package playbook, on Ubuntu 24.04. Each builds first and starts the
# built binary, never cargo run: a process cargo starts carries
# TP_SANDBOX_REQUIRED=1 (.cargo/config.toml), which refuses a real run. The
# providers are tests/machine-provider and tests/docker-provider in this
# directory (ignored by git). A run's files are under target/harness/.
#
# prove-machine needs a machine provider (copy
# crates/telepatch-harness/machine-provider.example for a machine you made, or
# crates/telepatch-harness/machine-provider.libvirt.example for a fresh VM at
# each up on a machine with libvirt) and ssh on PATH. The first run must exit 0.
# A proof, not a gate: the site twice on one machine; the second changes nothing.
prove-machine:
    cargo build -q -p telepatch-harness --bin harness-proof --example proof-site
    target/debug/harness-proof machine

# prove-comparison needs a machine provider that hands out a fresh machine at
# each up, as crates/telepatch-harness/machine-provider.libvirt.example does
# (the one-machine example hands out the same one), and ssh and
# ansible-playbook on PATH. The machines are up one at a time, Ansible's first.
# A proof, not a gate: Ansible on one machine, the site on a second. Ansible
# also leaves one wrapper script that the site leaves out, and that difference
# is written down in crates/telepatch-harness/proof/differences.json. The case
# passes only when tp match's answer with that file is the same except that
# difference, and its answer with no file is not the same and names that line.
# It prints both answers.
prove-comparison:
    cargo build -q -p telepatch-harness --bin harness-proof --example proof-site
    target/debug/harness-proof comparison

# prove-compare-cases needs what prove-comparison needs, and git on PATH. A
# proof, not a gate: the case-file runner, harness-compare, on a case file of
# one case. The proof runner lays out, in its case's directory under
# target/harness/, what a site keeps: a git repository of one commit made from
# crates/telepatch-harness/proof/ansible (one role with the playbook's two
# tasks, and an inventory directory), a one-line pre-seed, the differences
# file and the case file. Then it starts target/debug/harness-compare on them
# from this directory, so the provider is the same one, and passes on what it
# prints. That case brings up its own two machines, 1 GiB each, one at a time:
# the pre-seed and Ansible twice on the first, the pre-seed and the site twice
# on the second. It passes only when harness-compare exits 0 and said that
# the answer is the same except the one written-down difference.
prove-compare-cases:
    cargo build -q -p telepatch-harness --bin harness-proof --bin harness-compare --example proof-site
    target/debug/harness-proof compare-cases

# prove-docker needs a docker client and a Docker provider: copy
# crates/telepatch-harness/docker-provider.example to tests/docker-provider, or
# use another. With none in place the case fails with one line that names the
# path. The image is pulled when missing, and apt in the container needs the
# network. The container is removed when the case ends.
# A proof, not a gate: the playbook twice in ubuntu:24.04 through docker exec.
prove-docker:
    cargo build -q -p telepatch-harness --bin harness-proof
    target/debug/harness-proof docker

# Not a gate. `tp plan` on this repo's fixture site, with the real cargo. It
# builds tp and starts the built binary, never cargo run:
#   tp -C crates/telepatch-live plan services --distro ubuntu2404
# twice, and then the binary cargo built for the site, live-site, with the same
# arguments in the same directory. It passes when both calls print on stdout
# what the binary prints and the second call's stderr holds no Compiling line.
# It prints the seconds each of the three took; the first call's hold whatever
# cargo had to compile. What each printed is left under target/prove-tp-plan/.
prove-tp-plan:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -q -p tp
    tp=target/debug/tp
    site=crates/telepatch-live
    out=$PWD/target/prove-tp-plan
    mkdir -p "$out"
    TIMEFORMAT='  %R s'
    # start <name> <command>..: its stdout and stderr go to files of that name.
    start() {
        local name=$1
        shift
        echo "$name: $*"
        if ! { time "$@" >"$out/$name.stdout" 2>"$out/$name.stderr"; }; then
            cat "$out/$name.stderr" >&2
            echo "prove-tp-plan: FAIL: $name did not exit 0" >&2
            exit 1
        fi
    }
    start first "$tp" -C "$site" plan services --distro ubuntu2404
    start second "$tp" -C "$site" plan services --distro ubuntu2404
    start binary env -C "$site" "$PWD/target/debug/live-site" plan services --distro ubuntu2404
    for call in first second; do
        if ! cmp "$out/$call.stdout" "$out/binary.stdout"; then
            echo "prove-tp-plan: FAIL: the $call call did not print what the binary prints" >&2
            exit 1
        fi
    done
    if [ ! -s "$out/binary.stdout" ]; then
        echo "prove-tp-plan: FAIL: the binary printed no plan" >&2
        exit 1
    fi
    if grep Compiling "$out/second.stderr" >&2; then
        echo "prove-tp-plan: FAIL: the second call compiled" >&2
        exit 1
    fi
    echo "prove-tp-plan: ok: $(wc -l <"$out/binary.stdout") lines of plan, the same from tp twice and from the binary; the second call compiled nothing"

# Not a gate. `tp build` on this repo's fixture site, with the real cargo. It
# builds tp and starts the built binary, never cargo run:
#   tp -C crates/telepatch-live build
# which is a release build of the fixture site for the Linux musl target of
# this processor, and takes as long as cargo needs for what is not built yet.
# It passes when stdout is one line, a file is at the path the line names, and
# that file, started with `list`, exits 0 and prints the playbooks' names. It
# prints the seconds the build took. What each printed is left under
# target/prove-tp-build/.
prove-tp-build:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -q -p tp
    tp=target/debug/tp
    site=crates/telepatch-live
    out=$PWD/target/prove-tp-build
    mkdir -p "$out"
    TIMEFORMAT='  %R s'
    echo "build: $tp -C $site build"
    if ! { time "$tp" -C "$site" build >"$out/build.stdout" 2>"$out/build.stderr"; }; then
        cat "$out/build.stderr" >&2
        echo "prove-tp-build: FAIL: tp build did not exit 0" >&2
        exit 1
    fi
    if [ "$(wc -l <"$out/build.stdout")" != 1 ]; then
        cat "$out/build.stdout" >&2
        echo "prove-tp-build: FAIL: stdout is not one line" >&2
        exit 1
    fi
    path=$(cat "$out/build.stdout")
    if [ ! -f "$path" ]; then
        echo "prove-tp-build: FAIL: no file at the printed path, $path" >&2
        exit 1
    fi
    echo "list: $path list"
    if ! "$path" list >"$out/list.stdout" 2>"$out/list.stderr"; then
        cat "$out/list.stderr" >&2
        echo "prove-tp-build: FAIL: the file at the printed path did not answer list" >&2
        exit 1
    fi
    if [ ! -s "$out/list.stdout" ]; then
        echo "prove-tp-build: FAIL: list printed no name" >&2
        exit 1
    fi
    echo "prove-tp-build: ok: $path, $(stat -c %s "$path") bytes, answers list with $(wc -l <"$out/list.stdout") names"

# Not a gate, and it starts nothing. Builds the live runner, its fixture
# site, the proof runner, the case-file runner and the proof's site for
# x86_64-unknown-linux-musl, fails unless all five are static, and copies them
# to tmp/live/ (ignored by git) as live, live-site beside it, where the live
# runner looks for its site, harness-proof, examples/proof-site, where the
# proof runner looks for its site, and harness-compare beside the proof
# runner, where its compare-cases case looks for it: binaries that start on a
# machine that did not build them. A run is then tmp/live/live <name>,
# tmp/live/harness-proof <case> or tmp/live/harness-compare with its
# arguments, from the directory that holds the providers.
live-bin:
    #!/usr/bin/env bash
    set -euo pipefail
    target=x86_64-unknown-linux-musl
    cargo build --release --target "$target" -p telepatch-harness --bin harness-proof --bin harness-compare --example proof-site
    cargo build --release --target "$target" -p telepatch-live --bin live --bin live-site
    mkdir -p tmp/live/examples
    for f in harness-proof harness-compare examples/proof-site live live-site; do
        install -m 755 "target/$target/release/$f" "tmp/live/$f"
        desc=$(file -b "tmp/live/$f")
        ldd_out=$(ldd "tmp/live/$f" 2>&1 || true)
        if echo "$desc" | grep -Eq 'statically linked|static-pie linked' \
           || echo "$ldd_out" | grep -Eq 'not a dynamic executable|statically linked'; then
            echo "tmp/live/$f: static ($desc)"
        else
            echo "tmp/live/$f: NOT static ($desc; $ldd_out)" >&2; exit 1
        fi
    done

# Record the real stage, cache, run dir and every mount point's
# `.telepatch` before and after `cargo test --workspace` here and `cargo
# test --workspace` in ../tp_roles and `cargo test` in ../tp_basic; fail on any difference. Read-only.
check-sandbox:
    bash scripts/check-sandbox.sh
