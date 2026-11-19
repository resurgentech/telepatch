#!/usr/bin/env bash
# VM equivalence check, on demand: Ansible against the site's binary on the
# base that is actually deployed to. Two fresh machines from the machine
# provider (TP_MACHINES, lib/machine.sh), one at a time: the first gets the
# original Ansible playbook (ansible-playbook from this machine, as the
# machine's login user with become), the second gets `<binary> run --host`.
# Their image-state.sh captures are diffed by lib/compare.sh. The production
# acceptance runner was retired. Not part of any default gate. This is the
# generic runner: the site names its directory, binary, machine provider, case
# table and checks file through the environment (lib/site.sh); nothing of any
# site or provider is written here.
#
#   test-vm-oracle.sh [--keep] <distro> <case>   (ubuntu2404; a case of TP_ORACLE_CASES)
#   test-vm-oracle.sh --self-test                the generic checks, then the site's
#                                                `site_self_test` when it defines one
#   test-vm-oracle.sh --print-config <case>      the case's row as the runner reads it
#
# Env: TP_SITE_DIR, TP_SITE_BIN, TP_MACHINES, TP_ORACLE_CASES, TP_ORACLE_CHECKS,
#      TP_INTENDED_DIR, TP_ORACLE_SOURCE, TP_ANSIBLE_REPO, TP_BUILD_DIR (lib/site.sh),
#      and ANSIBLE_SHA, the Ansible commit to run (default: the `commit:` line of
#      TP_ORACLE_SOURCE). It is exported with `git archive`; the Ansible checkout is
#      only read.
# Needs: the site's binary built (TP_SITE_BIN), the case's vars file, a machine
#        provider, ansible-playbook on this machine.
#
# The case table, one case per line, fields separated by `|`, `#` comments:
#   case|ansible playbook|run name|vars file|extra vars|state users|roles|preseed|wrapper play name
#     case            the argument here; names the two machines (each `_` as `-`)
#     ansible playbook  relative to the export of the Ansible checkout; when `roles`
#                     is set, a wrapper playbook is written at this path (hosts all,
#                     remote_user root, the roles in order, the play named by the
#                     last field, default `<case>, roles`) into this run's export only
#     run name        what the binary's `run` is given
#     vars file       the site-relative vars file of the binary's side
#     extra vars      `ansible-playbook --extra-vars` JSON
#     state users     image-state.sh --users (comma separated, empty for none)
#     roles           the Ansible roles of a wrapper playbook, space separated, in order
#     preseed         a site-relative script run as root on both machines before the pre-state
#                     capture (empty for none)
# The checks file (TP_ORACLE_CHECKS) may define `site_self_test`, run by --self-test.
#
# Each side runs twice on its VM: the first run does the work, the second
# should change nothing. Both are timed (wall clock, from this machine) and
# the second run's "changed" count is recorded, so the two tools can be
# compared on a fresh host and on a converged one. The states are captured
# after the second run.
#
# Exit: 2 on usage or environment problems (unknown commit, no provider, a
# machine not made); 1 when ansible-playbook or the binary fails, on a gating diff of
# ansible.state against telepatch.state, or when machine_down failed for a
# machine of this run. Versions, timings and the second run's changed
# count are informational; whether the two pre-states match is printed, not
# gated.
#
# The machines are <case>-ansible-<UTC stamp> and <case>-telepatch-<UTC stamp>
# (each `_` of the case as `-`); each is taken down (machine_down) after its
# side, and a trap takes down whichever still exists on every exit, unless
# --keep. Both sides reach their machine through MACHINE_SSH_OPTIONS: the
# inventory's ansible_ssh_common_args is built from them and the binary gets
# each as --ssh-option (lib/machine.sh). Each machine is made and has waited
# for cloud-init and run apt-get update (machine_ready) before its side starts.
#
# Outputs (gitignored): <build dir>/test-vm-oracle/<case>-<distro>/
#   ansible-src/ (with inventories/vm.yml), ansible-version.txt, ansible{,2}.log,
#   telepatch{,2}.jsonl, telepatch{,2}.out, {ansible,telepatch}-{create,onboard,wait,prep}.log,
#   {ansible,telepatch}-pre.state, {ansible,telepatch}.{state,versions},
#   gating.diff, versions.diff, pre.diff, comparison.txt, timings.txt, known_hosts
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
MACHINE_TAG=test-vm-oracle

die() { echo "test-vm-oracle: $*" >&2; exit 2; }

# shellcheck source=lib/site.sh
source "$HERE/lib/site.sh"
site_dir_init
site_bin_init
ANSIBLE_REPO=${TP_ANSIBLE_REPO:-$ROOT/../ansible}
cases_file TP_ORACLE_CASES "${TP_ORACLE_CASES:-}"
if [[ -n ${TP_ORACLE_CHECKS:-} ]]; then
    [[ -f $TP_ORACLE_CHECKS ]] || die "TP_ORACLE_CHECKS '$TP_ORACLE_CHECKS' is not a file"
    # shellcheck source=/dev/null
    source "$TP_ORACLE_CHECKS"
