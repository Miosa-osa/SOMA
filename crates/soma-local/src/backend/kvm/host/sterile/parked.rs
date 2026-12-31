//! The parked machine hosts that still run.

use std::{sync::MutexGuard, time::Instant};

use super::{Desired, SterileHost, locked, pool};

/// The pool's machine hosts, less every one whose process has ended.
///
/// Nothing tells the pool that a parked host died, so each reader looks: one handed out dead
/// would fail the launch that claimed it, and one counted as prepared would never be replaced.
/// The look is one `waitpid` for each host, which also collects the exit status of a dead one.
/// A death counts as a failure of the host's shape, so machines that keep dying are not built
/// back to back. Taking `desired` also fixes the order of the two locks: that one first.
pub(super) fn parked(desired: &mut Desired) -> MutexGuard<'static, Vec<SterileHost>> {
    let now = Instant::now();
    let mut available = locked(&pool().available);
    available.retain_mut(|host| {
        let end = match host.child.try_wait() {
            Ok(None) => return true,
            Ok(Some(status)) => format!("a prepared machine host ended ({status})"),
            Err(_) => "a prepared machine host could not be looked at".to_owned(),
        };
        match host.primed.as_ref() {
            None => desired.spare_pace.failed(now),
            Some(key) => {
                if let Some(target) = desired.targets.iter_mut().find(|t| &t.key == key) {
                    target.pace.failed(now);
                    target.last_failure = Some(end);
                }
            }
        }
        false
    });
    available
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use super::super::{
        Builder,
        refill::{PoolStatus, peek_status, refill_pass},
        set_desired, snapshot, take,
        tests::{building, fresh, host, key, wanted},
    };
    use super::{locked, pool};
    use crate::backend::kvm::host::sterile::spawn::terminate;

    /// Waits for a killed host, which stays uncollected as nothing in the service collects one.
    fn until_ended(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| stat.contains(") Z "))
        {
            assert!(Instant::now() < deadline, "the killed process never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Machines that die once built, as on a host short of memory, are not built in a loop.
    #[test]
    fn a_shape_whose_machines_keep_dying_backs_off() {
        let _serial = fresh();
        let builds = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&builds);
        let dying: Builder = Arc::new(move || {
            // Stops the loop this test is about, should it come back.
            assert!(count.fetch_add(1, Ordering::SeqCst) < 8, "built in a loop");
            let mut built = host(Some(key("node:22")));
            built.child.kill().expect("killed");
            until_ended(built.child.id());
            Ok(built)
        });
        set_desired(vec![wanted("node:22", 2, dying)], 0);

        for passes in 1..=2 {
            refill_pass();
            assert_eq!(builds.load(Ordering::SeqCst), passes);
            assert!(matches!(peek_status(Instant::now()), PoolStatus::Wait(_)));
            assert!(snapshot().targets[0].last_failure.is_some());
            locked(&pool().desired).targets[0].pace.elapse();
        }
    }

    /// A parked host that was killed is neither handed to a launch nor counted as prepared, and
    /// the refill builds the one that is missing once the backoff its death began has passed.
    #[test]
    fn a_parked_host_that_died_is_not_claimed_and_is_replaced() {
        let _serial = fresh();
        set_desired(vec![wanted("node:22", 2, building("node:22"))], 0);
        let mut dead = host(Some(key("node:22")));
        let pid = dead.child.id();
        dead.child.kill().expect("killed");
        // The live one is found first by a scan that takes the last, so it goes in first.
        locked(&pool().available).extend([host(Some(key("node:22"))), dead]);
        until_ended(pid);

        let read = snapshot();
        assert_eq!(read.targets[0].prepared, 1);
        let reason = read.targets[0].last_failure.as_deref();
        assert!(reason.is_some_and(|reason| reason.contains("ended")));
        assert!(matches!(peek_status(Instant::now()), PoolStatus::Wait(_)));
        locked(&pool().desired).targets[0].pace.elapse();
        assert!(matches!(peek_status(Instant::now()), PoolStatus::Ready));
        let mut claimed = take(&key("node:22"), true).expect("the live one");
        assert_ne!(claimed.child.id(), pid);
        assert!(take(&key("node:22"), true).is_none());
        terminate(&mut claimed.child);
    }
}
