//! Whose the volume is that a fork makes for its child, whatever becomes of the fork.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::sync::mpsc::channel;

use soma_api::{
    owners::{Owners, Resource},
    retention::TerminalRecords as _,
    volumes::VolumeFailure,
};
use soma_hostd::FailureCode;
use support::{Call, FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call};

const TENANT: &str = "tenant-a";
const CHECKPOINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn shape() -> soma::MachineShape {
    soma::MachineShape::new(2, 2_048, 8_192).expect("shape")
}

/// The volume of a fork into `child`.
fn volume(child: &str) -> String {
    let child = soma_hostd::InstanceId::from_hex(child).expect("instance");
    soma_hostd::VolumeId::of_fork(child).expect("volume").hex()
}

/// A service whose source sandbox has a checkpoint with a durable volume. Each test forks into a
/// `child` of its own, because the tests of one process hold the identities they launch together.
fn service(owners: Owners, child: &str) -> FakeFacade {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.checkpoints.recorded_shape = Some(shape());
    facade.checkpoints.publish(CHECKPOINT);
    facade.checkpoints.forked_volume = Some(volume(child));
    facade.owners = owners;
    let source = facade
        .owners
        .claim(Resource::Sandbox, FIXTURE_INSTANCE_ID, TENANT);
    source.expect("the source's owner");
    facade
}

fn fork(facade: &mut FakeFacade, child: &str) -> (u16, serde_json::Value) {
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/fork");
    let body = format!(
        r#"{{"operation_id":"{}","checkpoint_id":"{CHECKPOINT}","instance_id":"{child}","image":"node:22","name":"child"}}"#,
        "c".repeat(32)
    );
    call(facade, &as_tenant(TENANT, "POST", &path, &body))
}

/// The status of the tenant's destroy of the child's volume.
fn destroy(facade: &mut FakeFacade, child: &str) -> u16 {
    let id = "d".repeat(32);
    let body = format!(
        r#"{{"operation_id":"{id}","instance_id":"{child}","volume_id":"{}","request_fingerprint":"{id}{id}"}}"#,
        volume(child)
    );
    let destroy = as_tenant(TENANT, "POST", "/v1/volumes/destroy", &body);
    call(facade, &destroy).0
}

/// The recorded owners of the child and of its volume.
fn owners(facade: &FakeFacade, child: &str) -> [Option<String>; 2] {
    [
        (Resource::Sandbox, child.to_owned()),
        (Resource::Volume, volume(child)),
    ]
    .map(|(resource, of)| facade.owners.owner(resource, &of).expect("read"))
}

fn ours() -> [Option<String>; 2] {
    [(); 2].map(|()| Some(TENANT.to_owned()))
}

/// Nobody was told which volume the child has, and nobody owned it, so no route could name it.
#[test]
fn a_fork_names_the_volume_its_child_owns_and_records_whose_it_is() {
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    // Pinned, because a caller of a host that does not name the volume derives it.
    let volume = "681727964193bb032c8ebfc25bdc6975";
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/fork");
    let body = format!(
        r#"{{"operation_id":"{OTHER}","checkpoint_id":"{CHECKPOINT}","instance_id":"{OTHER}","image":"node:22","name":"child"}}"#
    );
    let facade = |copies: bool| {
        let mut facade = FakeFacade::new(Mode::Succeed);
        facade.checkpoints.recorded_shape = Some(shape());
        facade.checkpoints.publish(CHECKPOINT);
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

    // After a reboot nothing says whose the volume of an earlier fork is, until the same fork is
    // served again. A volume that is recorded as another tenant's stays that tenant's.
    for recorded in [None, Some("tenant-b")] {
        let mut forgotten = facade(true);
        forgotten.owned = durable.owned.clone();
        if let Some(tenant) = recorded {
            let claimed = forgotten.owners.claim(Resource::Volume, volume, tenant);
            claimed.expect("the volume's owner");
        }
        let (status, answer) = call(&mut forgotten, &fork);
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["result"].get("volume").is_some(), recorded.is_none());
        let expected = recorded.unwrap_or("tenant-a");
        assert_eq!(owner(&forgotten).as_deref(), Some(expected));
    }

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

/// The copy itself needs the daemon. Without its answer the fork was launched with no owner
/// recorded, and the copy could be neither detached nor destroyed, also when the fork failed.
#[test]
fn a_fork_whose_volume_cannot_be_recorded_is_refused_before_it_begins() {
    const CHILD: &str = "77777777777777777777777777777777";
    let mut facade = service(Owners::in_memory(), CHILD);
    let answers = &mut facade.checkpoints.owned_answers;
    answers.push_back(Err(VolumeFailure::Transport));
    let (status, answer) = fork(&mut facade, CHILD);
    assert_eq!(status, 503, "{answer}");
    assert_eq!(answer["error"]["retryable"], true);
    assert!(!facade.calls.contains(&Call::Launch), "it was launched");
    assert_eq!(owners(&facade, CHILD), [None, None]);

    let (status, answer) = fork(&mut facade, CHILD);
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["result"]["volume"]["volume_id"], volume(CHILD));
    assert!(facade.calls.contains(&Call::Launch));
    assert_eq!(owners(&facade, CHILD), ours());

    // One that would be made under a record of another tenant would be that tenant's.
    let mut taken = service(Owners::in_memory(), CHILD);
    let claimed = taken
        .owners
        .claim(Resource::Volume, &volume(CHILD), "tenant-b");
    claimed.expect("the volume's owner");
    assert_eq!(fork(&mut taken, CHILD).0, 409);
    assert!(!taken.calls.contains(&Call::Launch), "it was launched");
    assert_eq!(owners(&taken, CHILD), [None, Some("tenant-b".to_owned())]);
}

