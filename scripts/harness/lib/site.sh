# shellcheck shell=bash
# What a harness script reads from its caller, the site (a repo with its own
# binary, case tables and checks). Sourced, not run; the caller defines die()
# (message, exit 2) first. No site, host or binary name is written into this
# directory: every one arrives through these variables, which the site's own
# config (its justfile or a script it sources) exports.
#
#   TP_SITE_DIR       the site repo's directory (required)
#   TP_SITE_BIN       the site's binary, relative to the site dir or absolute
#                     (test-vm.sh, test-vm-oracle.sh)
#   TP_MACHINES       the machine provider, a bash file that provides fresh
#                     machines (absolute, or relative to TP_SITE_DIR); the
#                     contract is at the top of lib/machine.sh (required by
#                     test-vm.sh, test-vm-oracle.sh and a site's docker endpoint runner)
#   TP_BUILD_DIR      where outputs go (default <site dir>/build)
#   TP_VM_CASES       test-vm.sh's case table
#   TP_VM_CHECKS      test-vm.sh's checks file (optional)
#   TP_ORACLE_CASES   test-vm-oracle.sh's case table
#   TP_ORACLE_CHECKS  test-vm-oracle.sh's checks file (optional)
#   TP_INTENDED_DIR   the intended-differences files <case>.txt (optional)
#   TP_ORACLE_SOURCE  a file with a `commit: <sha>` line, the default Ansible
#                     commit of test-vm-oracle.sh (default <site dir>/conversion/SOURCE)
#   TP_ANSIBLE_REPO   the Ansible checkout test-vm-oracle.sh reads (default <site dir>/../ansible)
#   TP_GUARD_TARGETS  docker-guard.sh --self-test: a file of recipes and scripts
#                     that must refuse to run outside the docker VM (optional)
#
# Case tables are text, one case per line, fields separated by `|`, empty
# fields allowed, `#` starts a comment line, a value never holds `|`.

# site_dir_init : sets ROOT (the site dir, absolute) and BUILD_DIR.
site_dir_init() {
    [[ -n ${TP_SITE_DIR:-} ]] || die "TP_SITE_DIR is not set (the site repo's directory; the caller's site config sets it)"
    [[ -d $TP_SITE_DIR ]] || die "TP_SITE_DIR '$TP_SITE_DIR' is not a directory"
    ROOT=$(cd "$TP_SITE_DIR" && pwd)
    BUILD_DIR=${TP_BUILD_DIR:-$ROOT/build}
}

# site_bin_init : sets SITE_BIN_REL (as given), SITE_BIN (absolute path) and
# SITE_BIN_NAME (its basename). Does not look at the file: the runner's
# preflight does, with the name the caller gave.
site_bin_init() {
    [[ -n ${TP_SITE_BIN:-} ]] || die "TP_SITE_BIN is not set (the site's binary, relative to TP_SITE_DIR or absolute)"
    SITE_BIN_REL=$TP_SITE_BIN
    case $SITE_BIN_REL in
        /*) SITE_BIN=$SITE_BIN_REL ;;
        *) SITE_BIN=$ROOT/$SITE_BIN_REL ;;
    esac
    SITE_BIN_NAME=${SITE_BIN##*/}
}

# cases_file <var name> <file> : dies unless the table file named by the caller
# exists. <var name> is only for the message.
cases_file() {
    [[ -n $2 ]] || die "$1 is not set (the case table of this site)"
    [[ -f $2 ]] || die "$1 '$2' is not a file"
}

# case_row <file> <name> : the table's line for <name> (its first field), or
# return 1.
case_row() {
    awk -F'|' -v want="$2" '/^[[:space:]]*#/ || NF == 0 { next } $1 == want { print; found = 1; exit } END { exit !found }' "$1"
}

# case_names <file> : the first fields, one comma-separated line ("a, b, c").
case_names() {
    awk -F'|' '/^[[:space:]]*#/ || NF == 0 { next } { printf "%s%s", sep, $1; sep = ", " } END { print "" }' "$1"
}
