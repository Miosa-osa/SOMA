#!/usr/bin/env bash
#
# Runs on the gate host: the sandbox calls the gate harness needs, against the local API.
# stepa-gate.sh installs it there, and the adapter it generates names every arm below; the two are
# held together by scripts/tests/stepa-gate-contract.sh, which drives each adapter call through
# this file.
# A call the API did not answer with success exits non-zero with the answer on stderr, and so does
# a command that did not run to its end in the guest and exit zero there.

set -euo pipefail
# No default of its own: the adapter passes the address the sequence attached and created on.
URL="${SOMA_GATE_URL:?the caller names the API}"
TENANT="${SOMA_GATE_TENANT:-step-a-cert}"
command_() {
    local instance="$1" script="$2" body answer
    body="$(printf '{"executable":"/bin/sh","arguments":["-c",%s],"operation_id":"%s"}' \
        "$(printf '%s' "${script}" | python3 -c 'import json,sys; sys.stdout.write(json.dumps(sys.stdin.read()))')" \
        "$(openssl rand -hex 16)")"
    answer="$(curl -sS -m 300 -w '\n%{http_code}' -H "x-soma-tenant: ${TENANT}" -H 'content-type: application/json' \
        -X POST "http://${URL}/v1/sandboxes/${instance}/commands" -d "${body}")"
    [[ "$(printf '%s' "${answer}" | tail -1)" == "200" ]] || { printf '%s' "${answer}" | sed '$d' >&2; return 1; }
    printf '%s' "${answer}" | sed '$d' | python3 -c '
import base64, json, sys
d = json.load(sys.stdin); r = d.get("result") if isinstance(d, dict) else None; r = r if isinstance(r, dict) else {}
def text(name):
    o = r.get(name) or {}
    return base64.b64decode(o.get("data","")).decode("utf-8","replace") if o.get("encoding") == "base64" else (o.get("data") or "")
# Only an exit has a code; a signal, a timeout or no result at all has none.
e = r.get("execution"); x = e.get("exited") if isinstance(e, dict) else None
if not isinstance(x, dict) or x.get("code") != 0:
    sys.exit("the guest command did not exit zero: %s %s" % (json.dumps(e), text("stderr")))
sys.stdout.write(text("stdout"))
'
}
# One call whose answer body the harness does not read.
plain() {
    local answer
    answer="$(curl -sS -m 300 -w '\n%{http_code}' -H "x-soma-tenant: ${TENANT}" "$@")"
    [[ "$(printf '%s' "${answer}" | tail -1)" == 2?? ]] || { printf '%s' "${answer}" | sed '$d' >&2; return 1; }
}
case "$1" in
    write-stdin) payload="$(cat)"; command_ "$2" "printf '%s' $(printf '%q' "${payload}") > $(printf '%q' "$3")" >/dev/null ;;
    read) command_ "$2" "cat $(printf '%q' "$3")" ;;
    exec-stdin) script="$(cat)"; command_ "$2" "${script}" ;;
    delete) plain -X DELETE "http://${URL}/v1/sandboxes/$2" ;;
    create-stdin) shape="$(cat)"; plain -H 'content-type: application/json' -X POST "http://${URL}/v1/sandboxes" \
                -d "{\"image\":\"$3\",\"instance_id\":\"$2\",\"operation_id\":\"$(openssl rand -hex 16)\",\"volume_id\":\"$4\",\"shape\":${shape}}" ;;
    *) printf 'unknown helper call %s\n' "$1" >&2; exit 2 ;;
esac
