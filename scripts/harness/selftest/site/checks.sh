# shellcheck shell=bash
# The fixture site's checks file: what a real site's hooks look like, with
# invented names. Sourced by the harness's runner, test-vm.sh (TP_VM_CHECKS).
site_self_test() {
    echo "ok   site_self_test hook ran (site dir $ROOT, binary $SITE_BIN_NAME)"
}
