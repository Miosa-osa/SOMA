//! Restore, destroy and the checkpoint listing, as a control plane reconciling its records sees
//! them (ADR 0093).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma_api::owners::Resource;
use support::{Call, FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call, identified, stating};

const CHECKPOINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OPERATION: &str = "cccccccccccccccccccccccccccccccc";

fn shape(vcpus: u16) -> soma::MachineShape {
    soma::MachineShape::new(vcpus, 2_048, 8_192).expect("shape")
}

#[test]
fn a_restore_that_states_no_shape_or_name_uses_what_the_record_holds() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let owner = soma::MachineName::parse("tenant-a").expect("name");
    facade.checkpoints.recorded_shape = Some(shape(2));
    facade.checkpoints.recorded_name = Some(owner.clone());
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/restore");
    let body = format!(
        r#"{{"operation_id":"{OPERATION}","checkpoint_id":"{CHECKPOINT}","image":"node:22"}}"#
    );

    let (status, answer) = call(&mut facade, &identified("POST", &path, &body));

    assert_eq!(status, 200, "{answer}");
    let expected = soma::LaunchMachineRequest::new(
        soma::OperationId::new(OPERATION).expect("operation"),
        soma::InstanceId::new(FIXTURE_INSTANCE_ID).expect("instance"),
        soma::OciImage::parse("node:22").expect("image"),
        shape(2),
    )
    .with_name(owner);
    assert_eq!(facade.checkpoints.restored, vec![expected]);
}

/// A restore starts a new machine host, which reaps an idle machine unless the restore says not to.
#[test]
fn a_restore_asked_to_keep_the_machine_alive_launches_it_kept() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.recorded_shape = Some(shape(2));
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/restore");
    let body = |keep_alive: &str| {
        format!(
            r#"{{"operation_id":"{OPERATION}","checkpoint_id":"{CHECKPOINT}","image":"node:22"{keep_alive}}}"#
        )
    };

    for field in [r#","keep_alive":true"#, ""] {
        let (status, answer) = call(&mut facade, &identified("POST", &path, &body(field)));
        assert_eq!(status, 200, "{answer}");
    }

    let kept: Vec<bool> = facade
        .checkpoints
        .restored
        .iter()
        .map(soma::LaunchMachineRequest::keep_alive)
        .collect();
    assert_eq!(kept, [true, false]);
}

#[test]
fn a_restore_with_no_shape_stated_or_recorded_never_reaches_the_engine() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/restore");
    let body = format!(
        r#"{{"operation_id":"{OPERATION}","checkpoint_id":"{CHECKPOINT}","image":"node:22"}}"#
    );

    let (status, answer) = call(&mut facade, &identified("POST", &path, &body));

    assert_eq!(status, 404, "{answer}");
    assert_eq!(answer["error"]["code"], "machine_not_found");
    assert!(facade.checkpoints.restored.is_empty());
}

/// The routes exist, so a sandbox that does not is never answered as a route that does not.
#[test]
fn a_fork_or_capture_of_a_sandbox_that_is_not_here_names_the_sandbox_as_missing() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.capture_refusal = Some(soma_local::CheckpointFailure::NotFound);
    let fork = format!(
        r#"{{"operation_id":"{OPERATION}","checkpoint_id":"{CHECKPOINT}","instance_id":"{OTHER}","image":"node:22"}}"#
    );
    let capture = format!(r#"{{"operation_id":"{OPERATION}"}}"#);

    for (route, body) in [("fork", fork), ("checkpoints", capture)] {
        let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/{route}");
        let (status, answer) = call(&mut facade, &identified("POST", &path, &body));
        assert_eq!(status, 404, "{route}: {answer}");
        assert_eq!(answer["error"]["code"], "machine_not_found", "{route}");
    }
}

/// Nobody was told which volume the child has, and nobody owned it, so no route could name it.
#[test]
fn a_fork_names_the_volume_its_child_owns_and_records_whose_it_is() {
    // The volume of a fork into `OTHER`.
    let volume = "681727964193bb032c8ebfc25bdc6975";
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/fork");
    let body = format!(
        r#"{{"operation_id":"{OPERATION}","checkpoint_id":"{CHECKPOINT}","instance_id":"{OTHER}","image":"node:22","name":"child"}}"#
    );
    let facade = |copies: bool| {
        let mut facade = FakeFacade::new(Mode::Succeed);
        facade.checkpoints.recorded_shape = Some(shape(2));
        facade.checkpoints.forked_volume = copies.then(|| volume.to_owned());
        facade
            .owners
            .claim(Resource::Sandbox, FIXTURE_INSTANCE_ID, "tenant-a")
            .expect("the source's owner");
        facade
    };
    let fork = as_tenant("tenant-a", "POST", &path, &body);
    let owner = |facade: &FakeFacade| facade.owners.owner(Resource::Volume, volume).expect("read");

    let mut durable = facade(true);
    for sent in ["first", "again"] {
        let (status, answer) = call(&mut durable, &fork);
        assert_eq!(status, 200, "{sent}: {answer}");
        assert_eq!(
            answer["result"]["volume"],
            serde_json::json!({"volume_id": volume, "state": "attached", "device": "vdc"}),
            "{sent}"
        );
    }
    assert_eq!(owner(&durable).as_deref(), Some("tenant-a"));

    // After a reboot nothing says whose the volume of an earlier fork is.
    let mut forgotten = facade(true);
    forgotten.owned = durable.owned.clone();
    let (status, answer) = call(&mut forgotten, &fork);
    assert_eq!(status, 200, "{answer}");
    assert!(answer["result"].get("volume").is_none(), "{answer}");
    assert_eq!(owner(&forgotten), None);

    let mut without = facade(false);
    let (status, answer) = call(&mut without, &fork);
    assert_eq!(status, 200, "{answer}");
    assert!(answer["result"].get("volume").is_none(), "{answer}");
    assert_eq!(owner(&without), None);

    // The host could not prove the machine gone, so it kept the copy, and the tenant can end it.
    let mut failed = facade(true);
    let failure = soma::ManagedFailure::Backend(soma::BackendFailureKind::Unavailable);
    failed.launch_meanwhile = Some(Box::new(|| Some(failure)));
    let (status, answer) = call(&mut failed, &fork);
    assert_ne!(status, 200, "{answer}");
    assert_eq!(owner(&failed).as_deref(), Some("tenant-a"));
}

