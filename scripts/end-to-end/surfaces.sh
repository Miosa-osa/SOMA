#!/usr/bin/env bash
#
# The host surfaces a leaked sandbox would show up on, sampled either side of the runs.
#
# Sourced by end-to-end-check.sh, which owns the globals these read: WORK, STATE_ROOT, HEAD_DIR,
# and RUNNER_STATE. Nothing here decides a verdict; the cleanup stage does.

# An empty table listing is ambiguous, because a host that holds many refuses to show them without
# privilege, so the listing command's own status decides and an unreadable one never reads as empty.
nft_tables() { nft list tables 2>/dev/null || sudo -n nft list tables 2>/dev/null; }

# Bytes alone would miss an empty file or an empty directory, so the entry count is held with them.
state_fingerprint() {
    printf '%s bytes in %s entries' "$(du -sb "$1" | cut -f1)" "$(find "$1" | wc -l)"
}

# Every process of this run, one `PID COMMAND` line each. A machine host is started as a plain
# `machine-host` with no path in its arguments, so the command line alone cannot find one. What
# names the run is the head directory in its environment, which is private to this work directory.
sandbox_processes() {
    {
        pgrep -f -- "$STATE_ROOT" 2>/dev/null || true
        pgrep -f -- "$RUNNER_STATE" 2>/dev/null || true
        grep -lszxF -- "SOMA_HEAD_DIR=$HEAD_DIR" /proc/[0-9]*/environ 2>/dev/null | cut -d/ -f3 || true
    } | sort -u | while IFS= read -r pid; do
        [[ -r "/proc/$pid/cmdline" ]] || continue
        printf '%s %s\n' "$pid" "$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null)"
    done
}

# A machine host is reaped after the call that ended its machine has answered, so a process still
# going is given a bounded time to finish. One that outlives it is a leak.
settle_processes() {
    local waited=0
    while (( waited < ${SETTLE_SECONDS:-10} )) && [[ -n "$(comm -13 "$WORK/procs.before" <(sandbox_processes | sort))" ]]; do
        sleep 1
        waited=$(( waited + 1 ))
    done
}

probe() {
    local when="$1"
    sandbox_processes | sort >"$WORK/procs.$when"
    { ip netns list 2>/dev/null || true; } | awk '{ print $1 }' | sort >"$WORK/netns.$when"
    if ! { nft_tables | sort >"$WORK/nft.$when"; }; then
        printf 'unreadable\n' >"$WORK/nft.$when"
    fi
    return 0
}
