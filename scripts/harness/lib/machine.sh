# shellcheck shell=bash
# The machine contract of the VM runners (test-vm.sh, test-vm-oracle.sh)
# and of a docker-daemon maker, and the ssh-side helpers they share. Sourced, not run. No
# comparison logic lives here, and no machine is made here: the runners are
# given machines by a provider.
#
# A MACHINE PROVIDER is a bash file named by TP_MACHINES (an absolute path, or
# relative to TP_SITE_DIR). The runners source it and call:
#
#   machine_up <name> <out dir> <log prefix> <memory GiB> <disk GB>
#       Make a fresh ubuntu2404 machine called <name> and wait until it can be
#       reached over ssh. <name> is neutral: lowercase letters, digits and `-`
#       (the provider may map it to its own naming). <out dir> is this run's
#       output directory, <log prefix> the start of the log file names the
#       provider writes there ("" for create.log, "ansible-" for
#       ansible-create.log), <memory GiB> the memory the case wants (a
#       positive integer; a provider may refuse a size it does not offer),
#       <disk GB> the disk size, empty for the provider's default. It runs in
#       the runner's shell and sets:
#         MACHINE_DEST          user@host, the login the runners use. The user
#                               needs passwordless sudo.
#         MACHINE_SSH_OPTIONS   an array of ssh -o values, each `Key=Value`
#                               (the key as IdentityFile=<path> with
#                               IdentitiesOnly=yes, a ProxyCommand, the host-key
#                               policy and known_hosts file, BatchMode and
#                               timeouts all go here). They are used as given:
#                               by sshv (`-o` each), by the site binary's
#                               `--ssh-option` (each) and by the oracle's
#                               Ansible inventory (ansible_host and
#                               ansible_user from MACHINE_DEST,
#                               ansible_ssh_common_args from the options).
#                               A value holds no `"`, no `\` and no control
#                               character: the options are written into a
#                               shlex-split YAML string, and a value that
#                               would break that quoting is refused.
#       A failure exits (die) or returns non-zero; the runner stops, and its
#       exit cleanup calls machine_down for the name.
#
#   machine_down <name>
#       Delete the machine. Called when a run is done with it, and again on
#       every exit for every name machine_up was called for (even one that
#       never came up or is already gone), so it succeeds when nothing is
#       left. A non-zero return is reported and fails the run.
#
#   machine_check              (optional)
#       Is the provider ready (its host reachable, its tool installed)? Run
#       before any machine is made; non-zero stops the run with exit 2.
#
#   machine_keep_hint <name>   (optional)
#       One line printed after `--keep` left <name> running, for how to delete it.
#
# After machine_up the runners call machine_ready (below): the first-boot wait
# and the package-list refresh every provider's machine needs the same way.
# A provider may also start a memory sampler on the machine, writing
# `vmstat -n -S M 5` to MACHINE_VMSTAT_LOG (default /var/tmp/machine-vmstat.log):
# the memory report reads it when present.
#
# The runners define die() (message, exit 2) and may set MACHINE_TAG, the
# prefix of this library's warnings (default "machine"). Only names passed to
# machine_start are ever given to machine_down.

MACHINE_LIB_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
MACHINE_RECORDED=()
# set by machine_up
MACHINE_DEST=
MACHINE_SSH_OPTIONS=()
# the memory the current machine was asked for (for the memory-failure report)
MACHINE_MEMORY_GIB=
# the memory GiB the runners ask for when a case does not say
MACHINE_DEFAULT_MEMORY_GIB=1
# the sampler log on the machine (a provider may set another path)
MACHINE_VMSTAT_LOG=${MACHINE_VMSTAT_LOG:-/var/tmp/machine-vmstat.log}
# What the current script is doing, for the memory-failure report.
MACHINE_STEP=
# machine_o_args fills this: -o <option> for each MACHINE_SSH_OPTIONS entry
MACHINE_O_ARGS=()

machine_warn() { echo "${MACHINE_TAG:-machine}: $*" >&2; }

# ---- names ----------------------------------------------------------------------

# machine_name_ok <name> : true for lowercase letters, digits and -, not
# starting with -.
machine_name_ok() { [[ $1 =~ ^[a-z0-9][a-z0-9-]*$ ]]; }
# machine_require_name <name> : any other name dies (exit 2) before a provider call.
machine_require_name() { machine_name_ok "$1" || die "refusing machine name '$1': lowercase letters, digits and - only"; }
# machine_name_for <part>... : the parts joined by `-`, each `_` as `-`
# (a case name has underscores, a machine name has none).
machine_name_for() { local IFS=-; local s="$*"; echo "${s//_/-}"; }

