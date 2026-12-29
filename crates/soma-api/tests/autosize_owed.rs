//! The memory a suspension takes, when it cannot give it back itself.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::sync::{Arc, Mutex};

use soma::InstanceId;
use soma_api::autosize::{Machines, give_back, remember_in};
use soma_local::{
    CpuResize, DimensionState, MemoryResize, ResizeFailure, ResizeOutcome, ResizeRequest,
};
use support::{FakeFacade, Mode, call, identified};

/// A sandbox that booted with 1 GiB and now has `total_mb`.
fn sized(total_mb: u64) -> ResizeOutcome {
    ResizeOutcome {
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
            plugged_mb: total_mb - 1_024,
            total_mb,
            booted_mb: 1_024,
            ceiling_mb: 8_192,
            reason: None,
        },
    }
}

/// One machine, which answers with the size it was last given, or not at all while it is busy.
struct Machine {
    total_mb: Mutex<u64>,
    busy: Mutex<bool>,
}

impl Machines for Machine {
    fn resize(
        &self,
        _instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        if *self.busy.lock().expect("busy") {
            return Err(ResizeFailure::Unavailable);
        }
        let mut total = self.total_mb.lock().expect("size");
        *total = request.memory_mb.unwrap_or(*total);
        Ok(sized(*total))
    }

    fn holds(&self, _instance: &InstanceId) -> Option<bool> {
        Some(true)
    }
}

/// One test, because the file the sizes are saved in is this process's own.
#[test]
fn a_service_killed_during_a_suspension_gives_the_memory_back_when_it_starts_again() {
    let root = std::env::temp_dir().join(format!("soma-autosize-owed-{}", std::process::id()));
    let _absent = std::fs::remove_dir_all(&root);
    let file = root.join("autosize.json");
    remember_in(file.clone());
    let instance = InstanceId::new("9".repeat(32)).expect("instance");
    let path = format!("/v1/sandboxes/{}/suspend", instance.as_str());

    // What is on disk while the capture is taken, which is all a service killed then leaves.
    let left = Arc::new(Mutex::new(Vec::new()));
    let (reads, seen) = (file.clone(), Arc::clone(&left));
    let mut facade = FakeFacade::new(Mode::Succeed).resizing(sized(4_096));
    facade.suspends = Some(Box::new(move || {
        *seen.lock().expect("seen") = std::fs::read(&reads).expect("saved");
        Err(soma_local::SuspensionFailure::Managed(
            soma::ManagedFailure::Backend(soma::BackendFailureKind::Unsupported),
        ))
    }));
    let (status, body) = call(&mut facade, &identified("POST", &path, ""));
    assert_eq!(status, 501, "{body}");

    // This one was not killed: it gave the memory back itself, and owes nothing.
    let machine = Machine {
        total_mb: Mutex::new(1_024),
        busy: Mutex::new(true),
    };
    assert!(!give_back(&machine));

    // Refused because another caller holds the machine, which then takes no memory back either.
    let held = || {
        Err(soma_local::SuspensionFailure::Managed(
            soma::ManagedFailure::StateStore(soma::StateStoreFailureKind::Conflict),
        ))
    };
    facade.suspends = Some(Box::new(held));
    let (status, body) = call(&mut facade, &identified("POST", &path, ""));
    assert_ne!(status, 200, "{body}");
    assert!(give_back(&machine), "it is still owed, and asked for again");

    // Suspended again before it has its memory back, and refused with only a part of it taken.
    let mut partly = FakeFacade::new(Mode::Succeed).resizing(sized(1_500));
    partly.suspends = Some(Box::new(held));
    let (status, body) = call(&mut partly, &identified("POST", &path, ""));
    assert_ne!(status, 200, "{body}");
    assert!(give_back(&machine), "still owed");
    *machine.busy.lock().expect("busy") = false;
    assert!(!give_back(&machine));
    assert_eq!(*machine.total_mb.lock().expect("size"), 4_096);

    let machine = Machine {
        total_mb: Mutex::new(1_024),
        busy: Mutex::new(true),
    };
    std::fs::write(&file, &*left.lock().expect("left")).expect("the file of the killed one");
    // Read by the start of the next service.
    remember_in(file.clone());
    assert!(give_back(&machine), "a busy machine is asked again");
    *machine.busy.lock().expect("busy") = false;
    assert!(!give_back(&machine));
    assert_eq!(*machine.total_mb.lock().expect("size"), 4_096);
    let saved = std::fs::read_to_string(&file).expect("saved");
    assert!(!saved.contains(instance.as_str()), "{saved}");
    std::fs::remove_dir_all(&root).expect("clean");
}
