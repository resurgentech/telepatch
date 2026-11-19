#!/usr/bin/env bash
# VM check over SSH, a proof of the SSH transport: create a fresh VM with
# ~/repos/jaredeh/vmtool, apply a case of the site's playbooks to it with the
# site's binary (`<binary> run <name> --host`), check what the case checks, and
# delete the VM. This is the generic runner: the site (the repo whose binary
# and playbooks these are) names its directory, binary, VM host, case table
# and checks file through the environment (lib/site.sh); nothing of any
# site is written here.
#
#   test-vm.sh [--keep] <distro> <case>   (ubuntu2404; a case of TP_VM_CASES)
#   test-vm.sh --self-test                the generic checks, then the site's
#                                         `site_self_test` when it defines one
#   test-vm.sh --print-config <case>      the case's row as the runner reads it
#
# Env (lib/site.sh): TP_SITE_DIR, TP_SITE_BIN, TP_VM_HOST, TP_VM_CASES (the
# case table), TP_VM_CHECKS (the checks file), TP_BUILD_DIR.
#
# The case table, one case per line, fields separated by `|`, `#` comments:
#   case|run name|vars file (site-relative)|memory GiB|disk GB (empty: the image's)
# `run name` is what the binary's `run` is given; `case` is the argument here
# and names the VM (each `_` as `-`). Memory is 1 for every tp-* VM (vm_up
# refuses any other size).
#
# The checks file, sourced by this runner, defines (all optional but the first):
#   site_run_cases    the case's flow, run once the VM is up and its pre-state
#                     captured: it uses run <n> (below), sshv and the globals
#                     below, exits non-zero on a failure, and sets `last` (the
#                     number of the final run) and `verdict` (what it says of it)
#                     for the PASS line
#   site_prepare      before anything is made: may set RUN_VARS (a vars file to
#                     use in place of the table's), export what the checks need
#   site_finish       after the post-state capture: may exit 1
#   site_self_test    the site's own self-test cases, run by --self-test
# Globals the checks may read: ROOT (the site dir), SITE_BIN and SITE_BIN_NAME
# (the binary, absolute path and name), container (the case), distro, PB_NAME,
# PB_VARS, PB_MEMORY, PB_DISK, out (this run's output dir), dest and key (the
# VM's ssh login and key), RUN_EXTRA, RUN_TARGET. Helpers: run, changed_of,
# status_of, table_row, site_ssh_args (fills SITE_SSH_ARGS).
#
# Needs: the site's binary built (TP_SITE_BIN). This script does not read a
# container record.
#
# The VM is named tp-<case>-<UTC stamp>; a trap deletes that one VM on every
# exit unless --keep, then checks `vmtool list` no longer shows it. The SSH key
# is vmtool's, used in place from .machines/<host>/<vm>/ and never copied; the
# binary and every guest command reach the guest through vmtool's tunnel
# (ProxyCommand, lib/vm.sh). The VM is created, commissioned and checked on the
# VM host before bot is onboarded (vm_up).
#
# The comparison with the docker oracle's record is NON-GATING, a report only:
# containers and VMs differ in structure (systemd, kernel, udev, cloud-init, a
# slimmer base), so a useful playbook cannot be expected to add the same
# packages to both (seen: binfmt-support, a Recommends the VM satisfies with
# systemd). It prints, for `packages`, `pip` and `/usr/local/bin` by name and
# architecture, what the oracle added and the VM lacks, what the run added and
# the oracle lacks, the apt-sources diff and the count of version
# differences. Equivalence of Ansible and the site's binary on a VM is
# a separate check, test-vm-oracle.sh. The VM lifecycle (create, commission,
# onboard, wait, apt-get update, delete) is lib/vm.sh.
#
# Exit: 2 on a usage error or an environment problem (no VM IP, no
# onboarding); 1 when the case's checks fail or a VM is still listed after the
# delete; 3 on a memory failure (the kernel's OOM killer ran in the VM).
#
# Outputs (gitignored): <build dir>/test-vm/<case>-<distro>/
#   create.log, onboard.log, wait.log, prep.log, vm-pre.state, vm-post.state, vm-post.versions,
#   run1.jsonl, run2.jsonl, run1.out, run2.out, known_hosts, comparison.txt
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
VM_TAG=test-vm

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

# the VM lifecycle: vmtool, vm_ip, vm_listed, vm_up, sshv, vm_state, vm_cleanup
# shellcheck source=lib/vm.sh
source "$HERE/lib/vm.sh"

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

# vm_name_for <playbook> <stamp> : the VM's name, tp-<playbook>-<stamp>, with
# every `_` of the playbook as `-` (vm.sh accepts only tp-[a-z0-9-]+).
vm_name_for() { echo "tp-${1//_/-}-$2"; }

