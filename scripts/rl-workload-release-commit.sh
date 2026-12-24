#!/usr/bin/env bash
#
# Prints the commit that the FrozenLake image archive of a checkout is released under: the last
# commit that changed the workload or the workflow that builds it.
#
# The RL workload workflow also runs for pushes that leave the workload alone, and one run can
# stand in for an earlier one that never reached its release step. Asking the history, and not
# the push, means whichever run comes next publishes the archive that is still owed and no run
# publishes a second one for the same workload.

set -euo pipefail

REPO_ROOT="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)}"
readonly REPO_ROOT

# A shallow history ends at a commit that seems to have changed every path, so its answer would
# name a commit that did not change the workload.
if [[ "$(git -C "$REPO_ROOT" rev-parse --is-shallow-repository)" != false ]]; then
    printf 'the history of %s is shallow, so the last workload change cannot be told\n' \
        "$REPO_ROOT" >&2
    exit 1
fi

commit="$(git -C "$REPO_ROOT" log -1 --format=%H -- \
    workloads/rl-frozenlake .github/workflows/rl-workload.yml)"
if [[ ! "$commit" =~ ^[0-9a-f]{40,64}$ ]]; then
    printf 'no commit of %s changed the workload\n' "$REPO_ROOT" >&2
    exit 1
fi
printf '%s\n' "$commit"
