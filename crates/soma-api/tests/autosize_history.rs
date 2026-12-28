//! What a caller that reads the size history learns: every change that was made, also once sizing
//! was turned off, and a size beside it that is not from before the last change.
#![cfg(target_os = "linux")]

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::cell::Cell;
use std::sync::Mutex;

use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::autosize::{Machines, Policy, set, tick, view};
use soma_local::{
    CpuResize, DimensionState, MemoryResize, ResizeFailure, ResizeOutcome, ResizeRequest,
};
use support::{FakeFacade, Mode, call, identified};

/// A machine held by this process, which has the processors last asked for.
struct Machine(Mutex<Cell<u16>>);

impl Machine {
    fn with(processors: u16) -> Self {
        Self(Mutex::new(Cell::new(processors)))
    }

    fn outcome(&self, request: ResizeRequest) -> ResizeOutcome {
        let applied = self.0.lock().expect("one at a time");
        applied.set(request.cpu_count.unwrap_or(applied.get()));
        ResizeOutcome {
            host_pid: std::process::id(),
            cpu: CpuResize {
                state: DimensionState::AppliedLive,
                requested: request.cpu_count,
                applied: applied.get(),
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
        }
    }

    /// The same machine as the route asks it for `instance`.
    fn facade(&self, instance: &InstanceId) -> FakeFacade {
        FakeFacade::new(Mode::Succeed)
            .resizing(self.outcome(ResizeRequest::default()))
            .holding(vec![SandboxEntry::new(
                instance.clone(),
                SandboxPhase::Active,
                BackendKind::LinuxKvm,
                None,
                SandboxLiveness::Live,
            )])
    }
}

impl Machines for Machine {
    fn resize(
        &self,
        _instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        Ok(self.outcome(request))
    }

    fn holds(&self, _instance: &InstanceId) -> Option<bool> {
        Some(true)
    }
}

fn up_to(max_cpu: u16) -> Policy {
    Policy {
        min_cpu: 1,
        max_cpu,
        min_memory_mb: 1_024,
        max_memory_mb: 1_024,
    }
}

/// A sandbox that was just taken from eight processors to four by its range.
fn changed(digits: &str) -> (Machine, InstanceId) {
    let machine = Machine::with(8);
    let instance = InstanceId::new(digits.repeat(16)).expect("instance");
    set(&instance, Some(up_to(4)));
    // The first reading has none before it to be compared with. The second makes the change.
    tick(&machine, &instance);
    tick(&machine, &instance);
    assert_eq!(view(&instance).history.len(), 1);
    (machine, instance)
}

#[test]
fn turning_sizing_off_keeps_the_changes_it_made_until_it_is_turned_on_again() {
    let (machine, instance) = changed("b1");
    let path = format!("/v1/sandboxes/{}/autosize", instance.as_str());
    let off = || identified("PUT", &path, r#"{"enabled":false}"#);

    // The answer that ends the sizing, the same request sent again, and a later read.
    for request in [off(), off(), identified("GET", &path, "")] {
        let (status, body) = call(&mut machine.facade(&instance), &request);
        assert_eq!(status, 200, "{body}");
        let result = &body["result"];
        assert_eq!(result["enabled"], false);
        assert_eq!(result["policy"], serde_json::Value::Null);
        assert_eq!(result["usage"], serde_json::Value::Null);
        assert_eq!(result["history"][0]["from"], 8, "{body}");
        assert_eq!(result["history"][0]["to"], 4, "{body}");
    }

    set(&instance, Some(up_to(4)));
    assert!(view(&instance).history.is_empty());
}

#[test]
fn a_change_still_on_its_way_when_sizing_is_turned_off_is_in_the_history() {
    /// Turned off by its owner while the machine makes a change.
    struct Ended(Machine);
    impl Machines for Ended {
        fn resize(
            &self,
            instance: &InstanceId,
            request: ResizeRequest,
        ) -> Result<ResizeOutcome, ResizeFailure> {
            if request != ResizeRequest::default() {
                set(instance, None);
            }
            self.0.resize(instance, request)
        }

        fn holds(&self, _instance: &InstanceId) -> Option<bool> {
            Some(true)
        }
    }
    let machine = Ended(Machine::with(8));
    let instance = InstanceId::new("b2".repeat(16)).expect("instance");
    set(&instance, Some(up_to(4)));
    for _ in 0..4 {
        tick(&machine, &instance);
    }

    let view = view(&instance);
    assert!(!view.enabled);
    let made: Vec<_> = view.history.iter().map(|change| change.to).collect();
    assert_eq!(
        made,
        [4],
        "one change, and none after sizing was turned off"
    );
}

#[test]
fn the_size_read_right_after_a_change_is_not_the_one_before_it() {
    let (machine, instance) = changed("b3");
    let limit = |instance| view(instance).usage.map(|usage| usage.cpu_limit);
    assert_eq!(limit(&instance), Some(4));

    // A size its owner sets is not in the history, so the one before it is no longer stated.
    let path = format!("/v1/sandboxes/{}/resources", instance.as_str());
    machine.0.lock().expect("one at a time").set(2);
    let request = identified("PATCH", &path, r#"{"cpu_count":2}"#);
    let (status, body) = call(&mut machine.facade(&instance), &request);
    assert_eq!(status, 200, "{body}");
    assert_eq!(limit(&instance), None);
    tick(&machine, &instance);
    assert_eq!(limit(&instance), Some(2));
}
