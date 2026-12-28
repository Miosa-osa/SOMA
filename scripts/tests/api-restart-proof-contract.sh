#!/usr/bin/env bash
#
# Proves that the restart proof takes its options in both forms its help shows. Every case ends at
# --help or at a refused option, so nothing here reaches the part that restarts a service.

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly PROOF="$TEST_REPO_ROOT/scripts/api-restart-proof.sh"

expect() {
    local expected_status="$1" expected_text="$2" status=0 output
    shift 2
    output="$("$PROOF" "$@" 2>&1)" || status=$?
    if (( status != expected_status )) || [[ "$output" != *"$expected_text"* ]]; then
        printf 'options "%s" exited %s, expected %s with "%s":\n%s\n' \
            "$*" "$status" "$expected_status" "$expected_text" "$output" >&2
        return 1
    fi
}

expect 0 "Usage:" --machines 3 --evidence-dir "a directory" --help
expect 0 "Usage:" --machines=3 --evidence-dir=evidence --help
expect 1 "--machines needs a value" --machines
expect 1 "unknown argument: --machine" --machine 3 --help

printf 'api-restart-proof shell contract passed\n'
