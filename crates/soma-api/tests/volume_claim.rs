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
    owners
        .claim(Resource::Volume, VOLUME, OTHER)
        .expect("claim");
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
            owners
                .claim(Resource::Sandbox, FIXTURE_INSTANCE_ID, OWNER)
                .expect("claim");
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
