#!/usr/bin/env bash
#
# Proves the persistence gate decides pass from fail correctly, without a host.
#
# The gate's value is that it never reports green for a sandbox whose data did not come back, so
# the judgement it applies is worth holding still. This drives it with a fake adapter that can be
# told to lose the file or to leave a process running, and asserts that each defect turns the gate
# red for the right reason rather than being swallowed.

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT
readonly GATE="$TEST_REPO_ROOT/scripts/persistence-gate.sh"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf -- "$WORK"' EXIT

cat >"$WORK/adapter" <<'ADAPTER'
#!/usr/bin/env bash
set -euo pipefail
state="${FAKE_STATE:?}"
action="$1"
case "$action" in
    # A fake whose disk takes one write and then drops the rest, reporting each as done.
    write) [[ "${FAKE_FROZEN:-0}" == 1 && -e "$state/file" ]] || printf '%s' "$4" >"$state/file" ;;
    read)
        [[ "${FAKE_UNREADABLE:-0}" != 1 ]] || { printf 'the fake cannot read\n' >&2; exit 2; }
        cat "$state/file" 2>/dev/null || true
        ;;
    exec)
        [[ "${FAKE_BLIND:-0}" != 1 || ! -e "$state/stopped" || "$3" != *pgrep* ]] || exit 2
        # The background process runs from the command that starts it until the stop, unless
        # the fake is told that it never started or that the stop left it running.
        if [[ "$3" == *pgrep* ]]; then
            if [[ -e "$state/running" ]]; then printf '4242\n'; fi
        elif [[ "$3" == *"sleep 600"* ]]; then
            [[ "${FAKE_STILLBORN:-0}" == 1 ]] || : >"$state/running"
        else
            printf 'alive\n'
        fi
        ;;
    stop)
        : >"$state/stopped"
        [[ "${FAKE_SURVIVOR:-0}" == 1 ]] || rm -f -- "$state/running"
        ;;
    start) : ;;
    reboot|api-restart) [[ "${FAKE_UNDISTURBED:-0}" == 1 ]] || printf 'x' >>"$state/$action" ;;
    boot-id) printf 'boot-'; cat "$state/reboot" 2>/dev/null || true ;;
    api-id) printf 'api-'; cat "$state/api-restart" 2>/dev/null || true ;;
    # A fake told so restarts into a binary installed since the gates began.
    runtime-digest)
        if [[ "${FAKE_REPLACED:-0}" == 1 && -e "$state/api-restart" ]]; then printf 'cafe\n'; else printf 'deadbeef\n'; fi
        ;;
    *) exit 2 ;;
esac
ADAPTER
chmod +x "$WORK/adapter"

run_gate() {
    local expect="$1" gate="$2" state="$3" survive="$4"
    shift 4
    local status=0
    FAKE_STATE="$state" FAKE_SURVIVOR="$survive" "$GATE" "$@" >"$WORK/out.txt" 2>&1 || status=$?
    if [[ "$expect" == pass && "$status" -ne 0 ]]; then
        printf 'gate %s should have passed but exited %s:\n' "$gate" "$status" >&2
        cat "$WORK/out.txt" >&2
        exit 1
    fi
    if [[ "$expect" != pass && "$status" -eq 0 ]]; then
        printf 'gate %s should have failed but passed\n' "$gate" >&2
        exit 1
    fi
}

mkdir -p "$WORK/good" "$WORK/survivor" "$WORK/stillborn" "$WORK/lost" "$WORK/unreadable" "$WORK/blind"

# A green gate 1: the file comes back and no process survived.
run_gate pass 1 "$WORK/good" 0 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 1 --evidence "$WORK/good"
[[ -s "$WORK/good/persistence-gate-1.txt" ]] || {
    printf 'the gate wrote no evidence file\n' >&2
    exit 1
}
grep -q '^result=pass$' "$WORK/good/persistence-gate-1.txt" || {
    printf 'the evidence did not record a pass\n' >&2
    exit 1
}

# A surviving process turns gate 1 red.
run_gate fail 1 "$WORK/survivor" 1 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 1

# A background process that was already gone before the stop turns gate 1 red: its absence
# afterwards would say nothing about the stop.
FAKE_STILLBORN=1 run_gate fail 1 "$WORK/stillborn" 0 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 1