# site_ssh_args <key> <known_hosts> : fills SITE_SSH_ARGS, the ssh arguments of
# `<binary> run --host bot@<vm>`. The guest is reached through vmtool's tunnel:
# VM_PROXY_COMMAND (lib/vm.sh) is passed as the ProxyCommand option,
# which the telepatch ssh master takes as an ordinary option (only mux channels
# override ProxyCommand, with their own, to reuse the master).
site_ssh_args() {
    SITE_SSH_ARGS=(--ssh-key "$1" --ssh-option StrictHostKeyChecking=accept-new
        --ssh-option UserKnownHostsFile="$2" --ssh-option "ProxyCommand=$VM_PROXY_COMMAND")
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

# undo_fs_mid_run <listing> : the run id the playbook's last op printed

# vm_lib_self_test : lib/vm.sh's memory rule, OOM check and memory
# report, with sshv replaced by a stub (no VM, no ssh, no vmtool).
vm_lib_self_test() {
    local t fails=0 rc
    t=$(mktemp -d)
    # every tp-* VM at 1 GiB: vm_up refuses any other size before vmtool runs
    rc=0; (vmtool() { echo "vmtool ran" >"$t/vmtool"; }; vm_up tp-x "$t" "" 4) >"$t/out" 2>&1 || rc=$?
    if [[ $rc -eq 2 && ! -e $t/vmtool ]] && grep -q 'every tp-\* VM gets 1 GiB' "$t/out"; then echo "ok   vm_up refuses 4 GiB before vmtool"
    else echo "FAIL vm_up 4 GiB: exit $rc"; sed 's/^/     | /' "$t/out"; fails=1; fi
    [[ $VM_MEMORY_GIB == 1 && $VM_SWAP_GIB == 4 ]] && echo "ok   VM_MEMORY_GIB=1 VM_SWAP_GIB=4" || { echo "FAIL VM_MEMORY_GIB=$VM_MEMORY_GIB VM_SWAP_GIB=$VM_SWAP_GIB"; fails=1; }
    # no script passes any other memory to vm_up or vmtool
    if grep -nE -- '--memory [^"$]' "$HERE"/*.sh "$HERE"/lib/*.sh | grep -v 'vm_lib_self_test\|grep -nE\|t "unknown flag"'; then
        echo "FAIL a script asks for another memory size"; fails=1; else echo "ok   no harness script asks for more than 1 GiB"; fi
    if awk -F'|' '/^[[:space:]]*#/ || NF == 0 { next } $4 != 1 { bad = 1; print "case " $1 ": memory " $4 } END { exit !bad }' "$TP_VM_CASES"; then
        echo "FAIL the case table asks for another memory size"; fails=1; else echo "ok   no case in the table asks for more than 1 GiB"; fi
    # the OOM check: a kernel log with an oom-kill
    local kern=$'[ 812.1] cc1plus invoked oom-killer: gfp_mask=0x140cca\n[ 812.3] Out of memory: Killed process 4242 (cc1plus) total-vm:900000kB\n[ 812.4] oom_reaper: reaped process 4242 (cc1plus)'
    rc=0; (sshv() { printf '%s\n' "$kern"; }; VM_DEST=bot@192.0.2.7 VM_STEP="run 1: site run demo"; vm_oom_check "$t" "") >"$t/out" 2>&1 || rc=$?
    if [[ $rc -eq 1 ]] && grep -q 'MEMORY FAILURE' "$t/out" && grep -q 'step running: run 1: site run demo' "$t/out" \
        && grep -q 'killed: Killed process 4242 (cc1plus)' "$t/out" && grep -q 'Out of memory: Killed process 4242' "$t/kernel.log"; then
        echo "ok   oom: line, killed process and step printed, kernel.log kept"
    else echo "FAIL oom check: exit $rc"; sed 's/^/     | /' "$t/out"; fails=1; fi
    rc=0; (sshv() { echo '[ 1.0] Linux version 6.8'; }; VM_DEST=bot@192.0.2.7; vm_oom_check "$t" "") >"$t/out" 2>&1 || rc=$?
    [[ $rc -eq 0 && ! -s $t/out ]] && echo "ok   no oom: silent, 0" || { echo "FAIL no-oom check: exit $rc"; fails=1; }
    # vm_end: a failure with an OOM returns 3, without one keeps the status
    rc=0; (sshv() { printf '%s\n' "$kern"; }; VM_DEST=bot@192.0.2.7; vm_end "$t" "" 1) >"$t/out" 2>&1 || rc=$?
    [[ $rc -eq 3 ]] && echo "ok   vm_end: failure with oom -> 3" || { echo "FAIL vm_end oom: $rc"; fails=1; }
    rc=0; (sshv() { echo quiet; }; VM_DEST=bot@192.0.2.7; vm_end "$t" "" 0) >"$t/out" 2>&1 || rc=$?
    [[ $rc -eq 0 ]] && echo "ok   vm_end: success -> 0" || { echo "FAIL vm_end ok: $rc"; fails=1; }
    # the memory report: peak used = total - free - buff - cache, peak swap
    local rep=$'== free -m\n               total        used        free      shared  buff/cache   available\nMem:             957         300         400           1         257         657\nSwap:           4095          12        4083\n== swapon --show\nNAME     TYPE SIZE USED PRIO\n/tp-swap file   4G  12M   -2\n== vmstat -S M -s\n 957 M total memory\n== vmstat -n -S M 5 (sampler)\nprocs -----------memory---------- ---swap-- -----io---- -system-- ------cpu-----\n r  b   swpd   free   buff  cache   si   so    bi    bo   in   cs us sy id wa st\n 1  0      0    600     20    200    0    0     1     1   10   10  1  1 98  0  0\n 2  0    700     50     10    100    0    0     1     1   10   10  1  1 98  0  0\n 1  0     12    400     17    240    0    0     1     1   10   10  1  1 98  0  0'
    (sshv() { printf '%s\n' "$rep"; }; VM_DEST=bot@192.0.2.7; vm_mem_report "$t" "") >"$t/out" 2>&1
    if grep -q 'memory: total 957 MiB; peak used 797 MiB, peak swap used 700 MiB (3 vmstat samples' "$t/out" && grep -q '^Mem: ' "$t/out"; then
        echo "ok   memory report: free -m and peak used 797, swap 700"
    else echo "FAIL memory report"; sed 's/^/     | /' "$t/out"; fails=1; fi
    rm -rf "$t"
    return $fails
}
# vm_host_self_test : lib/vm.sh's create, check, commission, onboard,
# reach and delete, with a stub `vmtool` (at VMTOOL_DIR/vmtool), ssh and a fake
# clock (no network, no daemon, no VM). Each ssh call is written as its
# arguments joined by US (0x1f) and ended by RS (0x1e); each vmtool call is its
# arguments on a line of $d/log.vmtool.
vm_host_self_test() {
    local d fails=0 rc n got want pre H mem1=1
    d=$(mktemp -d)
    mkdir -p "$d/bin" "$d/vt/.machines/$VM_HOST/tp-x" "$d/out"
    : >"$d/vt/.machines/$VM_HOST/tp-x/id_ed25519"
    cat >"$d/bin/ssh" <<'XEOF'
#!/usr/bin/env bash
{ printf '%s\x1f' "$@"; printf '\x1e'; } >>"$STUB_LOG"
case ${!#} in *swapon*) echo '/tp-swap file 4G' ;; esac
exit 0
XEOF
    # the stub vmtool: `list` is vmtool's real format; `cmd` answers like the
    # guest (uptime, kernel hostname), and the hostname becomes tp-x once the
    # commission playbook has run; STUB_CMD_FAILS connection failures first
    cat >"$d/vt/vmtool" <<'XEOF'
#!/usr/bin/env bash
echo "$*" >>"$STUB_LOG.vmtool"
case $1 in
    list)
        cat "$STUB_LIST"
        [[ -e $STUB_LOG.commissioned && -n ${STUB_POST_CLASH:-} ]] && echo "$TP_VM_HOST/vt-r9  running  8  8 GiB  off  192.168.122.50"
        exit "${STUB_LIST_RC:-0}" ;;
    delete) [[ ${STUB_DELETE_RC:-0} -ne 0 ]] && exit "$STUB_DELETE_RC"; sed -i "\\|^$2 |d" "$STUB_LIST"; echo "$2" >>"$STUB_LOG.deleted"; exit 0 ;;
    create) exit "${STUB_CREATE_RC:-0}" ;;
    playbook) [[ $3 == commission.yml ]] && : >"$STUB_LOG.commissioned"; exit "${STUB_PB_RC:-0}" ;;
    cmd)
        n=$(cat "$STUB_LOG.cmdn" 2>/dev/null || echo 0); echo $((n + 1)) >"$STUB_LOG.cmdn"
        [[ $n -ge ${STUB_CMD_FAILS:-0} ]] || { echo "ssh: connect to host failed" >&2; exit 255; }
        echo "${STUB_UP:-25.50} 40.20"
        if [[ -e $STUB_LOG.commissioned ]]; then echo "${STUB_POST_HOST:-tp-x}"; else echo "${STUB_PRE_HOST:-ubuntu}"; fi
        exit 0 ;;
esac
exit 0
XEOF
    chmod +x "$d/bin/ssh" "$d/vt/vmtool"
    local hdr='NAME              STATE    VCPUS  MEMORY  AUTOSTART  IP'
    local list="$hdr"$'\n'"$VM_HOST"$'/vt-r1  running  16     12 GiB  off        192.168.122.126\n'"$VM_HOST"$'/tp-x  running  1  1 GiB  off  192.168.122.50\n'"$VM_HOST"$'/vt-r4  running  8      8 GiB   off        -'
    reset() { : >"$d/log"; rm -f "$d/log.vmtool" "$d/log.commissioned" "$d/log.deleted" "$d/log.cmdn" "$d/log.clock"; printf '%s\n' "$list" >"$d/list"; rm -rf "$d/out"; mkdir -p "$d/out"; }
    decode() { # <log> : one line per ssh call, `RAW <args>`
        local rec f
        while IFS= read -r -d $'\x1e' rec; do
            mapfile -d $'\x1f' -t f < <(printf '%s' "$rec")
            printf 'RAW %s\n' "${f[*]}"
        done <"$1"
    }
    chk() { # name rc detail...
        local name=$1 ok=$2; shift 2
        if [[ $ok -eq 0 ]]; then echo "ok   $name"; else echo "FAIL $name"; printf '     | %s\n' "$@"; fails=1; fi
    }
    # run <keep> : record, vm_up, sshv, tunnel, then the cleanup an EXIT trap does in the
    # real scripts, in a subshell; facts into $d/facts, ending with `exit=<status>` (vm_up's
    # die exits the subshell, as it exits a script).
    # The clock: the first vm_epoch is 1000, every later one 1000 + STUB_ELAPSED (default 120).
    run() {
        local keep=$1
        reset
        : >"$d/facts"
        (
            export PATH="$d/bin:$PATH" STUB_LOG=$d/log STUB_LIST=$d/list VMTOOL_DIR=$d/vt VM_RETRY_SLEEP=0 VM_RETRY_SECS=${VM_RETRY_SECS:-2}
            vm_epoch() { local c; c=$(cat "$d/log.clock" 2>/dev/null || echo 0); echo $((c + 1)) >"$d/log.clock"; echo $((c == 0 ? 1000 : 1000 + ${STUB_ELAPSED:-120})); }
            vm_record tp-x
            trap 'echo "exit=$?" >>"$d/facts"; vm_cleanup "$keep" >"$d/cleanup.out" 2>&1 || echo "cleanup-rc=$?" >>"$d/facts"' EXIT
            vm_up tp-x "$d/out" "" >"$d/up.out" 2>&1
            { echo "key=$VM_KEY"; echo "dest=$VM_DEST"; echo "ip=$VM_IP"; echo "proxy=$VM_PROXY_COMMAND"; printf 'opts=%s\n' "${VM_SSH_OPTS[*]}"; } >>"$d/facts"
            sshv 'echo hi' >/dev/null
            vm_tunnel_argv "$d/s.sock"; echo "tunnel=${VM_TUNNEL_ARGV[*]}" >>"$d/facts"
        ) 2>"$d/up.err" || true
        decode "$d/log" >"$d/dec"
    }
    vlog() { cat "$d/log.vmtool"; }

    # ---- the happy path: one VM, create, check, commission, check, onboard, delete ----
    run 0
    got=$(vlog)
    want="create $VM_HOST/tp-x ubuntu2404.qcow2 --memory $mem1 --disk-size 14"$'\ncmd '"$VM_HOST"$'/tp-x cat /proc/uptime /proc/sys/kernel/hostname\nlist '"$VM_HOST"$'\nplaybook '"$VM_HOST"$'/tp-x commission.yml\ncmd '"$VM_HOST"$'/tp-x cat /proc/uptime /proc/sys/kernel/hostname\nlist '"$VM_HOST"$'\nplaybook '"$VM_HOST"$'/tp-x setup_bot.yml --extra-var ansible_ssh_extra_args=\'-o ProxyCommand="'"$d/vt/vmtool tunnel $VM_HOST/tp-x"$'"\'\nlist '"$VM_HOST"$'\ndelete '"$VM_HOST"$'/tp-x\nlist '"$VM_HOST"$''
    [[ $got == "$want" ]]; chk "vmtool argv in order: create (no --pool, no --playbook), packer check, commission.yml, packer check, setup_bot.yml (ProxyCommand as ssh extra args), delete" $? "$got" "$(head -10 "$d/up.out" "$d/up.err")"
    ! grep -q -- '--pool\|--playbook' "$d/log.vmtool"; chk "create has neither --pool nor --playbook" $?
    grep -qxF 'pre-commission check: ok (hostname ubuntu, uptime 25.50s < 120s since create, IP 192.168.122.50 on no other row)' "$d/up.out"
    chk "step 2 prints its ok line" $? "$(grep -a 'commission check' "$d/up.out")"
    grep -qxF 'post-commission check: ok (hostname tp-x, IP 192.168.122.50 on no other row)' "$d/up.out"
    chk "step 4 prints its ok line" $? "$(grep -a 'commission check' "$d/up.out")"
    grep -qx 'exit=0' "$d/facts" && ! grep -q '^cleanup-rc' "$d/facts"; chk "vm_up and cleanup succeed" $? "$(cat "$d/facts" "$d/cleanup.out")"
    [[ $(sed -n 's/^key=//p' "$d/facts") == "$d/vt/.machines/$VM_HOST/tp-x/id_ed25519" && $(sed -n 's/^dest=//p' "$d/facts") == bot@tp-x ]]
    chk "the bot key is used in place by path; destination bot@tp-x" $? "$(cat "$d/facts")"
    want="sh -c 'cd $d/vt && exec ./vmtool tunnel $VM_HOST/tp-x'"
    [[ $(sed -n 's/^proxy=//p' "$d/facts") == "$want" ]]; chk "ProxyCommand is vmtool's tunnel form" $? "$(grep '^proxy' "$d/facts")"
    pre="RAW -T -i $d/vt/.machines/$VM_HOST/tp-x/id_ed25519 -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=$d/out/known_hosts -o ProxyCommand=$want bot@tp-x "
    got=$(grep -c '^RAW ' "$d/dec")
    [[ $got -ge 4 && $(grep -cF "$pre" "$d/dec") -eq $got ]]; chk "sshv: -T, the key, IdentitiesOnly, per-run known_hosts, ProxyCommand, bot@tp-x, no ProxyJump ($got calls)" $? "$(cut -c1-300 "$d/dec" | head -3)"
    want="tunnel=ssh -i $d/vt/.machines/$VM_HOST/tp-x/id_ed25519 -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=$d/out/known_hosts -o ProxyCommand=sh -c 'cd $d/vt && exec ./vmtool tunnel $VM_HOST/tp-x' -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o StreamLocalBindUnlink=yes -N -L $d/s.sock:/var/run/docker.sock bot@tp-x"
    grep -qxF "$want" "$d/facts"; chk "docker tunnel argv: the same options plus the forward" $? "$(grep '^tunnel' "$d/facts")"
    ! grep -hE 'PRIVATE KEY|ssh-ed25519|packer/packer|--ssh-pass|sshpass' "$d/dec" "$d/facts" "$d/up.out" "$d/cleanup.out" | grep -q .; chk "no key material and no password in any argv or output" $?
    grep -qxF "VM tp-x deleted (not in 'vmtool list $VM_HOST')" "$d/cleanup.out"; chk "cleanup deletes and checks the list" $? "$(cat "$d/cleanup.out")"
    ! grep -q "@$VM_HOST\|ProxyJump" "$d/dec"; chk "no ssh to the VM host, no ProxyJump" $?

    # ---- --keep ----
    run 1
    grep -qxF -- "--keep: VM tp-x left running (delete with: cd $d/vt && ./vmtool delete $VM_HOST/tp-x)" "$d/cleanup.out"
    chk "--keep hint names the exact delete command" $? "$(cat "$d/cleanup.out")"
    ! grep -q '^delete' "$d/log.vmtool"; chk "--keep: nothing deleted" $?

    # ---- a connection failure is retried; a check failure is final ----
    STUB_CMD_FAILS=2 run 0
    [[ $(grep -c '^cmd ' "$d/log.vmtool") -eq 4 ]] && grep -qx 'exit=0' "$d/facts"; chk "step 2: two connection failures are retried, then it passes" $? "$(vlog)"
    VM_RETRY_SECS=0 STUB_CMD_FAILS=99 run 0
    grep -q '^exit=2$' "$d/facts" && grep -q 'pre-commission check: FAIL' "$d/up.out" && ! grep -q 'commission.yml' "$d/log.vmtool" && grep -q '^delete '"$VM_HOST"'/tp-x' "$d/log.vmtool"
    chk "step 2: no answer within the deadline: FAIL, no commission, VM deleted" $? "$(cat "$d/up.out"; vlog)"

    # ---- the refusals: each deletes our VM and never runs commission ----
    STUB_PRE_HOST=vt-r1 run 0
    grep -q '^exit=2$' "$d/facts" && grep -q 'pre-commission check: FAIL.*hostname vt-r1 is a vt-\* name' "$d/up.out" && ! grep -q 'commission.yml' "$d/log.vmtool" && [[ $(cat "$d/log.deleted") == $VM_HOST/tp-x ]]
    chk "pre-check: a vt-* hostname -> FAIL, commission never run, our VM deleted" $? "$(cat "$d/up.out"; vlog)"
    STUB_UP=9999.10 run 0
    grep -q '^exit=2$' "$d/facts" && grep -q 'pre-commission check: FAIL.*uptime 9999.10s is not less than the 120s' "$d/up.out" && ! grep -q 'commission.yml' "$d/log.vmtool" && [[ $(cat "$d/log.deleted") == $VM_HOST/tp-x ]]
    chk "pre-check: a stale uptime -> FAIL, commission never run, our VM deleted" $? "$(cat "$d/up.out"; vlog)"
    local list_keep=$list
    list=$list$'\n'"$VM_HOST"$'/vt-r2  running  16  12 GiB  off  192.168.122.50'
    run 0
    grep -q '^exit=2$' "$d/facts" && grep -q 'pre-commission check: FAIL.*IP 192.168.122.50 is also listed for: '"$VM_HOST"'/vt-r2' "$d/up.out" && ! grep -q 'commission.yml' "$d/log.vmtool" && [[ $(cat "$d/log.deleted") == $VM_HOST/tp-x ]]
    chk "pre-check: an IP on another row -> FAIL, commission never run, only our VM deleted" $? "$(cat "$d/up.out"; vlog)"
    list=$hdr$'\n'"$VM_HOST"$'/tp-x  running  1  1 GiB  off  -'
    run 0
    grep -q '^exit=2$' "$d/facts" && grep -q 'pre-commission check: FAIL.*no IP' "$d/up.out" && ! grep -q 'commission.yml' "$d/log.vmtool"
    chk "pre-check: no IP in the list -> FAIL, commission never run" $? "$(cat "$d/up.out")"
    list=$list_keep
    STUB_POST_HOST=ubuntu run 0
    grep -q '^exit=2$' "$d/facts" && grep -q 'post-commission check: FAIL.*hostname ubuntu, wanted tp-x' "$d/up.out" && grep -q 'commission.yml' "$d/log.vmtool" && ! grep -q 'setup_bot' "$d/log.vmtool" && [[ $(cat "$d/log.deleted") == $VM_HOST/tp-x ]]
    chk "post-check: wrong hostname -> FAIL, setup_bot never run, our VM deleted" $? "$(cat "$d/up.out"; vlog)"
    STUB_POST_CLASH=1 run 0
    grep -q '^exit=2$' "$d/facts" && grep -q 'post-commission check: FAIL.*IP 192.168.122.50 is also listed for: '"$VM_HOST"'/vt-r9' "$d/up.out" && ! grep -q 'setup_bot' "$d/log.vmtool" && [[ $(cat "$d/log.deleted") == $VM_HOST/tp-x ]]
    chk "post-check: a shared IP -> FAIL, setup_bot never run, our VM deleted" $? "$(cat "$d/up.out"; vlog)"
    STUB_PB_RC=1 run 0
    grep -q '^exit=2$' "$d/facts" && grep -q '^delete '"$VM_HOST"'/tp-x' "$d/log.vmtool" && ! grep -q 'setup_bot' "$d/log.vmtool"
    chk "a failing playbook stops the run and the VM is deleted" $? "$(cat "$d/up.out"; vlog)"
    # no vt-* VM is ever named in a vmtool command
    ! grep -hE '^(create|cmd|playbook|delete) '"$VM_HOST"'/vt-' "$d/log.vmtool" | grep -q .; chk "no command names a vt-* VM" $?

    # ---- delete: list failure, a failing delete ----
    reset
    rc=0; got=$( (export PATH="$d/bin:$PATH" STUB_LOG=$d/log STUB_LIST=$d/list STUB_LIST_RC=1 VMTOOL_DIR=$d/vt; vm_delete tp-x) 2>&1 ) || rc=$?
    [[ $rc -eq 1 && $got == *"delete tp-x by hand: cd $d/vt && ./vmtool delete $VM_HOST/tp-x"* ]] && ! grep -q '^delete' "$d/log.vmtool"
    chk "vm_delete: 'vmtool list' fails -> exit 1 and the exact command to run by hand" $? "rc=$rc $got"
    reset
    rc=0; got=$( (export PATH="$d/bin:$PATH" STUB_LOG=$d/log STUB_LIST=$d/list STUB_DELETE_RC=1 VMTOOL_DIR=$d/vt; vm_delete tp-x) 2>&1 ) || rc=$?
    [[ $rc -eq 1 && $got == *"vmtool delete $VM_HOST/tp-x failed"* ]]; chk "vm_delete: a failing delete -> exit 1 with a warning" $? "rc=$rc $got"

    # ---- names: vm_record and vm_delete refuse before any vmtool call ----
    for n in vt-r1 default 'tp-x;rm' tp- TP-x 'tp-x y' ''; do
        reset
        rc=0; (export PATH="$d/bin:$PATH" STUB_LOG=$d/log STUB_LIST=$d/list VMTOOL_DIR=$d/vt; vm_record "$n") >/dev/null 2>&1 || rc=$?
        [[ $rc -eq 2 && ! -s $d/log && ! -e $d/log.vmtool ]]; chk "vm_record '$n': exit 2, no call" $? "rc=$rc"
        rc=0; (export PATH="$d/bin:$PATH" STUB_LOG=$d/log STUB_LIST=$d/list VMTOOL_DIR=$d/vt; vm_delete "$n") >/dev/null 2>&1 || rc=$?
        [[ $rc -eq 2 && ! -s $d/log && ! -e $d/log.vmtool ]]; chk "vm_delete '$n': exit 2, no call" $? "rc=$rc"
    done
    rc=0; (VM_RECORDED=(); vm_record tp-ok-1; [[ ${VM_RECORDED[*]} == tp-ok-1 ]]) || rc=$?
    chk "vm_record tp-ok-1 is recorded" $rc
    # a VMTOOL_DIR the ProxyCommand text could not carry is refused
    rc=0; (VMTOOL_DIR="/x y/vt"; vm_proxy_command tp-x) >/dev/null 2>&1 || rc=$?
    [[ $rc -eq 2 ]]; chk "a VMTOOL_DIR with a space is refused (it would break the ProxyCommand quoting)" $? "rc=$rc"

    # ---- the 1 GiB refusal stays: before any call ----
    reset
    rc=0; (export PATH="$d/bin:$PATH" STUB_LOG=$d/log STUB_LIST=$d/list VMTOOL_DIR=$d/vt; vm_up tp-x "$d/out" "" 4) >"$d/o" 2>&1 || rc=$?
    [[ $rc -eq 2 && ! -s $d/log && ! -e $d/log.vmtool ]] && grep -q 'every tp-\* VM gets 1 GiB' "$d/o"; chk "vm_up 4 GiB refused before any vmtool or ssh call" $? "rc=$rc"

    # ---- test-vm.sh and test-vm-oracle.sh: bad args reach their own check, no call ----
    local s
    for s in test-vm test-vm-oracle; do
        reset
        rc=0
        PATH="$d/bin:$PATH" STUB_LOG="$d/log" STUB_LIST="$d/list" VMTOOL_DIR="$d/vt" bash "$HERE/$s.sh" nosuchdistro x >"$d/o" 2>&1 || rc=$?
        [[ $rc -eq 2 && ! -s $d/log && ! -e $d/log.vmtool ]] && grep -q 'only the ubuntu2404 image' "$d/o"
        chk "$s.sh reaches its own argument check with no ssh or vmtool call" $? "rc=$rc $(cat "$d/o")"
    done

    # ---- the site binary's ssh argv: the key, accept-new, the known_hosts, the ProxyCommand ----
    local -a want_a=(--ssh-key /k/id --ssh-option StrictHostKeyChecking=accept-new --ssh-option UserKnownHostsFile=/o/known_hosts
        --ssh-option "ProxyCommand=sh -c 'cd /v && exec ./vmtool tunnel $VM_HOST/tp-x'")
    if (VMTOOL_DIR=/v; VM_PROXY_COMMAND=$(vm_proxy_command tp-x); site_ssh_args /k/id /o/known_hosts; [[ $(printf '%s\x1f' "${SITE_SSH_ARGS[@]}") == "$(printf '%s\x1f' "${want_a[@]}")" ]])
    then chk "site binary ssh argv: --ssh-key, accept-new, known_hosts, --ssh-option ProxyCommand=<vmtool tunnel>, no ProxyJump" 0
    else chk "site binary ssh argv" 1; fi
    rm -rf "$d"
    return $fails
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

    # the case table: every row parses, runs with 1 GiB, names a VM vm.sh accepts
    # (`_` is not in tp-[a-z0-9-]+); a name not in the table is refused
    local names n
    names=$(awk -F'|' '/^[[:space:]]*#/ || NF == 0 { next } { print $1 }' "$TP_VM_CASES")
    [[ -n $names ]] && echo "ok   the case table has cases: $(case_names "$TP_VM_CASES")" || { echo "FAIL the case table is empty"; fails=1; }
    for n in $names; do
        if playbook_config "$n" && [[ -n $PB_NAME && -n $PB_VARS && $PB_MEMORY == 1 && ( -z $PB_DISK || $PB_DISK =~ ^[1-9][0-9]*$ ) ]]; then
            echo "ok   case $n -> $PB_NAME|$PB_VARS|$PB_MEMORY|$PB_DISK"
        else echo "FAIL case $n: a field is missing or malformed ($PB_NAME|$PB_VARS|$PB_MEMORY|$PB_DISK)"; fails=1; fi
        if [[ -f $ROOT/$PB_VARS ]]; then echo "ok   case $n: vars file $PB_VARS exists"
        else echo "FAIL case $n: vars file $PB_VARS not found under the site dir"; fails=1; fi
        got=$(vm_name_for "$n" 20261112t000000z)
        if vm_name_ok "$got"; then echo "ok   vm name for $n -> $got"
        else echo "FAIL vm name for $n -> '$got' is refused by vm_name_ok"; fails=1; fi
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
    vm_lib_self_test || fails=1
    vm_host_self_test || fails=1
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
[[ -x $SITE_BIN ]] || die "$SITE_BIN_REL not found: build the site's binary first"
[[ -f $ROOT/$PB_VARS ]] || die "$PB_VARS not found"
[[ -x $VMTOOL_DIR/vmtool ]] || die "$VMTOOL_DIR/vmtool not found"
declare -F site_run_cases >/dev/null || die "TP_VM_CHECKS (${TP_VM_CHECKS:-not set}) does not define site_run_cases"

name=$(vm_name_for "$container" "$(date -u +%Y%m%dt%H%M%Sz)")
vm_listed "$name" && die "a VM named $name already exists; not touching it"

out=$BUILD_DIR/test-vm/$container-$distro
mkdir -p "$out"
rm -f "$out"/*

# the site's setup before the VM exists (a vars copy, a throwaway secret)
if declare -F site_prepare >/dev/null; then site_prepare; fi

# the memory report always; on a failure the OOM check (exit 3 when the
# kernel killed for memory: the gate stops, the memory is not raised)
cleanup() {
    local rc=$?
    vm_end "$out" "" "$rc" || rc=$?
    vm_cleanup "$keep" || exit 1
    exit $rc
}
trap cleanup EXIT

# ---- create, onboard bot, wait, apt-get update (lib/vm.sh) -------------
vm_record "$name"
vm_up "$name" "$out" "" "$PB_MEMORY" "$PB_DISK"
key=$VM_KEY dest=$VM_DEST

# ---- state before -------------------------------------------------------------
vm_state "$HERE/image-state.sh" >"$out/vm-pre.state"
echo "captured $out/vm-pre.state ($(wc -l <"$out/vm-pre.state") lines)"

# ---- the runs -------------------------------------------------------------
changed_of() { table_row "$1" changed; }
status_of() { table_row "$1" status; }

# extra arguments for run(), empty unless the case's checks set them
RUN_EXTRA=()
# the target of run(): the VM by --host, or an inventory naming it
RUN_TARGET=(--host "$dest")

run() { # n
    echo "=== run $1: $SITE_BIN_NAME run $PB_NAME ${RUN_TARGET[*]} --vars ${RUN_VARS:+(changed copy) }$PB_VARS ${RUN_EXTRA[*]} ==="
    VM_STEP="run $1: $SITE_BIN_NAME run $PB_NAME --host $dest"
    local rc=0 t0=$SECONDS
    site_ssh_args "$key" "$out/known_hosts"
    "$SITE_BIN" run "$PB_NAME" "${RUN_TARGET[@]}" "${SITE_SSH_ARGS[@]}" \
        --vars "${RUN_VARS:-$ROOT/$PB_VARS}" --log "$out/run$1.jsonl" "${RUN_EXTRA[@]}" \
        >"$out/run$1.out" 2>&1 || rc=$?
    sed -n '/^HOST  *STATUS/,$p' "$out/run$1.out"
    echo "run $1 took $((SECONDS - t0))s"
    return $rc
}

# the case's flow (the site's checks file): exits non-zero on a failure
site_run_cases

# ---- state after -----------------------------------------------------------------
# The capture does not decide the exit code.
crc=0
{ vm_state "$HERE/image-state.sh" >"$out/vm-post.state" \
    && vm_state "$HERE/image-state.sh" --versions >"$out/vm-post.versions"; } || crc=$?
if [[ $crc -ne 0 ]]; then
    echo "test-vm: WARNING: the post capture exited $crc" >&2
else
    echo "captured $out/vm-post.state ($(wc -l <"$out/vm-post.state") lines)"
fi
if declare -F site_finish >/dev/null; then site_finish; fi
echo "PASS: $PB_NAME on a $distro VM over SSH (run 1 ok; run ${last:-?} ${verdict:-?})"
exit 0
