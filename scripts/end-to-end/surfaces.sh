#!/usr/bin/env bash
#
# The host surfaces a leaked sandbox would show up on, sampled either side of the runs.
#
# Sourced by end-to-end-check.sh, which owns the globals these read: WORK, STATE_ROOT, HEAD_DIR,
# and RUNNER_STATE. The cleanup stage decides what is checked and records each verdict through its
# own `verdict`; the two comparisons at the end are how it reads a pair of samples.

# An empty table listing is ambiguous, because a host that holds many refuses to show them without
# privilege, so the listing command's own status decides and an unreadable one never reads as empty.
nft_tables() { nft list tables 2>/dev/null || sudo -n nft list tables 2>/dev/null; }

# The same holds for namespaces: a host without `ip`, or one that refuses the listing, has not
# shown that it holds none.
netns_names() {
    local listing
    listing="$(ip netns list 2>/dev/null)" || return 1
    printf '%s\n' "$listing" | awk 'NF { print $1 }'
}

# What a listing that could not be read is recorded as. No namespace and no table can be named
# this, since a namespace is a file name and a table line starts with `table`.
UNREADABLE='/unreadable'

# Writes one listing, sorted, or the unreadable mark when the command that lists it failed.
sample() {
    local file="$1" listing
    shift
    if listing="$("$@")"; then
        printf '%s' "$listing" | sort >"$file"
    else
        printf '%s\n' "$UNREADABLE" >"$file"
    fi
}

# Bytes alone would miss an empty file or an empty directory, so the entry count is held with them.
state_fingerprint() {
    printf '%s bytes in %s entries' "$(du -sb "$1" | cut -f1)" "$(find "$1" | wc -l)"
}

# Where processes are read from. The contract test points this at a tree it built.
PROC_ROOT="${PROC_ROOT:-/proc}"

# Every process of this run, one `PID COMMAND` line each. A machine host is started as a plain
# `machine-host` with no path in its arguments, so the command line alone cannot find one. What
# names the run is the head directory in its environment, which is private to this work directory.
# A process whose environment cannot be read is not listed here; hidden_processes lists it.
sandbox_processes() {
    {
        pgrep -f -- "$STATE_ROOT" 2>/dev/null || true
        pgrep -f -- "$RUNNER_STATE" 2>/dev/null || true
        grep -lszxF -- "SOMA_HEAD_DIR=$HEAD_DIR" "$PROC_ROOT"/[0-9]*/environ 2>/dev/null |
            sed 's|/environ$||; s|.*/||' || true
    } | sort -u | while IFS= read -r pid; do
        [[ -r "$PROC_ROOT/$pid/cmdline" ]] || continue
        printf '%s %s\n' "$pid" "$(tr '\0' ' ' <"$PROC_ROOT/$pid/cmdline" 2>/dev/null)"
    done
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
    (( seen == 1 )) || printf '%s\n' "$UNREADABLE"
}

# Who is reading. The contract test replaces this, since it may itself be run by root.
caller_uid() { id -u; }

# The hidepid setting of the mount the processes are read from, or nothing when it has none. The
# last line for a mount point is the mount on top. `0` and `off` hide nothing.
proc_hidepid() {
    awk -v root="$PROC_ROOT" '
        $2 == root && $3 == "proc" {
            mode = ""
            count = split($4, option, ",")
            for (i = 1; i <= count; i++) if (option[i] ~ /^hidepid=/) mode = substr(option[i], 9)
        }
        END { if (mode != "" && mode != "0" && mode != "off") print mode }
    ' "$PROC_ROOT/self/mounts" 2>/dev/null || true
}

# Why the process samples cannot show that no machine host is left, or nothing when they can. It
# reads the samples probe wrote, so it says what was compared and not what is true a moment later.
process_blind_spot() {
    local mode added unknown
    if grep -qxF -- "$UNREADABLE" "$WORK/hidden.before" "$WORK/hidden.after"; then
        printf 'no process could be listed under %s' "$PROC_ROOT"
        return 0
    fi
    mode="$(proc_hidepid)"
    if [[ -n "$mode" && "$(caller_uid)" != 0 ]]; then
        printf '%s is mounted with hidepid=%s, which hides the processes of other users' \
            "$PROC_ROOT" "$mode"
        return 0
    fi
    # A process with no start time cannot be told from an older one that had the same number, so
    # one in the second sample counts whether or not the first sample held that number.
    unknown="$(grep -c ' unknown$' "$WORK/hidden.after" || true)"
    if (( unknown > 0 )); then
        printf '%s live processes could not be inspected at all' "$unknown"
        return 0
    fi
    if ! added="$(comm -13 "$WORK/hidden.before" "$WORK/hidden.after")"; then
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
    while (( waited < ${SETTLE_SECONDS:-10} )) && {
        [[ -n "$(comm -13 "$WORK/procs.before" <(sandbox_processes | sort))" ]] ||
            [[ -n "$(comm -13 "$WORK/hidden.before" <(hidden_processes | sort))" ]]
    }; do
        sleep 1
        waited=$(( waited + 1 ))
    done
}

probe() {
    local when="$1"
    sandbox_processes | sort >"$WORK/procs.$when"
    hidden_processes | sort >"$WORK/hidden.$when"
    sample "$WORK/netns.$when" netns_names
    sample "$WORK/nft.$when" nft_tables
    return 0
}

# A surface that could not be listed on either side was not compared, and is never called clean.
compared() {
    if grep -qxF -- "$UNREADABLE" "$2" "$3"; then
        verdict "$1" unverified "the $4 could not be listed, so nothing was compared"
    else
        differed "$@"
    fi
}

# The verdict rests on what `comm` printed and on nothing that only words it: `bound` runs python3,
# and when that failed over a leaked line its empty answer once read as clean.
differed() {
    local name="$1" what="$4" added
    if ! added="$(comm -13 "$2" "$3")"; then
        verdict "$name" unverified "the two samples of $what could not be compared"
    elif [[ -z "$added" ]]; then verdict "$name" clean "no $what appeared"
    else verdict "$name" leaked "$what appeared: $(printf '%s' "$added" | bound)"; fi
}
