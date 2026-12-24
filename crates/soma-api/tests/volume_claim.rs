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

use std::sync::mpsc::channel;

use soma_api::owners::{Owners, Resource};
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
            !refused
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
