//! Process resource-limit preparation for spawned guest commands.

use std::sync::Once;

use super::MIN_NOFILE_LIMIT;

/// Raises `RLIMIT_NOFILE` to at least [`MIN_NOFILE_LIMIT`] once per agent process so spawned
/// commands inherit the higher open-file ceiling without needing a `pre_exec` hook (which would
/// defeat `posix_spawn`).
#[allow(unsafe_code)]
pub(super) fn raise_nofile_limit() {
    static RAISED: Once = Once::new();
    RAISED.call_once(|| {
        let mut current = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `RLIMIT_NOFILE` is a valid resource and `current` is a valid writable `rlimit`.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut current) } != 0 {
            return;
        }
        let target_max = current.rlim_max.max(MIN_NOFILE_LIMIT);
        let target_cur = current.rlim_cur.max(MIN_NOFILE_LIMIT).min(target_max);
        if target_cur == current.rlim_cur && target_max == current.rlim_max {
            return;
        }
        let raised = libc::rlimit {
            rlim_cur: target_cur,
            rlim_max: target_max,
        };
        // SAFETY: `RLIMIT_NOFILE` is a valid resource and `raised` holds initialized limits.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const raised) } != 0 {
            // Unprivileged test hosts may refuse raising `rlim_max`; fall back to raising
            // `rlim_cur` up to the existing hard ceiling.
            let soft_only = libc::rlimit {
                rlim_cur: current.rlim_cur.max(MIN_NOFILE_LIMIT).min(current.rlim_max),
                rlim_max: current.rlim_max,
            };
            // SAFETY: `RLIMIT_NOFILE` is a valid resource and `soft_only` is within `rlim_max`.
            let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const soft_only) };
        }
    });
}
