# shellcheck shell=bash
# The fixture site's machine provider (see lib/machine.sh): a stub with
# invented values. It makes no machine and runs no ssh; it only logs what the
# runners ask of it, so the self-tests can check the calls.
#
#   STUB_MACHINES_LOG   a file each call is appended to (default /dev/null)
#   STUB_CHECK_RC, STUB_UP_RC, STUB_DOWN_RC   a non-zero status for that call
machine_check() { echo check >>"${STUB_MACHINES_LOG:-/dev/null}"; return "${STUB_CHECK_RC:-0}"; }

# machine_up <name> <out dir> <log prefix> <memory GiB> <disk GB>
machine_up() {
    echo "up $1 $3 $4 $5" >>"${STUB_MACHINES_LOG:-/dev/null}"
    [[ ${STUB_UP_RC:-0} -eq 0 ]] || return "$STUB_UP_RC"
    MACHINE_DEST=bot@$1.invalid
    MACHINE_SSH_OPTIONS=(IdentityFile=/stub/key IdentitiesOnly=yes "UserKnownHostsFile=$2/known_hosts"
        "ProxyCommand=sh -c 'exec stub-tunnel $1'")
}

machine_down() { echo "down $1" >>"${STUB_MACHINES_LOG:-/dev/null}"; return "${STUB_DOWN_RC:-0}"; }

machine_keep_hint() { echo "stub: delete $1 by hand"; }
