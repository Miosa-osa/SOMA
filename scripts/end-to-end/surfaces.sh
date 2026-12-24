#!/usr/bin/env bash
#
# The host surfaces a leaked sandbox would show up on, sampled either side of the runs.
#
# Sourced by end-to-end-check.sh, which owns the globals these use: WORK, STATE_ROOT, HEAD_DIR,
# and RUNNER_STATE. The cleanup stage decides what is checked and records each verdict
# through its own `verdict`; the comparisons at the end are how it reads a pair of samples.

# An empty table listing is ambiguous, because a host that holds many refuses to show them without
# privilege, so the listing command's own status decides and an unreadable one never reads as empty.
nft_tables() { nft list tables 2>/dev/null || sudo -n nft list tables 2>/dev/null; }

# The same holds for namespaces: a host without `ip`, or one that refuses the listing, has not
# shown that it holds none. The callers run with pipefail, so the status is that of `ip`.
netns_names() { ip netns list 2>/dev/null | awk 'NF { print $1 }'; }

# What each listing printed, and a mark for each that failed. What a failed one did print is kept,
# since a leak it saw is a leak, but what it did not print is not shown to be absent.
declare -A SAMPLE=() UNREAD=()

# Keeps one listing, sorted. It is compared from memory, since a sample file cut short by a full
# disk reads as a surface that holds nothing. The file is only there to be read afterwards.
sample() {
    local name="$1"
    shift
    UNREAD["$name"]=""
    SAMPLE["$name"]="$("$@" | sort -u)" || UNREAD["$name"]="/unreadable"
    printf '%s\n' "${SAMPLE[$name]}" ${UNREAD[$name]:+"${UNREAD[$name]}"} >"$WORK/$name" || true
}

# What the second sample of a surface holds that the first does not. It fails when the two could
# not be compared.
appeared() {
    comm -13 <(printf '%s\n' "${SAMPLE[$1.before]}") <(printf '%s\n' "${SAMPLE[$1.after]}")
}

# One mark for each entry under a directory that `find` matches. A name may hold a newline, so
# names are not counted, and the status is that of `find`.
entries() { find "$@" -printf x; }

# Bytes alone would miss an empty file or an empty directory, so the entry count is held with them.
# It prints nothing when either could not be read, and an empty fingerprint is never compared.
state_fingerprint() {
    local bytes marks
    bytes="$(du -sb "$1")" && marks="$(entries "$1")" || return 1
    printf '%s bytes in %s entries' "${bytes%%[[:space:]]*}" "${#marks}"
}

# Where processes are read from. The contract test points this at a tree it built.
PROC_ROOT="${PROC_ROOT:-/proc}"

# Every process of this run, one `PID COMMAND` line each. A machine host is started as a plain
# `machine-host` with no path in its arguments, so the command line alone cannot find one. What
# names the run is the head directory in its environment, which is private to this work directory.
# A process whose environment cannot be read is not listed here; hidden_processes lists it. That is
# also what `grep` exits 2 for, so only a status past it says that the search itself did not run.
# It fails when a search did, after it has printed what the others found.
sandbox_processes() {
    local root found pids="" status failed=0
    for root in "$STATE_ROOT" "$RUNNER_STATE"; do
        status=0
        found="$(pgrep -f -- "$root")" || status=$?
        (( status <= 1 )) || failed=1
        pids+="$found"$'\n'
    done
    status=0
    found="$(grep -lszxF -- "SOMA_HEAD_DIR=$HEAD_DIR" "$PROC_ROOT"/[0-9]*/environ 2>/dev/null)" ||
        status=$?
    (( status <= 2 )) || failed=1
    found="${found//"$PROC_ROOT/"/}"
    pids+="${found//\/environ/}"
    while IFS= read -r pid; do
        [[ -n "$pid" ]] || continue
        [[ -r "$PROC_ROOT/$pid/cmdline" ]] || continue
        printf '%s %s\n' "$pid" "$(tr '\0' ' ' <"$PROC_ROOT/$pid/cmdline" 2>/dev/null)"
    done < <(printf '%s\n' "$pids")
    return "$failed"
}

# Every live process whose environment this user cannot open, one `PID STARTTIME` line each. The
# environment is the only place a machine host names its run, so such a process may be one, and
# only the start time tells one that was already there from one that came with the runs. A zombie
# and a kernel thread are neither of them a machine, and nor is a process whose directory went
# while it was being read. One that is still there with a `stat` that cannot be read, as under a
# /proc mounted with hidepid=1, is listed as `PID unknown`: it has no start time to compare, so
# process_blind_spot never lets it read as clean. A tree with no process in it at all was not
# read, since a live /proc always shows the reader itself.
hidden_processes() {
    local dir stat seen=0
    local -a field
    for dir in "$PROC_ROOT"/[0-9]*; do
        [[ -d "$dir" ]] || continue
        seen=1
        { : <"$dir/environ"; } 2>/dev/null && continue
        if ! stat="$(cat "$dir/stat" 2>/dev/null)"; then
            [[ ! -d "$dir" ]] || printf '%s unknown\n' "${dir##*/}"
            continue
        fi
        # The command name is in brackets and may itself hold spaces and brackets. What follows
        # the last bracket is the state, then five numbers, then the flags; the start time is the
        # twentieth field after it. PF_KTHREAD is 0x00200000.
        read -r -a field <<<"${stat##*) }"
        [[ "${field[0]:-}" != Z ]] || continue
        if [[ ! "${field[6]:-}" =~ ^[0-9]+$ || ! "${field[19]:-}" =~ ^[0-9]+$ ]]; then
            printf '%s unknown\n' "${dir##*/}"
            continue
        fi
        (( (field[6] & 0x200000) == 0 )) || continue
        printf '%s %s\n' "${dir##*/}" "${field[19]}"
    done
    (( seen == 1 ))
}

