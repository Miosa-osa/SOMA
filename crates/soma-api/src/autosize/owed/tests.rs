use soma_local::{CpuResize, DimensionState, MemoryResize, ResizeOutcome};

use super::*;

/// A machine whose owner begins a change to 2 GiB while its host states the size it had before.
#[derive(Default)]
struct Machine {
    asked: Mutex<Vec<Option<u64>>>,
}

impl Machines for Machine {
    fn resize(
        &self,
        instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        self.asked.lock().expect("asked").push(request.memory_mb);
        // What the resize route does before it asks the host, which has not answered it yet.
        size_changed(instance);
        Ok(ResizeOutcome {
            host_pid: 0,
            cpu: CpuResize {
                state: DimensionState::Unchanged,
                requested: None,
                applied: 1,
                booted: 1,
                reason: None,
            },
            memory: MemoryResize {
                state: DimensionState::Unchanged,
                requested_mb: None,
                plugged_mb: 0,
                total_mb: 1_024,
                booted_mb: 1_024,
                ceiling_mb: 8_192,
                reason: None,
            },
        })
    }

    fn holds(&self, _instance: &InstanceId) -> Option<bool> {
        Some(true)
    }
}

/// The owed size would follow the owner's at the host and replace it.
#[test]
fn a_size_its_owner_sets_meanwhile_is_not_replaced_by_the_owed_one() {
    let instance = InstanceId::new("8".repeat(32)).expect("instance");
    owe(&instance, 4_096);
    let machine = Machine::default();
    give_back(&machine);
    assert_eq!(*machine.asked.lock().expect("asked"), [None]);

    // Once the owner's request is answered, its size is the one that is owed.
    owner_set(&instance, 2_048);
    assert_eq!(size(&instance), Some(2_048));
    settle(&instance);
}
