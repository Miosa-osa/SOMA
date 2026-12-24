use soma_local::{CpuResize, DimensionState, MemoryResize};

use super::*;
use crate::autosize::{Policy, set};

/// A machine held by this process that may use one of its four processors. Its host answers a
/// question and, because a command runs, no change.
struct Commanded;

impl Machines for Commanded {
    fn resize(
        &self,
        _instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        if request != ResizeRequest::default() {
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

#[test]
fn a_rise_in_memory_is_measured_from_the_first_reading_of_a_command_that_refuses_a_change() {
    let instance = InstanceId::new("c9".repeat(16)).expect("instance");
    set(
        &instance,
        Some(Policy {
            min_cpu: 2,
            max_cpu: 4,
            min_memory_mb: 1 << 20,
            max_memory_mb: 1 << 20,
        }),
    );

    // The first reading has none before it to be compared with. The second calls for processors.
    tick(&Commanded, &instance);
    tick(&Commanded, &instance);

    let all = sandboxes();
    let entry = all.get(instance.as_str()).expect("entry");
    assert!(entry.problem.is_some(), "a change was refused");
    let first = entry.last.map(|sample| sample.memory_used_mb);
    assert!(first.is_some());
    assert_eq!(entry.calm.baseline_mb, first);
}
