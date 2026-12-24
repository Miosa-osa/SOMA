//! An attach the host has not accepted proves nothing about whose volume it names.
//!
//! The host daemon compares the tenant of an attach with the volume's own record, and finds the
//! volume of a detach, a destroy or a start by the Instance alone. Those are therefore authorized
//! by the service's owner records, which a reboot clears.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{sync::mpsc::channel, time::Duration};

use soma_api::owners::{Owners, Resource};
use soma_hostd::FailureCode;
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-desktop-proof";
const OTHER: &str = "wl-edge-other";
const VOLUME: &str = "759e3025aa11bb22cc33dd44ee55ff66";

fn volume_body(digit: &str) -> String {
    let id = digit.repeat(32);
    format!(
        r#"{{"operation_id":"{id}","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{VOLUME}","request_fingerprint":"{id}{id}","size_class_gib":10,"generation_id":"{id}{id}","tenant":"{OTHER}"}}"#
    )
}

/// While the host still works on another tenant's attach, that tenant can neither destroy, detach,
/// read nor start on the volume, and what the attach leaves is what the host decided.
#[test]
fn an_attach_in_flight_authorizes_nothing_until_the_host_accepts_it() {
    for refused in [true, false] {
        let root = std::env::temp_dir().join(format!(
            "soma-volume-claim-{refused}-{}",
            std::process::id()
        ));
        let _absent = std::fs::remove_dir_all(&root);
        let service = || {
            let mut facade = FakeFacade::new(Mode::Succeed);
            facade.owners = Owners::in_directory(root.clone());
            facade
        };
        let mut second = service().with_volume_binding(VOLUME, "/srv/soma/volumes/7/volume.img");
        let (answer, answered) = channel();
        let mut first = service();
        let meanwhile = move || {
            let create = format!(
                r#"{{"image":"node:22","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{VOLUME}"}}"#
            );
            let read = format!("/v1/volumes/{VOLUME}");
            for (method, path, body) in [
                ("POST", "/v1/volumes/destroy", volume_body("2")),
                ("POST", "/v1/volumes/detach", volume_body("3")),
                ("GET", read.as_str(), String::new()),
                ("POST", "/v1/sandboxes", create),
            ] {
                let (status, body) = call(&mut second, &as_tenant(OTHER, method, path, &body));
                assert_eq!(status, 404, "{method} {path}: {body}");
                assert_eq!(body["error"]["code"], "VolumeMissing");
            }
            answer
                .send((second.volume_operations.len(), second.volume_calls.len()))
                .expect("the test waits");
            refused.then_some(FailureCode::VolumeBusy)
        };
        first.volume_meanwhile = Some(Box::new(meanwhile));

        let attach = as_tenant(OTHER, "POST", "/v1/volumes/attach", &volume_body("1"));
        let (status, body) = call(&mut first, &attach);
        assert_eq!(status, if refused { 409 } else { 200 }, "{body}");
        assert_eq!(answered.recv().expect("ran"), (0, 0), "the host was asked");
        assert_eq!(
            first.owners.owner(Resource::Volume, VOLUME).expect("read"),
            (!refused).then(|| OTHER.to_owned())
        );
        std::fs::remove_dir_all(&root).expect("the owner records were on disk");
    }
}

/// The daemon repairs a volume only after it found the caller to be its tenant. The records are
/// gone after a reboot, and a tenant whose damaged volume was refused could not destroy it: every
/// attach was refused and every destroy answered that it owns no such volume.
#[test]
fn a_volume_too_damaged_to_attach_can_still_be_destroyed_by_its_tenant() {
    for (refusal, exists, owned) in [
        (FailureCode::VolumeFsckFailed, true, true),
        (FailureCode::VolumeRepairRefused, true, true),
        // The attach failed to create it.
        (FailureCode::VolumeFsckFailed, false, false),
        // Said before the daemon has compared anything the caller could not have guessed.
        (FailureCode::VolumeBusy, true, false),
    ] {
        let mut facade = FakeFacade::new(Mode::Succeed);
        facade.volume_bound = exists.then(|| (VOLUME.to_owned(), FIXTURE_INSTANCE_ID.to_owned()));
        facade.volume_meanwhile = Some(Box::new(move || Some(refusal)));
        let attach = as_tenant(OTHER, "POST", "/v1/volumes/attach", &volume_body("1"));
        let (status, body) = call(&mut facade, &attach);
        assert_ne!(status, 200, "{body}");
        assert_eq!(
            facade.owners.owner(Resource::Volume, VOLUME).expect("read"),
            owned.then(|| OTHER.to_owned()),
            "{refusal:?} {exists}"
        );

        let destroy = as_tenant(OTHER, "POST", "/v1/volumes/destroy", &volume_body("2"));
        let (status, body) = call(&mut facade, &destroy);
        assert_eq!(status, if owned { 200 } else { 404 }, "{body}");
    }
}

