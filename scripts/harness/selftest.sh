#!/usr/bin/env bash
# The harness's own self-test (`just harness-selftest`): the rules every harness
# script keeps, then each script's --self-test, all against a fixture site
# (scripts/harness/selftest/site) with invented names. No VM, no docker, no
# network: stub vmtool and stub docker only.
#
#   bash scripts/harness/selftest.sh
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
fails=0
ok() { echo "ok   $*"; }
bad() { echo "FAIL $*"; fails=1; }

# 1. no site's or host's name inside the harness (the pattern is built in
# pieces so this file does not match itself)
lit='tp[-_]'"basic|veri"'tech|lab'"two|tp[-_]"'roles|ansible_lab'
if hits=$(grep -rInE "$lit" "$HERE" --exclude=selftest.sh); then
    bad "a site or host literal is in the harness:"; sed 's/^/     | /' <<<"$hits"
else ok "no site or host literal in scripts/harness (only the caller's env names them)"; fi

# 2. the fixture site, and the env a caller sets
scratch=$(mktemp -d); trap 'rm -rf "$scratch"' EXIT
site=$HERE/selftest/site
env_for() { # the common caller env, then the command
    env -u TP_SITE_DIR -u TP_SITE_BIN -u TP_VM_HOST -u TP_VM_CASES -u TP_ORACLE_CASES -u TP_VM_CHECKS -u TP_ORACLE_CHECKS \
        TP_SITE_DIR="$site" TP_SITE_BIN=build/demo-bin TP_VM_HOST=vmhost-x TP_BUILD_DIR="$scratch/build" \
        TP_VM_CASES="$site/vm.cases" TP_VM_CHECKS="$site/checks.sh" \
        TP_ORACLE_CASES="$site/oracle.cases" TP_ORACLE_CHECKS="$site/checks.sh" \
        TP_INTENDED_DIR="$site/intended" "$@"
}

# 3. every script's own self-test
for s in vm-host.sh docker-vm.sh lib/docker-guard.sh lib/compare.sh test-vm.sh test-vm-oracle.sh; do
    if [[ ! -f $HERE/$s ]]; then bad "$s is not in scripts/harness"; continue; fi
    rc=0; env_for bash "$HERE/$s" --self-test >"$scratch/out" 2>&1 || rc=$?
    if [[ $rc -eq 0 ]] && ! grep -q '^FAIL' "$scratch/out"; then ok "$s --self-test ($(grep -c '^ok' "$scratch/out") ok lines)"
    else bad "$s --self-test exited $rc"; grep -E '^FAIL' "$scratch/out" | head -5 | sed 's/^/     | /'; tail -3 "$scratch/out" | sed 's/^/     | /'; fi
done

# 4. the runners read the case table and the binary path from the caller
for r in test-vm.sh test-vm-oracle.sh; do
    [[ -f $HERE/$r ]] || { bad "$r is not in scripts/harness"; continue; }
done
if [[ -f $HERE/test-vm.sh ]]; then
    got=$(env_for bash "$HERE/test-vm.sh" --print-config demo_big 2>&1 || true)
    want=$'PB_NAME=demo/run\nPB_VARS=vars/demo-big.toml\nPB_MEMORY=1\nPB_DISK=30\nSITE_BIN=build/demo-bin'
    if [[ $got == "$want" ]]; then ok "test-vm.sh reads its row from the caller's table and the binary from TP_SITE_BIN"
    else bad "test-vm.sh --print-config demo_big:"; sed 's/^/     | /' <<<"$got"; fi
    rc=0; got=$(env_for bash "$HERE/test-vm.sh" ubuntu2404 no_such_case 2>&1) || rc=$?
    if [[ $rc -eq 2 && $got == *"no_such_case"*"demo, demo_big"* ]]; then ok "test-vm.sh refuses a case that is not in the table, naming the table's cases"
    else bad "test-vm.sh unknown case: exit $rc: $got"; fi
    rc=0; got=$(env_for bash "$HERE/test-vm.sh" ubuntu2404 demo 2>&1) || rc=$?
    if [[ $rc -eq 2 && $got == *"build/demo-bin not found"* ]]; then ok "test-vm.sh stops at a missing binary the caller named, before any VM"
    else bad "test-vm.sh missing binary: exit $rc: $got"; fi
    rc=0; got=$(env_for env -u TP_VM_CASES bash "$HERE/test-vm.sh" ubuntu2404 demo 2>&1) || rc=$?
    if [[ $rc -eq 2 && $got == *TP_VM_CASES* ]]; then ok "test-vm.sh without a case table: exit 2 naming TP_VM_CASES"
    else bad "test-vm.sh without TP_VM_CASES: exit $rc: $got"; fi
fi
if [[ -f $HERE/test-vm-oracle.sh ]]; then
    got=$(env_for bash "$HERE/test-vm-oracle.sh" --print-config demo_roles 2>&1 || true)
    want=$'OC_PLAYBOOK=playbooks/tp_demo_roles.yml\nOC_TP=demo_roles\nOC_VARS=vars/demo.toml\nOC_EXTRA={"x":["a","b"]}\nOC_USERS=bot,dev\nOC_ROLES=alpha beta\nOC_PRESEED=preseed/demo.sh\nOC_PLAYNAME=demo, two roles\nSITE_BIN=build/demo-bin'
    if [[ $got == "$want" ]]; then ok "test-vm-oracle.sh reads its row from the caller's table and the binary from TP_SITE_BIN"
    else bad "test-vm-oracle.sh --print-config demo_roles:"; sed 's/^/     | /' <<<"$got"; fi
    rc=0; got=$(env_for bash "$HERE/test-vm-oracle.sh" ubuntu2404 no_such_case 2>&1) || rc=$?
    if [[ $rc -eq 2 && $got == *"no_such_case"*"demo_plain, demo_roles"* ]]; then ok "test-vm-oracle.sh refuses a case that is not in the table, naming the table's cases"
    else bad "test-vm-oracle.sh unknown case: exit $rc: $got"; fi
    rc=0; got=$(env_for bash "$HERE/test-vm-oracle.sh" ubuntu2404 demo_plain 2>&1) || rc=$?
    if [[ $rc -eq 2 && $got == *"build/demo-bin not found"* ]]; then ok "test-vm-oracle.sh stops at a missing binary the caller named, before any VM"
    else bad "test-vm-oracle.sh missing binary: exit $rc: $got"; fi
fi
rc=0; got=$(env_for env -u TP_VM_HOST bash "$HERE/vm-host.sh" check 2>&1) || rc=$?
if [[ $rc -eq 2 && $got == *TP_VM_HOST* ]]; then ok "vm-host.sh without TP_VM_HOST: exit 2 naming it (the host comes from the caller)"
else bad "vm-host.sh without TP_VM_HOST: exit $rc: $got"; fi

exit $fails
