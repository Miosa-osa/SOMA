use soma_local::{CpuResize, DimensionState, MemoryResize};

use super::*;
use crate::autosize::{Policy, set};

/// A machine held by this process that may use one of its four processors. Its host answers a
/// question and, because a command runs, no change. It counts the changes asked for.
#[derive(Default)]
struct Commanded(std::sync::atomic::AtomicUsize);

impl Commanded {
    fn changes(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Machines for Commanded {
    fn resize(
        &self,
        _instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        if request != ResizeRequest::default() {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err(ResizeFailure::Unavailable);
        }
        Ok(ResizeOutcome {
            host_pid: std::process::id(),
            cpu: CpuResize {
                state: DimensionState::Unchanged,
                requested: None,
                applied: 1,
                booted: 4,
                reason: None,
            },
            memory: MemoryResize {
                state: DimensionState::Unchanged,
                requested_mb: None,
                plugged_mb: 0,
                total_mb: 1 << 20,
                booted_mb: 1 << 20,
                ceiling_mb: 1 << 20,
                reason: None,
            },
        })
    }

    fn holds(&self, _instance: &InstanceId) -> Option<bool> {
        Some(true)
    }
}

/// A sandbox whose range calls for more processors than it may use.
fn sized(digits: &str) -> InstanceId {
    let instance = InstanceId::new(digits.repeat(16)).expect("instance");
    set(
        &instance,
        Some(Policy {
            min_cpu: 2,
            max_cpu: 4,
            min_memory_mb: 1 << 20,
            max_memory_mb: 1 << 20,
        }),
    );
    instance
}

#[test]
fn a_change_is_not_asked_for_once_the_size_changed_after_it_was_decided() {
    let instance = sized("d4");
    let host = Commanded::default();
    tick(&host, &instance);
    let decided = || {
        let (known, reading) = ask(&host, &instance, None).expect("the host answers");
        let changes = sandboxes()[instance.as_str()].changes;
        due(&instance, known, reading, changes).expect("more processors are due")
    };

    let stale = decided();
    size_changed(&instance);
    apply(&host, &instance, &stale);
    assert_eq!(host.changes(), 0, "the owner's size would be replaced");

    apply(&host, &instance, &decided());
    assert_eq!(host.changes(), 1);
}

#[test]
fn a_rise_in_memory_is_measured_from_the_first_reading_of_a_command_that_refuses_a_change() {
    let instance = sized("c9");
    let host = Commanded::default();

    // The first reading has none before it to be compared with. The second calls for processors.
    tick(&host, &instance);
    tick(&host, &instance);

    let all = sandboxes();
    let entry = all.get(instance.as_str()).expect("entry");
    assert!(entry.problem.is_some(), "a change was refused");
    let first = entry.last.map(|sample| sample.memory_used_mb);
    assert!(first.is_some());
    assert_eq!(entry.calm.baseline_mb, first);
}
