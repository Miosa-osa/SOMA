#!/usr/bin/env bash
#
# Proves the two pieces of the end to end check that decide pass from fail.
#
# The check's value is that a failure is never swallowed, so the judgement it applies to a run
# envelope, and the truncation it applies to a detail string, are worth holding still. The
# fixture is a real `soma run --format json` envelope from a KVM host; the failing cases are
# derived from it so each one differs from a passing run in exactly one field.
#
# The commands and probes replaced below are called by the scripts this sources.
# shellcheck disable=SC2317,SC2329

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT
readonly INSPECT="$TEST_REPO_ROOT/scripts/end-to-end/inspect-run.py"
readonly GOOD="$TEST_REPO_ROOT/scripts/tests/fixtures/run-envelope.json"

FIXTURE_WORK="$(mktemp -d)"
readonly FIXTURE_WORK
trap 'rm -rf -- "$FIXTURE_WORK"' EXIT

# shellcheck disable=SC1091
source "$TEST_REPO_ROOT/scripts/end-to-end-check.sh"

expect_bound() {
    local actual
    actual="$(printf '%s' "$1" | bound)"
    if [[ "$actual" != "$2" ]]; then
        printf 'bound gave %s, expected %s\n' "$actual" "$2" >&2
        exit 1
    fi
}

expect_bound 'a	b
c' 'a b c'
expect_bound 'say "no" \ok' 'say \"no\" \\ok'
if (( $(printf 'x%.0s' {1..400} | bound | wc -c) != 201 )); then
    printf 'bound did not hold the detail string to 200 characters\n' >&2
    exit 1
fi
# The bound falls on a quote, and then inside a character of two bytes: both stay valid JSON.
for tail in '"' $'\xc3\xa9'; do
    printf '%0199d%s%s' 0 "$tail" "$tail" | bound | python3 -c '
import json, sys
assert len(json.loads(b"\"" + sys.stdin.buffer.read().rstrip(b"\n") + b"\"")) == 200
' || { printf 'a detail cut at %s is not a JSON string\n' "$tail" >&2; exit 1; }
done

expect_run() {
    local name="$1" expected="$2" actual status=0
    actual="$(python3 "$INSPECT" "$FIXTURE_WORK/$name.json" '^v[0-9]')" || status=$?
    if [[ "$expected" == pass && "$status" -ne 0 ]]; then
        printf '%s should have passed, got: %s\n' "$name" "$actual" >&2
        exit 1
    fi
    if [[ "$expected" != pass && "$status" -eq 0 ]]; then
        printf '%s should have failed, got: %s\n' "$name" "$actual" >&2
        exit 1
    fi
    if [[ "$expected" != pass && "$actual" != *"$expected"* ]]; then
        printf '%s failed for the wrong reason: %s\n' "$name" "$actual" >&2
        exit 1
    fi
}

python3 - "$GOOD" "$FIXTURE_WORK" <<'PY'
import base64, json, sys

good, work = sys.argv[1], sys.argv[2]
with open(good, "r", encoding="utf-8") as handle:
    original = json.load(handle)


def variant(name, mutate):
    record = json.loads(json.dumps(original))
    mutate(record)
    with open(f"{work}/{name}.json", "w", encoding="utf-8") as out:
        out.write(json.dumps(record) + "\n")


variant("good", lambda record: None)
variant("refused", lambda record: record.update({"status": "error"}))
variant("nonzero", lambda record: record["result"]["execution"].update({"exited": {"code": 3}}))
variant(
    "wrong_output",
    lambda record: record["result"]["stdout"].update(
        {"data": base64.b64encode(b"not a version").decode()}
    ),
)
variant("leaked", lambda record: record["receipt"]["cleanup"].update({"storage": "incomplete"}))
variant(
    "leaked_network",
    lambda record: record["receipt"]["cleanup"]["network"].update({"lease": "incomplete"}),
)
with open(f"{work}/empty.json", "w", encoding="utf-8") as out:
    out.write("")
PY

expect_run good pass
expect_run refused "the run reported error"
expect_run nonzero "did not exit zero"
expect_run wrong_output "does not match"
expect_run leaked "storage=incomplete"
expect_run leaked_network "network.lease=incomplete"
expect_run empty "wrote no envelope"