# Who is reading. The contract test replaces this, since it may itself be run by root.
caller_uid() { id -u; }

# The hidepid setting of the mount the processes are read from, or nothing when it has none. It
# fails when the mounts cannot be read. The last line for a mount point is the mount on top. `0`
# and `off` hide nothing.
proc_hidepid() {
    awk -v root="$PROC_ROOT" '
        $2 == root && $3 == "proc" {
            mode = ""
            count = split($4, option, ",")
            for (i = 1; i <= count; i++) if (option[i] ~ /^hidepid=/) mode = substr(option[i], 9)
        }
        END { if (mode != "" && mode != "0" && mode != "off") print mode }
    ' "$PROC_ROOT/self/mounts" 2>/dev/null
}

# Why the process samples cannot show that no machine host is left, or nothing when they can. It
# reads the samples probe took, so it says what was compared and not what is true a moment later.
process_blind_spot() {
    local mode added unknown
    if [[ -n "${UNREAD[hidden.before]}${UNREAD[hidden.after]}" ]]; then
        printf 'no process could be listed under %s' "$PROC_ROOT"
        return 0
    fi
    # Only the second search: one that is whole and holds nothing new leaves no process unseen.
    if [[ -n "${UNREAD[procs.after]}" ]]; then
        printf 'a search for the processes of this run failed'
        return 0
    fi
    if ! mode="$(proc_hidepid)"; then
        printf 'the mount options of %s could not be read' "$PROC_ROOT"
        return 0
    fi
    if [[ -n "$mode" && "$(caller_uid)" != 0 ]]; then
        printf '%s is mounted with hidepid=%s, which hides the processes of other users' \
            "$PROC_ROOT" "$mode"
        return 0
    fi
    # A process with no start time cannot be told from an older one that had the same number, so
    # one in the second sample counts whether or not the first sample held that number.
    if [[ "${SAMPLE[hidden.after]}"$'\n' == *' unknown'$'\n'* ]]; then
        unknown="$(grep -c ' unknown$' <<<"${SAMPLE[hidden.after]}")"
        printf '%s live processes could not be inspected at all' "$unknown"
        return 0
    fi
    if ! added="$(appeared hidden)"; then
        printf 'the two samples of hidden processes could not be compared'
    elif [[ -n "$added" ]]; then
        printf '%s processes started since the first sample hide the environment that names a run' \
            "$(wc -l <<<"$added")"
    fi
}

# A machine host is reaped after the call that ended its machine has answered, so a process still
# going is given a bounded time to finish. One that outlives it is a leak.
settle_processes() {
    local waited=0
    while (( waited < ${SETTLE_SECONDS:-10} )); do
        sample procs.after sandbox_processes
        sample hidden.after hidden_processes
        [[ -n "$(appeared procs; appeared hidden)${UNREAD[procs.after]}${UNREAD[hidden.after]}" ]] ||
            break
        sleep 1
        waited=$(( waited + 1 ))
    done
}

probe() {
    local when="$1"
    sample "procs.$when" sandbox_processes
    sample "hidden.$when" hidden_processes
    sample "netns.$when" netns_names
    sample "nft.$when" nft_tables
}

# Records as the check $1 what the second sample $2 of the surface $3 holds that the first does not.
# With nothing new it is clean only when $4, the reason it could not all be seen, is empty. The
# verdict rests on what `appeared` printed and on nothing that only words it: `bound` runs python3,
# and when that failed over a leaked line its empty answer once read as clean.
judge() {
    local name="$1" what="$3" blind="$4" added
    if ! added="$(appeared "$2")"; then
        verdict "$name" unverified "the two samples of $what could not be compared"
    elif [[ -n "$added" ]]; then
        verdict "$name" leaked "$what appeared: $(printf '%s' "$added" | bound)"
    elif [[ -n "$blind" ]]; then verdict "$name" unverified "$blind"
    else verdict "$name" clean "no $what appeared"; fi
}

# The same for a surface the host shares with others, where only a whole first sample tells what
# was there before the runs.
compared() {
    if [[ -n "${UNREAD[$2.before]}" ]]; then
        verdict "$1" unverified "the $3 could not be listed before the runs, so nothing was compared"
    else
        judge "$1" "$2" "$3" "${UNREAD[$2.after]:+the $3 could not all be listed after the runs}"
    fi
}

# Records as the check $1 whether the directory $2 still has the fingerprint $3; $4 words the span.
unchanged() {
    local name="$1" dir="$2" base="$3" span="$4" now
    if [[ -z "$base" ]] || ! now="$(state_fingerprint "$dir")"; then
        verdict "$name" unverified "$dir could not be measured, so nothing was compared"
    elif [[ "$now" == "$base" ]]; then verdict "$name" clean "$now, unchanged $span"
    else verdict "$name" leaked "went from $base to $now, and was to be unchanged $span"; fi
}