/// The machine host died while the daemon was copying, so the copy is attached to the child after
/// the fork has failed. The owner was forgotten because there was no volume yet.
#[test]
fn a_failed_fork_keeps_its_owner_until_no_copy_can_come_any_more() {
    const CHILD: &str = "88888888888888888888888888888888";
    let copying = || Err(VolumeFailure::Refused(FailureCode::VolumeBusy as u16));
    let failed = || {
        let mut facade = service(Owners::in_memory(), CHILD);
        facade.launch_meanwhile = Some(Box::new(|| {
            Some(soma::ManagedFailure::Backend(
                soma::BackendFailureKind::Unavailable,
            ))
        }));
        facade
            .checkpoints
            .owned_answers
            .extend([Ok(None), Ok(None), copying()]);
        assert_eq!(fork(&mut facade, CHILD).0, 503);
        assert_eq!(owners(&facade, CHILD), ours(), "still copying");
        facade
    };

    let mut arrived = failed();
    arrived.reconcile_owners(&mut None);
    assert_eq!(owners(&arrived, CHILD), ours(), "bound to the child");
    assert_eq!(destroy(&mut arrived, CHILD), 200);
    assert_eq!(owners(&arrived, CHILD)[1], None);

    let mut never = failed();
    never.owned = None;
    never.reconcile_owners(&mut None);
    assert_eq!(
        owners(&never, CHILD),
        [None, None],
        "nothing is left on file"
    );
}

/// After a reboot the owner records are gone and the volumes are not, and any tenant can name the
/// child of another tenant's earlier fork.
#[test]
fn a_fork_never_takes_a_volume_that_was_there_for_somebody_else() {
    const CHILD: &str = "66666666666666666666666666666666";
    let mut bound = service(Owners::in_memory(), CHILD);
    assert_eq!(fork(&mut bound, CHILD).0, 200);

    // This checkpoint has no volume, so nothing compared the child's volume with the fork.
    let mut diskless = service(Owners::in_memory(), CHILD);
    diskless.checkpoints.forked_volume = None;
    diskless.owned = bound.owned.clone();
    let (status, answer) = fork(&mut diskless, CHILD);
    assert_eq!(status, 200, "{answer}");
    assert!(answer["result"].get("volume").is_none(), "{answer}");
    assert_eq!(owners(&diskless, CHILD), [Some(TENANT.to_owned()), None]);

    // The volume was moved to another sandbox, so the child has none and the name is taken.
    let mut moved = service(Owners::in_memory(), CHILD);
    moved.checkpoints.gone = Some(false);
    assert_eq!(fork(&mut moved, CHILD).0, 409);
    assert!(!moved.calls.contains(&Call::Launch), "it was launched");
    assert_eq!(owners(&moved, CHILD)[1], None);
}

/// Two forks sent at once: the one that is refused had recorded the owner the other relies on.
#[test]
fn a_repeat_that_is_refused_leaves_the_fork_at_work_the_owner_of_its_volume() {
    const CHILD: &str = "99999999999999999999999999999999";
    let root = std::env::temp_dir().join(format!("soma-fork-volume-{}", std::process::id()));
    let _absent = std::fs::remove_dir_all(&root);
    let mut refused = service(Owners::in_directory(root.clone()), CHILD);
    let mut at_work = service(Owners::in_directory(root.clone()), CHILD);
    let (started, at_launch) = channel();
    let (end, ended) = channel::<()>();
    let (reply, replied) = channel();
    at_work.launch_meanwhile = Some(Box::new(move || {
        started.send(()).expect("the test waits");
        ended.recv().expect("the test ends it");
        None
    }));
    refused.launch_meanwhile = Some(Box::new(move || {
        std::thread::spawn(move || reply.send(fork(&mut at_work, CHILD)));
        at_launch.recv().expect("the other launch is at work");
        Some(soma::ManagedFailure::Backend(
            soma::BackendFailureKind::ResourceConflict,
        ))
    }));
    // The volume is not there yet, for whoever asks.
    refused
        .checkpoints
        .owned_answers
        .extend([Ok(None), Ok(None), Ok(None)]);
    assert_ne!(fork(&mut refused, CHILD).0, 200);
    assert_eq!(owners(&refused, CHILD), ours());

    end.send(()).expect("the other launch waits");
    let (status, body) = replied.recv().expect("answered");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["volume"]["volume_id"], volume(CHILD));
    assert_eq!(owners(&refused, CHILD), ours());
    std::fs::remove_dir_all(&root).expect("the owner records were on disk");
}
