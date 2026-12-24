#!/usr/bin/env bash
#
# Proves the workflow policy check ties each gated path to the trigger that reaches its gate.
#
# Each case is the repository's own workflows with one change, so a case that fails to be refused
# shows the check would pass the regression it exists to stop.

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT
readonly CHECK="$TEST_REPO_ROOT/scripts/check-workflows.sh"
readonly E2E='      - scripts/end-to-end/**'
readonly KERNEL='      - kernel/**'

FIXTURE_WORK="$(mktemp -d)"
readonly FIXTURE_WORK
trap 'rm -rf -- "$FIXTURE_WORK"' EXIT

# Copies the workflows, rewrites one of them with an awk program, and runs the check on the copy.
check_with() {
    local workflow="$1" program="$2" tree="$FIXTURE_WORK/tree"
    rm -rf -- "$tree"
    mkdir -p "$tree/.github"
    cp -R "$TEST_REPO_ROOT/.github/workflows" "$tree/.github/workflows"
    awk -v e2e="$E2E" -v kernel="$KERNEL" "$program" \
        "$TEST_REPO_ROOT/.github/workflows/$workflow" >"$tree/.github/workflows/$workflow"
    SOMA_WORKFLOW_ROOT="$tree" "$CHECK" >/dev/null 2>"$FIXTURE_WORK/stderr"
}

refused() {
    local name="$1" message="$2"
    shift 2
    if check_with "$@"; then
        printf '%s was accepted\n' "$name" >&2
        exit 1
    fi
    grep -qF -- "$message" "$FIXTURE_WORK/stderr" || {
        printf '%s was refused for another reason: %s\n' "$name" "$(cat "$FIXTURE_WORK/stderr")" >&2
        exit 1
    }
}

check_with rl-workload.yml '{ print }' || {
    printf 'the unchanged workflows were refused: %s\n' "$(cat "$FIXTURE_WORK/stderr")" >&2
    exit 1
}

# The pull request never reaches the KVM job, so the path listed there alone starts nothing.
refused 'an end to end path under pull_request only' \
    'must list scripts/end-to-end/** in the paths of its push trigger' rl-workload.yml '
    $0 == e2e { next }
    { print }
    $0 == "  pull_request:" { getline; print; print e2e }'

# Two entries under one trigger are still one trigger.
refused 'a kernel path twice under pull_request and not under push' \
    'must list kernel/** in the paths of its push trigger' ci.yml '
    $0 == kernel { if (seen++) next; print }
    { print }'

# An ignored path is the opposite of a watched one.
refused 'a kernel path under paths-ignore' \
    'must list kernel/** in the paths of its push trigger' ci.yml '
    $0 == "  push:" { in_push = 1 }
    in_push && $0 == "    paths:" { print "    paths-ignore:"; in_push = 0; next }
    { print }'

printf 'workflow check contract passed\n'