/// An attach that creates a volume anew while the destroy of the old one is still being answered.
/// The destroy used to forget the owner the attach had just recorded, and the tenant could then
/// neither destroy nor detach the volume it had been given.
#[test]
fn an_attach_beside_a_destroy_of_the_same_volume_keeps_its_owner() {
    let root = std::env::temp_dir().join(format!("soma-volume-beside-{}", std::process::id()));
    let _absent = std::fs::remove_dir_all(&root);
    let owners = Owners::in_directory(root.clone());
    let mut destroying = FakeFacade::new(Mode::Succeed);
    destroying.owners = Owners::in_directory(root.clone());
    let claimed = owners.claim(Resource::Volume, VOLUME, OTHER);
    claimed.expect("claim");
    let (answer, answered) = channel();
    let attaching = Owners::in_directory(root.clone());
    destroying.volume_meanwhile = Some(Box::new(move || {
        let (ended, end) = channel();
        std::thread::spawn(move || {
            let mut facade = FakeFacade::new(Mode::Succeed);
            facade.owners = attaching;
            let attach = as_tenant(OTHER, "POST", "/v1/volumes/attach", &volume_body("1"));
            let _ignored = answer.send(call(&mut facade, &attach).0);
            let _ignored = ended.send(());
        });
        // An attach that does not wait for this destroy ends in here, whatever the machine's
        // load does to the length of this wait.
        let _waited = end.recv_timeout(Duration::from_millis(300));
        None
    }));

    let destroy = as_tenant(OTHER, "POST", "/v1/volumes/destroy", &volume_body("2"));
    let (status, body) = call(&mut destroying, &destroy);
    assert_eq!(status, 200, "{body}");
    let attached = answered.recv_timeout(Duration::from_secs(20));
    assert_eq!(attached, Ok(200), "the attach follows the destroy");
    let owner = owners.owner(Resource::Volume, VOLUME).expect("read");
    assert_eq!(owner.as_deref(), Some(OTHER));
    std::fs::remove_dir_all(&root).expect("the owner records were on disk");
}

/// A sandbox under an identity another tenant's volume is bound to ends without touching or naming
/// that volume.
#[test]
fn ending_a_sandbox_leaves_a_volume_that_is_not_the_callers_alone() {
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");
    for recorded in [None, Some(OTHER), Some(OWNER)] {
        for (method, path) in [("POST", format!("{path}/stop")), ("DELETE", path.clone())] {
            let mut facade = FakeFacade::new(Mode::Succeed).with_owned_volume(VOLUME, "attached");
            let owners = &facade.owners;
            let claimed = owners.claim(Resource::Sandbox, FIXTURE_INSTANCE_ID, OWNER);
            claimed.expect("claim");
            if let Some(tenant) = recorded {
                owners
                    .claim(Resource::Volume, VOLUME, tenant)
                    .expect("claim");
            }
            let (status, body) = call(&mut facade, &as_tenant(OWNER, method, &path, "{}"));
            assert_eq!(status, 200, "{body}");
            let own = recorded == Some(OWNER);
            assert_eq!(facade.volume_operations.len(), usize::from(own));
            assert!(own || !body.to_string().contains(VOLUME), "{body}");
        }
    }
}