# ---- the provider ---------------------------------------------------------------

# machine_load : source the provider TP_MACHINES names and check it defines
# machine_up and machine_down. Dies (exit 2) before anything is made.
machine_load() {
    local f=${TP_MACHINES:-} fn
    [[ -n $f ]] || die "TP_MACHINES is not set. It names a machine provider: a bash file that provides fresh machines (it defines machine_up and machine_down, and optionally machine_check). The contract is at the top of $MACHINE_LIB_DIR/machine.sh. Set TP_MACHINES in the environment or in the site's .env."
    case $f in /*) ;; *) f=${TP_SITE_DIR:-.}/$f ;; esac
    [[ -f $f ]] || die "TP_MACHINES '${TP_MACHINES}' is not a file (a machine provider: a bash file that provides fresh machines; the contract is at the top of $MACHINE_LIB_DIR/machine.sh)"
    # shellcheck source=/dev/null
    source "$f"
    for fn in machine_up machine_down; do
        declare -F "$fn" >/dev/null || die "TP_MACHINES '${TP_MACHINES}' does not define $fn (a machine provider must define machine_up and machine_down; the contract is at the top of $MACHINE_LIB_DIR/machine.sh)"
    done
}

# machine_provider_check : machine_check when the provider defines one; a
# failure dies (exit 2): no machine has been made.
machine_provider_check() {
    declare -F machine_check >/dev/null || return 0
    machine_check || die "the provider's machine_check failed ($TP_MACHINES); no machine was made"
}

# machine_validate_options : MACHINE_DEST is user@host and every option is
# Key=Value without a character that breaks the inventory's quoting. Dies otherwise.
machine_validate_options() {
    local o re='^[A-Za-z][A-Za-z0-9]*=[^"\\[:cntrl:]]+$'
    [[ $MACHINE_DEST =~ ^[^@[:space:]]+@[^@[:space:]]+$ ]] || die "the provider set MACHINE_DEST '$MACHINE_DEST'; it must be user@host"
    for o in "${MACHINE_SSH_OPTIONS[@]}"; do
        [[ $o =~ $re ]] || die "the provider set the ssh option '$o'; each must be Key=Value, with no double quote, backslash or control character in the value"
    done
}

# machine_o_args : fills MACHINE_O_ARGS with -o <option> per MACHINE_SSH_OPTIONS entry.
machine_o_args() {
    local o
    MACHINE_O_ARGS=()
    for o in "${MACHINE_SSH_OPTIONS[@]}"; do MACHINE_O_ARGS+=(-o "$o"); done
}

# machine_start <name> <out dir> <log prefix> <memory GiB> <disk GB> : record
# <name> as made by this run (before making it), call the provider's machine_up,
# check what it set, then machine_ready. The name is then the current machine.
machine_start() {
    local name=$1 out=$2 p=$3 mem=${4:-$MACHINE_DEFAULT_MEMORY_GIB} disk=${5:-}
    machine_require_name "$name"
    [[ $mem =~ ^[1-9][0-9]*$ ]] || die "memory '$mem' for $name is not a positive integer (GiB)"
    [[ -z $disk || $disk =~ ^[1-9][0-9]*$ ]] || die "disk '$disk' for $name is not a positive integer (GB)"
    MACHINE_RECORDED+=("$name")
    MACHINE_DEST= MACHINE_SSH_OPTIONS=() MACHINE_MEMORY_GIB=$mem
    MACHINE_STEP="making $name"
    machine_up "$name" "$out" "$p" "$mem" "$disk" || die "machine_up $name failed"
    machine_validate_options
    machine_ready "$out" "$p"
    MACHINE_STEP=
}

# machine_release <name> : machine_down now, and drop <name> from the names the
# exit cleanup would take down. Returns machine_down's status (the name stays
# recorded on a failure, so the cleanup tries again and reports it).
machine_release() {
    local n=$1 rc=0 keep=() r
    machine_down "$n" || rc=$?
    [[ $rc -eq 0 ]] || return "$rc"
    for r in "${MACHINE_RECORDED[@]}"; do [[ $r == "$n" ]] || keep+=("$r"); done
    MACHINE_RECORDED=("${keep[@]}")
}

# machine_cleanup <keep> : for every recorded name, say it is left running when
# <keep> is 1 (with the provider's machine_keep_hint line when it has one); else
# machine_down. Returns 1 when a machine_down failed.
machine_cleanup() {
    local keep=$1 n rc=0
    for n in "${MACHINE_RECORDED[@]}"; do
        if [[ $keep -eq 1 ]]; then
            echo "--keep: machine $n left running"
            if declare -F machine_keep_hint >/dev/null; then machine_keep_hint "$n" || true; fi
        else
            machine_down "$n" || rc=1
        fi
    done
    return $rc
}

# ---- reaching the machine -------------------------------------------------------

# sshv <remote command> : ssh to the current machine with its options.
sshv() { machine_o_args; ssh -T "${MACHINE_O_ARGS[@]}" "$MACHINE_DEST" "$@"; }

# site_ssh_args [ignored...] : fills SITE_SSH_ARGS, the ssh arguments of
# `<binary> run --host <dest>`: `--ssh-option <option>` for each of
# MACHINE_SSH_OPTIONS, which the site binary hands to ssh as -o. (The key and
# known_hosts arguments site checks still pass are ignored: both are options.)
site_ssh_args() {
    local o
    SITE_SSH_ARGS=()
    for o in "${MACHINE_SSH_OPTIONS[@]}"; do SITE_SSH_ARGS+=(--ssh-option "$o"); done
}

# machine_ansible_ssh_args : the options as the text of Ansible's
# ansible_ssh_common_args, which Ansible shlex-splits: `-o Key=Value` each, a
# value with a space or other shell-special character in double quotes (its
# single quotes stay literal inside them). machine_validate_options admits no
# character that breaks this.
machine_ansible_ssh_args() {
    local o s=
    for o in "${MACHINE_SSH_OPTIONS[@]}"; do
        if [[ $o =~ ^[A-Za-z0-9._/:=@+,-]+$ ]]; then s+="${s:+ }-o $o"; else s+="${s:+ }-o \"$o\""; fi
    done
    printf '%s' "$s"
}

# machine_tunnel_argv <sock> [port...] : sets MACHINE_TUNNEL_ARGV, the ssh that
# forwards the current machine's docker socket to <sock>. Built on
# MACHINE_SSH_OPTIONS, so its key and ProxyCommand are sshv's. Each <port> adds
# `-L 127.0.0.1:P:127.0.0.1:P` (after the socket forward): a TCP port a container
# publishes on the machine's loopback is reachable here on 127.0.0.1 with the
# same number. With only <sock> the argv is the socket forward alone.
machine_tunnel_argv() {
    local sock=$1 p fwd=()
    shift
    for p in "$@"; do fwd+=(-L "127.0.0.1:$p:127.0.0.1:$p"); done
    machine_o_args
    MACHINE_TUNNEL_ARGV=(ssh "${MACHINE_O_ARGS[@]}" -o ExitOnForwardFailure=yes -o ServerAliveInterval=30
        -o StreamLocalBindUnlink=yes -N -L "$sock:/var/run/docker.sock" "${fwd[@]}" "$MACHINE_DEST")
}

# machine_state <image-state.sh> [--versions] : scripts/image-state.sh on the
# current machine as root; the capture on stdout.
machine_state() {
    local script=$1; shift
    sshv "sudo -n sh -s -- $*" <"$script"
}

# machine_ready <out dir> <log prefix> : on the current machine, wait (bounded,
# 10 min) for cloud-init and a free dpkg lock, then `apt-get update
# --fix-missing`. The cloud image ships package lists from its build date,
# whose archive files are gone (observed: 404 on the first install); the
# oracle's Dockerfile runs the same update before the site's binary. It is done
# before the "before" capture so it is not counted as something the run added.
# Logs: <out>/<prefix>{wait,prep}.log.
machine_ready() {
    local out=$1 p=$2 ready deadline
    echo "=== waiting for cloud-init and a free dpkg lock ==="
    MACHINE_STEP="waiting for cloud-init on $MACHINE_DEST"
    ready='cloud-init status --wait >/dev/null 2>&1; s=$?; [ $s -eq 0 ] || [ $s -eq 2 ] || exit 1
if command -v fuser >/dev/null 2>&1; then
  ! sudo -n fuser /var/lib/dpkg/lock-frontend /var/lib/dpkg/lock >/dev/null 2>&1
else
  ! pgrep -x "apt|apt-get|dpkg|unattended-upgr" >/dev/null
fi'
    deadline=$((SECONDS + ${MACHINE_READY_SECS:-600}))
    until sshv "$ready" >>"$out/${p}wait.log" 2>&1; do
        [[ $SECONDS -lt $deadline ]] || { tail -5 "$out/${p}wait.log"; echo "FAIL: machine not ready after ${MACHINE_READY_SECS:-600}s (log: $out/${p}wait.log)"; exit 1; }
        sleep "${MACHINE_READY_SLEEP:-5}"
    done
    echo "ready"
    echo "=== apt-get update on the machine (as the oracle's Dockerfile does) ==="
    MACHINE_STEP="apt-get update on $MACHINE_DEST"
    sshv 'sudo -n apt-get -q update --fix-missing' >"$out/${p}prep.log" 2>&1 \
        || { tail -10 "$out/${p}prep.log"; die "apt-get update on the machine failed (log: $out/${p}prep.log)"; }
}

# ---- the memory report ----------------------------------------------------------

# machine_mem_report <out dir> <log prefix> : on the current machine, `free -m`,
# `vmstat -s` and the sampler's log (when there is one) into
# <out>/<prefix>memory.log, and a summary line: total memory, peak used (total -
# free - buffers - cache over the samples) and peak swap used. Never fails the
# caller.
machine_mem_report() {
    local out=$1 p=$2 f
    f=$out/${p}memory.log
    sshv "echo \"== free -m\"; free -m; echo \"== swapon --show\"; swapon --show; echo \"== vmstat -S M -s\"; vmstat -S M -s; echo \"== vmstat -n -S M 5 (sampler)\"; cat $MACHINE_VMSTAT_LOG 2>/dev/null" >"$f" 2>&1 || {
        machine_warn "WARNING: no memory report from $MACHINE_DEST"; return 0; }
    echo "=== memory on the machine (asked for ${MACHINE_MEMORY_GIB:-?} GiB) ==="
    sed -n '/^== free -m/,/^== swapon/p' "$f" | sed '1d;$d'
    awk '/^== free -m/ { s = "free" } /^== vmstat -n/ { s = "vm"; next }
         s == "free" && $1 == "Mem:" { total = $2 }
         s == "vm" && $1 ~ /^[0-9]+$/ && NF >= 6 {
             n++; used = total - $4 - $5 - $6; if (used > pu) pu = used; if ($3 > ps) ps = $3 }
         END { if (n) printf "memory: total %d MiB; peak used %d MiB, peak swap used %d MiB (%d vmstat samples, 5 s apart)\n", total, pu, ps, n
               else printf "memory: total %d MiB (no vmstat sampler log on the machine)\n", total }' "$f"
    return 0
}

# machine_oom_check <out dir> <log prefix> : the kernel log of the current
# machine into <out>/<prefix>kernel.log; when it has an `Out of memory` or
# `oom-kill` line, print those lines, the process the kernel killed and
# MACHINE_STEP, and return 1. The caller then stops the gate, keeps the evidence
# and takes the machine down; the memory is never raised.
machine_oom_check() {
    local out=$1 p=$2 f
    f=$out/${p}kernel.log
    sshv 'sudo -n journalctl -k --no-pager -o short-monotonic 2>/dev/null || sudo -n dmesg' >"$f" 2>&1 || return 0
    grep -Eq 'Out of memory|oom-kill|oom_reaper' "$f" || return 0
    echo "=== MEMORY FAILURE on $MACHINE_DEST at ${MACHINE_MEMORY_GIB:-?} GiB: the gate stops (memory is not raised) ==="
    echo "step running: ${MACHINE_STEP:-unknown}"
    echo "kernel:"
    grep -E 'Out of memory|oom-kill|oom_reaper' "$f" | sed 's/^/  /'
    echo "killed: $(grep -oE 'Killed process [0-9]+ \([^)]*\)' "$f" | sort -u | tr '\n' ' ')"
    echo "evidence: $f (and the memory report beside it)"
    return 1
}

# machine_end <out dir> <log prefix> <rc> : at the end of a run on the current
# machine, before it is taken down: the memory report, and on a failure
# (rc != 0) the memory-failure check. Returns 3 when the failure was a memory
# failure, else <rc>.
machine_end() {
    local out=$1 p=$2 rc=$3
    [[ -n ${MACHINE_DEST:-} ]] || return "$rc"
    machine_mem_report "$out" "$p"
    if [[ $rc -ne 0 ]] && ! machine_oom_check "$out" "$p"; then return 3; fi
    return "$rc"
}

# ---- self-test ------------------------------------------------------------------

# machine_lib_self_test : this library against the harness's stub provider
# (selftest/site/machines.sh) and a stub ssh: no machine, no network. Uses a
# TP_MACHINES of its own; the caller's is not read.
machine_lib_self_test() {
    local t fails=0 rc got want stub=$MACHINE_LIB_DIR/../selftest/site/machines.sh
    t=$(mktemp -d)
    mkdir -p "$t/bin" "$t/out"
    chk() { # name rc detail...
        local name=$1 ok=$2; shift 2
        if [[ $ok -eq 0 ]]; then echo "ok   $name"; else echo "FAIL $name"; printf '     | %s\n' "$@"; fails=1; fi
    }
    # a stub ssh: each call is its arguments joined by US (0x1f), ended by RS (0x1e)
    cat >"$t/bin/ssh" <<'XEOF'
#!/usr/bin/env bash
{ printf '%s\x1f' "$@"; printf '\x1e'; } >>"$STUB_SSH_LOG"
exit 0
XEOF
    chmod +x "$t/bin/ssh"

    # names
    local n ok_names=(dev-base-20261119t061749z a 0x demo-ansible-1) bad_names=('' -x 'a b' 'a_b' A 'a;b' 'a/b')
    for n in "${ok_names[@]}"; do machine_name_ok "$n"; chk "machine name '$n' is accepted" $?; done
    for n in "${bad_names[@]}"; do ! machine_name_ok "$n"; chk "machine name '$n' is refused" $?; done
    [[ $(machine_name_for dev_base 20261119t061749z) == dev-base-20261119t061749z && $(machine_name_for a_b ansible 1) == a-b-ansible-1 ]]
    chk "machine_name_for joins with - and turns _ into -" $?
    rc=0; (die() { echo "$*" >&2; exit 2; }; machine_require_name 'a b') >/dev/null 2>&1 || rc=$?
    [[ $rc -eq 2 ]]; chk "machine_require_name refuses a bad name (exit 2)" $? "rc=$rc"

    # the provider: unset, missing, not defining what it must, then good
    local sub
    sub() { (die() { echo "$*" >&2; exit 2; }; "$@") 2>&1; }
    rc=0; got=$(unset TP_MACHINES; sub machine_load) || rc=$?
    [[ $rc -eq 2 && $got == *TP_MACHINES* && $got == *"bash file that provides fresh machines"* && $got == *"lib/machine.sh"* ]]
    chk "TP_MACHINES unset: exit 2 naming it, what it is and where the contract is" $? "rc=$rc $got"
    rc=0; got=$(TP_MACHINES=$t/none.sh sub machine_load) || rc=$?
    [[ $rc -eq 2 && $got == *TP_MACHINES* && $got == *"not a file"* ]]; chk "TP_MACHINES a missing file: exit 2" $? "rc=$rc $got"
    printf 'machine_up() { :; }\n' >"$t/nodown.sh"
    rc=0; got=$(TP_MACHINES=$t/nodown.sh sub machine_load) || rc=$?
    [[ $rc -eq 2 && $got == *TP_MACHINES* && $got == *"machine_down"* ]]; chk "a provider without machine_down: exit 2 naming it" $? "rc=$rc $got"
    printf 'machine_down() { :; }\n' >"$t/noup.sh"
    rc=0; got=$(TP_MACHINES=$t/noup.sh sub machine_load) || rc=$?
    [[ $rc -eq 2 && $got == *"machine_up"* ]]; chk "a provider without machine_up: exit 2 naming it" $? "rc=$rc $got"
    (TP_MACHINES=$stub; machine_load; declare -F machine_up machine_down >/dev/null)
    chk "the stub provider loads" $?
    # a relative TP_MACHINES is resolved against TP_SITE_DIR
    (TP_SITE_DIR=$(dirname "$stub"); TP_MACHINES=machines.sh; machine_load; declare -F machine_up >/dev/null)
    chk "a relative TP_MACHINES is resolved against TP_SITE_DIR" $?

    # the flow with the stub provider: check first, record, up, options, down
    export STUB_MACHINES_LOG=$t/prov.log STUB_SSH_LOG=$t/ssh.log
    : >"$t/prov.log"; : >"$t/ssh.log"
    rc=0
    (
        export PATH="$t/bin:$PATH" MACHINE_READY_SLEEP=0
        die() { echo "$*" >&2; exit 2; }
        TP_MACHINES=$stub; machine_load
        machine_provider_check
        machine_start m-one "$t/out" "p-" 3 20
        { echo "dest=$MACHINE_DEST"; printf 'opts=%s\n' "${MACHINE_SSH_OPTIONS[*]}"; } >"$t/facts"
        sshv 'echo hi' >/dev/null
        site_ssh_args ignored ignored; printf '%s\x1f' "${SITE_SSH_ARGS[@]}" >"$t/siteargs"
        machine_tunnel_argv /s.sock 42201 42202; echo "tunnel=${MACHINE_TUNNEL_ARGV[*]}" >>"$t/facts"
        machine_cleanup 0 >"$t/cleanup.out"
    ) >"$t/flow.out" 2>&1 || rc=$?
    [[ $rc -eq 0 ]]; chk "start and cleanup with the stub provider succeed" $? "rc=$rc" "$(cat "$t/flow.out")"
    want=$'check\nup m-one p- 3 20\ndown m-one'
    [[ $(cat "$t/prov.log") == "$want" ]]; chk "provider calls in order: machine_check, machine_up <name> <prefix> <memory> <disk>, machine_down" $? "$(cat "$t/prov.log")"
    grep -qx 'dest=bot@m-one.invalid' "$t/facts"; chk "MACHINE_DEST is what the provider set" $? "$(cat "$t/facts")"
    local dec
    dec=$(tr '\037\036' ' \n' <"$t/ssh.log")
    [[ $(tr -cd '\036' <"$t/ssh.log" | wc -c) -eq 3 && $(head -1 <<<"$dec") == "-T -o IdentityFile=/stub/key -o IdentitiesOnly=yes -o UserKnownHostsFile=$t/out/known_hosts -o ProxyCommand=sh -c 'exec stub-tunnel m-one' bot@m-one.invalid "* ]]
    chk "sshv: -T, then -o <option> for each of MACHINE_SSH_OPTIONS as given, then the destination, nothing else" $? "$(head -3 <<<"$dec")"
    got=$(tr '\037' '\n' <"$t/siteargs")
    want=$(printf '%s\n' --ssh-option IdentityFile=/stub/key --ssh-option IdentitiesOnly=yes --ssh-option "UserKnownHostsFile=$t/out/known_hosts" --ssh-option "ProxyCommand=sh -c 'exec stub-tunnel m-one'")
    [[ $got == "$want" ]]; chk "the binary's ssh argv: --ssh-option <option> each, no --ssh-key, no ProxyJump" $? "$got"
    want="tunnel=ssh -o IdentityFile=/stub/key -o IdentitiesOnly=yes -o UserKnownHostsFile=$t/out/known_hosts -o ProxyCommand=sh -c 'exec stub-tunnel m-one' -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o StreamLocalBindUnlink=yes -N -L /s.sock:/var/run/docker.sock -L 127.0.0.1:42201:127.0.0.1:42201 -L 127.0.0.1:42202:127.0.0.1:42202 bot@m-one.invalid"
    grep -qxF "$want" "$t/facts"; chk "docker tunnel argv: the same options, the socket forward, one -L per port" $? "$(grep '^tunnel' "$t/facts")"
    [[ -s $t/out/p-wait.log || -f $t/out/p-prep.log ]]; chk "machine_ready ran on the new machine (wait and prep logs under the prefix)" $? "$(ls "$t/out")"
    # --keep, and the hint
    : >"$t/prov.log"
    (export PATH="$t/bin:$PATH" MACHINE_READY_SLEEP=0; die() { echo "$*" >&2; exit 2; }; TP_MACHINES=$stub; machine_load
        machine_start m-two "$t/out" "" 1 ""; machine_cleanup 1) >"$t/keep.out" 2>&1
    grep -qx -- '--keep: machine m-two left running' "$t/keep.out" && grep -qx 'stub: delete m-two by hand' "$t/keep.out" && ! grep -q '^down' "$t/prov.log"
    chk "--keep: says the machine was left, prints the provider's hint, takes nothing down" $? "$(cat "$t/keep.out" "$t/prov.log")"
    # a failing machine_check stops before anything is made
    : >"$t/prov.log"
    rc=0; (die() { echo "$*" >&2; exit 2; }; TP_MACHINES=$stub; STUB_CHECK_RC=1; machine_load; machine_provider_check) >"$t/o" 2>&1 || rc=$?
    [[ $rc -eq 2 && $(cat "$t/prov.log") == check ]]; chk "a failing machine_check: exit 2, no machine_up" $? "rc=$rc $(cat "$t/prov.log")"
    # the name is recorded before machine_up; a failing machine_up still gets machine_down
    : >"$t/prov.log"
    rc=0
    (die() { echo "$*" >&2; exit 2; }; TP_MACHINES=$stub; STUB_UP_RC=1; machine_load
        trap 'machine_cleanup 0 >/dev/null 2>&1' EXIT; machine_start m-three "$t/out" "" 1 "") >"$t/o" 2>&1 || rc=$?
    [[ $rc -eq 2 && $(cat "$t/prov.log") == $'up m-three  1 \ndown m-three' ]]; chk "a failing machine_up: exit 2, and the exit cleanup still takes the name down" $? "rc=$rc $(cat "$t/prov.log")"
    # machine_release: down now, not again at the cleanup
    : >"$t/prov.log"
    (export PATH="$t/bin:$PATH" MACHINE_READY_SLEEP=0; die() { echo "$*" >&2; exit 2; }; TP_MACHINES=$stub; machine_load
        machine_start m-four "$t/out" "" 1 ""; machine_release m-four; machine_cleanup 0) >/dev/null 2>&1
    [[ $(grep -c '^down m-four' "$t/prov.log") -eq 1 ]]; chk "machine_release takes the name down once; the cleanup does not repeat it" $? "$(cat "$t/prov.log")"
    # bad provider output is refused
    local bad_o
    for bad_o in 'ProxyCommand=a"b' 'Key=a\b' 'noequals' 'K=' 'K=a'$'\n''b'; do
        rc=0; (die() { echo "$*" >&2; exit 2; }; MACHINE_DEST=u@h; MACHINE_SSH_OPTIONS=("$bad_o"); machine_validate_options) >/dev/null 2>&1 || rc=$?
        [[ $rc -eq 2 ]]; chk "ssh option '${bad_o//$'\n'/\\n}' is refused (exit 2)" $? "rc=$rc"
    done
    rc=0; (die() { echo "$*" >&2; exit 2; }; MACHINE_DEST=justahost; MACHINE_SSH_OPTIONS=(); machine_validate_options) >/dev/null 2>&1 || rc=$?
    [[ $rc -eq 2 ]]; chk "a MACHINE_DEST without a user is refused (exit 2)" $? "rc=$rc"
    got=$(MACHINE_SSH_OPTIONS=(IdentityFile=/k "ProxyCommand=sh -c 'x y'" UserKnownHostsFile=/o/kh); machine_ansible_ssh_args)
    [[ $got == "-o IdentityFile=/k -o \"ProxyCommand=sh -c 'x y'\" -o UserKnownHostsFile=/o/kh" ]]; chk "ansible_ssh_common_args text: bare options, a value with spaces in double quotes" $? "$got"

    # the OOM check: a kernel log with an oom-kill
    local kern=$'[ 812.1] cc1plus invoked oom-killer: gfp_mask=0x140cca\n[ 812.3] Out of memory: Killed process 4242 (cc1plus) total-vm:900000kB\n[ 812.4] oom_reaper: reaped process 4242 (cc1plus)'
    rc=0; (sshv() { printf '%s\n' "$kern"; }; MACHINE_DEST=bot@192.0.2.7 MACHINE_STEP="run 1: site run demo"; machine_oom_check "$t" "") >"$t/out2" 2>&1 || rc=$?
    if [[ $rc -eq 1 ]] && grep -q 'MEMORY FAILURE' "$t/out2" && grep -q 'step running: run 1: site run demo' "$t/out2" \
        && grep -q 'killed: Killed process 4242 (cc1plus)' "$t/out2" && grep -q 'Out of memory: Killed process 4242' "$t/kernel.log"; then
        echo "ok   oom: line, killed process and step printed, kernel.log kept"
    else echo "FAIL oom check: exit $rc"; sed 's/^/     | /' "$t/out2"; fails=1; fi
    rc=0; (sshv() { echo '[ 1.0] Linux version 6.8'; }; MACHINE_DEST=bot@192.0.2.7; machine_oom_check "$t" "") >"$t/out2" 2>&1 || rc=$?
    [[ $rc -eq 0 && ! -s $t/out2 ]]; chk "no oom: silent, 0" $? "rc=$rc"
    # machine_end: a failure with an OOM returns 3, without one keeps the status
    rc=0; (sshv() { printf '%s\n' "$kern"; }; MACHINE_DEST=bot@192.0.2.7; machine_end "$t" "" 1) >"$t/out2" 2>&1 || rc=$?
    [[ $rc -eq 3 ]]; chk "machine_end: failure with oom -> 3" $? "rc=$rc"
    rc=0; (sshv() { echo quiet; }; MACHINE_DEST=bot@192.0.2.7; machine_end "$t" "" 0) >"$t/out2" 2>&1 || rc=$?
    [[ $rc -eq 0 ]]; chk "machine_end: success -> 0" $? "rc=$rc"
    rc=0; (sshv() { echo never; }; MACHINE_DEST=; machine_end "$t" "" 5) >"$t/out2" 2>&1 || rc=$?
    [[ $rc -eq 5 && ! -s $t/out2 ]]; chk "machine_end with no current machine keeps the status, runs nothing" $? "rc=$rc"
    # the memory report: peak used = total - free - buff - cache, peak swap
    local rep=$'== free -m\n               total        used        free      shared  buff/cache   available\nMem:             957         300         400           1         257         657\nSwap:           4095          12        4083\n== swapon --show\nNAME     TYPE SIZE USED PRIO\n/swapfile file   4G  12M   -2\n== vmstat -S M -s\n 957 M total memory\n== vmstat -n -S M 5 (sampler)\nprocs -----------memory---------- ---swap-- -----io---- -system-- ------cpu-----\n r  b   swpd   free   buff  cache   si   so    bi    bo   in   cs us sy id wa st\n 1  0      0    600     20    200    0    0     1     1   10   10  1  1 98  0  0\n 2  0    700     50     10    100    0    0     1     1   10   10  1  1 98  0  0\n 1  0     12    400     17    240    0    0     1     1   10   10  1  1 98  0  0'
    (sshv() { printf '%s\n' "$rep"; }; MACHINE_DEST=bot@192.0.2.7; machine_mem_report "$t" "") >"$t/out2" 2>&1
    if grep -q 'memory: total 957 MiB; peak used 797 MiB, peak swap used 700 MiB (3 vmstat samples' "$t/out2" && grep -q '^Mem: ' "$t/out2"; then
        echo "ok   memory report: free -m and peak used 797, swap 700"
    else echo "FAIL memory report"; sed 's/^/     | /' "$t/out2"; fails=1; fi
    (sshv() { printf '%s\n' "${rep%%== vmstat -n*}"; }; MACHINE_DEST=bot@192.0.2.7; machine_mem_report "$t" "") >"$t/out2" 2>&1
    grep -q 'memory: total 957 MiB (no vmstat sampler log' "$t/out2"; chk "memory report without a sampler log: the total, and says so" $? "$(cat "$t/out2")"
    # machine_ready: the wait then the update, each an ssh call; a never-ready machine is a FAIL
    : >"$t/ssh.log"
    (export PATH="$t/bin:$PATH"; MACHINE_DEST=bot@h MACHINE_SSH_OPTIONS=(A=b); machine_ready "$t/out" "r-") >"$t/out2" 2>&1
    dec=$(tr '\037\036' ' \n' <"$t/ssh.log")
    [[ $(tr -cd '\036' <"$t/ssh.log" | wc -c) -eq 2 ]] && grep -q 'cloud-init status --wait' <<<"$dec" && grep -q 'apt-get -q update --fix-missing' <<<"$dec"
    chk "machine_ready: one wait call, one apt-get update --fix-missing call" $? "$dec"
    rc=0; (sshv() { return 1; }; MACHINE_READY_SECS=0 MACHINE_READY_SLEEP=0; MACHINE_DEST=bot@h; machine_ready "$t/out" "x-") >"$t/out2" 2>&1 || rc=$?
    [[ $rc -eq 1 ]] && grep -q 'FAIL: machine not ready' "$t/out2"; chk "machine_ready: a machine that never gets ready fails (exit 1)" $? "rc=$rc"
    rm -rf "$t"
    unset STUB_MACHINES_LOG STUB_SSH_LOG
    return $fails
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    set -euo pipefail
    die() { echo "machine: $*" >&2; exit 2; }
    if [[ ${1:-} == --self-test ]]; then rc=0; machine_lib_self_test || rc=$?; exit "$rc"; fi
    die "usage: machine.sh --self-test (this file is sourced by the runners)"
fi
