#!/usr/bin/env bash
# VM check over SSH, a proof of the SSH transport: get a fresh machine from the
# machine provider (TP_MACHINES, lib/machine.sh), apply a case of the site's
# playbooks to it with the site's binary (`<binary> run <name> --host`), check
# what the case checks, and take the machine down. This is the generic runner:
# the site (the repo whose binary and playbooks these are) names its directory,
# binary, machine provider, case table and checks file through the environment
# (lib/site.sh); nothing of any site or provider is written here.
#
#   test-vm.sh [--keep] <distro> <case>   (ubuntu2404; a case of TP_VM_CASES)
#   test-vm.sh --self-test                the generic checks, then the site's
#                                         `site_self_test` when it defines one
#   test-vm.sh --print-config <case>      the case's row as the runner reads it
#
# Env (lib/site.sh): TP_SITE_DIR, TP_SITE_BIN, TP_MACHINES (the provider),
# TP_VM_CASES (the case table), TP_VM_CHECKS (the checks file), TP_BUILD_DIR.
#
# The case table, one case per line, fields separated by `|`, `#` comments:
#   case|run name|vars file (site-relative)|memory GiB|disk GB (empty: the provider's)
# `run name` is what the binary's `run` is given; `case` is the argument here
# and names the machine (each `_` as `-`). Memory and disk are passed to the
# provider's machine_up as given.
#
# The checks file, sourced by this runner, defines (all optional but the first):
#   site_run_cases    the case's flow, run once the machine is up and its pre-state
#                     captured: it uses run <n> (below; each run is started with
#                     --shell, so run<n>.out holds the stream), sshv and the globals
#                     below, exits non-zero on a failure, and sets `last` (the
#                     number of the final run) and `verdict` (what it says of it)
#                     for the PASS line
#   site_prepare      before anything is made: may set RUN_VARS (a vars file to
#                     use in place of the table's), export what the checks need
#   site_finish       after the post-state capture: may exit 1
#   site_self_test    the site's own self-test cases, run by --self-test
# Globals the checks may read: ROOT (the site dir), SITE_BIN and SITE_BIN_NAME
# (the binary, absolute path and name), container (the case), distro, PB_NAME,
# PB_VARS, PB_MEMORY, PB_DISK, out (this run's output dir), dest (the machine's
# ssh login, MACHINE_DEST), key (empty: the key is one of MACHINE_SSH_OPTIONS,
# kept so `site_ssh_args "$key" ...` calls still work), RUN_EXTRA, RUN_TARGET.
# Helpers: run, changed_of, status_of, table_row, site_ssh_args (fills
# SITE_SSH_ARGS), machine_o_args (fills MACHINE_O_ARGS, ssh's -o arguments).
#
# Needs: the site's binary built (TP_SITE_BIN). This script does not read a
# container record.
#
# The machine is named <case>-<UTC stamp> (each `_` of the case as `-`); a trap
# calls machine_down for that one machine on every exit unless --keep. The
# binary and every guest command reach the machine through MACHINE_SSH_OPTIONS
# (lib/machine.sh).
#
# The comparison with the docker oracle's record is NON-GATING, a report only:
# containers and VMs differ in structure (systemd, kernel, udev, cloud-init, a
# slimmer base), so a useful playbook cannot be expected to add the same
# packages to both (seen: binfmt-support, a Recommends the VM satisfies with
# systemd). It prints, for `packages`, `pip` and `/usr/local/bin` by name and
# architecture, what the oracle added and the VM lacks, what the run added and
# the oracle lacks, the apt-sources diff and the count of version
# differences. Equivalence of Ansible and the site's binary on a VM is
# a separate check, test-vm-oracle.sh. The machine's first-boot wait and
# apt-get update are lib/machine.sh's machine_ready.
#
# Exit: 2 on a usage error or an environment problem (no provider, the machine
# not made); 1 when the case's checks fail or a machine is still up after
# machine_down failed; 3 on a memory failure (the kernel's OOM killer ran on
# the machine).
#
# Outputs (gitignored): <build dir>/test-vm/<case>-<distro>/
#   the provider's logs, vm-pre.state, vm-post.state, vm-post.versions,
#   run1.jsonl, run2.jsonl, run1.out, run2.out, comparison.txt
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
MACHINE_TAG=test-vm

