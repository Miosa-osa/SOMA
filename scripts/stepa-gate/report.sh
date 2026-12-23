#!/usr/bin/env bash
#
# Runs the gate harness and files the Step A report, whatever the harness decided.
#
# Sourced by stepa-gate.sh, which owns the globals this reads: EVIDENCE, STAMP, HOST,
# RUNTIME_DIGEST, REFERENCE, GENERATION, VOLUME, INSTANCE, and TENANT.

# Runs the harness given as arguments. A red gate is the outcome a report matters most for, so its
# status is held until the report is on disk and then returned.
gate_and_report() {
    local status=0 verdict=pass name="${EVIDENCE##*/}"
    "$@" 2>&1 | tee "${EVIDENCE}.log" || status="${PIPESTATUS[0]}"
    [[ "${status}" == 0 ]] || verdict="fail, exit ${status}"
    {
        printf '# Step A gates, %s\n\n' "${STAMP}"
        printf -- '- verdict: %s\n- host: %s\n- runtime digest: %s\n- Generation reference: %s\n- Generation id: %s\n- volume: %s\n- instance: %s\n- tenant: %s\n\n' \
            "${verdict}" "${HOST}" "${RUNTIME_DIGEST}" \
            "${REFERENCE}" "${GENERATION}" "${VOLUME}" "${INSTANCE}" "${TENANT}"
        # shellcheck disable=SC2016 # the backquotes are Markdown
        printf 'Raw output: `%s.log`, `.attach.json`, `.create.json`; the adapter is beside them as\n`%s.adapter.sh`.\n\n' "${name}" "${name}"
        printf '## The harness output\n\n```\n'
        tail -14 "${EVIDENCE}.log"
        printf '```\n'
    } >"${EVIDENCE}.md"
    return "${status}"
}
