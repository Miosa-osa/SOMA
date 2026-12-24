//! A volume destroy must name the Instance the volume is bound to (SOMA#268, ADR 0098).
//!
//! The daemon makes the check; these drive the route handler over a facade that refuses as it
//! does, to pin what the handler does with the volume's tenant claim.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma_api::owners::Resource;
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-desktop-proof";
const VOLUME: &str = "759e3025aa11bb22cc33dd44ee55ff66";

fn volume_body(operation: &str, tenant: &str) -> String {
    format!(
        r#"{{"operation_id":"{operation}","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{VOLUME}","request_fingerprint":"{operation}{operation}","size_class_gib":10,"generation_id":"{operation}{operation}","tenant":"{tenant}"}}"#
    )
}

/// SOMA#268: a destroy naming an Instance the volume is not bound to changes nothing here either.
#[test]
fn a_destroy_for_another_instance_is_a_conflict_that_keeps_the_volume_claimed() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let attach = volume_body("11111111111111111111111111111111", OWNER);
    let (status, _) = call(
        &mut facade,
        &as_tenant(OWNER, "POST", "/v1/volumes/attach", &attach),
    );
    assert_eq!(status, 200, "the owner attaches its volume");
    let owner = |facade: &FakeFacade| facade.owners.owner(Resource::Volume, VOLUME).expect("read");

    let elsewhere = volume_body("22222222222222222222222222222222", OWNER)
        .replace(FIXTURE_INSTANCE_ID, "0123456789abcdef0123456789abcdef");
    let (status, body) = call(
        &mut facade,
        &as_tenant(OWNER, "POST", "/v1/volumes/destroy", &elsewhere),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "VolumeInstanceMismatch");
    assert_eq!(
        owner(&facade).as_deref(),
        Some(OWNER),
        "a refused destroy leaves the volume with its tenant"
    );

    let bound = volume_body("33333333333333333333333333333333", OWNER);
    let (status, body) = call(
        &mut facade,
        &as_tenant(OWNER, "POST", "/v1/volumes/destroy", &bound),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        owner(&facade),
        None,
        "the destroy that happened ends the claim"
    );
}
