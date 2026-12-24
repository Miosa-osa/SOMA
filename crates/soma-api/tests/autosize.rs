//! What becomes of a sandbox's sizing range while the sandbox cannot be read, and of its size when
//! it could not be suspended.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::autosize::{Machines, Policy, remember_in, set, view};
use soma_api::facade::SandboxFacade as _;
use soma_local::{
    CpuResize, DimensionState, MemoryResize, ResizeFailure, ResizeOutcome, ResizeRequest,
};
use support::{Call, FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified, stating};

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

#[test]
fn a_range_is_kept_while_the_host_holds_the_stopped_sandbox_and_dropped_after() {
    let instance = InstanceId::new("6".repeat(32)).expect("instance");
    let policy = Policy {
        min_cpu: 1,
        max_cpu: 8,
        min_memory_mb: 2_048,
        max_memory_mb: 16_384,
    };
    set(&instance, Some(policy));
    let stopped = SandboxEntry::new(
        instance.clone(),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Absent,
    );

    let mut facade = FakeFacade::new(Mode::Succeed).holding(vec![stopped]);
    facade.stopped = true;
    tick(&mut facade, &instance);
    assert_eq!(view(&instance).policy, Some(policy));

    let mut facade = facade.holding(Vec::new());
    tick(&mut facade, &instance);
    assert!(!view(&instance).enabled);
}

#[test]
fn a_sandbox_that_could_not_be_reached_is_not_reported_as_gone() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/autosize");
    let (status, body) = call(&mut facade, &identified("GET", &path, ""));
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["retryable"], true);
}

/// The controller keeps a stopped sandbox's range, so its owner must be able to see it and to
/// turn it off without starting the sandbox first.
#[test]
fn a_stopped_sandboxs_range_can_be_read_and_turned_off_but_not_set() {
    let instance = InstanceId::new(FIXTURE_INSTANCE_ID).expect("instance");
    set(
        &instance,
        Some(Policy {
            min_cpu: 1,
            max_cpu: 4,
            min_memory_mb: 1_024,
            max_memory_mb: 4_096,
        }),
    );
    let stopped = SandboxEntry::new(
        instance.clone(),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Absent,
    );
    let mut facade = FakeFacade::new(Mode::Succeed).holding(vec![stopped]);
    facade.stopped = true;
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/autosize");

    let (status, body) = call(&mut facade, &identified("GET", &path, ""));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["policy"]["max_cpu"], 4);

    let (status, body) = call(&mut facade, &identified("PUT", &path, r#"{"max_cpu":2}"#));
    assert_eq!(status, 409, "{body}");
    assert_eq!(view(&instance).policy.map(|policy| policy.max_cpu), Some(4));

    let (status, body) = call(
        &mut facade,
        &identified("PUT", &path, r#"{"enabled":false}"#),
    );
    assert_eq!(status, 200, "{body}");
    assert!(!view(&instance).enabled);

    // One the host no longer holds at all is still gone.
    let mut facade = facade.holding(Vec::new());
    let (status, _) = call(&mut facade, &identified("GET", &path, ""));
    assert_eq!(status, 404);
}

/// A suspension turns automatic sizing off for the capture. One that gave up waiting for its
/// sandbox captured nothing, so the sandbox keeps running under the range it had.
#[test]
fn a_suspension_that_gave_up_waiting_gives_the_range_back() {
    let instance = InstanceId::new("7".repeat(32)).expect("instance");
    let policy = Policy {
        min_cpu: 1,
        max_cpu: 4,
        min_memory_mb: 1_024,
        max_memory_mb: 4_096,
    };
    set(&instance, Some(policy));
    let mut facade = FakeFacade::new(Mode::TurnBusy);
    let path = format!("/v1/sandboxes/{}/suspend", instance.as_str());

    let (status, body) = call(&mut facade, &stating("1.18", "POST", &path, ""));

    assert_eq!(status, 429, "{body}");
    assert_eq!(view(&instance).policy, Some(policy));
}

/// A sandbox that booted with 1 GiB of the 8 it may have, and has `plugged_mb` more.
fn holding(plugged_mb: u64) -> ResizeOutcome {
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
            plugged_mb,
            total_mb: 1_024 + plugged_mb,
            booted_mb: 1_024,
            ceiling_mb: 8_192,
            reason: None,
        },
    }
}

/// What a refused suspension asks of the memory of a sandbox that holds `plugged_mb`, in order.
fn asked_around_a_refusal(plugged_mb: u64) -> Vec<Option<u64>> {
    asked_while(&format!("e{plugged_mb:031x}"), plugged_mb, || {})
}

