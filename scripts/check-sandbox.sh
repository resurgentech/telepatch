#!/usr/bin/env bash
# T124: the whole gate must leave the real machine as it found it.
#
# Records an inventory, runs `cargo test --workspace` here, `cargo test
# --workspace` in ../tp_roles, `cargo test` in ../tp_basic and in each sibling
# repo TP_SANDBOX_REPOS names (from .env), records it again, and fails on any
# difference. Read-only on the real machine: it lists, it deletes nothing.
#
# The inventory:
#   - `find` listings (names and mtimes) of the real stage, cache and run
#     directory, where they exist;
#   - `ls -l` of /etc/localtime (the link, and its target) and
#     /etc/timezone, where they exist (T146);
#   - `ls -l` of /etc/default/grub and /boot/grub/grub.cfg and a `find`
#     listing of /etc/default/grub.d, where they exist: what `kernel_args`
#     writes and `update-grub` regenerates (T147);
#   - whether `.telepatch` exists at `/`, `/tmp`, `/home`, `/var` and
#     `/var/tmp`, and every other mount point `findmnt -rno TARGET` lists
#     that holds one.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -r -f -- "$tmp"' EXIT

inventory() {
    local d m
    for d in /var/tmp/telepatch /var/cache/telepatch /run/telepatch; do
        if [ -e "$d" ]; then
            echo "== $d"
            # No -L: a link is listed, never followed.
            find "$d" -printf '%p %T@\n' 2>&1 | LC_ALL=C sort
        else
            echo "== $d (absent)"
        fi
    done
    # The time zone files the `timezone` op guards (T146): the link (`ls -l`),
    # the file it points at (`ls -lL`), and /etc/timezone.
    for d in /etc/localtime /etc/timezone; do
        if [ -e "$d" ] || [ -L "$d" ]; then
            echo "== $d"
            ls -l -- "$d" 2>&1
            [ ! -L "$d" ] || ls -lL -- "$d" 2>&1
        else
            echo "== $d (absent)"
        fi
    done
    # The bootloader files the `kernel_args` op guards (T147): the main
    # defaults file and the generated config (`ls -l`, never read), and the
    # drop-in directory (names and mtimes).
    for d in /etc/default/grub /boot/grub/grub.cfg; do
        if [ -e "$d" ] || [ -L "$d" ]; then
            echo "== $d"
            ls -l -- "$d" 2>&1
        else
            echo "== $d (absent)"
        fi
    done
    if [ -e /etc/default/grub.d ]; then
        echo "== /etc/default/grub.d"
        find /etc/default/grub.d -printf '%p %T@\n' 2>&1 | LC_ALL=C sort
    else
        echo "== /etc/default/grub.d (absent)"
    fi
    # The fixed roots say absent or exists; any other mount point is listed
    # only when it holds a `.telepatch`, so mounts that come and go during
    # the run (other containers on this machine) do not show as a
    # difference (T128).
    {
        printf 'fixed %s\n' / /tmp /home /var /var/tmp
        findmnt -rno TARGET | sed 's/^/mount /'
    } | LC_ALL=C sort -s -k2 -u | while read -r kind m; do
        # findmnt -r escapes spaces as \x20.
        m=$(printf '%b' "$m")
        if [ -e "${m%/}/.telepatch" ] || [ -L "${m%/}/.telepatch" ]; then
            echo "${m%/}/.telepatch: exists"
        elif [ "$kind" = fixed ]; then
            echo "${m%/}/.telepatch: absent"
        fi
    done
}

inventory >"$tmp/before"
(cd "$here" && cargo test --workspace)
if [ -d "$here/../tp_roles" ]; then
    (cd "$here/../tp_roles" && cargo test --workspace)
else
    echo "check-sandbox: ../tp_roles is missing; its tests were not run" >&2
    exit 1
fi
if [ -d "$here/../tp_basic" ]; then
    (cd "$here/../tp_basic" && cargo test)
else
    echo "check-sandbox: ../tp_basic is missing; its tests were not run" >&2
    exit 1
fi
# Further sibling repos (a private site, say) from TP_SANDBOX_REPOS: names of
# directories beside this one, space-separated (just fills it from .env).
for r in ${TP_SANDBOX_REPOS:-}; do
    case $r in
        */*|.|..|'') echo "check-sandbox: TP_SANDBOX_REPOS: '$r' is not a sibling repo name" >&2; exit 1 ;;
    esac
    if [ -d "$here/../$r" ]; then
        (cd "$here/../$r" && cargo test)
    else
        echo "check-sandbox: ../$r (TP_SANDBOX_REPOS) is missing; its tests were not run" >&2
        exit 1
    fi
done
inventory >"$tmp/after"

if diff -u "$tmp/before" "$tmp/after"; then
    echo "check-sandbox: the real stage, cache, run dir, time zone and bootloader files and filesystem roots are unchanged"
else
    echo "check-sandbox: FAILED: a test touched the real machine (diff above)" >&2
    exit 1
fi
