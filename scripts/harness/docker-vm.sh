#!/usr/bin/env bash
# Runs a command against the docker daemon of a fresh, disposable machine from
# the machine provider (TP_MACHINES, lib/machine.sh), so no container runs and
# no image is built or pulled on this machine's daemon. The command itself (a
# just recipe, a bash script, `cargo test --test live`) and the docker/buildx
# clients stay here; only the daemon is the machine's.
#
#   docker-vm.sh run [--disk N] [--keep] -- <command...>
#   docker-vm.sh --self-test        (argument checks; a stub provider; no machine, no docker)
#
# Env: TP_SITE_DIR (the site repo; outputs go under its build dir, TP_BUILD_DIR)
#      and TP_MACHINES (the provider), both from the caller (lib/site.sh).
#
#   0. The provider is loaded and its machine_check runs: when it fails the
#      exit is 2 and no machine is made.
#   1. machine_start a machine named docker-<UTC stamp> (memory 1, disk N GB,
#      default 60) with lib/machine.sh.
#   2. Over sshv: apt-get install docker.io docker-buildx, add the login user
#      to the docker group, write /etc/docker/daemon.json with the label
#      tp-docker-vm=<name>, restart docker.
#   3. Forward the machine's /var/run/docker.sock to <scratch>/docker.sock with
#      machine_tunnel_argv (MACHINE_SSH_OPTIONS: the provider's key and
#      ProxyCommand) and `-N -L` (plus the port forwards below).
#   4. Run the command with DOCKER_HOST=unix://<scratch>/docker.sock,
#      TP_DOCKER_VM=<name>, BUILDX_BUILDER=default (DOCKER_CONTEXT unset), which
#      every docker recipe's guard (lib/docker-guard.sh) checks against
#      the daemon's label, and the endpoint for a container's published port:
#        TP_DOCKER_VM_PUBLISH  the address on the machine a container publishes on
#        TP_DOCKER_VM_ADDR     the address this machine connects to
#        TP_DOCKER_VM_PORTS    first-last, default 42201-42208 (override: the
#                              same variable, 1024-65535); a port has the same
#                              number at both ends
#      Both addresses are 127.0.0.1 (the guest's own address is not routable
#      from here) and the tunnel of step 3 also carries
#      `-L 127.0.0.1:P:127.0.0.1:P` for each port.
#      TP_DOCKER_VM_IP is unset.
#   5. Whatever the command's status (and on INT/TERM): kill the tunnel, and
#      take the machine down (machine_down) unless --keep. The socket's
#      scratch dir is removed.
#
# Exit: the command's status; 2 on a usage or setup error; 1 when machine_down
# failed. Image pulls on the machine are anonymous (no registry login is copied
# in). No key is copied or printed.
#
# Outputs (gitignored): build/docker-vm/<name>/{docker-install,docker-config,
# tunnel}.log, wait.log, prep.log and the provider's logs
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
die() { echo "docker-vm: $*" >&2; exit 2; }
MACHINE_TAG=docker-vm
# shellcheck source=lib/site.sh
source "$HERE/lib/site.sh"
site_dir_init
# shellcheck source=lib/machine.sh
source "$HERE/lib/machine.sh"

usage="usage: docker-vm.sh run [--disk N] [--keep] -- <command...> | --self-test"

