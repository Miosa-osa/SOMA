//! Releasing a machine this process holds on a thread of its own.

use std::sync::{Mutex, OnceLock, PoisonError};

use soma::{CleanupMethod, InstanceId};
use soma_guest::FLUSH_BUDGET;
use soma_kvm::x86_64::SandboxEvidence;
use soma_vmm::sandbox::{Session, Teardown, dump_timeline};

use crate::backend::kvm::lifecycle::Force;

/// The switch that makes a forced release end the machine without asking the guest.
///
/// Off by default. Without it, dropping the session closes its request channel and the sandbox
/// thread treats that as an ordinary end: it asks the guest to shut down and waits for the guest
/// kernel's whole poweroff path, so a "forced" destroy costs a graceful one.
const IMMEDIATE_FORCED_RELEASE: &str = "SOMA_IMMEDIATE_FORCED_DESTROY";

/// Whether a forced release aborts the machine rather than shutting the guest down.
///
/// Read once per process. A machine host inherits the environment of the service that spawned
/// it, so the service's setting is the one every machine it holds follows.
fn immediate_forced_release() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| enabled(std::env::var(IMMEDIATE_FORCED_RELEASE).ok().as_deref()))
}

/// Only an explicit `1` or `true` turns a switch on; anything else leaves the default.
fn enabled(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true"))
}

/// Releases of aborted machines that are still under way in this process.
fn pending() -> std::sync::MutexGuard<'static, Vec<Teardown>> {
    static PENDING: Mutex<Vec<Teardown>> = Mutex::new(Vec::new());
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until every aborted machine this process held is fully released.
///
/// A machine host calls it after it has answered the destroy and closed the caller's
/// connection, so the caller is not held for the release, and before it exits, so the process
/// never outlives a machine it reported released by more than that release takes.
pub(in crate::backend::kvm) fn finish_released() {
    let teardowns = std::mem::take(&mut *pending());
    for teardown in teardowns {
        teardown.wait();
    }
}

/// Releases a machine this process holds.
///
/// A forced release ends the sandbox thread, and the thread finishes the machine before it
/// returns, so it needs nothing else. With [`IMMEDIATE_FORCED_RELEASE`] on, the thread is told
/// to abort, which kicks the vCPU out of `KVM_RUN` without asking the guest and returns as soon
/// as the guest cannot run, leaving the VM's release to [`finish_released`]; otherwise dropping
/// the session asks the guest to shut down first.
pub(super) fn release_resident(
    session: Session,
    instance: &InstanceId,
    force: Force,
) -> CleanupMethod {
    let flush = match force {
        Force::Immediately | Force::ToStartAgain => None,
        Force::OnlyIfTheGuestWillNotLeave => Some(FLUSH_BUDGET),
        Force::AfterLastWrites(within) => Some(within),
    };
    let Some(flush) = flush else {
        if immediate_forced_release() {
            // Once abort answers, the guest cannot run again. An error means the thread already
            // ended and finished the machine on its way out, so there is nothing left to wait on.
            if let Ok(teardown) = session.abort() {
                pending().push(teardown);
            }
        } else {
            drop(session);
        }
        return CleanupMethod::Forced;
    };
    match session.shutdown_within(flush) {
        Ok(evidence) => {
            dump_timeline(instance.as_str(), &evidence);
            shutdown_method(&evidence)
        }
        // The exchange did not complete, and the sandbox thread finished the machine on its way
        // out, so the machine is gone and the guest was not the one that ended it.
        Err(_) => CleanupMethod::GracefulThenForced,
    }
}

/// How a guest that was asked to shut down actually left.
///
/// A guest that halted, shut down, reset, or reached its sentinel left on its own, which is a
/// graceful release. Anything else means the host had to end a machine the guest was still in,
/// and reporting that as graceful would describe a termination that did not happen. Nor is a stop
/// graceful that lost what the guest wrote to its durable volume.
fn shutdown_method(evidence: &SandboxEvidence) -> CleanupMethod {
    if evidence.stopped_cleanly() {
        CleanupMethod::Graceful
    } else {
        CleanupMethod::GracefulThenForced
    }
}

#[cfg(test)]
mod tests {
    use super::enabled;

    #[test]
    fn the_immediate_release_switch_is_off_unless_explicitly_on() {
        assert!(!enabled(None));
        for off in ["", "0", "false", "yes", "TRUE", " 1"] {
            assert!(!enabled(Some(off)), "{off:?} must leave the default");
        }
        assert!(enabled(Some("1")));
        assert!(enabled(Some("true")));
    }
}