# A machine host names the run only in its environment, and must still be seen by the probe.
if [[ "$(uname -s)" == Linux ]]; then
    WORK="$FIXTURE_WORK/work" SETTLE_SECONDS=1
    STATE_ROOT="$WORK/state" HEAD_DIR="$WORK/heads" RUNNER_STATE="$WORK/rf"
    mkdir -p "$STATE_ROOT" "$HEAD_DIR" "$RUNNER_STATE"
    probe before
    STATE_BASE="$(state_fingerprint "$STATE_ROOT")"
    RUNNER_BASE="$(state_fingerprint "$RUNNER_STATE")"
    stage_cleanup_proof || { printf 'a clean run was called leaked: %s\n' "$DETAIL" >&2; exit 1; }
    SOMA_HEAD_DIR="$HEAD_DIR" sleep 60 &
    host=$!
    status=0
    stage_cleanup_proof || status=$?
    kill "$host"
    wait "$host" 2>/dev/null || true
    [[ "$status" -ne 0 && "$DETAIL" == *processes=leaked* ]] || {
        printf 'a surviving machine host was not seen: %s\n' "$DETAIL" >&2
        exit 1
    }
    python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$RUNNER_STATE/m.sock"
    status=0
    stage_cleanup_proof || status=$?
    [[ "$status" -ne 0 && "$DETAIL" == *runner_state=leaked* ]] || {
        printf 'a machine socket left by the runner was not seen: %s\n' "$DETAIL" >&2
        exit 1
    }
    rm -f -- "$RUNNER_STATE/m.sock"

    # A surface that could not be read is unverified, never clean, and the closing line says so.
    # The listing failing after a good first sample is the case an empty listing used to hide.
    check_of() { printf '%s\n' "${CHECKS[@]}" | awk -F '\t' -v name="$1" '$1 == name { print $2 }'; }
    nft_tables() { printf 'table ip filter\n'; }
    netns_names() { printf 'held\n'; }
    probe before
    nft_tables() { return 1; }
    netns_names() { return 1; }
    stage_cleanup_proof || { printf 'an unread surface was called leaked: %s\n' "$DETAIL" >&2; exit 1; }
    [[ "$(check_of netns)" == unverified && "$(check_of nftables)" == unverified ]] || {
        printf 'a listing that failed was not unverified: %s\n' "$DETAIL" >&2
        exit 1
    }
    LOG_DIR="$WORK/logs" FIRST_FAILURE=""
    mkdir -p "$LOG_DIR"
    # Unmade checks are not a pass: the run exits 3, apart from the checks the caller accepted.
    summary_of() {
        local status=0
        ACCEPT_UNVERIFIED="$1" summarize >"$FIXTURE_WORK/summary" || status=$?
        printf '%s\n' "$status"
    }
    [[ "$(summary_of '')" == 3 && "$(summary_of netns)" == 3 ]] || {
        printf 'a run with unmade cleanup checks was a pass: %s\n' "$(cat "$FIXTURE_WORK/summary")" >&2
        exit 1
    }
    grep -qx 'NOT VERIFIED: nftables. Run where it can be read, or pass --accept-unverified.' \
        "$FIXTURE_WORK/summary" || {
        printf 'the summary does not name the unmade check: %s\n' "$(cat "$FIXTURE_WORK/summary")" >&2
        exit 1
    }
    [[ "$(grep -c "$(printf '\tunverified\t')" "$WORK/cleanup-checks.tsv")" == 2 ]] || {
        printf 'the written checks do not name the unmade ones\n' >&2
        exit 1
    }
    grep -q '"first_failure":null,"cleanup_unverified":\["netns","nftables"\],' "$WORK/results.json" || {
        printf 'the results do not name the unmade checks: %s\n' "$(cat "$WORK/results.json")" >&2
        exit 1
    }
    [[ "$(summary_of nftables,netns)" == 0 ]] || {
        printf 'accepted unmade checks were not accepted\n' >&2
        exit 1
    }
    closing="$(tail -1 "$FIXTURE_WORK/summary")"
    [[ "$closing" == *'nothing is claimed about: netns, nftables.' ]] || {
        printf 'the summary claimed more than was verified: %s\n' "$closing" >&2
        exit 1
    }
    FIRST_FAILURE=large_command
    [[ "$(summary_of '')" == 1 ]] || { printf 'a failed stage did not exit 1\n' >&2; exit 1; }
    FIRST_FAILURE=""
    status=0
    (parse_args --accept-unverified state_root) 2>/dev/null || status=$?
    [[ "$status" -eq 2 ]] || { printf 'an unknown check to accept exited %s\n' "$status" >&2; exit 1; }
    # An option whose value is missing is a usage error. It once shifted nothing and read itself
    # again without end, so each gets ten seconds and no more.
    for option in --accept-unverified --image --work --fs-tools --expect; do
        status=0
        # shellcheck disable=SC2016 # the inner shell expands these
        timeout 10 bash -c 'source "$1"; shift; parse_args "$@"' _ \
            "$TEST_REPO_ROOT/scripts/end-to-end-check.sh" --purge "$option" 2>/dev/null || status=$?
        [[ "$status" -eq 2 ]] || {
            printf '%s with no value exited %s\n' "$option" "$status" >&2
            exit 1
        }
    done
    # Read the other way round, a first sample that failed must not turn every entry into a leak.
    probe before
    nft_tables() { printf 'table ip filter\n'; }
    netns_names() { printf 'held\n'; }
    stage_cleanup_proof || { printf 'an unread first sample was a leak: %s\n' "$DETAIL" >&2; exit 1; }
    [[ "$(check_of netns)" == unverified && "$(check_of nftables)" == unverified ]] || {
        printf 'a first sample that failed was compared: %s\n' "$DETAIL" >&2
        exit 1
    }
    probe before

    # What only words a verdict must not decide it: a leak stays a leak when python3 fails. And a
    # pair of samples that could not be compared is unverified, never clean.
    nft_tables() { printf 'table inet leaked\ntable ip filter\n'; }
    python3() { return 1; }
    status=0
    stage_cleanup_proof || status=$?
    unset -f python3
    [[ "$status" -ne 0 && "$(check_of nftables)" == leaked ]] || {
        printf 'a leak that could not be worded was not a leak: %s\n' "$DETAIL" >&2
        exit 1
    }
    comm() { return 1; }
    stage_cleanup_proof || { printf 'samples not compared were a leak: %s\n' "$DETAIL" >&2; exit 1; }
    unset -f comm
    for name in processes netns nftables; do
        [[ "$(check_of "$name")" == unverified ]] || {
            printf 'samples that could not be compared were not unverified: %s\n' "$DETAIL" >&2
            exit 1
        }
    done
    nft_tables() { printf 'table ip filter\n'; }

    # A process that hides its environment and started during the runs may be a machine host. The
    # tree stands in for /proc, since the user running this may be able to read every process.
    PROC_ROOT="$FIXTURE_WORK/proc"
    mkdir -p "$PROC_ROOT/7" "$PROC_ROOT/8" "$PROC_ROOT/9" "$PROC_ROOT/10" "$PROC_ROOT/self"
    : >"$PROC_ROOT/self/mounts"
    printf '7 (old (one) S 1 7 7 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 111 0 0\n' >"$PROC_ROOT/7/stat"
    printf '8 (kworker/0:1) I 2 0 0 0 -1 69238880 0 0 0 0 0 0 0 0 20 0 1 0 999 0 0\n' >"$PROC_ROOT/8/stat"
    printf '9 (gone) Z 1 9 9 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 999 0 0\n' >"$PROC_ROOT/9/stat"
    printf 'PATH=/bin\0' >"$PROC_ROOT/10/environ"
    printf '10 (open) S 1 10 10 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 999 0 0\n' >"$PROC_ROOT/10/stat"
    probe before
    stage_cleanup_proof || { printf 'a clean run was called leaked: %s\n' "$DETAIL" >&2; exit 1; }
    [[ "$(check_of processes)" == clean ]] || {
        printf 'processes that were there before, or cannot be a machine, were counted: %s\n' "$DETAIL" >&2
        exit 1
    }
    mkdir -p "$PROC_ROOT/11"
    printf '11 (machine-host) S 1 11 11 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 999 0 0\n' >"$PROC_ROOT/11/stat"
    stage_cleanup_proof || { printf 'a hidden process was called leaked: %s\n' "$DETAIL" >&2; exit 1; }
    [[ "$(check_of processes)" == unverified ]] || {
        printf 'a process hiding its environment was called clean: %s\n' "$DETAIL" >&2
        exit 1
    }

    # What stands between this user and a process is said, and none of it reads as clean.
    reason_of() { printf '%s\n' "${CHECKS[@]}" | awk -F '\t' '$1 == "processes" { print $3 }'; }
    expect_blind() {
        probe before
        stage_cleanup_proof || { printf '%s was called leaked: %s\n' "$1" "$DETAIL" >&2; exit 1; }
        [[ "$(check_of processes)" == unverified && "$(reason_of)" == *"$2"* ]] || {
            printf '%s was not unverified: %s %s\n' "$1" "$(check_of processes)" "$(reason_of)" >&2
            exit 1
        }
    }
    # Under hidepid=1 another user's process keeps its directory and shows nothing inside it. It
    # is in both samples here, since with no start time it cannot be told from an older one.
    rm -rf -- "$PROC_ROOT/11"
    mkdir -p "$PROC_ROOT/12"
    expect_blind 'a process with no readable stat' '1 live processes could not be inspected'
    rm -rf -- "$PROC_ROOT/12"
    # Under hidepid=2 the directory is not listed at all, so only the mount options can tell.
    rm -- "$PROC_ROOT/self/mounts"
    expect_blind 'a /proc whose mount options are not known' 'mount options'
    printf 'proc %s proc rw,nosuid,hidepid=0 0 0\nproc %s proc rw,nosuid,hidepid=invisible 0 0\n' \
        "$PROC_ROOT" "$PROC_ROOT" >"$PROC_ROOT/self/mounts"
    caller_uid() { printf '1000\n'; }
    expect_blind 'a /proc that hides other users' 'hidepid=invisible'
    caller_uid() { printf '0\n'; }
    probe before
    stage_cleanup_proof || { printf 'root on a hidepid host was leaked: %s\n' "$DETAIL" >&2; exit 1; }
    [[ "$(check_of processes)" == clean ]] || {
        printf 'root, who sees every process, was not clean: %s\n' "$(reason_of)" >&2
        exit 1
    }
    PROC_ROOT="$FIXTURE_WORK/no-proc"
    expect_blind 'a process tree that is not there' 'no process could be listed'
fi

printf 'end to end check contract passed\n'
