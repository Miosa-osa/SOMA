//! What the answer to a volume attach says of the volume's size (ADR 0118).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-desktop-proof";

/// An attach that names a larger class than the volume has is accepted and changes nothing, and
/// its answer did not say so.
#[test]
fn an_attach_says_how_large_the_volume_is_and_not_what_was_asked() {
    let size = |stated: &str| {
        let mut facade = FakeFacade::new(Mode::Succeed);
        let id = "1".repeat(32);
        let body = format!(
            r#"{{"operation_id":"{id}","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{id}","request_fingerprint":"{id}{id}","size_class_gib":50,"generation_id":"{id}{id}","tenant":"{OWNER}"}}"#
        );
        let attach = as_tenant(OWNER, "POST", "/v1/volumes/attach", &body);
        let attach = attach.replacen("content-type", &format!("{stated}content-type"), 1);
        let (status, body) = call(&mut facade, &attach);
        assert_eq!(status, 200, "{body}");
        body["result"].get("size_class_gib").cloned()
    };
    assert_eq!(size("soma-api-version: 1.19\r\n"), Some(40.into()));
    assert_eq!(size("soma-api-version: 1.18\r\n"), None);
    assert_eq!(size(""), None);
}
