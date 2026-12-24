#!/usr/bin/env bash
#
# Proves which commit the FrozenLake image archive is released under, on a history made here.
#
# The case that matters is a workload push followed by a source push: the run for the second
# must still name the first, or an archive whose own run was cut short is never published.

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT
readonly ASK="$TEST_REPO_ROOT/scripts/rl-workload-release-commit.sh"

FIXTURE_WORK="$(mktemp -d)"
readonly FIXTURE_WORK
trap 'rm -rf -- "$FIXTURE_WORK"' EXIT
readonly HISTORY="$FIXTURE_WORK/history"

in_history() {
    git -C "$HISTORY" -c user.name=contract -c user.email=contract@example.invalid \
        -c commit.gpgsign=false "$@"
}

# Commits one change to `path` and prints the commit.
change() {
    mkdir -p "$HISTORY/$(dirname "$1")"
    printf '%s\n' "$RANDOM" >>"$HISTORY/$1"
    in_history add -- "$1"
    in_history commit --quiet --message "change $1"
    in_history rev-parse HEAD
}

expect() {
    local name="$1" wanted="$2" given
    given="$("$ASK" "$HISTORY")" || { printf '%s: no commit was named\n' "$name" >&2; exit 1; }
    [[ "$given" == "$wanted" ]] || {
        printf '%s: named %s, expected %s\n' "$name" "$given" "$wanted" >&2
        exit 1
    }
}

git init --quiet "$HISTORY"
change README.md >/dev/null
if "$ASK" "$HISTORY" >/dev/null 2>&1; then
    printf 'a history with no workload named a commit\n' >&2
    exit 1
fi
workload="$(change workloads/rl-frozenlake/train.py)"
expect 'the workload push itself' "$workload"
change crates/soma/src/lib.rs >/dev/null
change scripts/build-soma.sh >/dev/null
expect 'source pushes after a workload push' "$workload"
workflow="$(change .github/workflows/rl-workload.yml)"
expect 'a change to the workflow that builds the image' "$workflow"
change kernel/config >/dev/null
expect 'a source push after the workflow change' "$workflow"

# The default checkout of the workflow is one commit deep, and there every path looks changed.
git clone --quiet --depth 1 "file://$HISTORY" "$FIXTURE_WORK/shallow"
if "$ASK" "$FIXTURE_WORK/shallow" >/dev/null 2>&1; then
    printf 'a shallow history named a commit\n' >&2
    exit 1
fi

printf 'rl workload release contract passed\n'
