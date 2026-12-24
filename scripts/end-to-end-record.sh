#!/usr/bin/env bash
#
# The record end-to-end-check.sh and live-memory-resize.sh keep: how a stage is timed and
# classified, and how the run is reported once every stage has been attempted.
#
# It is separated from the stages themselves because the two answer different questions. The
# stages decide what the host did; this decides what is written down about it, and that record is
# what a reader trusts weeks later when the host is gone. Keeping it apart means a change to the
# results schema cannot quietly change what a stage checks, and the reverse.
#
# Sourced by both, which own the stage functions and the globals used here: the arrays NAMES,
# STATUSES, DETAILS and DURATIONS, plus DETAIL, FIRST_FAILURE, LOG_DIR, WORK and IMAGE.

# The cleanup verdicts, one `CHECK<tab>OUTCOME<tab>DETAIL` each. Only end-to-end-check.sh makes
# any. They are only copied to a file, so that a disk that is full cannot decide a verdict.
declare -a CHECKS=()

# The checks a host may be unable to show the caller, and the ones the caller accepts unmade.
readonly ACCEPTABLE_CHECKS='processes|netns|nftables'
ACCEPT_UNVERIFIED=""

# A detail string goes into a JSON field on one line, so control characters are dropped, tabs and
# newlines become spaces, and the text is cut to a bound before it is escaped: a cut made after
# could leave half an escape, or half a character, and with it a record no JSON parser reads.
bound() {
    python3 -c '
import json, re, sys
text = sys.stdin.buffer.read().decode("utf-8", "replace")
text = re.sub(r"[\x00-\x1f]", "", re.sub(r"[\n\t]", " ", text))[:200]
if text:
    sys.stdout.buffer.write((json.dumps(text, ensure_ascii=False)[1:-1] + "\n").encode())
'
}

record() {
    NAMES+=("$1"); STATUSES+=("$2"); DETAILS+=("$3"); DURATIONS+=("$4")
    printf '  %-8s %-18s %s\n' "$2" "$1" "$3"
}

# A failure is never worked around: once one stage fails every later stage records skipped, so the
# break stays visible instead of being buried under whatever the remaining stages would have said.
run_stage() {
    local name="$1" fn="$2" started ended status
    DETAIL=""
    if [[ -n "$FIRST_FAILURE" ]]; then
        record "$name" skipped "not attempted after $FIRST_FAILURE failed" 0
        return
    fi
    log "$name"
    started="$(date +%s%3N)"
    if "$fn" >"$LOG_DIR/$name.log" 2>&1; then status=passed; else status=failed; fi
    ended="$(date +%s%3N)"
    [[ -n "$DETAIL" ]] || DETAIL="$(tail -n 1 "$LOG_DIR/$name.log" 2>/dev/null)"
    [[ "$status" == passed ]] || FIRST_FAILURE="$name"
    record "$name" "$status" "$(printf '%s' "$DETAIL" | bound)" "$(( ended - started ))"
}

# Writes the lines $2 on to the file $1, or leaves no file when they could not all be written.
write_lines() { printf '%s\n' "${@:2}" >"$1" || { rm -f -- "$1"; return 1; }; }