/// An attach, or a create, that took a sandbox's identity and then failed while another create of
/// the same tenant is at work on it. It used to forget the owner that create relies on, and the
/// sandbox then answered nobody but the platform.
#[test]
fn a_failure_beside_a_create_of_the_same_sandbox_keeps_its_owner() {
    for (name, path) in [
        ("attach", "/v1/volumes/attach"),
        ("create", "/v1/sandboxes"),
    ] {
        let root = std::env::temp_dir().join(format!("soma-beside-{name}-{}", std::process::id()));
        let _absent = std::fs::remove_dir_all(&root);
        let service = || {
            let mut facade = FakeFacade::new(Mode::Succeed);
            facade.owners = Owners::in_directory(root.clone());
            facade
        };
        let instance = "e".repeat(32);
        let create = format!(r#"{{"image":"node:22","instance_id":"{instance}"}}"#);
        let body = if name == "attach" {
            volume_body("1").replace(FIXTURE_INSTANCE_ID, &instance)
        } else {
            create.clone()
        };
        let mut creating = service();
        let (launching, launched) = channel();
        let (failed, first_failed) = channel::<()>();
        creating.launch_meanwhile = Some(Box::new(move || {
            launching.send(()).expect("the first waits");
            let _ended = first_failed.recv();
            None
        }));
        let (answer, answered) = channel();
        let meanwhile = move || {
            std::thread::spawn(move || {
                let sent = as_tenant(OTHER, "POST", "/v1/sandboxes", &create);
                let _ignored = answer.send(call(&mut creating, &sent));
            });
            launched.recv().expect("the create reached its launch");
        };
        let mut first = service();
        if name == "attach" {
            first.volume_meanwhile = Some(Box::new(move || {
                meanwhile();
                Some(FailureCode::VolumeBusy)
            }));
        } else {
            first.launch_meanwhile = Some(Box::new(move || {
                meanwhile();
                Some(soma::ManagedFailure::State(
                    soma::ManagedStateError::OperationConflict,
                ))
            }));
        }

        let (status, body) = call(&mut first, &as_tenant(OTHER, "POST", path, &body));
        assert_eq!(status, 409, "{name}: {body}");
        drop(first);
        drop(failed);
        let (status, body) = answered.recv().expect("the create ends");
        assert_eq!(status, 201, "{name}: {body}");
        let owner = service().owners.owner(Resource::Sandbox, &instance);
        assert_eq!(owner.expect("read").as_deref(), Some(OTHER), "{name}");
        std::fs::remove_dir_all(&root).expect("the owner records were on disk");
    }
}

/// A failed attach whose sandbox another attach of the same tenant relies on, at work or answered.
/// It used to forget the owner, and another tenant could then take the identity that volume is
/// bound to. A volume of another tenant keeps nobody the owner.
#[test]
fn a_failed_attach_keeps_the_owner_another_attached_volume_relies_on() {
    let other_volume = "a".repeat(32);
    for (name, digit, at_work, whose, kept) in [
        ("at-work", "b", true, None, true),
        ("answered", "c", false, Some(OTHER), true),
        ("anothers", "d", false, Some(OWNER), false),
    ] {
        // One identity per case: what another test of this process holds keeps its owner too.
        let instance = digit.repeat(32);
        let body = |id: &str| volume_body(id).replace(FIXTURE_INSTANCE_ID, &instance);
        let root = std::env::temp_dir().join(format!("soma-two-{name}-{}", std::process::id()));
        let _absent = std::fs::remove_dir_all(&root);
        let service = || {
            let mut facade = FakeFacade::new(Mode::Succeed);
            facade.owners = Owners::in_directory(root.clone());
            facade
        };
        let (mut first, mut second) = (service(), service());
        if let Some(tenant) = whose {
            first = first.with_owned_volume(&other_volume, "attached");
            let claimed = first.owners.claim(Resource::Volume, &other_volume, tenant);
            claimed.expect("claim");
        }
        let (reached, waiting) = channel();
        let (failed, first_failed) = channel::<()>();
        let (answer, answered) = channel();
        second.volume_meanwhile = Some(Box::new(move || {
            reached.send(()).expect("the first waits");
            let _ended = first_failed.recv();
            None
        }));
        let other = body("2").replace(VOLUME, &other_volume);
        first.volume_meanwhile = Some(Box::new(move || {
            if at_work {
                std::thread::spawn(move || {
                    let attach = as_tenant(OTHER, "POST", "/v1/volumes/attach", &other);
                    let _ignored = answer.send(call(&mut second, &attach).0);
                });
                waiting.recv().expect("the second reached the host");
            }
            Some(FailureCode::VolumeBusy)
        }));

        let attach = as_tenant(OTHER, "POST", "/v1/volumes/attach", &body("1"));
        assert_eq!(call(&mut first, &attach).0, 409, "{name}");
        drop(failed);
        if at_work {
            assert_eq!(answered.recv().expect("the second ends"), 200);
        }
        let owner = first.owners.owner(Resource::Sandbox, &instance);
        assert_eq!(owner.expect("read").is_some(), kept, "{name}");
        std::fs::remove_dir_all(&root).expect("the owner records were on disk");
    }
}