fi

# the machine contract and the ssh-side helpers: sshv, machine_state, machine_start, machine_release
# shellcheck source=lib/machine.sh
source "$HERE/lib/machine.sh"
# compare_captures and intended_for (lib/compare.sh)
# shellcheck source=lib/compare.sh
source "$HERE/lib/compare.sh"

# ---- the comparison (also used by --self-test) -------------------------------

# compare_pre <dir> : NON-GATING. Whether ansible-pre.state and
# telepatch-pre.state are identical; when not, their diff, which explains a
# post diff caused by the environment rather than the roles.
compare_pre() {
    local dir=$1
    if diff -u --label ansible-pre.state --label telepatch-pre.state "$dir/ansible-pre.state" "$dir/telepatch-pre.state" >"$dir/pre.diff"; then
        echo "NON-GATING: pre-states identical (both VMs started from the same state)"
    else
        echo "NON-GATING: pre-states differ (ansible VM vs telepatch VM before the runs):"
        cat "$dir/pre.diff"
    fi
}

# oracle_compare <dir> [<intended file> [<distro>]] : compare_pre, then compare_captures,
# printed and written to <dir>/comparison.txt. Returns compare_captures' code.
oracle_compare() {
    local dir=$1 rc=0
    compare_pre "$dir" >"$dir/comparison.txt"
    compare_captures "$dir" "${2:-}" "${3:-}" >>"$dir/comparison.txt" || rc=$?
    cat "$dir/comparison.txt"
    return $rc
}

# ---- timings ------------------------------------------------------------------

# now_s : seconds since the epoch, with the fraction (bash 5's EPOCHREALTIME).
now_s() { echo "$EPOCHREALTIME"; }

# fmt_secs <seconds> : "4m35.4s" or "2.1s".
fmt_secs() {
    awk -v s="$1" 'BEGIN { if (s >= 60) printf "%dm%04.1fs\n", int(s / 60), s - 60 * int(s / 60); else printf "%.1fs\n", s }'
}

# timings_table <file> <a1> <a2> <ac> <t1> <t2> <tc> : writes and prints the
# table. a1/t1 are the first-run seconds, a2/t2 the second-run seconds, ac/tc
# the second run's changed count on each side.
timings_table() {
    local file=$1 a1=$2 a2=$3 ac=$4 t1=$5 t2=$6 tc=$7
    {
        echo "TIMINGS (non-gating; wall clock from this machine, ssh included):"
        printf '  %-10s %12s %12s   %s\n' side "first run" "second run" "changed on the second run"
        printf '  %-10s %12s %12s   %s\n' ansible "$(fmt_secs "$a1")" "$(fmt_secs "$a2")" "$ac"
        printf '  %-10s %12s %12s   %s\n' telepatch "$(fmt_secs "$t1")" "$(fmt_secs "$t2")" "$tc"
    } | tee "$file"
}

# ansible_changed <log> : the changed= count from the PLAY RECAP, or "?".
ansible_changed() {
    sed -n '/^PLAY RECAP/,$p' "$1" | sed -n 's/.*changed=\([0-9]*\).*/\1/p' | head -1 | grep . || echo "?"
}

# telepatch_changed <out> : the CHANGED column of the host row, or "?".
telepatch_changed() {
    awk '/^HOST +STATUS/ { for (i = 1; i <= NF; i++) if ($i == "CHANGED") c = i; next }
         c && NF >= c && !done { print $c; done = 1 }
         END { if (!done) print "?" }' "$1"
}

# write_inventory <file> <machine name> : the Ansible inventory for the current
# machine. The host is the machine's name; ansible_host and ansible_user come
# from MACHINE_DEST, and ansible_ssh_common_args is MACHINE_SSH_OPTIONS as `-o`
# arguments (machine_ansible_ssh_args: Ansible shlex-splits it, so an option
# with a space is one double-quoted word, its inner single quotes literal
# there; the quotes around it are \" in the YAML string).
# machine_validate_options admits no character that breaks this. The key is one
# of the options (IdentityFile=...): its path is named, never its contents.
write_inventory() {
    local file=$1 host=$2 args
    args=$(machine_ansible_ssh_args)
    {
        echo "# Written by test-vm-oracle.sh for one machine of one run."
        echo "all:"
        echo "  hosts:"
        echo "    $host:"
        echo "      ansible_host: ${MACHINE_DEST#*@}"
        echo "      ansible_user: ${MACHINE_DEST%%@*}"
        echo "      ansible_become: true"
        echo "      ansible_python_interpreter: /usr/bin/python3"
        [[ -z $args ]] || echo "      ansible_ssh_common_args: \"${args//\"/\\\"}\""
    } >"$file"
}

