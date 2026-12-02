#!/usr/bin/env bash
# RustCode build-size budget gate (Phase 12 M0).
#
# Fails when the Cargo target directory grows past a budget. The budget is a ceiling,
# not the expected size: CI reports the real size on every run (see the
# "Report build size (target/)" step), and the ceiling is tightened toward that
# baseline as it settles.
#
# Usage: check-build-size.sh [TARGET_DIR]
# Env:
#   RUSTCODE_TARGET_BUDGET_GIB  total budget for TARGET_DIR in GiB (default: 14)
#   RUSTCODE_DEBUG_BUDGET_GIB   budget for TARGET_DIR/debug in GiB (default: 10)
set -euo pipefail

TARGET_DIR="${1:-${CARGO_TARGET_DIR:-target}}"
TOTAL_BUDGET_GIB="${RUSTCODE_TARGET_BUDGET_GIB:-14}"
DEBUG_BUDGET_GIB="${RUSTCODE_DEBUG_BUDGET_GIB:-10}"

if [ ! -d "${TARGET_DIR}" ]; then
    echo "check-build-size: no target dir at ${TARGET_DIR}; nothing to check"
    exit 0
fi

size_kib() {
    if [ -d "$1" ]; then
        du -sk "$1" 2>/dev/null | awk '{print $1}'
    else
        echo 0
    fi
}

to_gib() {
    awk -v k="$1" 'BEGIN { printf "%.2f", k / 1048576 }'
}

total_kib="$(size_kib "${TARGET_DIR}")"
debug_kib="$(size_kib "${TARGET_DIR}/debug")"
total_budget_kib=$(( TOTAL_BUDGET_GIB * 1048576 ))
debug_budget_kib=$(( DEBUG_BUDGET_GIB * 1048576 ))

report="target/: $(to_gib "${total_kib}") GiB (budget ${TOTAL_BUDGET_GIB} GiB), target/debug: $(to_gib "${debug_kib}") GiB (budget ${DEBUG_BUDGET_GIB} GiB)"
echo "${report}"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    {
        echo "### Build size"
        echo ""
        echo "${report}"
    } >> "${GITHUB_STEP_SUMMARY}"
fi

status=0
if [ "${total_kib}" -gt "${total_budget_kib}" ]; then
    echo "::error::target/ is $(to_gib "${total_kib}") GiB, over the ${TOTAL_BUDGET_GIB} GiB build-size budget" >&2
    status=1
fi
if [ "${debug_kib}" -gt "${debug_budget_kib}" ]; then
    echo "::error::target/debug is $(to_gib "${debug_kib}") GiB, over the ${DEBUG_BUDGET_GIB} GiB build-size budget" >&2
    status=1
fi
exit "${status}"