#[test]
fn a_destroy_that_kept_checkpoints_names_them() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.publish(CHECKPOINT);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");

    let (status, answer) = call(&mut facade, &identified("DELETE", &path, ""));

    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["result"]["state"], "destroyed");
    let retained = &answer["result"]["retained_checkpoints"];
    assert_eq!(retained[0]["checkpoint_id"], CHECKPOINT);
    assert_eq!(
        retained[0]["state_digest"],
        format!("sha256:{}", "2".repeat(64))
    );
    assert!(facade.checkpoints.discarded.is_empty());
}

#[test]
fn a_destroy_asked_to_discard_checkpoints_removes_each_before_the_sandbox() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.publish(CHECKPOINT);
    facade.checkpoints.publish(OTHER);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");

    let (status, answer) = call(
        &mut facade,
        &identified("DELETE", &path, r#"{"discard_checkpoints":true}"#),
    );

    assert_eq!(status, 200, "{answer}");
    assert_eq!(facade.checkpoints.discarded.len(), 2);
    assert_eq!(facade.calls, vec![Call::Destroy]);
    assert_eq!(
        answer["result"]["retained_checkpoints"],
        serde_json::json!([])
    );
}

#[test]
fn a_destroy_never_says_nothing_was_kept_while_a_discarded_checkpoint_is_still_on_the_host() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.unfinished_discard = true;
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");

    let (status, answer) = call(
        &mut facade,
        &identified("DELETE", &path, r#"{"discard_checkpoints":true}"#),
    );

    assert_eq!(status, 503, "{answer}");
    assert_eq!(answer["error"]["code"], "checkpoint_discard_unconfirmed");
    assert!(facade.calls.is_empty(), "the destroy never started");

    let (status, answer) = call(&mut facade, &identified("DELETE", &path, ""));

    assert_eq!(status, 200, "{answer}");
    assert!(
        answer["result"].get("retained_checkpoints").is_none(),
        "an empty list would say the host holds nothing: {answer}"
    );
}

#[test]
fn the_checkpoint_listing_answers_each_published_receipt() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.publish(CHECKPOINT);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/checkpoints");

    let (status, answer) = call(&mut facade, &identified("GET", &path, ""));

    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["operation"], "sandbox.checkpoint.list");
    assert_eq!(answer["result"]["instance_id"], FIXTURE_INSTANCE_ID);
    let listed = &answer["result"]["checkpoints"];
    assert_eq!(listed.as_array().map(Vec::len), Some(1));
    assert_eq!(listed[0]["checkpoint_id"], CHECKPOINT);
    assert_eq!(listed[0]["memory_bytes"], 4096);
    assert_eq!(
        listed[0]["state_digest"],
        format!("sha256:{}", "2".repeat(64))
    );
}

/// A facade that cannot list checkpoints cannot say there are none. A destroy asked to discard
/// them is refused before it starts, and one that was not leaves the list out of its answer.
#[test]
fn a_facade_that_cannot_list_checkpoints_never_says_there_are_none() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.unlisted = true;
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");

    for refused in [
        identified("GET", &format!("{path}/checkpoints"), ""),
        identified("DELETE", &path, r#"{"discard_checkpoints":true}"#),
    ] {
        let (status, answer) = call(&mut facade, &refused);
        assert_eq!(status, 409, "{answer}");
        assert_eq!(answer["error"]["code"], "checkpoint_unsupported");
        assert_eq!(answer["error"]["retryable"], false);
    }
    assert!(facade.calls.is_empty(), "the destroy never started");

    let (status, answer) = call(&mut facade, &identified("DELETE", &path, ""));
    assert_eq!(status, 200, "{answer}");
    assert!(answer["result"].get("retained_checkpoints").is_none());
}

/// answered `checkpoint_refused` before each cause had a code. A caller that states no API
/// version, or one before the codes, matches on that and is still sent it.
#[test]
fn a_capture_refusal_is_named_as_the_callers_api_version_names_it() {
    use soma_local::CheckpointFailure::{MemoryPlugged, Paused, VolumeNotAttached};
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/checkpoints");
    let body = format!(r#"{{"operation_id":"{OPERATION}"}}"#);
    for (cause, named) in [
        (Paused, "sandbox_paused"),
        (MemoryPlugged, "memory_plugged"),
        (VolumeNotAttached, "volume_not_attached"),
    ] {
        let answered = |request: &str| {
            let mut facade = FakeFacade::new(Mode::Succeed);
            facade.checkpoints.capture_refusal = Some(cause);
            let (status, answer) = call(&mut facade, request);
            let error = &answer["error"];
            (status, error["code"].clone(), error["retryable"].clone())
        };
        let before = (409, "checkpoint_refused".into(), false.into());
        assert_eq!(answered(&identified("POST", &path, &body)), before);
        assert_eq!(answered(&stating("1.17", "POST", &path, &body)), before);
        assert_eq!(
            answered(&stating("1.18", "POST", &path, &body)),
            (409, named.into(), false.into())
        );
    }
}