die() { echo "test-vm: $*" >&2; exit 2; }

# shellcheck source=lib/site.sh
source "$HERE/lib/site.sh"
site_dir_init
site_bin_init
cases_file TP_VM_CASES "${TP_VM_CASES:-}"
# the site's checks: its hooks and its case flow (functions only; nothing runs yet)
if [[ -n ${TP_VM_CHECKS:-} ]]; then
    [[ -f $TP_VM_CHECKS ]] || die "TP_VM_CHECKS '$TP_VM_CHECKS' is not a file"
    # shellcheck source=/dev/null
    source "$TP_VM_CHECKS"
fi

# the machine contract and the ssh-side helpers: sshv, machine_state, machine_start, machine_cleanup
# shellcheck source=lib/machine.sh
source "$HERE/lib/machine.sh"

# ---- the comparison (also used by --self-test) -----------------------------

GATED='^(packages|pip|/usr/local/bin)$'

# items <state> : "<section>|<item>" for every line of a gated section.
items() {
    awk -v gated="$GATED" '
        /^== .* ==$/ { s = substr($0, 4, length($0) - 6); next }
        s ~ gated && NF { print s "|" $0 }
    ' "$1" | LC_ALL=C sort -u
}

# section <state> <name> : the lines of one section.
section_of() {
    awk -v want="$2" '
        /^== .* ==$/ { s = substr($0, 4, length($0) - 6); next }
        s == want { print }
    ' "$1"
}

