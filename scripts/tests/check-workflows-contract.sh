#!/usr/bin/env bash
#
# Proves the workflow policy check ties each gated path to the trigger that reaches its gate.
#
# Each case is the repository's own workflows with one change, so a case that fails to be refused
# shows the check would pass the regression it exists to stop.
#
# shellcheck disable=SC2016 # the dollar signs belong to awk

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT
readonly CHECK="$TEST_REPO_ROOT/scripts/check-workflows.sh"
readonly E2E='      - scripts/**'
readonly KERNEL='      - kernel/**'

FIXTURE_WORK="$(mktemp -d)"
readonly FIXTURE_WORK
trap 'rm -rf -- "$FIXTURE_WORK"' EXIT

# Copies the workflows, rewrites one of them with an awk program, and runs the check on the copy.
check_with() {
    local workflow="$1" program="$2" assignment="${3:-unused=}" tree="$FIXTURE_WORK/tree"
    rm -rf -- "$tree"
    mkdir -p "$tree/.github"
    cp -R "$TEST_REPO_ROOT/.github/workflows" "$tree/.github/workflows"
    awk -v e2e="$E2E" -v kernel="$KERNEL" -v "$assignment" "$program" \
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
refused 'the scripts under pull_request only' \
    'must list scripts/** in the paths of its push trigger' rl-workload.yml '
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

# A path listed and then negated does not start the workflow, however the negation is quoted.
for negation in "'!kernel/**'" '"!kernel/**"' '!kernel/config-*'; do
    refused "a kernel path negated by $negation" \
        'negates a path in the paths of its push trigger, which must list kernel/**' ci.yml '
        { print }
        $0 == "  push:" { in_push = 1 }
        in_push && $0 == kernel { print "      - " negation; in_push = 0 }' negation="$negation"
done
# The KVM job builds from the crates, so a push that changes only them has to reach it.
refused 'the crates left out of the KVM workflow' \
    'must list crates/** in the paths of its push trigger' rl-workload.yml '
    $0 != "      - crates/**" { print }'

# Every source push starts that workflow, so one that cancelled the run before it would stop the
# KVM job and the release of a workload change.
refused 'a run for main that the next push cancels' \
    'must cancel a superseded run for a pull request only' rl-workload.yml '
    /^  cancel-in-progress:/ { print "  cancel-in-progress: true"; next }
    { print }'
# The release step asks the history for the last workload change, which one commit cannot answer.
refused 'an archive job with a checkout one commit deep' \
    'must check out the whole history in its archive job' rl-workload.yml '
    !/^ +fetch-depth: 0$/ { print }'

# A save that failed inside a pipe is seen only by a shell that runs with pipefail.
refused 'an image saved through a pipe without pipefail' \
    'must name bash as the shell, before run, of the step that saves the image' rl-workload.yml '
    !/^        shell: bash$/ { print }'

# A release that GitHub refuses must not stop the KVM job, whichever way the two are tied.
refused 'a KVM job that needs the archive job' \
    'must publish its release in a job the kvm job does not need' rl-workload.yml '
    /^  [^ #]/ { in_kvm = ($0 == "  kvm:") }
    in_kvm && /^    needs:/ { print "    needs: [image, archive]"; next }
    { print }'
refused 'a release made in the image job' \
    'must publish its release in a job the kvm job does not need' rl-workload.yml '
    { print }
    $0 == "  image:" { in_image = 1 }
    in_image && /^    steps:/ { print "      - run: gh release create early"; in_image = 0 }'

printf 'workflow check contract passed\n'