# oracle_config <case> : the case's row of TP_ORACLE_CASES. Sets OC_PLAYBOOK (the
# Ansible playbook, relative to the export), OC_TP (what the binary's `run` is
# given), OC_VARS, OC_EXTRA (ansible --extra-vars JSON), OC_USERS
# (image-state.sh --users, empty for none), OC_ROLES (the Ansible roles of a
# wrapper playbook written into the export, space-separated and in order; empty
# when OC_PLAYBOOK is a playbook of the export), OC_PRESEED (a script, relative
# to the site, run as root on both VMs before either side, empty for none) and
# OC_PLAYNAME (the wrapper play's name). Returns 1 for a case not in the table.
oracle_config() {
    local row
    row=$(case_row "$TP_ORACLE_CASES" "$1") || return 1
    IFS='|' read -r _ OC_PLAYBOOK OC_TP OC_VARS OC_EXTRA OC_USERS OC_ROLES OC_PRESEED OC_PLAYNAME <<<"$row"
    [[ -n $OC_PLAYNAME ]] || OC_PLAYNAME="$1, roles"
}

# the comment line of a wrapper playbook
WRAP_COMMENT='# Written by test-vm-oracle.sh: the wrapper playbook of one case, for this run only.'

# write_role_playbook <file> <play name> <role>... : the wrapper playbook of a
# case with roles: hosts all, the roles in order, the original's remote_user.
# Written into this run's export only.
write_role_playbook() {
    local f=$1 name=$2 r; shift 2
    {
        printf '%s\n' '---' "$WRAP_COMMENT" "- name: $name" '  hosts: all' '  remote_user: root' '  roles:'
        for r in "$@"; do echo "    - $r"; done
    } >"$f"
}

# selftest_image_state <scratch dir> : the image-state.sh single-file sections
# on a fake root (IMAGE_STATE_ROOT) with a stub sshd; nothing reads the real
# /etc. Returns 1 on any failure.
selftest_image_state() {
    local t=$1 fails=0 want got
    # image-state.sh single-file sections on a fake root
    local fr=$t/fake-root st
    mkdir -p "$fr/etc/systemd/system/b.service.d" "$fr/etc/systemd/system/a.service.d" "$fr/etc/profile.d" "$fr/boot/grub"
    ln -s /usr/share/zoneinfo/America/Los_Angeles "$fr/etc/localtime"
    printf '%s\n' '#!/bin/sh' 'printf "%s\n" "port 22" "permitrootlogin yes" "passwordauthentication no" "pubkeyauthentication yes"' >"$t/sshd-stub"
    chmod +x "$t/sshd-stub"
    printf '%s\n' 'Defaults	env_reset' 'Defaults	secure_path="/usr/local/sbin:/usr/bin"' '@includedir /etc/sudoers.d' 'root ALL=(ALL) ALL' >"$fr/etc/sudoers"
    printf '[Service]\nExecStart=\n' >"$fr/etc/systemd/system/b.service.d/override.conf"
    printf '[Unit]\n' >"$fr/etc/systemd/system/a.service.d/x.conf"
    printf '%s\n' 'menuentry "Ubuntu" {' '	linux	/boot/vmlinuz-6.8.0 root=UUID=1234 ro quiet reboot=efi console=tty1' '}' \
        'menuentry "Recovery" {' '	linux	/boot/vmlinuz-6.8.0 root=UUID=1234 ro recovery nomodeset' '}' '# linux is not a line' >"$fr/boot/grub/grub.cfg"
    printf '%s\n' 'root:x:0:' 'kvm:x:36:zed,bot' 'libvirt:x:100:' >"$fr/etc/group"
    printf 'export CUDA_HOME=/x\n' >"$fr/etc/profile.d/cuda.sh"
    local sha_u1 sha_u2 sha_c
    sha_u1=$(sha256sum <"$fr/etc/systemd/system/a.service.d/x.conf" | cut -d' ' -f1)
    sha_u2=$(sha256sum <"$fr/etc/systemd/system/b.service.d/override.conf" | cut -d' ' -f1)
    sha_c=$(sha256sum <"$fr/etc/profile.d/cuda.sh" | cut -d' ' -f1)
    st=$(IMAGE_STATE_ROOT=$fr SSHD=$t/sshd-stub sh "$HERE/image-state.sh" --only 2>&1)
    want=$(printf '%s\n' '== timezone ==' '/usr/share/zoneinfo/America/Los_Angeles' \
        '== sshd ==' 'passwordauthentication no' 'permitrootlogin yes' \
        '== sudoers ==' '@includedir /etc/sudoers.d' 'Defaults	secure_path="/usr/local/sbin:/usr/bin"' \
        '== units ==' "/etc/systemd/system/a.service.d/x.conf $sha_u1" "/etc/systemd/system/b.service.d/override.conf $sha_u2" \
        '== grub ==' 'arg console=tty1' 'arg nomodeset' 'arg quiet' 'arg reboot=efi' 'arg recovery' 'arg ro' \
        '== groups ==' 'docker (no group)' 'kvm: bot zed' 'libvirt: ' \
        '== profile.d ==' "cuda.sh $sha_c")
    if [[ $st == "$want" ]]; then echo "ok   image-state single-file sections (fake root, stub sshd)"
    else echo "FAIL image-state single-file sections; diff of wanted vs got:"; diff <(echo "$want") <(echo "$st") | sed 's/^/     | /'; fails=1; fi
    # each section's body is in LC_ALL=C order
    local sec bad=0
    for sec in timezone sshd sudoers units grub groups profile.d; do
        printf '%s\n' "$st" | sed -n "/^== $sec ==\$/,/^== /p" | grep -v '^==' | LC_ALL=C sort -c 2>/dev/null || { echo "FAIL section $sec not sorted"; bad=1; }
    done
    if [[ $bad -eq 0 ]]; then echo "ok   image-state sections sorted with LC_ALL=C"; else fails=1; fi
    # an empty root: every section has a header and a stated body, never an error
    mkdir -p "$t/empty-root"
    st=$(IMAGE_STATE_ROOT=$t/empty-root SSHD=/nonexistent/sshd sh "$HERE/image-state.sh" --only 2>&1)
    want=$(printf '%s\n' '== timezone ==' '(none)' '== sshd ==' '(none)' '== sudoers ==' '(none)' '== units ==' '(none)' \
        '== grub ==' '(none)' '== groups ==' 'docker (no group)' 'kvm (no group)' 'libvirt (no group)' '== profile.d ==' '(none)')
    if [[ $st == "$want" ]]; then echo "ok   image-state single-file sections on an empty root"
    else echo "FAIL image-state on an empty root:"; diff <(echo "$want") <(echo "$st") | sed 's/^/     | /'; fails=1; fi
    # one sudoers section only (--users used to print its own)
    got=$(grep -c 'section "sudoers"' "$HERE/image-state.sh" || true)
    if [[ $got -eq 1 ]]; then echo "ok   image-state has one sudoers section"; else echo "FAIL sudoers section defined $got times"; fails=1; fi
    return $fails
}

