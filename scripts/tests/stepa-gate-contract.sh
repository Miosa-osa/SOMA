#!/usr/bin/env bash
#
# Proves the Step A gate sequence refuses before it touches a host it must not, and files a report
# for a red gate. Nothing here reaches a network: ssh is a stub that records that it was called.

set -euo pipefail

TEST_REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
readonly TEST_REPO_ROOT

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf -- "$WORK"' EXIT

fail() { printf '%s\n' "$1" >&2; exit 1; }

mkdir -p "$WORK/bin"
printf '#!/bin/sh\necho called >>"%s/ssh.log"\nexit 1\n' "$WORK" >"$WORK/bin/ssh"
chmod +x "$WORK/bin/ssh"

expect_refusal() {
    local reason="$1" said status=0
    shift
    said="$(env -u SOMA_JUMP -u SOMA_GATE_HOST -u SOMA_BUILD_HOST -u SOMA_PROTECTED_HOSTS \
        PATH="$WORK/bin:$PATH" "$@" \
        "$TEST_REPO_ROOT/scripts/stepa-gate.sh" --report-dir "$WORK" 2>&1)" || status=$?
    [[ "$status" -eq 2 && "$said" == *"$reason"* ]] ||
        fail "expected a refusal naming '$reason', got status $status: $said"
    [[ ! -e "$WORK/ssh.log" ]] || fail "a host was contacted before the refusal of: $reason"
}

expect_refusal SOMA_GATE_HOST SOMA_JUMP=jump
expect_refusal SOMA_BUILD_HOST SOMA_JUMP=jump SOMA_GATE_HOST=gate
expect_refusal SOMA_PROTECTED_HOSTS SOMA_JUMP=jump SOMA_GATE_HOST=gate SOMA_BUILD_HOST=build
expect_refusal 'the gate host gate.example is a protected' \
    SOMA_JUMP=jump SOMA_GATE_HOST=gate.example SOMA_BUILD_HOST=build SOMA_PROTECTED_HOSTS='other gate'
expect_refusal 'the build host build.example is a protected' \
    SOMA_JUMP=jump SOMA_GATE_HOST=gate SOMA_BUILD_HOST=build.example SOMA_PROTECTED_HOSTS='other build'

# The recapture boots the vCPUs the create and the adapter's restart ask for. The stub answers each
# host command up to the placing of the API helper, where the sequence stops.
cat >"$WORK/bin/ssh" <<'STUB'
#!/usr/bin/env bash
said="${*//\\/}"
printf '%s\n' "$said" >>"$STUB_LOG"
case "$said" in
    *'-X POST'*/v1/sandboxes*) cat >"$STUB_LOG.create"; printf '{}\n201\n' ;;
    *'-X POST'*) cat >/dev/null; printf '{}\n200\n' ;;
    *create-stdin*) cat >"$STUB_LOG.start" ;;
    *SOMA_GENERATION_STORE*) echo /store ;;
    *SOMA_HOSTD_VOLUME_KEY_FILE*) echo /key ;;
    */generation.id*) printf 'sha256:%064d\n' 0 ;;
    *'cat /store/'*/reference*) echo stub:1 ;;
    *'rand -hex 32'*) printf '%064d\n' 0 ;;
    *'rand -hex 16'* | *uuidgen*) printf '%032d\n' 0 ;;
    *'cat >'*stepa-api.sh*) exit 1 ;;
esac
STUB
export STUB_LOG="$WORK/sequence"
mkdir "$WORK/reports"
said="$(PATH="$WORK/bin:$PATH" SOMA_JUMP=jump SOMA_GATE_HOST=gate SOMA_BUILD_HOST=build \
    SOMA_PROTECTED_HOSTS=other "$TEST_REPO_ROOT/scripts/stepa-gate.sh" --reference stub:1 \
    --report-dir "$WORK/reports" 2>&1)" && fail 'the stubbed sequence did not stop at the API helper'
[[ "$said" == *'could not place the API helper'* ]] || fail "the sequence stopped early: $said"
PATH="$WORK/bin:$PATH" bash "$WORK"/reports/*.adapter.sh start 1
vcpus="$(sed -n 's/.*SOMA_PREPARE_VCPUS=\([0-9]*\) .*prepare-generation.sh.*/\1/p' "$STUB_LOG")"
[[ -n "$vcpus" ]] || fail 'the recapture does not say how many vCPUs to boot'
python3 - "$vcpus" "$STUB_LOG.create" "$STUB_LOG.start" <<'PY' || fail 'the shapes differ'
import json, sys
created = json.load(open(sys.argv[2]))["shape"]
assert created == json.load(open(sys.argv[3])), "the restart asks for another shape"
assert created["vcpu_count"] == int(sys.argv[1]), "the recapture boots other vCPUs"
PY

# A red gate still leaves its report, and its status still reaches the caller.
# shellcheck disable=SC2034 # read by gate_and_report
EVIDENCE="$WORK/run" STAMP=now HOST=gate RUNTIME_DIGEST=d REFERENCE=r GENERATION=g VOLUME=v \
    INSTANCE=i TENANT=t
# shellcheck source=scripts/stepa-gate/report.sh
source "$TEST_REPO_ROOT/scripts/stepa-gate/report.sh"
status=0
gate_and_report bash -c 'echo gate 1 lost the file; exit 7' >/dev/null || status=$?
[[ "$status" -eq 7 ]] || fail "a gate that exited 7 was returned as $status"
grep -q 'verdict: fail, exit 7' "$WORK/run.md" || fail 'the report does not say the gate failed'
grep -q 'lost the file' "$WORK/run.md" || fail 'the report does not carry the harness output'

printf 'step A gate contract passed\n'
