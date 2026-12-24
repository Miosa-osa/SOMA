#!/usr/bin/env bash
#
# Proves the cleanup proof of the end to end check never calls a surface clean when a command it
# rests on failed, or when its files could not be written.
#
# The commands and probes replaced below are called by the scripts this sources.
# shellcheck disable=SC2317,SC2329

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT
[[ "$(uname -s)" == Linux ]] || { printf 'cleanup proof contract skipped: it reads /proc\n'; exit 0; }

FIXTURE_WORK="$(mktemp -d)"
readonly FIXTURE_WORK
trap 'rm -rf -- "$FIXTURE_WORK"' EXIT

# shellcheck disable=SC1091
source "$TEST_REPO_ROOT/scripts/end-to-end-check.sh"

# shellcheck disable=SC2034 # read by the scripts sourced above
WORK="$FIXTURE_WORK/work" SETTLE_SECONDS=1 FIRST_FAILURE="" LOG_DIR="$FIXTURE_WORK/work/logs"
STATE_ROOT="$WORK/state" HEAD_DIR="$WORK/heads" RUNNER_STATE="$WORK/rf"
mkdir -p "$STATE_ROOT" "$HEAD_DIR" "$RUNNER_STATE" "$LOG_DIR"
# An empty process tree but for one process, so that nothing else on this host changes a verdict.
PROC_ROOT="$FIXTURE_WORK/proc"
mkdir -p "$PROC_ROOT/10" "$PROC_ROOT/self"
: >"$PROC_ROOT/self/mounts"
printf 'PATH=/bin\0' >"$PROC_ROOT/10/environ"
nft_tables() { printf 'table ip filter\n'; }
netns_names() { printf 'held\n'; }
probe before
# shellcheck disable=SC2034 # read by the stage
STATE_BASE="$(state_fingerprint "$STATE_ROOT")" RUNNER_BASE="$(state_fingerprint "$RUNNER_STATE")"
check_of() { printf '%s\n' "${CHECKS[@]}" | awk -F '\t' -v name="$1" '$1 == name { print $2 }'; }

# A check whose own command fails is unverified, whichever check it is, unless what it did see
# is a leak already.
expect_check() {
    stage_cleanup_proof || true
    [[ "$(check_of "$1")" == "$2" ]] || {
        printf '%s was not %s while %s: %s\n' "$1" "$2" "$3" "$DETAIL" >&2
        exit 1
    }
}
find() { return 1; }
expect_check overlay_heads unverified 'find failed'
expect_check state_root unverified 'find failed'
expect_check runner_state unverified 'find failed'
find() { printf x; return 1; }
expect_check overlay_heads leaked 'find failed after it had seen a head'
unset -f find
du() { return 1; }
expect_check state_root unverified 'du failed'
expect_check runner_state unverified 'du failed'
unset -f du
for tool in pgrep grep sort; do
    eval "$tool() { return 3; }"
    expect_check processes unverified "$tool failed"
    unset -f "$tool"
done
# What the searches that did run found is not thrown away with the one that failed.
mkdir "$PROC_ROOT/11"
printf 'SOMA_HEAD_DIR=%s\0' "$HEAD_DIR" >"$PROC_ROOT/11/environ"
printf 'machine-host\0' >"$PROC_ROOT/11/cmdline"
pgrep() { return 3; }
expect_check processes leaked 'pgrep failed and grep had found a machine host'
unset -f pgrep
rm -r -- "$PROC_ROOT/11"
pgrep() { printf '11\n'; }
grep() { return 3; }
mkdir "$PROC_ROOT/11"
printf 'worker\0' >"$PROC_ROOT/11/cmdline"
printf 'PATH=/bin\0' >"$PROC_ROOT/11/environ"
expect_check processes leaked 'grep failed and pgrep had found a worker'
unset -f pgrep grep
rm -r -- "$PROC_ROOT/11"
nft_tables() { printf 'table inet leaked\n'; return 1; }
expect_check nftables leaked 'nft failed after it had shown a new table'
nft_tables() { printf 'table ip filter\n'; }

# A machine host that is still on its way out when the proof starts is waited for, and is no leak.
mkdir "$PROC_ROOT/11"
printf 'SOMA_HEAD_DIR=%s\0' "$HEAD_DIR" >"$PROC_ROOT/11/environ"
printf 'machine-host\0' >"$PROC_ROOT/11/cmdline"
(sleep 0.5; mv "$PROC_ROOT/11" "$FIXTURE_WORK/left") &
SETTLE_SECONDS=30 expect_check processes clean 'a machine host left within the bounded time'
wait

# A socket the runner's stage left is a leak by itself. It was there when that stage ended, so
# nothing in the directory has changed since, and only the search for sockets can tell.
python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$RUNNER_STATE/m.sock"
before_socket="$RUNNER_BASE"
RUNNER_BASE="$(state_fingerprint "$RUNNER_STATE")"
expect_check runner_state leaked 'a machine socket was left'
rm -- "$RUNNER_STATE/m.sock"
RUNNER_BASE="$before_socket"

# A directory that could not be read is never accepted, so the closing line does not say it can be.
du() { return 1; }
stage_cleanup_proof
unset -f du
closing="$(summarize)" && status=0 || status=$?
[[ "$status" -eq 3 && "$closing" == *'NOT VERIFIED: state_root, runner_state. '* &&
    "$closing" != *--accept-unverified* ]] || {
    printf 'an unread directory exited %s with the wrong advice: %s\n' "$status" "$closing" >&2
    exit 1
}

# No byte can be written to a file here, as on a full disk. A leak is still a leak, and a clean
# run is not a pass, since its results were not written.
on_full_disk() { (trap '' XFSZ; ulimit -f 0; "$@") 2>/dev/null; }
nft_tables() { printf 'table inet leaked\ntable ip filter\n'; }
! on_full_disk stage_cleanup_proof || {
    printf 'a leaked table was not a leak on a full disk\n' >&2
    exit 1
}
nft_tables() { printf 'table ip filter\n'; }
stage_cleanup_proof || { printf 'a clean run was called leaked: %s\n' "$DETAIL" >&2; exit 1; }
status=0
# The record of an earlier run in the same directory is not left to be read as this one's.
printf 'earlier\n' | tee "$WORK/results.json" >"$WORK/cleanup-checks.tsv"
closing="$(on_full_disk summarize)" || status=$?
[[ "$status" -eq 2 && "$closing" == *'the results could not be written'* ]] || {
    printf 'results that were not written exited %s: %s\n' "$status" "$closing" >&2
    exit 1
}
[[ "$closing" != *"$WORK/results.json"* && ! -e "$WORK/results.json" &&
    ! -e "$WORK/cleanup-checks.tsv" ]] || {
    printf 'the record of an earlier run was left for this one: %s\n' "$closing" >&2
    exit 1
}
# The results are written even when the checks cannot be.
mkdir "$WORK/cleanup-checks.tsv"
status=0
summarize >/dev/null 2>&1 || status=$?
[[ "$status" -eq 2 && -s "$WORK/results.json" ]] || {
    printf 'checks that were not written exited %s or took the results along\n' "$status" >&2
    exit 1
}

printf 'cleanup proof contract passed\n'