self_test() {
    local t fails=0
    t=$(mktemp -d)
    trap 'rm -rf "$t"' RETURN
    local state=$'== packages ==\nbash amd64\ncurl amd64\n== /usr/local/bin ==\nuv\n'
    local vers=$'== packages ==\nbash amd64 5.2\ncurl amd64 8.5\n'
    local pre=$'== packages ==\nbash amd64\n'
    expect() { # name expected-rc
        local name=$1 want=$2 rc=0
        oracle_compare "$t" >"$t/out" 2>&1 || rc=$?
        if [[ $rc -eq $want ]]; then echo "ok   $name (exit $rc)"; else echo "FAIL $name: exit $rc, wanted $want"; fails=1; fi
        sed 's/^/     | /' "$t/out"
    }
    printf '%s' "$pre" >"$t/ansible-pre.state"; cp "$t/ansible-pre.state" "$t/telepatch-pre.state"
    # equal -> 0
    printf '%s' "$state" >"$t/ansible.state"; cp "$t/ansible.state" "$t/telepatch.state"
    printf '%s' "$vers" >"$t/ansible.versions"; cp "$t/ansible.versions" "$t/telepatch.versions"
    expect "equal" 0
    grep -q '^NON-GATING: pre-states identical' "$t/out" || { echo "FAIL equal: no 'pre-states identical' line"; fails=1; }
    # a package missing on the telepatch side -> 1, diff printed
    printf '%s' "$state" | grep -v '^curl' >"$t/telepatch.state"
    expect "package missing" 1
    grep -q '^-curl amd64' "$t/out" || { echo "FAIL package missing: diff not printed"; fails=1; }
    # version-only change -> 0, side diff printed
    cp "$t/ansible.state" "$t/telepatch.state"
    printf '%s' "${vers/8.5/8.6}" >"$t/telepatch.versions"
    expect "version only" 0
    grep -q '^+curl amd64 8.6' "$t/out" || { echo "FAIL version only: side diff not printed"; fails=1; }
    # pre-states differ -> 0, the non-gating pre diff printed
    cp "$t/ansible.versions" "$t/telepatch.versions"
    printf '%s' "${pre}snapd amd64"$'\n' >"$t/telepatch-pre.state"
    expect "pre-states differ" 0
    grep -q '^NON-GATING: pre-states differ' "$t/out" || { echo "FAIL pre-states differ: no 'pre-states differ' line"; fails=1; }
    grep -q '^+snapd amd64' "$t/out" || { echo "FAIL pre-states differ: pre diff not printed"; fails=1; }
    [[ -s $t/comparison.txt ]] || { echo "FAIL comparison.txt not written"; fails=1; }

    # the shared cases: intended differences, and no local compare_captures
    selftest_intended oracle_compare "$t" || fails=1
    selftest_no_local_copy "${BASH_SOURCE[0]}" || fails=1

    # the inventory writer: host vars present, the key's path only, the machine
    # reached by its address with the options as one shlex-safe common_args value
    local key=/stub/machines/x/key pc="sh -c 'cd /v && exec ./stub-tunnel x'"
    mkdir -p "$t/src/inventories"
    (MACHINE_DEST=bot@x.invalid; MACHINE_SSH_OPTIONS=("IdentityFile=$key" IdentitiesOnly=yes StrictHostKeyChecking=accept-new "UserKnownHostsFile=$t/known_hosts" "ProxyCommand=$pc")
        write_inventory "$t/src/inventories/vm.yml" x)
    local inv=$t/src/inventories/vm.yml want ok=1
    for want in 'ansible_host: x.invalid' 'ansible_user: bot' 'ansible_become: true' \
        "IdentityFile=$key" 'ansible_python_interpreter: /usr/bin/python3' \
        'IdentitiesOnly=yes' 'StrictHostKeyChecking=accept-new' "UserKnownHostsFile=$t/known_hosts"; do
        grep -qF -- "$want" "$inv" || { echo "FAIL inventory lacks '$want'"; ok=0; }
    done
    if grep -qE 'PRIVATE KEY|ProxyJump|ansible_ssh_private_key_file' "$inv"; then echo "FAIL inventory holds key material, a ProxyJump or a key-file variable"; ok=0; fi
    if [[ $ok -eq 1 ]]; then echo "ok   inventory writer (host vars, key path only, no ProxyJump)"; else fails=1; fi
    sed 's/^/     | /' "$inv"
    local inv_want
    inv_want=$(printf '%s\n' '# Written by test-vm-oracle.sh for one machine of one run.' 'all:' '  hosts:' '    x:' \
        '      ansible_host: x.invalid' '      ansible_user: bot' '      ansible_become: true' \
        '      ansible_python_interpreter: /usr/bin/python3' \
        "      ansible_ssh_common_args: \"-o IdentityFile=$key -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=$t/known_hosts -o \\\"ProxyCommand=$pc\\\"\"")
    if [[ $(cat "$inv") == "$inv_want" ]] && [[ $(grep -c 'ansible_ssh_common_args' "$inv") -eq 1 ]]
    then echo "ok   inventory text: the exact lines, the ProxyCommand inside the one common_args value"
    else echo "FAIL inventory text:"; diff <(echo "$inv_want") "$inv" | sed 's/^/     | /'; fails=1; fi
    # what ansible sees: the YAML value, shlex-split, is -o options with the ProxyCommand as ONE word
    if python3 -c 'import yaml' 2>/dev/null; then
        got=$(python3 -I - "$inv" <<'PYEOF'
import shlex, sys, yaml
d = yaml.safe_load(open(sys.argv[1]))
v = d["all"]["hosts"]["x"]
for w in shlex.split(v["ansible_ssh_common_args"]):
    print(w)
PYEOF
        ) || got=
        if [[ $got == "$(printf '%s\n' -o "IdentityFile=$key" -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new -o "UserKnownHostsFile=$t/known_hosts" -o "ProxyCommand=$pc")" ]]
        then echo "ok   inventory: YAML then shlex gives -o ... -o ProxyCommand=<one word>"
        else echo "FAIL inventory shlex split: '$got'"; fails=1; fi
    else echo "skip inventory YAML+shlex check (python3 yaml not installed here)"; fi
    # no options at all (a provider that hands back a host ssh reaches as is): no common_args line
    (MACHINE_DEST=bot@h.invalid; MACHINE_SSH_OPTIONS=(); write_inventory "$t/src/inventories/none.yml" h)
    if ! grep -q 'ansible_ssh_common_args' "$t/src/inventories/none.yml" && grep -q 'ansible_host: h.invalid' "$t/src/inventories/none.yml"; then echo "ok   inventory with no ssh options has no common_args line"
    else echo "FAIL inventory with no ssh options"; fails=1; fi

    # the site binary's ssh argv: --ssh-option for each option as given; no ProxyJump
    local -a a_want=(--ssh-option "IdentityFile=$key" --ssh-option IdentitiesOnly=yes --ssh-option StrictHostKeyChecking=accept-new
        --ssh-option "UserKnownHostsFile=$t/known_hosts" --ssh-option "ProxyCommand=$pc")
    # (in an `if`: a bare failing subshell would end the self-test under set -e without its FAIL line)
    if (MACHINE_SSH_OPTIONS=("IdentityFile=$key" IdentitiesOnly=yes StrictHostKeyChecking=accept-new "UserKnownHostsFile=$t/known_hosts" "ProxyCommand=$pc")
        site_ssh_args; [[ $(printf '%s\x1f' "${SITE_SSH_ARGS[@]}") == "$(printf '%s\x1f' "${a_want[@]}")" ]])
    then echo "ok   site binary ssh argv: --ssh-option for each machine option, no ProxyJump"; else echo "FAIL site binary ssh argv"; fails=1; fi

    # timings: the formatter, the changed-count readers, the table
    local got
    got=$(fmt_secs 275.37); [[ $got == 4m35.4s ]] || { echo "FAIL fmt_secs 275.37 -> '$got'"; fails=1; }
    got=$(fmt_secs 2.06); [[ $got == 2.1s ]] || { echo "FAIL fmt_secs 2.06 -> '$got'"; fails=1; }
    printf '%s\n' 'PLAY RECAP ****' 'vm : ok=6    changed=4    unreachable=0    failed=0' >"$t/a.log"
    got=$(ansible_changed "$t/a.log"); [[ $got == 4 ]] || { echo "FAIL ansible_changed -> '$got'"; fails=1; }
    got=$(ansible_changed /dev/null); [[ $got == '?' ]] || { echo "FAIL ansible_changed on empty -> '$got'"; fails=1; }
    printf '%s\n' 'HOST                 STATUS    OK CHANGED FAILED NOT RUN  DETAIL' 'bot@192.0.2.7  ok         2       0      0       0' >"$t/t.out"
    got=$(telepatch_changed "$t/t.out"); [[ $got == 0 ]] || { echo "FAIL telepatch_changed -> '$got'"; fails=1; }
    got=$(telepatch_changed /dev/null); [[ $got == '?' ]] || { echo "FAIL telepatch_changed on empty -> '$got'"; fails=1; }
    timings_table "$t/timings.txt" 275.37 130.2 1 250.0 2.06 0 >"$t/out"
    if grep -qE '^  ansible +4m35.4s +2m10.2s +1$' "$t/timings.txt" && grep -qE '^  telepatch +4m10.0s +2.1s +0$' "$t/timings.txt"; then
        echo "ok   timings (fmt_secs, changed readers, table)"
    else
        echo "FAIL timings table:"; fails=1
    fi
    sed 's/^/     | /' "$t/timings.txt"


    # the case table: every row parses, its vars, wrapper and pre-seed make sense, and
    # both sides' machine names pass lib/machine.sh's check (no `_`); lowercase stamp
    local names n side stamp_t r
    names=$(awk -F'|' '/^[[:space:]]*#/ || NF == 0 { next } { print $1 }' "$TP_ORACLE_CASES")
    [[ -n $names ]] && echo "ok   the case table has cases: $(case_names "$TP_ORACLE_CASES")" || { echo "FAIL the case table is empty"; fails=1; }
    stamp_t=$(date -u +%Y%m%dt%H%M%Sz)
    if [[ $stamp_t == "${stamp_t,,}" ]]; then echo "ok   stamp is lowercase -> $stamp_t"; else echo "FAIL stamp has uppercase: $stamp_t"; fails=1; fi
    for n in $names; do
        if oracle_config "$n" && [[ -n $OC_PLAYBOOK && -n $OC_TP && -n $OC_VARS && -n $OC_EXTRA ]]; then echo "ok   case $n -> $OC_PLAYBOOK|$OC_TP|$OC_VARS|$OC_USERS|$OC_ROLES|$OC_PRESEED"
        else echo "FAIL case $n: a required field is empty"; fails=1; fi
        [[ -f $ROOT/$OC_VARS ]] && echo "ok   case $n: vars file $OC_VARS exists" || { echo "FAIL case $n: vars file $OC_VARS not found under the site dir"; fails=1; }
        if [[ -n $OC_PRESEED ]]; then
            [[ -f $ROOT/$OC_PRESEED ]] && echo "ok   case $n: pre-seed $OC_PRESEED exists" || { echo "FAIL case $n: pre-seed $OC_PRESEED not found"; fails=1; }
        fi
        for side in ansible telepatch; do
            got=$(machine_name_for "$n" "$side" 20261114t051210z 2>&1)
            if [[ $got == "${n//_/-}-$side-20261114t051210z" ]] && machine_name_ok "$got"; then echo "ok   machine name for $n $side -> $got"
            else echo "FAIL machine name for $n $side -> '$got'"; fails=1; fi
        done
        if [[ -n $OC_ROLES ]]; then
            mkdir -p "$t/wrap"
            # shellcheck disable=SC2086  # OC_ROLES is a word list
            write_role_playbook "$t/wrap/$n.yml" "$OC_PLAYNAME" $OC_ROLES
            want=$(printf '%s\n' '---' "$WRAP_COMMENT" "- name: $OC_PLAYNAME" '  hosts: all' '  remote_user: root' '  roles:'
                for r in $OC_ROLES; do echo "    - $r"; done)
            if [[ $(cat "$t/wrap/$n.yml") == "$want" ]]; then echo "ok   wrapper playbook $n"
            else echo "FAIL wrapper playbook $n:"; sed 's/^/     | /' "$t/wrap/$n.yml"; fails=1; fi
        fi
    done
    if (oracle_config no_such_case_here) >/dev/null 2>&1; then echo "FAIL oracle_config accepted a case not in the table"; fails=1
    else echo "ok   a case not in the table is refused"; fi
    selftest_image_state "$t" || fails=1
    # the site's own cases
    if declare -F site_self_test >/dev/null; then site_self_test || fails=1; fi
    return $fails
}