# compare_vm <oracle dir> <vm dir> : reads base.state and telepatch.state from
# the oracle dir, vm-pre.state and vm-post.state from the vm dir; writes and
# prints <vm dir>/comparison.txt. A report only: it always returns 0.
compare_vm() {
    local o=$1 v=$2 t
    t=$(mktemp -d)
    items "$o/base.state" >"$t/base"
    items "$o/telepatch.state" >"$t/oracle"
    items "$v/vm-pre.state" >"$t/pre"
    items "$v/vm-post.state" >"$t/post"
    LC_ALL=C comm -23 "$t/oracle" "$t/base" >"$t/oracle-added"
    LC_ALL=C comm -23 "$t/post" "$t/pre" >"$t/vm-added"
    LC_ALL=C comm -23 "$t/oracle-added" "$t/post" >"$t/missing"
    LC_ALL=C comm -23 "$t/vm-added" "$t/oracle" >"$t/extra"
    {
        echo "NON-GATING: comparison with the docker oracle's record"
        echo "(containers and VMs differ in structure: systemd, kernel, udev, cloud-init, a slimmer base)"
        echo "oracle added $(wc -l <"$t/oracle-added") items; the run added $(wc -l <"$t/vm-added") items to the VM"
        if [[ -s $t/missing ]]; then
            echo "the oracle added these, the VM lacks them after the run ($(wc -l <"$t/missing")):"
            sed 's/^/  - /' "$t/missing"
        else
            echo "everything the oracle added is on the VM"
        fi
        if [[ -s $t/extra ]]; then
            echo "the run added these, the oracle's telepatch image lacks them ($(wc -l <"$t/extra")):"
            sed 's/^/  + /' "$t/extra"
        else
            echo "everything the run added is in the oracle"
        fi
        echo "the VM had $(wc -l <"$t/pre") gated items before the run ($(LC_ALL=C comm -23 "$t/pre" "$t/oracle" | wc -l) of them not in the oracle image)"
        if diff -u --label oracle-sources --label vm-sources \
            <(section_of "$o/telepatch.state" "apt sources") \
            <(section_of "$v/vm-post.state" "apt sources") >"$t/sources.diff"; then
            echo "apt sources identical"
        else
            echo "apt sources differ (oracle vs VM after the run):"
            sed 's/^/  /' "$t/sources.diff"
        fi
        if [[ -f $o/telepatch.versions && -f $v/vm-post.versions ]]; then
            # versions of the oracle-added packages, both sides
            local want
            want=$(sed -n 's/^packages|//p' "$t/oracle-added" | awk '{print $1 " " $2}')
            if [[ -n $want ]]; then
                section_of "$o/telepatch.versions" packages | awk 'NR==FNR{w[$1" "$2]=1; next} ($1" "$2) in w' <(echo "$want") - | LC_ALL=C sort >"$t/ov"
                section_of "$v/vm-post.versions" packages | awk 'NR==FNR{w[$1" "$2]=1; next} ($1" "$2) in w' <(echo "$want") - | LC_ALL=C sort >"$t/vv"
                local n
                n=$(diff "$t/ov" "$t/vv" | grep -c '^>' || true)
                echo "$n oracle-added packages have another version on the VM"
            fi
        fi
    } | tee "$v/comparison.txt"
    rm -f "$t"/*
    rmdir "$t"
    return 0
}

# oracle_report <oracle dir> <vm dir> : the comparison when the oracle record
# exists, else the skip line. Always returns 0.
oracle_report() {
    local o=$1 v=$2
    if [[ ! -f $o/base.state || ! -f $o/telepatch.state ]]; then
        echo "NON-GATING: no oracle record (the production acceptance runner was retired)"
        return 0
    fi
    compare_vm "$o" "$v"
}

# ---- the case table ------------------------------------------------------------

# playbook_config <case> : the case's row of TP_VM_CASES. Sets PB_NAME (what the
# binary's `run` is given), PB_VARS (relative to the site), PB_MEMORY (GiB) and
# PB_DISK (GB, empty for the image's size). Returns 1 for a case not in the table.
playbook_config() {
    local row
    row=$(case_row "$TP_VM_CASES" "$1") || return 1
    IFS='|' read -r _ PB_NAME PB_VARS PB_MEMORY PB_DISK <<<"$row"
}

# table_row <run.out> <status|changed> : the STATUS or CHANGED cell of the
# host row under the `HOST STATUS OK CHANGED ..` header. STATUS can be two
# words (`reboot pending`), so the row is read from the right of the status:
# the first field from the third on that starts four numbers (OK CHANGED
# FAILED NOT RUN) ends it.
table_row() {
    awk -v want="$2" '/^HOST  *STATUS/ {
        getline
        for (i = 3; i + 3 <= NF; i++)
            if ($i ~ /^[0-9]+$/ && $(i+1) ~ /^[0-9]+$/ && $(i+2) ~ /^[0-9]+$/ && $(i+3) ~ /^[0-9]+$/) break
        if (want == "changed") { print $(i+1); exit }
        s = $2; for (k = 3; k < i; k++) s = s " " $k
        print s; exit
    }' "$1"
}

# ---- a run (also used by --self-test) ---------------------------------------

# run <n> : starts the site's binary on the case's playbook, with what it
# prints in $out/run<n>.out and its events in $out/run<n>.jsonl, and then
# prints the status table. The binary is asked for --shell: without it a run
# prints one line per op, and with it the stream, a header
# `== <host> [<roles>] #<id> <desc> ==` and a result line `-> ..` for each op
# and the [prepare] lines, which is what a site's checks read from
# run<n>.out. The flow below sets RUN_TARGET and RUN_EXTRA before the first
# run.
run() { # n
    echo "=== run $1: $SITE_BIN_NAME run $PB_NAME ${RUN_TARGET[*]} --vars ${RUN_VARS:+(changed copy) }$PB_VARS --shell ${RUN_EXTRA[*]} ==="
    MACHINE_STEP="run $1: $SITE_BIN_NAME run $PB_NAME --host $dest"
    local rc=0 t0=$SECONDS
    site_ssh_args
    "$SITE_BIN" run "$PB_NAME" "${RUN_TARGET[@]}" "${SITE_SSH_ARGS[@]}" \
        --vars "${RUN_VARS:-$ROOT/$PB_VARS}" --log "$out/run$1.jsonl" --shell "${RUN_EXTRA[@]}" \
        >"$out/run$1.out" 2>&1 || rc=$?
    sed -n '/^HOST  *STATUS/,$p' "$out/run$1.out"
    echo "run $1 took $((SECONDS - t0))s"
    return $rc
}

# services_vm_self_test : the log readers of the services_vm checks, on
# synthetic run output (the wording is telepatch's executor: a header
# `== <host> [<roles>] #<id> <desc> ==`, then the op's result line).

self_test() {
    local t fails=0 got
    t=$(mktemp -d)
    mkdir "$t/o" "$t/v" "$t/none"
    local base=$'== packages ==\nbash amd64\n== pip ==\n== apt sources ==\n-- /etc/apt/sources.list\ndeb a\n== /usr/local/bin ==\n'
    local tp=$'== packages ==\nbash amd64\ncurl amd64\n== pip ==\n== apt sources ==\n-- /etc/apt/sources.list\ndeb a\n== /usr/local/bin ==\nuv\n'
    local pre=$'== packages ==\nbash amd64\nsnapd amd64\n== pip ==\n== apt sources ==\n-- /etc/apt/sources.list\ndeb a\n== /usr/local/bin ==\n'
    local post=$'== packages ==\nbash amd64\ncurl amd64\nsnapd amd64\n== pip ==\n== apt sources ==\n-- /etc/apt/sources.list\ndeb a\n== /usr/local/bin ==\nuv\n'
    printf '%s' "$base" >"$t/o/base.state"
    printf '%s' "$tp" >"$t/o/telepatch.state"
    printf '%s' "$pre" >"$t/v/vm-pre.state"
    # expect <name> <oracle dir> <text that must be in the output>: the report
    # returns 0, prints the text, and prints no line that says GATING (other
    # than NON-GATING) or FAIL.
    expect() {
        local name=$1 odir=$2 rc=0 ok=1
        oracle_report "$odir" "$t/v" >"$t/out" 2>&1 || rc=$?
        if [[ $rc -ne 0 ]]; then echo "FAIL $name: returned $rc, wanted 0"; ok=0; fi
        if ! grep -qF -- "$3" "$t/out"; then echo "FAIL $name: output lacks '$3'"; ok=0; fi
        if grep -E '(^|[^-])GATING|FAIL' "$t/out" >/dev/null; then echo "FAIL $name: output has a GATING or FAIL line"; ok=0; fi
        if [[ $ok -eq 1 ]]; then echo "ok   $name (returned $rc)"; else fails=1; fi
        sed 's/^/     | /' "$t/out"
    }
    # equal: the VM got what the oracle added (it also had snapd before)
    printf '%s' "$post" >"$t/v/vm-post.state"
    expect "equal" "$t/o" "NON-GATING: comparison with the docker oracle's record"
    # a package the oracle added is missing on the VM: reported, still 0
    printf '%s' "$post" | grep -v '^curl' >"$t/v/vm-post.state"
    expect "missing package" "$t/o" "- packages|curl amd64"
    # the run added a package the oracle lacks: reported, still 0
    printf '%s' "${post/snapd amd64/snapd amd64$'\n'zsh amd64}" >"$t/v/vm-post.state"
    expect "extra package" "$t/o" "+ packages|zsh amd64"
    # only apt sources differ: reported, still 0
    printf '%s' "${post/deb a/deb b}" >"$t/v/vm-post.state"
    expect "sources only" "$t/o" "apt sources differ"
    # no oracle record: the skip line is printed, still 0
    printf '%s' "$post" >"$t/v/vm-post.state"
    expect "no oracle record" "$t/none" "NON-GATING: no oracle record (the production acceptance runner was retired)"
    rm -f "$t"/o/* "$t"/v/* "$t/out"
    rmdir "$t/o" "$t/v" "$t/none" "$t"

    # the case table: every row parses, asks for a positive memory size, names a
    # machine lib/machine.sh accepts (`_` is not allowed); a name not in the
    # table is refused
    local names n
    names=$(awk -F'|' '/^[[:space:]]*#/ || NF == 0 { next } { print $1 }' "$TP_VM_CASES")
    [[ -n $names ]] && echo "ok   the case table has cases: $(case_names "$TP_VM_CASES")" || { echo "FAIL the case table is empty"; fails=1; }
    for n in $names; do
        if playbook_config "$n" && [[ -n $PB_NAME && -n $PB_VARS && $PB_MEMORY =~ ^[1-9][0-9]*$ && ( -z $PB_DISK || $PB_DISK =~ ^[1-9][0-9]*$ ) ]]; then
            echo "ok   case $n -> $PB_NAME|$PB_VARS|$PB_MEMORY|$PB_DISK"
        else echo "FAIL case $n: a field is missing or malformed ($PB_NAME|$PB_VARS|$PB_MEMORY|$PB_DISK)"; fails=1; fi
        if [[ -f $ROOT/$PB_VARS ]]; then echo "ok   case $n: vars file $PB_VARS exists"
        else echo "FAIL case $n: vars file $PB_VARS not found under the site dir"; fails=1; fi
        got=$(machine_name_for "$n" 20261112t000000z)
        if machine_name_ok "$got"; then echo "ok   machine name for $n -> $got"
        else echo "FAIL machine name for $n -> '$got' is refused by machine_name_ok"; fails=1; fi
    done
    if (playbook_config no_such_case_here) >/dev/null 2>&1; then echo "FAIL playbook_config accepted a case not in the table"; fails=1
    else echo "ok   a case not in the table is refused"; fi
    # table_row: STATUS (two words too) and CHANGED from a run's host row
    local hdr='HOST                 STATUS    OK CHANGED FAILED NOT RUN  DETAIL' tr
    tr=$(mktemp -d)
    printf '%s\n' "$hdr" 'bot@192.0.2.7  reboot pending    9       2      0       0' >"$tr/out"
    if [[ $(table_row "$tr/out" status) == "reboot pending" && $(table_row "$tr/out" changed) == 2 ]]; then echo "ok   table_row reads STATUS and CHANGED"
    else echo "FAIL table_row: '$(table_row "$tr/out" status)' '$(table_row "$tr/out" changed)'"; fails=1; fi
    rm -rf "$tr"
    # run: a stand-in for the site's binary records its arguments and prints a
    # stream and a table. It must be started with --shell, after the log and
    # before the case's extra arguments; what it printed is kept in run1.out,
    # and only the table is shown.
    local rs rc=0
    rs=$(mktemp -d)
    cat >"$rs/site-bin" <<EOF
#!/bin/sh
printf '%s\n' "\$@" >'$rs/argv'
echo '== bot@192.0.2.7 [demo] #1 sh true =='
echo '-> changed'
echo
echo '$hdr'
echo 'bot@192.0.2.7  changed    0       1      0       0'
EOF
    chmod +x "$rs/site-bin"
    got=$(
        SITE_BIN=$rs/site-bin
        SITE_BIN_NAME=site-bin
        PB_NAME=demo/run
        PB_VARS=vars/demo.toml
        out=$rs
        dest=bot@192.0.2.7
        MACHINE_SSH_OPTIONS=(IdentitiesOnly=yes)
        RUN_TARGET=(--host "$dest")
        RUN_EXTRA=(--reboot never)
        unset RUN_VARS
        run 1 2>&1
    ) || rc=$?
    local want
    want=$(printf '%s\n' run demo/run --host bot@192.0.2.7 --ssh-option IdentitiesOnly=yes \
        --vars "$ROOT/vars/demo.toml" --log "$rs/run1.jsonl" --shell --reboot never)
    if [[ $rc -eq 0 && -f $rs/argv && $(cat "$rs/argv") == "$want" ]]; then echo "ok   run starts the site's binary with --shell, after the log and before the case's extra arguments"
    else echo "FAIL run: exit $rc, the site's binary was started with: $(tr '\n' ' ' <"$rs/argv" 2>/dev/null || true)"; fails=1; fi
    if [[ $got == *"--shell --reboot never ==="* && $got == *"$hdr"* && $got != *"-> changed"* && $(cat "$rs/run1.out" 2>/dev/null) == *"-> changed"* ]]; then echo "ok   run names --shell in its heading, keeps what the binary printed in run1.out and shows the table"
    else echo "FAIL run printed:"; sed 's/^/     | /' <<<"$got"; fails=1; fi
    rm -rf "$rs"
    machine_lib_self_test || fails=1
    # the site's own cases
    if declare -F site_self_test >/dev/null; then site_self_test || fails=1; fi
    return $fails
}

print_config() {
    playbook_config "$1" || die "case '$1' is not in $TP_VM_CASES (one of: $(case_names "$TP_VM_CASES"))"
    printf '%s\n' "PB_NAME=$PB_NAME" "PB_VARS=$PB_VARS" "PB_MEMORY=$PB_MEMORY" "PB_DISK=$PB_DISK" "SITE_BIN=$SITE_BIN_REL"
}

if [[ ${1:-} == --self-test ]]; then self_test; exit $?; fi
if [[ ${1:-} == --print-config ]]; then print_config "${2:-}"; exit 0; fi

# ---- arguments --------------------------------------------------------------
keep=0
if [[ ${1:-} == --keep ]]; then keep=1; shift; fi
distro=${1:-}; container=${2:-}
[[ -n $distro && -n $container ]] || die "usage: test-vm.sh [--keep] <distro> <case> | --self-test | --print-config <case>"
[[ $distro == ubuntu2404 ]] || die "only the ubuntu2404 image is supported, not '$distro'"
playbook_config "$container" || die "case '$container' is not in $TP_VM_CASES (one of: $(case_names "$TP_VM_CASES"))"

# ---- preflight --------------------------------------------------------------
# the machine provider first: nothing is made without one, and its own check runs
machine_load
machine_provider_check
[[ -x $SITE_BIN ]] || die "$SITE_BIN_REL not found: build the site's binary first"
[[ -f $ROOT/$PB_VARS ]] || die "$PB_VARS not found"
declare -F site_run_cases >/dev/null || die "TP_VM_CHECKS (${TP_VM_CHECKS:-not set}) does not define site_run_cases"

name=$(machine_name_for "$container" "$(date -u +%Y%m%dt%H%M%Sz)")

out=$BUILD_DIR/test-vm/$container-$distro
mkdir -p "$out"
rm -f "$out"/*

# the site's setup before the VM exists (a vars copy, a throwaway secret)
if declare -F site_prepare >/dev/null; then site_prepare; fi

# the memory report always; on a failure the OOM check (exit 3 when the
# kernel killed for memory: the gate stops, the memory is not raised); then
# machine_down unless --keep
cleanup() {
    local rc=$?
    machine_end "$out" "" "$rc" || rc=$?
    machine_cleanup "$keep" || exit 1
    exit $rc
}
trap cleanup EXIT

# ---- the machine (the provider's machine_up, then machine_ready) --------------
machine_start "$name" "$out" "" "$PB_MEMORY" "$PB_DISK"
dest=$MACHINE_DEST key=

# ---- state before -------------------------------------------------------------
machine_state "$HERE/image-state.sh" >"$out/vm-pre.state"
echo "captured $out/vm-pre.state ($(wc -l <"$out/vm-pre.state") lines)"

# ---- the runs -------------------------------------------------------------
changed_of() { table_row "$1" changed; }
status_of() { table_row "$1" status; }

# extra arguments for run() (above), empty unless the case's checks set them
RUN_EXTRA=()
# the target of run(): the VM by --host, or an inventory naming it
RUN_TARGET=(--host "$dest")

# the case's flow (the site's checks file): exits non-zero on a failure
site_run_cases

# ---- state after -----------------------------------------------------------------
# The capture does not decide the exit code.
crc=0
{ machine_state "$HERE/image-state.sh" >"$out/vm-post.state" \
    && machine_state "$HERE/image-state.sh" --versions >"$out/vm-post.versions"; } || crc=$?
if [[ $crc -ne 0 ]]; then
    echo "test-vm: WARNING: the post capture exited $crc" >&2
else
    echo "captured $out/vm-post.state ($(wc -l <"$out/vm-post.state") lines)"
fi
if declare -F site_finish >/dev/null; then site_finish; fi
echo "PASS: $PB_NAME on a $distro VM over SSH (run 1 ok; run ${last:-?} ${verdict:-?})"
exit 0
