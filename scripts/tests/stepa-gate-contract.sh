#!/usr/bin/env bash
#
# Proves the Step A gate sequence refuses before it touches a host it must not, that every call of
# the adapter it generates is answered by the API helper it places on the host, and that it files a
# report for a red gate. Nothing here reaches a network: ssh, curl and openssl are stubs.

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

# What the API asks of the identities in a request: `soma::OperationId` and `soma::InstanceId` are
# 32 lowercase hex digits that are not all zero, and the fingerprint of an attach is 64.
cat >"$WORK/bin/ids-accepted" <<'STUB'
#!/usr/bin/env python3
import json, re, sys

body = json.load(sys.stdin)
for field in ("operation_id", "instance_id", "volume_id", "request_fingerprint"):
    length = 64 if field == "request_fingerprint" else 32
    value = body.get(field, "1" * length)
    if not re.fullmatch("[0-9a-f]{%d}" % length, value) or not value.strip("0"):
        sys.exit(f"{field} is not {length} lowercase hex digits: {value}")
STUB
chmod +x "$WORK/bin/ids-accepted"

# The recapture boots the vCPUs the create and the adapter's restart ask for. The stub answers each
# host command up to the placing of the API helper, where the sequence stops. It answers a probe it
# does not know with success, which is what the preflight wants of a healthy host; the adapter's
# calls are driven further down against a stub that refuses what it does not know.
cat >"$WORK/bin/ssh" <<'STUB'
#!/usr/bin/env bash
said="${*//\\/}"
printf '%s\n' "$said" >>"$STUB_LOG"
case "$said" in
    # The host's own shell runs this one, against a service that is a process of this test.
    *sha256sum*MainPID*)
        eval "words=(${2#sudo -n })"
        exec bash -c "${words[-1]}"
        ;;
    *'-X POST'*)
        # The create is the last request of the sequence, so its body is the one kept.
        cat >"$STUB_LOG.create"
        ids-accepted <"$STUB_LOG.create" 2>&1 && printf '{}\n200\n' || printf '\n400\n'
        ;;
    *SOMA_GENERATION_STORE*) echo /store ;;
    *SOMA_HOSTD_VOLUME_KEY_FILE*) echo /key ;;
    */generation.id*) printf 'sha256:%064d\n' 0 ;;
    *'cat /store/'*/reference*) echo "${STUB_REFERENCE-stub:1}" ;;
    # The jump host's own shell runs the carry, and the build host cannot read all of the entry.
    'jump '*'tar --sparse'*) eval "${2#sudo -n }" ;;
    *root@build*'tar --sparse'*) exit 2 ;;
    *'rand -hex 32'*) printf '%064d\n' 1 ;;
    *'rand -hex 16'* | *uuidgen*) printf '%032d\n' 1 ;;
    *'cat >'*stepa-api.sh*) cat >/dev/null; exit "${STUB_PLACED:-1}" ;;
esac
STUB
export STUB_LOG="$WORK/sequence"
mkdir "$WORK/reports" "$WORK/carry"
# The API of this host is not on the default address, and the curl stub answers on no other.
said="$(SOMA_GATE_URL=127.0.0.1:9 PATH="$WORK/bin:$PATH" SOMA_JUMP=jump SOMA_GATE_HOST=gate \
    SOMA_BUILD_HOST=build SOMA_PROTECTED_HOSTS=other "$TEST_REPO_ROOT/scripts/stepa-gate.sh" \
    --reference stub:1 --report-dir "$WORK/reports" 2>&1)" && fail 'the stubbed sequence did not stop at the API helper'
[[ "$said" == *'could not place the API helper'* ]] || fail "the sequence stopped early: $said"
vcpus="$(sed -n 's/.*SOMA_PREPARE_VCPUS=\([0-9]*\) .*prepare-generation.sh.*/\1/p' "$STUB_LOG")"
[[ -n "$vcpus" ]] || fail 'the recapture does not say how many vCPUs to boot'

# An entry the build host could not read whole is not carried as if it were.
said="$(STUB_REFERENCE='' PATH="$WORK/bin:$PATH" SOMA_JUMP=jump SOMA_GATE_HOST=gate \
    SOMA_BUILD_HOST=build SOMA_PROTECTED_HOSTS=other "$TEST_REPO_ROOT/scripts/stepa-gate.sh" \
    --reference stub:1 --skip-recapture --report-dir "$WORK/carry" 2>&1)" &&
    fail 'the sequence went on after a carry that failed'
