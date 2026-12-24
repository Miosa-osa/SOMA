//! What automatic sizing does beside a size its owner sets while the machine's host is busy.
#![cfg(target_os = "linux")]

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma::InstanceId;
use soma_api::autosize::{Machines, Policy, set, view};
use soma_api::facade::SandboxFacade as _;
use soma_local::{
    CpuResize, DimensionState, MemoryResize, ResizeFailure, ResizeOutcome, ResizeRequest,
};
use support::{Call, FakeFacade, Mode, call, identified};

/// The machines behind a facade, as the controller asks them.
struct Behind<'a>(std::sync::Mutex<&'a mut FakeFacade>);

impl Machines for Behind<'_> {
    fn resize(
        &self,
        instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        self.0
            .lock()
            .expect("one at a time")
            .resize(instance, request)
    }

    fn holds(&self, instance: &InstanceId) -> Option<bool> {
        self.0.lock().expect("one at a time").holds(instance).ok()
    }
}

fn tick(facade: &mut FakeFacade, instance: &InstanceId) {
    soma_api::autosize::tick(&Behind(std::sync::Mutex::new(facade)), instance);
}

/// Whatever the order, a size the host stated before its owner changed it decides nothing: a
/// growth from that size would take away what the owner just gave.
#[test]
fn nothing_is_decided_from_a_size_its_owner_changed_while_the_host_is_busy() {
    // This process stands for the machine's, so its usage can be read.
    let with = |processors| {
        FakeFacade::new(Mode::Succeed).resizing(ResizeOutcome {
            host_pid: std::process::id(),
            cpu: CpuResize {
                state: DimensionState::Unchanged,
                requested: None,
                applied: processors,
                booted: 8,
                reason: None,
            },
            memory: MemoryResize {
                state: DimensionState::Unchanged,
                requested_mb: None,
                plugged_mb: 0,
                total_mb: 1_024,
                booted_mb: 1_024,
                ceiling_mb: 1_024,
                reason: None,
            },
        })
    };
    let patch = |facade: &mut FakeFacade, instance: &InstanceId| {
        let path = format!("/v1/sandboxes/{}/resources", instance.as_str());
        let (status, body) = call(facade, &identified("PATCH", &path, r#"{"cpu_count":8}"#));
        assert_eq!(status, 200, "{body}");
    };
    // A host that runs a command: what it is asked meanwhile, as the processors named.
    let asked_while_busy = |instance: &InstanceId| {
        let mut busy = FakeFacade::new(Mode::Succeed);
        for _ in 0..2 {
            tick(&mut busy, instance);
        }
        let asked = busy.calls.iter().map(|call| match call {
            Call::Resize(request) => request.cpu_count,
            other => panic!("{other:?}"),
        });
        asked.collect::<Vec<_>>()
    };
    let sized = |digits: &str| {
        let instance = InstanceId::new(digits.repeat(16)).expect("instance");
        let policy = Policy {
            min_cpu: 4,
            max_cpu: 8,
            min_memory_mb: 1_024,
            max_memory_mb: 1_024,
        };
        set(&instance, Some(policy));
        instance
    };

    // The owner's change is answered, and a command starts at once.
    let after = sized("a1");
    tick(&mut with(2), &after);
    patch(&mut with(8), &after);
    assert_eq!(asked_while_busy(&after), [None, None]);
    // The next answer is used again.
    tick(&mut with(8), &after);
    assert_eq!(view(&after).usage.map(|usage| usage.cpu_limit), Some(8));

    // The owner's change waits for the host, in front of whatever is asked next.
    let before = sized("a2");
    tick(&mut with(2), &before);
    let mut host = with(8);
    let waiting = before.clone();
    host.resize_meanwhile = Some(Box::new(move || {
        assert_eq!(asked_while_busy(&waiting), [None, None]);
    }));
    patch(&mut host, &before);

    // The size is asked for before the owner's change and heard after it.
    let beside = sized("a3");
    let mut host = with(2);
    let owner = beside.clone();
    host.resize_meanwhile = Some(Box::new(move || patch(&mut with(8), &owner)));
    tick(&mut host, &beside);
    assert_eq!(asked_while_busy(&beside), [None, None]);

    // A suspension that is refused before the next reading lowered the size and gave it back,
    // perhaps in part.
    let suspended = sized("a4");
    tick(&mut with(2), &suspended);
    let route = format!("/v1/sandboxes/{}/suspend", suspended.as_str());
    let (status, body) = call(&mut with(2), &identified("POST", &route, ""));
    assert_eq!(status, 501, "{body}");
    assert_eq!(asked_while_busy(&suspended), [None, None]);
}
