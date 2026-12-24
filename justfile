# The tests of this repo that touch a real system are cases of the Rust
# harness (crates/telepatch-harness, crates/telepatch-live): test-live,
# os-fixtures and the prove-* recipes below. What is left here of the bash
# harness is:
#   - scripts/harness/ itself, which stays for the repos that call it by path;
#   - `just harness-selftest`, its own self-test;
#   - `just compare-proof`, which holds its comparison (lib/compare.sh) to
#     the Rust one.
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

# prove-docker needs a docker client and a Docker provider: copy
# crates/telepatch-harness/docker-provider.example to tests/docker-provider, or
# use another. With none in place the case fails with one line that names the
# path. The image is pulled when missing, and apt in the container needs the
# network. The container is removed when the case ends.
# A proof, not a gate: the playbook twice in ubuntu:24.04 through docker exec.
prove-docker:
    cargo build -q -p telepatch-harness --bin harness-proof
    target/debug/harness-proof docker

# Not a gate, and it starts nothing. Builds the live runner, its fixture
# site, the proof runner and the proof's site for x86_64-unknown-linux-musl,
# fails unless all four are static, and copies them to tmp/live/ (ignored by
# git) as live, live-site beside it, where the live runner looks for its
# site, harness-proof and examples/proof-site, where the proof runner looks
# for its own: binaries that start on a machine that did not build them. A
# run is then tmp/live/live <name> or tmp/live/harness-proof <case>, from the
# directory that holds the providers.
live-bin:
    #!/usr/bin/env bash
    set -euo pipefail
    target=x86_64-unknown-linux-musl
    cargo build --release --target "$target" -p telepatch-harness --bin harness-proof --example proof-site
    cargo build --release --target "$target" -p telepatch-live --bin live --bin live-site
    mkdir -p tmp/live/examples
    for f in harness-proof examples/proof-site live live-site; do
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