[[ "$said" == *'could not carry'* ]] || fail "a carry that lost files was accepted: $said"

# The report names the running service binary, and a stopped service ends the sequence (Linux /proc).
if [[ -r /proc/$$/exe ]]; then
    # shellcheck disable=SC2016 # the stub expands it
    printf '#!/bin/sh\necho "$STUB_PID"\n' >"$WORK/bin/systemctl"; chmod +x "$WORK/bin/systemctl"
    sleep 60 >/dev/null 2>&1 & STUB_PID=$!
    sequence_against() {
        mkdir "$WORK/$1"
        STUB_PID="$2" STUB_PLACED=0 PATH="$WORK/bin:$PATH" SOMA_JUMP=jump SOMA_GATE_HOST=gate \
            SOMA_BUILD_HOST=build SOMA_PROTECTED_HOSTS=other "$TEST_REPO_ROOT/scripts/stepa-gate.sh" \
            --reference stub:1 --gate 1 --report-dir "$WORK/$1" 2>&1
    }
    digest="$(sha256sum <"$(command -v sleep)" | cut -d' ' -f1)"
    said="$(sequence_against running "$STUB_PID")" && fail 'gate 1 passed against a stub that keeps no file'
    grep -qx -- "- runtime digest: $digest" "$WORK"/running/*.md ||
        fail "the report does not name the binary of the running service: $said"
    kill "$STUB_PID"
    said="$(sequence_against stopped 0)" && fail 'the sequence went on with no service running'
    [[ "$said" == *'could not hash the running soma-api'* ]] || fail "no refusal of a stopped service: $said"
fi

# From here the gate host is real enough to answer: ssh runs the API helper the sequence would
# have placed there, and curl is a sandbox whose /workspace is a directory of this test. Every
# call the adapter can make goes through both files, and a host command neither stub knows is
# refused, so an adapter call with no arm in the helper fails here as it would on the host.
mkdir "$WORK/guest"
export GATE_HELPER="$TEST_REPO_ROOT/scripts/stepa-gate/host-api.sh" GUEST="$WORK/guest"
cat >"$WORK/bin/ssh" <<'STUB'
#!/usr/bin/env bash
remote="$2"
case "$remote" in
    *"'SOMA_GATE_URL="*" /srv/soma/stepa-tools/stepa-api.sh "*"'")
        inner="${remote#*\'}"
        read -r -a words <<<"${inner%\'}"
        exec env "${words[0]}" bash "$GATE_HELPER" "${words[@]:2}"
        ;;
    # A reboot: the host still answers with its old boot id, then not at all, then with a new one.
    # STUB_STUCK is a host that refuses, one that ignores it, or one that never comes back.
    *"'systemctl reboot'")
        echo reboot >>"$STUB_LOG.host"
        case "${STUB_STUCK:-}" in
            refused) echo 'Access denied' >&2; exit 1 ;;
            ignored) ;;
            gone) printf 'old\ndown\n' >"$STUB_LOG.boot" ;;
            # The connection dies with the host, as it can when the reboot works.
            *) printf 'old\ndown\nboot-%s\n' "$RANDOM$RANDOM" >"$STUB_LOG.boot"; exit 255 ;;
        esac
        ;;
    *"'cat /proc/sys/kernel/random/boot_id'")
        now="$(head -1 "$STUB_LOG.boot")"
        [[ "$(wc -l <"$STUB_LOG.boot")" -eq 1 ]] || { tail -n +2 "$STUB_LOG.boot" >"$STUB_LOG.boot.n" && mv "$STUB_LOG.boot.n" "$STUB_LOG.boot"; }
        [[ "$now" != down ]] || exit 255
        printf '%s\n' "$now"
        ;;
    *"'systemctl show soma-api.service -p InvocationID --value'") cat "$STUB_LOG.invocation" ;;
    *"'sha256sum /proc/"*MainPID*) printf '%s  exe\n' "${STUB_DIGEST:-d}" ;;
    *"'systemctl is-system-running --wait'") echo rebooted >>"$STUB_LOG.host" ;;
    *"'systemctl restart soma-api.service && systemctl is-active --wait soma-api.service'")
        echo api-restart >>"$STUB_LOG.host"
        [[ "${STUB_STUCK:-}" == ignored ]] || printf '%s\n' "$RANDOM$RANDOM" >"$STUB_LOG.invocation" ;;
    *) printf 'the stub host does not know: %s\n' "$remote" >&2; exit 97 ;;
esac
STUB
cat >"$WORK/bin/curl" <<'STUB'
#!/usr/bin/env python3
import base64, json, os, subprocess, sys

args = sys.argv[1:]
method = args[args.index("-X") + 1]
body = args[args.index("-d") + 1] if "-d" in args else ""
url = next(arg for arg in args if arg.startswith("http://"))
route = url.split("http://127.0.0.1:9/v1/", 1)[1]
status = os.environ.get("STUB_HTTP", "200")
with open(os.environ["STUB_LOG"] + ".api", "a") as log:
    log.write(f"{method} {route}\n")
if status == "200" and body:
    accepted = subprocess.run(["ids-accepted"], input=body.encode(), check=False)
    status = "200" if accepted.returncode == 0 else "400"
if status != "200":
    sys.stdout.write('{"error":"refused"}')
elif method == "POST" and route.endswith("/commands"):
    script = json.loads(body)["arguments"][1].replace("/workspace/", os.environ["GUEST"] + "/")
    ran = subprocess.run(["/bin/sh", "-c", script], capture_output=True, check=False)
    data = base64.b64encode(ran.stdout).decode()
    ended = json.loads(os.environ.get("STUB_ENDED", "null")) or {"exited": {"code": ran.returncode}}
    result = {"execution": ended, "stdout": {"encoding": "base64", "data": data}}
    sys.stdout.write(json.dumps({"result": result}))
elif method == "POST" and route == "sandboxes":
    with open(os.environ["STUB_LOG"] + ".start", "w") as start:
        start.write(body)
    sys.stdout.write("{}")
elif method == "DELETE":
    sys.stdout.write("{}")
else:
    sys.exit(f"the stub API does not know: {method} {route}")
sys.stdout.write("\n" + status)
STUB
echo old >"$STUB_LOG.boot"
echo first >"$STUB_LOG.invocation"
# `openssl rand -hex N` prints N bytes, which is twice as many digits.
# shellcheck disable=SC2016 # the stub expands it
printf '#!/bin/sh\nprintf "%%0$((2 * $3))d\\n" 1\n' >"$WORK/bin/openssl"
# The adapter waits between two looks at a host that is rebooting.
printf '#!/bin/sh\nexit 0\n' >"$WORK/bin/sleep"
chmod +x "$WORK/bin/curl" "$WORK/bin/openssl" "$WORK/bin/sleep"
ADAPTER_FILE="$(echo "$WORK"/reports/*.adapter.sh)"
SANDBOX="$(printf '%032d' 2)"
adapter() { PATH="$WORK/bin:$PATH" "$ADAPTER_FILE" "$@"; }

adapter write "$SANDBOX" /workspace/note "it's \$HOME; two  spaces" || fail 'the adapter could not write'
[[ "$(cat "$GUEST/note")" == "it's \$HOME; two  spaces" ]] || fail 'the write changed the content'
[[ "$(adapter read "$SANDBOX" /workspace/note)" == "it's \$HOME; two  spaces" ]] ||
    fail 'the adapter did not read back what it wrote'
[[ "$(adapter exec "$SANDBOX" 'echo alive')" == alive ]] || fail 'the adapter did not run a command'
adapter stop "$SANDBOX" || fail 'the adapter could not stop'
adapter start "$SANDBOX" || fail 'the adapter could not start'
adapter reboot gate || fail 'the adapter could not reboot'
adapter api-restart gate || fail 'the adapter could not restart the API'
diff <(printf 'reboot\nrebooted\napi-restart\n') "$STUB_LOG.host" ||
    fail 'the host was not asked to reboot and to restart the API, once each and in that order'
diff <(printf 'POST sandboxes/%s/commands\n' "$SANDBOX" "$SANDBOX" "$SANDBOX"
    printf 'DELETE sandboxes/%s\nPOST sandboxes\n' "$SANDBOX") \
    "$STUB_LOG.api" || fail 'the adapter made other API calls than the five asked of it'
status=0
adapter erase "$SANDBOX" 2>/dev/null || status=$?
[[ "$status" -eq 2 ]] || fail "a call the adapter does not know exited $status"
# An answer that is not a success fails the call, whichever call it is.
for call in "write $SANDBOX /workspace/note x" "read $SANDBOX /workspace/note" "exec $SANDBOX true" \
    "stop $SANDBOX" "start $SANDBOX"; do
    # shellcheck disable=SC2086 # the words of one call
    if STUB_HTTP=500 adapter $call >/dev/null 2>&1; then fail "a refused '$call' was reported as done"; fi
done

# The API answers 200 for a command that failed in the guest, and the call fails all the same:
# whether it exited with a status or never came to an exit.
for call in "write $SANDBOX /workspace/absent/note x" "read $SANDBOX /workspace/absent" "exec $SANDBOX false"; do
    # shellcheck disable=SC2086 # the words of one call
    if adapter $call >/dev/null 2>&1; then fail "'$call' failed in the guest and was reported as done"; fi
done
for ended in '"timed_out"' '{"signaled":{"signal":9}}'; do
    if STUB_ENDED="$ended" adapter exec "$SANDBOX" true >/dev/null 2>&1; then
        fail "a command that ended as $ended was reported as done"
    fi
done
# A reboot the host refused, ignored or never came back from is not a reboot.
for stuck in refused ignored gone; do
    if STUB_STUCK="$stuck" adapter reboot gate >/dev/null 2>&1; then fail "a reboot that was $stuck passed"; fi
    echo old >"$STUB_LOG.boot"
done

python3 - "$vcpus" "$STUB_LOG.create" "$STUB_LOG.start" "$SANDBOX" <<'PY' || fail 'the shapes differ'
import json, sys
created = json.load(open(sys.argv[2]))
restarted = json.load(open(sys.argv[3]))
assert created["shape"] == restarted["shape"], "the restart asks for another shape"
assert created["shape"]["vcpu_count"] == int(sys.argv[1]), "the recapture boots other vCPUs"
for field in ("image", "volume_id"):
    assert created[field] == restarted[field], f"the restart names another {field}"
assert restarted["instance_id"] == sys.argv[4]
PY

# The harness itself, through the generated adapter and the helper: the two gates that need no
# process table pass when the file comes back, which no gate could while the helper had no read.
for gate in 2 3; do
    PATH="$WORK/bin:$PATH" "$TEST_REPO_ROOT/scripts/persistence-gate.sh" --adapter "$ADAPTER_FILE" \
        --sandbox "$SANDBOX" --runtime-digest d --host gate --gate "$gate" >"$WORK/gate.out" 2>&1 ||
        fail "gate $gate is red through the generated adapter: $(cat "$WORK/gate.out")"
    # The same gate on a host where the reboot and the restart do nothing.
    if STUB_STUCK=ignored PATH="$WORK/bin:$PATH" "$TEST_REPO_ROOT/scripts/persistence-gate.sh" \
        --adapter "$ADAPTER_FILE" --sandbox "$SANDBOX" --runtime-digest d --host gate --gate "$gate" \
        >"$WORK/gate.out" 2>&1; then
        fail "gate $gate passed on a host that was not disrupted"
    fi
    # The same gate on a host that came back with another binary.
    echo old >"$STUB_LOG.boot"
    if STUB_DIGEST=e PATH="$WORK/bin:$PATH" "$TEST_REPO_ROOT/scripts/persistence-gate.sh" \
        --adapter "$ADAPTER_FILE" --sandbox "$SANDBOX" --runtime-digest d --host gate --gate "$gate" \
        >"$WORK/gate.out" 2>&1; then
        fail "gate $gate passed for a binary that no longer serves"
    fi
    [[ "$(grep -c '^FAIL:' "$WORK/gate.out")" == 1 && "$(<"$WORK/gate.out")" == *'runs from binary e after'* ]] ||
        fail "gate $gate is red for another reason than its binary: $(cat "$WORK/gate.out")"
done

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
