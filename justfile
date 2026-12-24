# The shared test harness (scripts/harness, T180): the machine contract, the
# docker guard, the oracle and test-vm runners. It names no site, host or VM
# tool; this justfile is its caller here and exports what it reads
# (scripts/harness/lib/site.sh). A machine provider comes from TP_MACHINES
# (lib/machine.sh).
#
# Local settings (TP_SANDBOX_REPOS, TP_PRIVATE_WORDS) come from .env
# (gitignored; .env.example shows them).
set dotenv-load

harness := "scripts/harness"
export TP_SITE_DIR := justfile_directory()
# outputs under target/ (gitignored), not a build/ dir of this repo
export TP_BUILD_DIR := justfile_directory() / "target/harness"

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

# Regenerate crates/telepatch/tests/fixtures/os-release/<distro> from the
# upstream images named in ../docker_images/docker-bake.hcl (needs docker and
# network; not part of the gate). omarchy's base image is stock Arch plus a
# pacman repo, so its os-release is Arch's. pop-os and omarchy-host are
# hand-kept and not touched here.
os-fixtures:
    #!/usr/bin/env bash
    set -euo pipefail
    bash {{harness}}/lib/docker-guard.sh
    out=crates/telepatch/tests/fixtures/os-release
    mkdir -p "$out"
    sed -nE 's/^ *([a-z0-9]+) += \{ root = "([^"]+)".*/\1 \2/p' ../docker_images/docker-bake.hcl |
    while read -r distro image; do
        echo "$distro <- $image"
        docker run --rm "$image" sh -c 'cat /etc/os-release 2>/dev/null || cat /usr/lib/os-release' > "$out/$distro"
    done

# Every docker recipe below (and os-fixtures) starts with the guard and takes a
# docker endpoint: DOCKER_HOST reaching a disposable daemon, TP_DOCKER_VM its
# name, and the label tp-docker-vm=<name> on that daemon; without them it
# exits 2. The recipes that publish a port also read TP_DOCKER_VM_PUBLISH (the
# address the daemon's machine publishes on), TP_DOCKER_VM_ADDR (the address to
# connect to) and TP_DOCKER_VM_PORTS (first-last).
#
# Live: start each upstream image in docker, read `os` through the docker
# transport, compare with the committed fixtures. Needs docker; may pull.
test-live-os:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored os_

# Live: the package playbook through the executor on ubuntu:24.04 and
# rockylinux/rockylinux:10 via docker exec; second run must change nothing.
test-live-pkg:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture pkg_

# Live: the mise source's system layer in a fresh ubuntu:24.04 container as
# root (mise installed with an InstallerScript): run 2 changed 0 with the network
# cut, root-owned config, system shim, a plain user runs it, pin, latest.
# Needs docker and the network.
test-live-mise:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture mise_

# Live: the SSH transport against an ubuntu:24.04 sshd container (root
# shell via sudo, read_os, AuthFailed, ConnectRefused, SudoRefused). Needs
# docker, ssh, ssh-keygen and the network for apt.
test-live-ssh:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture ssh_

# Live: `run --inventory` over two sshd containers on the docker endpoint, each on
# its own port of TP_DOCKER_VM_PORTS (named in one inventory as
# ssh://tp@addr:port, a throwaway known-hosts file); a group var reaches one
# only. Needs docker, ssh, ssh-keygen and the network for apt.
test-live-inventory:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture inventory::

# Live: the group primitive (and, from T47, the user primitive) on
# ubuntu:24.04 and rockylinux/rockylinux:10 via docker exec; second run
# must change nothing. Needs docker.
test-live-user:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture group:: user::

# Live: the repo primitive with Docker's real repositories on ubuntu:24.04
# (apt, deb822 + keyring) and rockylinux/rockylinux:10 (dnf .repo), each
# installing docker-ce-cli from it in the same run; second run must change
# nothing. Needs docker and the network.
test-live-repo:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture repo_

# Live: the svc primitive on ubuntu:24.04 and rockylinux/rockylinux:10 in
# plain containers with no init: skipped without systemctl; with systemd
# installed, the unit is enabled offline and the start is skipped; second
# run must change nothing. Needs docker and the network (apt/dnf).
test-live-svc:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture svc_

# Live: the unit primitive on ubuntu:24.04 and rockylinux/rockylinux:10 in
# plain containers with no init: systemd installed by a pkg op, then a unit
# and a drop-in written and checked by systemd-analyze verify, the unit
# enabled offline (no daemon-reload without a running systemd); second run
# must change nothing; a unit verify refuses is not written. Needs docker
# and the network (apt/dnf).
test-live-unit:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture unit_

# Live: the fetch value with .from(..) and .unpack(..).strip(1) on
# ubuntu:24.04 and rockylinux/rockylinux:10 in plain containers with no init:
# a python3 http.server on 127.0.0.1 inside the container serves a file and a
# tar.gz; run 1 downloads, verifies, caches by sha256, places and unpacks;
# the server is then stopped and run 2 must change nothing and call no
# network; a wrong checksum blocks before apply. Needs docker and the network
# (apt/dnf for python3, and curl where the image has none).
test-live-fetch:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture fetch_

# Live: git checkout on ubuntu:24.04. The remote is a bare repo created
# inside the container. Needs docker and the network (apt install git).
test-live-git:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture git_

# Live: the Terminfo resource on ubuntu:24.04. Run 1 compiles an entry with
# tic; run 2 changes nothing. Needs docker and the network (apt install
# ncurses-bin).
test-live-resource:
    bash {{harness}}/lib/docker-guard.sh
    cargo test -p telepatch --test live -- --ignored --nocapture resource_

# Live: OpenBao dev server in a plain debian:13 container on the docker
# endpoint's daemon. Inherited BAO_* and VAULT_* are dropped here; the test
# sets its own. Nothing reads .env. Needs the docker endpoint and the network.
test-live-openbao:
    #!/usr/bin/env bash
    set -euo pipefail
    bash {{harness}}/lib/docker-guard.sh
    while IFS='=' read -r name _; do
        case $name in
            BAO_*|VAULT_*) unset "$name" ;;
        esac
    done < <(env)
    cargo test -p telepatch-openbao --test live -- --ignored --nocapture live_

# The harness's self-tests: the rules every harness script keeps (no site or
# host name in it), each script's --self-test against a fixture site, and the
# docker guard refusing every docker recipe of this justfile without a labelled
# daemon. No VM, no docker, no network: stubs only.
harness-selftest:
    bash {{harness}}/selftest.sh
    TP_GUARD_TARGETS=scripts/guard.targets bash {{harness}}/lib/docker-guard.sh --self-test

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
# A proof, not a gate: Ansible on one machine, the site on a second; same state.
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

# T124: record the real stage, cache, run dir and every mount point's
# `.telepatch` before and after `cargo test --workspace` here and `cargo
# test --workspace` in ../tp_roles and `cargo test` in ../tp_basic; fail on any difference. Read-only.
check-sandbox:
    bash scripts/check-sandbox.sh
