//! Stopping one command inside the container.

use std::time::Duration;

use super::command::command;

/// How long the whole stop may take. The script gives up by itself before this.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Kills every process of the command that started at `$1`, and succeeds once none is left.
///
/// Each pass first stops every process but the container's init and this shell, so none can fork
/// or exit out of the scan, and the ones that are not the command's continue at the end.
/// A process is the command's when the oldest of its ancestors below init is no older than the
/// command. That rests on the kernel's own records, so clearing the environment, starting a new
/// session, or being orphaned does not hide one. An orphan that an earlier command's process made
/// after this command started cannot be told apart, and is killed with it.
/// The time spent is bounded by the clock and not by passes; a pass that finds nothing ends it.
const SCRIPT: &str = r#"
since=$1
read -r begun _ < /proc/uptime
while :; do
    kill -STOP -1 2>/dev/null
    pids=
    for entry in /proc/[0-9]*; do
        stat=
        { while IFS= read -r line || [ -n "$line" ]; do stat=$stat$line; done < "$entry/stat"; } 2>/dev/null
        set -- ${stat##*) }
        [ "$#" -ge 20 ] || continue
        pid=${entry#/proc/} parent=$2 start=${20}
        if [ "$1" = Z ] || [ "$1" = X ]; then
            set -- "$entry"/task/*
            [ "$#" -gt 1 ] || continue
        fi
        pids="$pids $pid"
        eval "parent_$pid=$parent start_$pid=$start"
    done
    found=
    for pid in $pids; do
        top=$pid
        while eval "parent=\${parent_$top-}" && [ "${parent:-0}" -gt 1 ]; do top=$parent; done
        if [ -z "$parent" ]; then
            found=1
        elif [ "$top" -ne 1 ] && [ "$top" -ne "$$" ] && eval "[ \"\$start_$top\" -ge $since ]"; then
            found=1
            kill -KILL "$pid" 2>/dev/null
        fi
    done
    [ -n "$found" ] || break
    read -r now _ < /proc/uptime
    [ "$((${now%%.*} - ${begun%%.*}))" -lt 6 ] || break
    for pid in $pids; do unset "parent_$pid" "start_$pid"; done
    sleep 0.02 2>/dev/null || sleep 1
done
kill -CONT -1 2>/dev/null
[ -z "$found" ]
"#;

/// Whether nothing of the command that started at `since` runs in the container any more.
pub(super) fn kill(name: &str, since: u64) -> bool {
    let since = since.to_string();
    let args = ["exec", name, "/bin/sh", "-c", SCRIPT, "sh", &since];
    command(&args, TIMEOUT).succeeded()
}