# parse_args <args...> : sets DV_DISK, DV_KEEP and DV_CMD; returns 2 with a
# message on a usage error. No side effects (the self-test calls it).
parse_args() {
    DV_DISK=60 DV_KEEP=0 DV_CMD=()
    [[ ${1:-} == run ]] || { echo "$usage" >&2; return 2; }
    shift
    while [[ $# -gt 0 ]]; do
        case $1 in
            --disk)
                [[ ${2:-} =~ ^[1-9][0-9]*$ ]] || { echo "--disk needs a size in GB, not '${2:-}'" >&2; return 2; }
                DV_DISK=$2; shift 2 ;;
            --keep) DV_KEEP=1; shift ;;
            --) shift; break ;;
            *) echo "unknown argument '$1' ($usage)" >&2; return 2 ;;
        esac
    done
    [[ $# -gt 0 ]] || { echo "no command after -- ($usage)" >&2; return 2; }
    DV_CMD=("$@")
}

# parse_ports <first-last> : sets DV_PORT_FIRST and DV_PORT_LAST; returns 2 with a
# message unless it is two decimal ports in 1024-65535 with first <= last.
parse_ports() {
    local r=${1:-}
    if ! [[ $r =~ ^([0-9]{1,5})-([0-9]{1,5})$ ]]; then
        echo "TP_DOCKER_VM_PORTS='$r' is not first-last (for example 42201-42208)" >&2; return 2
    fi
    DV_PORT_FIRST=$((10#${BASH_REMATCH[1]})) DV_PORT_LAST=$((10#${BASH_REMATCH[2]}))
    if (( DV_PORT_FIRST < 1024 || DV_PORT_LAST > 65535 || DV_PORT_FIRST > DV_PORT_LAST )); then
        echo "TP_DOCKER_VM_PORTS=$r: ports must be in 1024-65535 and first <= last" >&2; return 2
    fi
    DV_PORT_RANGE=$DV_PORT_FIRST-$DV_PORT_LAST
}

# export_endpoint : the contract the tests that reach a container's published port
# read. Needs parse_ports. Sets DV_FWD_PORTS, the ports the tunnel forwards.
#   TP_DOCKER_VM_PUBLISH  the address on the machine a container publishes on
#   TP_DOCKER_VM_ADDR     the address this machine connects to
#   TP_DOCKER_VM_PORTS    first-last; every port has the same number at both ends
# The guest's 192.168.122.x is not routable from here (this machine's own
# virbr0 is the same network), so both are 127.0.0.1 and the tunnel forwards
# each port. TP_DOCKER_VM_IP is unset.
export_endpoint() {
    DV_FWD_PORTS=()
    export TP_DOCKER_VM_PORTS=$DV_PORT_RANGE
    unset TP_DOCKER_VM_IP
    export TP_DOCKER_VM_PUBLISH=127.0.0.1 TP_DOCKER_VM_ADDR=127.0.0.1
    local p
    for ((p = DV_PORT_FIRST; p <= DV_PORT_LAST; p++)); do DV_FWD_PORTS+=("$p"); done
}

self_test() {
    local fails=0 rc got
    t() { # name want-rc args...
        local name=$1 want=$2; shift 2
        rc=0; (parse_args "$@") >/dev/null 2>&1 || rc=$?
        if [[ $rc -eq $want ]]; then echo "ok   $name (exit $rc)"; else echo "FAIL $name: exit $rc, wanted $want"; fails=1; fi
    }
    t "no arguments" 2
    t "not run" 2 start -- true
    t "no --" 2 run true
    t "nothing after --" 2 run --keep --
    t "bad --disk" 2 run --disk x -- true
    t "zero --disk" 2 run --disk 0 -- true
    t "unknown flag" 2 run --memory 4 -- true
    t "plain" 0 run -- just test-live-os
    t "--disk and --keep" 0 run --disk 80 --keep -- just test-services ubuntu2404
    parse_args run --disk 80 --keep -- just test-services ubuntu2404
    if [[ $DV_DISK == 80 && $DV_KEEP == 1 && ${DV_CMD[*]} == "just test-services ubuntu2404" ]]; then
        echo "ok   parsed values"; else echo "FAIL parsed values: disk=$DV_DISK keep=$DV_KEEP cmd=${DV_CMD[*]}"; fails=1; fi
    parse_args run -- true
    [[ $DV_DISK == 60 && $DV_KEEP == 0 ]] && echo "ok   defaults (60 GB, delete)" || { echo "FAIL defaults: disk=$DV_DISK keep=$DV_KEEP"; fails=1; }
    # one machine, asked for with the memory size 1 and the --disk size
    local calls ones
    calls=$(grep -c '^ *machine_start ' "${BASH_SOURCE[0]}")
    ones=$(grep -c '^machine_start "$name" "$out" "" 1 "$DV_DISK"$' "${BASH_SOURCE[0]}")
    if [[ $calls -eq 1 && $ones -eq 1 ]]; then echo "ok   the one machine_start asks for memory 1 and the --disk size"; else echo "FAIL machine_start calls: $calls, with memory 1: $ones"; fails=1; fi
    # the endpoint contract: PUBLISH (in the VM), ADDR (here), PORTS, and the forwards
    ep() { # range : prints "PUBLISH ADDR PORTS IP", then the tunnel argv
        ( export TP_DOCKER_VM_IP=9.9.9.9
          MACHINE_DEST=bot@x.invalid MACHINE_SSH_OPTIONS=(IdentityFile=/k "ProxyCommand=sh -c 'exec stub-tunnel x'")
          parse_ports "$1" || exit 2
          export_endpoint
          machine_tunnel_argv /s.sock "${DV_FWD_PORTS[@]}"
          echo "$TP_DOCKER_VM_PUBLISH $TP_DOCKER_VM_ADDR $TP_DOCKER_VM_PORTS ${TP_DOCKER_VM_IP-unset}"
          echo "${MACHINE_TUNNEL_ARGV[*]}" )
    }
    local today="ssh -o IdentityFile=/k -o ProxyCommand=sh -c 'exec stub-tunnel x' -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o StreamLocalBindUnlink=yes -N -L /s.sock:/var/run/docker.sock bot@x.invalid"
    local fw='' p
    for p in 42201 42202 42203 42204 42205 42206 42207 42208; do fw+=" -L 127.0.0.1:$p:127.0.0.1:$p"; done
    got=$(ep 42201-42208)
    [[ $(sed -n 1p <<<"$got") == "127.0.0.1 127.0.0.1 42201-42208 unset" ]] \
        && echo "ok   PUBLISH=ADDR=127.0.0.1, PORTS=42201-42208, TP_DOCKER_VM_IP unset" || { echo "FAIL endpoint: '$got'"; fails=1; }
    want=${today/ bot@/$fw bot@}
    [[ $(sed -n 2p <<<"$got") == "$want" ]] && echo "ok   one -L 127.0.0.1:P:127.0.0.1:P per port after the socket forward, over the provider's ProxyCommand" || { echo "FAIL tunnel argv: '$(sed -n 2p <<<"$got")'"; fails=1; }
    got=$(ep 42210-42210 | sed -n 1p)
    [[ $got == "127.0.0.1 127.0.0.1 42210-42210 unset" ]] && echo "ok   an override range is exported as given" || { echo "FAIL override: '$got'"; fails=1; }
    local r
    for r in 1023-1030 42201-65536 42208-42201 42201 a-b 42201-42208-1 ""; do
        rc=0; (parse_ports "$r") >/dev/null 2>&1 || rc=$?
        [[ $rc -eq 2 ]] && echo "ok   range '$r' is a usage error (exit 2)" || { echo "FAIL range '$r': exit $rc"; fails=1; }
    done
    rc=0; (parse_ports 1024-65535) >/dev/null 2>&1 || rc=$?
    [[ $rc -eq 0 ]] && echo "ok   range 1024-65535 is accepted" || { echo "FAIL range 1024-65535: exit $rc"; fails=1; }
    # the socket forward is built by lib/machine.sh on MACHINE_SSH_OPTIONS; no ssh of its own here
    if grep -q 'machine_tunnel_argv "\$sock"' "${BASH_SOURCE[0]}" && ! grep -qE '^ssh -i|^ssh -o' "${BASH_SOURCE[0]}"; then echo "ok   the tunnel uses machine_tunnel_argv (MACHINE_SSH_OPTIONS)"
    else echo "FAIL the tunnel does not use machine_tunnel_argv"; fails=1; fi
    # the port forwards exist only once export_endpoint has set DV_FWD_PORTS, so the
    # run calls it before it builds the tunnel argv (T97l's first live run had no -L)
    local ln_ep ln_tun
    ln_ep=$(grep -n '^export_endpoint$' "${BASH_SOURCE[0]}" | head -1 | cut -d: -f1)
    ln_tun=$(grep -n '^machine_tunnel_argv "\$sock" "\${DV_FWD_PORTS\[@\]}"$' "${BASH_SOURCE[0]}" | head -1 | cut -d: -f1)
    if [[ -n $ln_ep && -n $ln_tun && $ln_ep -lt $ln_tun ]]; then echo "ok   export_endpoint runs before the tunnel argv is built (the -L list is in it)"
    else echo "FAIL export_endpoint (line ${ln_ep:-none}) must run before machine_tunnel_argv (line ${ln_tun:-none})"; fails=1; fi
    # the provider's machine_check runs before any machine is named or made; when it fails the exit is 2
    # (the stub provider is the harness's own: the caller's TP_MACHINES is not used)
    local d before after stub=$HERE/selftest/site/machines.sh
    d=$(mktemp -d); mkdir -p "$d/bin"
    printf '#!/usr/bin/env bash\nexit 0\n' >"$d/bin/docker"
    chmod +x "$d/bin/docker"
    before=$({ ls "$BUILD_DIR/docker-vm" 2>/dev/null || true; } | wc -l)
    : >"$d/log"
    rc=0; TP_MACHINES=$stub STUB_MACHINES_LOG=$d/log STUB_CHECK_RC=1 PATH="$d/bin:$PATH" bash "${BASH_SOURCE[0]}" run -- true >"$d/o" 2>&1 || rc=$?
    after=$({ ls "$BUILD_DIR/docker-vm" 2>/dev/null || true; } | wc -l)
    if [[ $rc -eq 2 && $before -eq $after && $(cat "$d/log") == check ]] && grep -q 'machine_check failed' "$d/o"; then
        echo "ok   a failing machine_check: exit 2, only the check ran, no machine made, no output dir"
    else echo "FAIL failing machine_check: exit $rc, dirs $before -> $after"; cat "$d/log"; sed 's/^/     | /' "$d/o" | tail -8; fails=1; fi
    # without a provider: exit 2 naming TP_MACHINES, before anything is made
    rc=0; env -u TP_MACHINES PATH="$d/bin:$PATH" bash "${BASH_SOURCE[0]}" run -- true >"$d/o" 2>&1 || rc=$?
    if [[ $rc -eq 2 ]] && grep -q 'TP_MACHINES' "$d/o" && grep -q 'lib/machine.sh' "$d/o"; then echo "ok   TP_MACHINES unset: exit 2 naming it and the contract's place"
    else echo "FAIL TP_MACHINES unset: exit $rc"; sed 's/^/     | /' "$d/o" | tail -5; fails=1; fi
    # a bad port range is refused (exit 2) before the provider is even asked
    : >"$d/log"
    rc=0; TP_MACHINES=$stub STUB_MACHINES_LOG=$d/log PATH="$d/bin:$PATH" TP_DOCKER_VM_PORTS=900-950 bash "${BASH_SOURCE[0]}" run -- true >"$d/o" 2>&1 || rc=$?
    if [[ $rc -eq 2 && ! -s $d/log ]] && grep -q 'TP_DOCKER_VM_PORTS' "$d/o"; then echo "ok   a bad TP_DOCKER_VM_PORTS: exit 2 before any provider call"
    else echo "FAIL bad TP_DOCKER_VM_PORTS: exit $rc"; sed 's/^/     | /' "$d/o" | tail -5; fails=1; fi
    rm -rf "$d"
    return $fails
}

if [[ ${1:-} == --self-test ]]; then self_test; exit $?; fi
parse_args "$@" || exit 2
# the forwarded port range: checked before the VM host is asked, a VM is named or made
parse_ports "${TP_DOCKER_VM_PORTS:-42201-42208}" || exit 2

command -v docker >/dev/null || die "no docker client on this machine"
command -v ssh >/dev/null || die "no ssh client on this machine"
# the provider must be ready before anything is named, made or recorded
machine_load
machine_provider_check

name=docker-$(date -u +%Y%m%d-%H%M%S)
out=$BUILD_DIR/docker-vm/$name
mkdir -p "$out"
# a short path for the socket (sun_path holds 108 bytes)
scratch=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/tp-docker-vm.XXXXXX")
sock=$scratch/docker.sock
tunnel_pid=

cleanup() {
    local rc=$? crc=0
    trap - EXIT INT TERM
    if [[ -n $tunnel_pid ]]; then kill "$tunnel_pid" 2>/dev/null || true; wait "$tunnel_pid" 2>/dev/null || true; fi
    rm -f "$sock"; rmdir "$scratch" 2>/dev/null || true
    # the memory report always; on a failure the OOM check (3: memory failure)
    machine_end "$out" "" "$rc" || rc=$?
    machine_cleanup "$DV_KEEP" || crc=1
    if [[ $crc -ne 0 ]]; then
        echo "docker-vm: FAIL: machine_down failed for $name" >&2
        [[ $rc -ne 0 ]] || rc=1
    fi
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

machine_start "$name" "$out" "" 1 "$DV_DISK"

echo "=== docker in the VM: docker.io and docker-buildx from apt ==="
MACHINE_STEP="installing docker.io and docker-buildx"
sshv 'sudo -n DEBIAN_FRONTEND=noninteractive apt-get install -y -q docker.io docker-buildx' >"$out/docker-install.log" 2>&1 \
    || { tail -20 "$out/docker-install.log"; die "installing docker in $name failed (log: $out/docker-install.log)"; }
# the label is what docker-guard.sh looks for; the login user (bot) reaches the
# socket through the docker group (the tunnel logs in after this, so it has the group)
sshv "sudo -n usermod -aG docker ${MACHINE_DEST%%@*} && printf '{\"labels\": [\"tp-docker-vm=%s\"]}\n' '$name' | sudo -n tee /etc/docker/daemon.json >/dev/null && sudo -n systemctl restart docker && sudo -n docker info --format '{{json .Labels}} {{.ServerVersion}}'" \
    >"$out/docker-config.log" 2>&1 || { cat "$out/docker-config.log"; die "configuring docker in $name failed (log: $out/docker-config.log)"; }
echo "machine's daemon: $(tail -1 "$out/docker-config.log")"

echo "=== forwarding $name:/var/run/docker.sock to $sock ==="
# the endpoint first: it sets DV_FWD_PORTS, the ports the tunnel forwards
export_endpoint
machine_tunnel_argv "$sock" "${DV_FWD_PORTS[@]}"
"${MACHINE_TUNNEL_ARGV[@]}" >"$out/tunnel.log" 2>&1 &
tunnel_pid=$!

export DOCKER_HOST=unix://$sock TP_DOCKER_VM=$name BUILDX_BUILDER=default
unset DOCKER_CONTEXT
deadline=$((SECONDS + 60))
until [[ -S $sock ]] && docker info --format '{{json .Labels}}' 2>/dev/null | grep -qF "\"tp-docker-vm=$name\""; do
    kill -0 "$tunnel_pid" 2>/dev/null || { cat "$out/tunnel.log"; die "the ssh tunnel to $name exited (log: $out/tunnel.log)"; }
    [[ $SECONDS -lt $deadline ]] || die "the machine's daemon did not answer on $sock within 60s"
    sleep 1
done
echo "DOCKER_HOST=$DOCKER_HOST TP_DOCKER_VM=$TP_DOCKER_VM TP_DOCKER_VM_IP=${TP_DOCKER_VM_IP:-(not set: the machine is reached through its ssh options)}"
echo "TP_DOCKER_VM_PUBLISH=$TP_DOCKER_VM_PUBLISH TP_DOCKER_VM_ADDR=$TP_DOCKER_VM_ADDR TP_DOCKER_VM_PORTS=$TP_DOCKER_VM_PORTS"
echo "tunnel: ${MACHINE_TUNNEL_ARGV[*]}"
# where builds go: the default builder must be the VM's daemon behind the socket
docker buildx inspect default 2>&1 | grep -E '^(Name|Driver|Endpoint|Status|BuildKit version):|^ *(Endpoint|Status|BuildKit version):' | sed 's/^/buildx: /' || true
bash "$HERE/lib/docker-guard.sh" || die "the guard refused the machine's own daemon"
echo "guard: ok"

echo "=== running: ${DV_CMD[*]} ==="
MACHINE_STEP="the command: ${DV_CMD[*]} (its last lines are above)"
rc=0; "${DV_CMD[@]}" || rc=$?
echo "=== command exited $rc ==="
exit "$rc"