print_config() {
    oracle_config "$1" || die "case '$1' is not in $TP_ORACLE_CASES (one of: $(case_names "$TP_ORACLE_CASES"))"
    printf '%s\n' "OC_PLAYBOOK=$OC_PLAYBOOK" "OC_TP=$OC_TP" "OC_VARS=$OC_VARS" "OC_EXTRA=$OC_EXTRA" "OC_USERS=$OC_USERS" \
        "OC_ROLES=$OC_ROLES" "OC_PRESEED=$OC_PRESEED" "OC_PLAYNAME=$OC_PLAYNAME" "SITE_BIN=$SITE_BIN_REL"
}

if [[ ${1:-} == --self-test ]]; then self_test; exit $?; fi
if [[ ${1:-} == --print-config ]]; then print_config "${2:-}"; exit 0; fi

# ---- arguments --------------------------------------------------------------
keep=0
if [[ ${1:-} == --keep ]]; then keep=1; shift; fi
distro=${1:-}; container=${2:-}
[[ -n $distro && -n $container ]] || die "usage: test-vm-oracle.sh [--keep] <distro> <case> | --self-test | --print-config <case>"
[[ $distro == ubuntu2404 ]] || die "only the ubuntu2404 image is supported, not '$distro'"
oracle_config "$container" || die "case '$container' is not in $TP_ORACLE_CASES (one of: $(case_names "$TP_ORACLE_CASES"))"
playbook=$OC_PLAYBOOK
state_args=()
[[ -z $OC_USERS ]] || state_args=(--users "$OC_USERS")

