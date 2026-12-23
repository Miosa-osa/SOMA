#!/usr/bin/env bash
#
# Runs on the gate host: the four sandbox calls the gate harness needs, against the local API.
# stepa-gate.sh installs it there.

set -euo pipefail
URL="${SOMA_GATE_URL:-127.0.0.1:18787}"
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
o = r.get("stdout") or {}
sys.stdout.write(base64.b64decode(o.get("data","")).decode("utf-8","replace") if o.get("encoding") == "base64" else (o.get("data") or ""))
'
}
case "$1" in
    write-stdin) payload="$(cat)"; command_ "$2" "printf '%s' $(printf '%q' "${payload}") > $(printf '%q' "$3")" >/dev/null ;;
    exec-stdin) script="$(cat)"; command_ "$2" "${script}" ;;
    delete) curl -sS -m 300 -H "x-soma-tenant: ${TENANT}" -X DELETE "http://${URL}/v1/sandboxes/$2" >/dev/null ;;
    create-stdin) shape="$(cat)"; curl -sS -m 300 -H "x-soma-tenant: ${TENANT}" -H 'content-type: application/json' -X POST "http://${URL}/v1/sandboxes" \
                -d "{\"image\":\"$3\",\"instance_id\":\"$2\",\"operation_id\":\"$(openssl rand -hex 32)\",\"volume_id\":\"$4\",\"shape\":${shape}}" >/dev/null ;;
    *) printf 'unknown helper call %s\n' "$1" >&2; exit 2 ;;
esac