# A lost file turns gate 1 red even when every call succeeded: the adapter accepts every call
# and answers the read with nothing, which is what a start that did not reattach the volume looks
# like from the outside.
run_gate fail 1 "$WORK/lost" 0 --adapter /bin/true --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 1

# A read the adapter cannot make turns the gate red as a failed read, with the adapter's reason
# shown, and not as a file that changed: an adapter with no read call looked like data loss.
FAKE_UNREADABLE=1 run_gate fail 1 "$WORK/unreadable" 0 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 1
if ! grep -q 'FAIL: gate 1 the adapter could not read the file back' "$WORK/out.txt" ||
    ! grep -q 'the fake cannot read' "$WORK/out.txt" ||
    grep -q 'content changed' "$WORK/out.txt"; then
    printf 'a failed read was not reported as one:\n' >&2
    cat "$WORK/out.txt" >&2
    exit 1
fi

# A survivor check the adapter cannot make turns gate 1 red even though it names no process, and
# here one did survive.
FAKE_BLIND=1 run_gate fail 1 "$WORK/blind" 1 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 1
grep -q 'could not look for a surviving process' "$WORK/out.txt" || {
    printf 'a failed survivor check was not reported:\n' >&2
    cat "$WORK/out.txt" >&2
    exit 1
}

# A green gate 3: exec answers and the file is present after the api restart.
run_gate pass 3 "$WORK/good" 0 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 3

# Every gate in one run, as the Step A sequence asks for them.
mkdir "$WORK/all" "$WORK/frozen" "$WORK/undisturbed"
run_gate pass 0 "$WORK/all" 0 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 0

# A write that did not happen is not hidden by the file an earlier gate left.
FAKE_FROZEN=1 run_gate fail 0 "$WORK/frozen" 0 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 0
if grep -q 'FAIL: gate 1' "$WORK/out.txt" || ! grep -q 'FAIL: gate 2 .*recover the volume' "$WORK/out.txt"; then
    printf 'a dropped write was not caught by the gate that made it:\n' >&2
    cat "$WORK/out.txt" >&2
    exit 1
fi

# An adapter that reports a reboot or a restart that did not happen turns its gate red.
for gate in 2 3; do
    FAKE_UNDISTURBED=1 run_gate fail "$gate" "$WORK/undisturbed" 0 --adapter "$WORK/adapter" \
        --sandbox sb-1 --runtime-digest deadbeef --host host-11 --gate "$gate"
    grep -q "FAIL: gate $gate the .* did not happen" "$WORK/out.txt" || {
        printf 'gate %s is red for another reason:\n' "$gate" >&2
        cat "$WORK/out.txt" >&2
        exit 1
    }
done

# A restart into another binary turns the run red, and its evidence says which one served last.
mkdir "$WORK/replaced"
FAKE_REPLACED=1 run_gate fail 0 "$WORK/replaced" 0 --adapter "$WORK/adapter" --sandbox sb-1 \
    --runtime-digest deadbeef --host host-11 --gate 0 --evidence "$WORK/replaced"
if ! grep -q '^result=fail$' "$WORK/replaced/persistence-gate-0.txt" ||
    ! grep -q '^first_failure=soma-api runs from binary cafe after the gates' \
        "$WORK/replaced/persistence-gate-0.txt"; then
    printf 'a binary replaced during the gates was not recorded as the failure:\n' >&2
    cat "$WORK/out.txt" >&2
    exit 1
fi

# A missing adapter is a usage error, not a red gate.
status=0
"$GATE" --adapter "$WORK/nope" --sandbox sb-1 --runtime-digest deadbeef --host host-11 --gate 1 \
    >/dev/null 2>&1 || status=$?
[[ "$status" -eq 2 ]] || {
    printf 'a missing adapter should exit 2, got %s\n' "$status" >&2
    exit 1
}

# An unknown gate is a usage error.
status=0
"$GATE" --adapter "$WORK/adapter" --sandbox sb-1 --runtime-digest deadbeef --host host-11 --gate 9 \
    >/dev/null 2>&1 || status=$?
[[ "$status" -eq 2 ]] || {
    printf 'an unknown gate should exit 2, got %s\n' "$status" >&2
    exit 1
}

printf 'persistence-gate contract: all cases passed\n'