# Writes the cleanup checks and the results to the work directory, and fails when it could not.
# What an earlier run left in the same directory goes first, so it is never read as this run's.
write_results() {
    local failed=0 index=0 results separator="" failure=null
    [[ -z "$FIRST_FAILURE" ]] || failure="\"$FIRST_FAILURE\""
    results="$(
        printf '{"schema":"soma.e2e.v1","image":"%s","host":"%s","commit":"%s",' \
            "$IMAGE" "$(uname -srm | bound)" \
            "${SOMA_E2E_COMMIT:-$(git rev-parse HEAD 2>/dev/null || echo unknown)}"
        printf '"work":"%s","first_failure":%s,"cleanup_unverified":[%s],"stages":[' "$WORK" \
            "$failure" "$(unverified_checks | sed 's/[^,]\{1,\}/"&"/g')"
        while (( index < ${#NAMES[@]} )); do
            printf '%s{"stage":"%s","status":"%s","detail":"%s","duration_ms":%s,"log":"%s"}' \
                "$separator" "${NAMES[index]}" "${STATUSES[index]}" "${DETAILS[index]}" \
                "${DURATIONS[index]}" "logs/${NAMES[index]}.log"
            separator=","
            index=$(( index + 1 ))
        done
        printf ']}\n'
    )"
    rm -f -- "$WORK/cleanup-checks.tsv" "$WORK/results.json" || failed=1
    (( ${#CHECKS[@]} == 0 )) || write_lines "$WORK/cleanup-checks.tsv" "${CHECKS[@]}" || failed=1
    write_lines "$WORK/results.json" "$results" || failed=1
    return "$failed"
}

# The cleanup checks that could not be made, separated by commas.
unverified_checks() {
    local check separator=""
    for check in ${CHECKS[@]+"${CHECKS[@]}"}; do
        [[ "${check#*$'\t'}" == unverified$'\t'* ]] || continue
        printf '%s%s' "$separator" "${check%%$'\t'*}"
        separator=","
    done
}

# Returns 0 when every stage passed and every cleanup check was made or was accepted unmade, 1 when
# a stage failed, 3 when every stage passed but a cleanup check that was not accepted could not be
# made, since a surface nobody read is not a surface that was clean, and 2 when neither is so but
# the results could not be written.
summarize() {
    log "summary"
    # Every name assigned here is declared local. An undeclared `status` here once silently
    # overwrote main's own exit status.
    local index=0 check rest recorded=1 written="$WORK/results.json"
    while (( index < ${#NAMES[@]} )); do
        printf '  %-8s %-18s %6s ms  %s\n' "${STATUSES[index]}" "${NAMES[index]}" \
            "${DURATIONS[index]}" "${DETAILS[index]}"
        index=$(( index + 1 ))
    done
    if (( ${#CHECKS[@]} > 0 )); then
        printf '\n  cleanup checks:\n'
        for check in "${CHECKS[@]}"; do
            rest="${check#*$'\t'}"
            printf '    %-14s %-11s %s\n' "${check%%$'\t'*}" "${rest%%$'\t'*}" "${rest#*$'\t'}"
        done
    fi
    write_results || { recorded=0; written="not written, since $WORK could not be written to"; }
    printf '\n  results: %s\n  logs:    %s\n' "$written" "$LOG_DIR"
    if [[ -n "$FIRST_FAILURE" ]]; then
        printf '\nFAILED at stage %s. Read %s.\n' "$FIRST_FAILURE" "$LOG_DIR/$FIRST_FAILURE.log"
        return 1
    fi
    # A surface that could not be read was not compared, so the closing line does not cover it,
    # and the run is not a pass unless the caller said beforehand that this host cannot show it.
    local name unverified refused="" accepted=""
    local advice='Run where it can be read, or pass --accept-unverified.'
    unverified="$(unverified_checks)"
    for name in ${unverified//,/ }; do
        if [[ ",$ACCEPT_UNVERIFIED," == *",$name,"* ]]; then accepted+="${accepted:+, }$name"
        else refused+="${refused:+, }$name"; fi
        [[ "$name" =~ ^($ACCEPTABLE_CHECKS)$ ]] ||
            advice='A directory named above must be readable, and its check is never accepted.'
    done
    if [[ -n "$refused" ]]; then
        printf '\nEvery stage passed, but nothing is claimed about: %s.\n' "${unverified//,/, }"
        printf 'NOT VERIFIED: %s. %s\n' "$refused" "$advice"
        return 3
    fi
    if (( ! recorded )); then
        printf '\nEvery stage passed, but the results could not be written to %s.\n' "$WORK"
        return 2
    fi
    if [[ -n "$accepted" ]]; then
        printf '\nEvery stage passed. Not verified, as accepted, so nothing is claimed about: %s.\n' \
            "$accepted"
        return 0
    fi
    printf '\nEvery stage passed and the sandbox left nothing behind.\n'
}