# ---- preflight --------------------------------------------------------------
# the machine provider first: nothing is made without one, and its own check runs
machine_load
machine_provider_check
[[ -x $SITE_BIN ]] || die "$SITE_BIN_REL not found: build the site's binary first"
[[ -f $ROOT/$OC_VARS ]] || die "$OC_VARS not found"
command -v ansible-playbook >/dev/null || die "ansible-playbook not found on this machine"

oracle_source=${TP_ORACLE_SOURCE:-$ROOT/conversion/SOURCE}
sha=${ANSIBLE_SHA:-$(sed -n 's/^commit: //p' "$oracle_source" 2>/dev/null | head -1)}
[[ -n $sha ]] || die "no ANSIBLE_SHA and no commit in $oracle_source"
git -C "$ANSIBLE_REPO" cat-file -e "$sha^{commit}" 2>/dev/null \
    || die "commit $sha not in $ANSIBLE_REPO (only read here: no fetch)"

stamp=$(date -u +%Y%m%dt%H%M%Sz)
name_ansible=$(machine_name_for "$container" ansible "$stamp")
name_telepatch=$(machine_name_for "$container" telepatch "$stamp")

out=$BUILD_DIR/test-vm-oracle/$container-$distro
mkdir -p "$out"
rm -rf "$out/ansible-src"   # a previous run's export; the rest are files
rm -f "$out"/*
mkdir "$out/ansible-src"
git -C "$ANSIBLE_REPO" archive "$sha" | tar -x -C "$out/ansible-src"
# shellcheck disable=SC2086  # OC_ROLES is a word list
[[ -z $OC_ROLES ]] || write_role_playbook "$out/ansible-src/$playbook" "$OC_PLAYNAME" $OC_ROLES
[[ -f $out/ansible-src/$playbook && -f $out/ansible-src/inventories/group_vars/all ]] \
    || die "the export of $sha lacks $playbook or inventories/group_vars/all"
ansible-playbook --version >"$out/ansible-version.txt" 2>&1
echo "ansible: $ANSIBLE_REPO @ $sha (exported to $out/ansible-src)"
echo "ansible-playbook: $(head -1 "$out/ansible-version.txt")"

cleanup() {
    local rc=$?
    # the machine still up (a failure before side_down): memory report, OOM check
    machine_end "$out" "${MACHINE_PREFIX:-}" "$rc" || rc=$?
    if ! machine_cleanup "$keep"; then
        echo "test-vm-oracle: WARNING: machine_down failed for a machine of this run" >&2
        exit 1
    fi
    exit $rc
}
trap cleanup EXIT

# side_up <side> <name> : the environment steps, identical on both sides, then
# <side>-pre.state.
side_up() {
    MACHINE_PREFIX=$1-
    machine_start "$2" "$out" "$1-" "$MACHINE_DEFAULT_MEMORY_GIB" ""
    # the case's pre-seed: the same script on both VMs, before the pre-state
    if [[ -n $OC_PRESEED ]]; then
        [[ -f $ROOT/$OC_PRESEED ]] || die "pre-seed $OC_PRESEED not found"
        MACHINE_STEP="pre-seed $OC_PRESEED"
        sshv "sudo -n sh -s" <"$ROOT/$OC_PRESEED" >"$out/$1-preseed.log" 2>&1 \
            || die "pre-seed $OC_PRESEED failed on $2 (log: $out/$1-preseed.log)"
        echo "pre-seeded $2 with $OC_PRESEED"
    fi
    machine_state "$HERE/image-state.sh" "${state_args[@]}" >"$out/$1-pre.state"
    echo "captured $out/$1-pre.state ($(wc -l <"$out/$1-pre.state") lines)"
}

# side_down <side> <name> : <side>.state and <side>.versions, then delete the
# VM (unless --keep) before the next one is created.
side_down() {
    machine_state "$HERE/image-state.sh" "${state_args[@]}" >"$out/$1.state"
    machine_state "$HERE/image-state.sh" --versions >"$out/$1.versions"
    echo "captured $out/$1.state ($(wc -l <"$out/$1.state") lines)"
    machine_mem_report "$out" "$1-"
    MACHINE_DEST= MACHINE_PREFIX=
    if [[ $keep -eq 0 ]]; then
        machine_release "$2" || exit 1
    fi
}

# run_ansible <log> : one ansible-playbook pass on the current VM, timed.
# Sets RUN_SECS. Exits 1 on failure.
run_ansible() {
    local log=$1 rc=0 t0
    echo "=== ansible-playbook $playbook on $MACHINE_DEST (become; ansible-src/inventories/vm.yml) -> $(basename "$log") ==="
    MACHINE_STEP="ansible-playbook $playbook -> $(basename "$log")"
    t0=$(now_s)
    (cd "$out/ansible-src" && ANSIBLE_ROLES_PATH="$out/ansible-src/roles" ansible-playbook \
        --inventory inventories/vm.yml "$playbook" \
        --extra-vars "$OC_EXTRA") \
        >"$log" 2>&1 || rc=$?
    RUN_SECS=$(awk -v a="$t0" -v b="$(now_s)" 'BEGIN { print b - a }')
    sed -n '/^PLAY RECAP/,$p' "$log"
    echo "took $(fmt_secs "$RUN_SECS")"
    if [[ $rc -ne 0 ]]; then
        grep -E '^fatal|FAILED' "$log" | tail -10 || true
        echo "FAIL: ansible-playbook exited $rc (log: $log)"
        exit 1
    fi
}

# run_telepatch <jsonl> <out> : one run of the site binary on the current VM, timed.
# Sets RUN_SECS. Exits 1 on failure.
run_telepatch() {
    local jsonl=$1 txt=$2 rc=0 t0
    echo "=== $SITE_BIN_NAME run $OC_TP --host $MACHINE_DEST --vars $OC_VARS -> $(basename "$txt") ==="
    MACHINE_STEP="$SITE_BIN_NAME run $OC_TP -> $(basename "$txt")"
    t0=$(now_s)
    site_ssh_args
    "$SITE_BIN" run "$OC_TP" --host "$MACHINE_DEST" "${SITE_SSH_ARGS[@]}" \
        --vars "$ROOT/$OC_VARS" --log "$jsonl" \
        >"$txt" 2>&1 || rc=$?
    RUN_SECS=$(awk -v a="$t0" -v b="$(now_s)" 'BEGIN { print b - a }')
    sed -n '/^HOST  *STATUS/,$p' "$txt"
    echo "took $(fmt_secs "$RUN_SECS")"
    if [[ $rc -ne 0 ]]; then
        tail -40 "$txt"
        echo "FAIL: $SITE_BIN_NAME run exited $rc (log: $txt)"
        exit 1
    fi
}

# ---- ansible VM ---------------------------------------------------------------
side_up ansible "$name_ansible"
inv=$out/ansible-src/inventories/vm.yml
write_inventory "$inv" "$name_ansible"
run_ansible "$out/ansible.log"; a1=$RUN_SECS
run_ansible "$out/ansible2.log"; a2=$RUN_SECS
ac=$(ansible_changed "$out/ansible2.log")
side_down ansible "$name_ansible"

# ---- telepatch VM -------------------------------------------------------------
side_up telepatch "$name_telepatch"
run_telepatch "$out/telepatch.jsonl" "$out/telepatch.out"; t1=$RUN_SECS
run_telepatch "$out/telepatch2.jsonl" "$out/telepatch2.out"; t2=$RUN_SECS
tc=$(telepatch_changed "$out/telepatch2.out")
side_down telepatch "$name_telepatch"

# ---- timings and the diff -------------------------------------------------------
echo "=== timings ==="
timings_table "$out/timings.txt" "$a1" "$a2" "$ac" "$t1" "$t2" "$tc"
echo "=== ansible.state against telepatch.state ==="
if oracle_compare "$out" "$(intended_for "$container")" "$distro"; then
    echo "PASS: Ansible and telepatch agree on $container on a $distro VM"
    exit 0
fi
echo "FAIL: gating diff (see $out/gating.diff)"
exit 1