/// The same for the sandbox `instance`, when `meanwhile` happens after the suspension began.
fn asked_while(
    instance: &str,
    plugged_mb: u64,
    meanwhile: impl FnOnce() + Send + 'static,
) -> Vec<Option<u64>> {
    let mut facade = FakeFacade::new(Mode::Succeed).resizing(holding(plugged_mb));
    facade.resize_meanwhile = Some(Box::new(meanwhile));
    let path = format!("/v1/sandboxes/{instance}/suspend");
    let (status, body) = call(&mut facade, &identified("POST", &path, ""));
    assert_eq!(status, 501, "{body}");
    facade
        .calls
        .iter()
        .filter_map(|call| match call {
            Call::Resize(ResizeRequest { memory_mb, .. }) => Some(*memory_mb),
            _ => None,
        })
        .collect()
}

#[test]
fn a_grown_sandbox_that_was_not_suspended_is_given_its_memory_back() {
    assert_eq!(
        asked_around_a_refusal(3_072),
        [None, Some(1_024), Some(4_096)]
    );
}

/// The report does not show an offer the guest never took, which a suspension refuses too.
#[test]
fn a_suspension_withdraws_memory_that_was_offered_and_never_plugged() {
    assert_eq!(asked_around_a_refusal(0), [None, Some(1_024)]);
}

/// What the owner sets while a suspension is at work stands when the suspension is refused, and
/// the range is on disk throughout, for a service that is restarted in between.
#[test]
fn what_the_owner_sets_while_a_suspension_waits_is_not_undone_by_its_refusal() {
    let root = std::env::temp_dir().join(format!("soma-autosize-owner-{}", std::process::id()));
    let _absent = std::fs::remove_dir_all(&root);
    let saved = root.join("autosize.json");
    remember_in(saved.clone());
    let policy = Policy {
        min_cpu: 1,
        max_cpu: 1,
        min_memory_mb: 1_024,
        max_memory_mb: 8_192,
    };
    // What the owner sends meanwhile, what the host makes of a memory size, what the refused
    // suspension then asks for, and whether the sandbox still has its range.
    let given_back = vec![None, Some(1_024), Some(4_096)];
    let left_alone = vec![None, Some(1_024)];
    let owners = vec![None, Some(1_024), Some(8_192)];
    for (digit, sent, state, asked, sized) in [
        ("a", None, None, &given_back, true),
        (
            "b",
            Some(("PUT", "autosize", r#"{"enabled":false}"#)),
            None,
            &given_back,
            false,
        ),
        (
            "c",
            Some(("PATCH", "resources", r#"{"memory_mb":1024}"#)),
            Some(DimensionState::Unchanged),
            &left_alone,
            true,
        ),
        (
            "d",
            Some(("PATCH", "resources", r#"{"memory_mb":9999999}"#)),
            Some(DimensionState::Failed),
            &given_back,
            true,
        ),
        // Served before the suspension's own shrink, which takes it away again.
        (
            "f",
            Some(("PATCH", "resources", r#"{"memory_mb":8192}"#)),
            Some(DimensionState::AppliedLive),
            &owners,
            true,
        ),
    ] {
        let name = digit.repeat(32);
        let instance = InstanceId::new(name.clone()).expect("instance");
        set(&instance, Some(policy));
        let (saved, during) = (saved.clone(), instance.clone());
        let meanwhile = move || {
            let on_disk = std::fs::read_to_string(&saved).expect("saved");
            assert!(on_disk.contains(during.as_str()), "{on_disk}");
            let mut outcome = holding(3_072);
            outcome.memory.state = state.unwrap_or(DimensionState::Unchanged);
            let mut facade = FakeFacade::new(Mode::Succeed).resizing(outcome);
            tick(&mut facade, &during);
            assert!(facade.calls.is_empty(), "automatic sizing rests");
            if let Some((method, route, body)) = sent {
                let path = format!("/v1/sandboxes/{}/{route}", during.as_str());
                let (status, body) = call(&mut facade, &identified(method, &path, body));
                let refused = state == Some(DimensionState::Failed);
                assert_eq!(status, if refused { 409 } else { 200 }, "{body}");
            }
        };
        assert_eq!(&asked_while(&name, 3_072, meanwhile), asked, "{sent:?}");
        assert_eq!(view(&instance).enabled, sized, "{sent:?}");
    }
    // Every other test of this process saves its ranges here too, so one may be doing it now.
    let _cleaned = std::fs::remove_dir_all(&root);
}
