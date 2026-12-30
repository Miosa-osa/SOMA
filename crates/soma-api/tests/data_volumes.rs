//! End-to-end HTTP route tests for portable extra data volumes (`API 1.20`).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

#[path = "data_volumes/host.rs"]
mod host;

use std::io::Cursor;

use host::DataVolumeHost;
use soma_api::{Request, handle};
use soma_hostd::{VolumeId, VolumeStore as _};
use soma_local::ExtraVolumeFailure;
use support::{FIXTURE_INSTANCE_ID, as_tenant};

fn call(facade: &mut DataVolumeHost, raw: &str) -> (u16, serde_json::Value) {
    let request = Request::read_from(&mut Cursor::new(raw.as_bytes())).expect("valid request");
    let response = handle(facade, &request);
    let body = serde_json::from_slice(&response.body).expect("json response");
    (response.status, body)
}

const TENANT_A: &str = "tenant-alpha";
const TENANT_B: &str = "tenant-beta";
const SIZE_16MIB: u64 = 16 << 20;

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "walks the full attach -> busy -> detach -> cross-sandbox move -> stop -> delete lifecycle"
)]
fn data_volume_attach_busy_detach_cross_sandbox_move_stop_and_delete() {
    let mut host = DataVolumeHost::new();
    let vol_id = "aa".repeat(16);
    let inst_b = "bb".repeat(16);

    // Create sandbox A (owned by TENANT_A).
    let (status, _) = call(
        &mut host,
        &as_tenant(
            TENANT_A,
            "POST",
            "/v1/sandboxes",
            &format!(r#"{{"image":"alpine:3.20","instance_id":"{FIXTURE_INSTANCE_ID}"}}"#),
        ),
    );
    assert_eq!(status, 201);

    // Attach portable data volume to slot 0.
    let attach_body = format!(
        r#"{{"kind":"data","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{vol_id}","slot":0,"size_bytes":{SIZE_16MIB}}}"#
    );
    let (status, body) = call(
        &mut host,
        &as_tenant(TENANT_A, "POST", "/v1/volumes/attach", &attach_body),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["kind"], "data");
    assert_eq!(body["result"]["slot"], 0);
    assert_eq!(body["result"]["device"], "vdd");
    assert_eq!(body["result"]["mount_point"], "/mnt/volumes/0");
    assert_eq!(body["result"]["read_only"], false);
    assert_eq!(body["result"]["size_bytes"], SIZE_16MIB);
    assert_eq!(body["result"]["state"], "attached");

    // Checkpoint is refused with 409 extra_volumes_attached while data volume is mounted.
    let (status, body) = call(
        &mut host,
        &as_tenant(
            TENANT_A,
            "POST",
            &format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/checkpoints"),
            r#"{"operation_id":"11111111111111111111111111111111"}"#,
        ),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "extra_volumes_attached");

    // Busy detach returns 409 volume_busy and keeps hostd state attached.
    host.busy_slot = Some(0);
    let detach_body = format!(
        r#"{{"kind":"data","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{vol_id}","slot":0}}"#
    );
    let (status, body) = call(
        &mut host,
        &as_tenant(TENANT_A, "POST", "/v1/volumes/detach", &detach_body),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "volume_busy");
    host.busy_slot = None;

    // Cross-tenant DELETE is refused with 403 wrong_tenant.
    let (status, body) = call(
        &mut host,
        &as_tenant(TENANT_B, "DELETE", &format!("/v1/volumes/{vol_id}"), ""),
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"]["code"], "wrong_tenant");

    // Clean detach succeeds.
    let (status, body) = call(
        &mut host,
        &as_tenant(TENANT_A, "POST", "/v1/volumes/detach", &detach_body),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["state"], "detached");

    // Create sandbox B in the SAME tenant with the SAME data volume mounted read-only on slot 2.
    let create_b = format!(
        r#"{{"image":"alpine:3.20","instance_id":"{inst_b}","extra_volumes":[{{"volume_id":"{vol_id}","slot":2,"read_only":true}}]}}"#
    );
    let (status, body) = call(
        &mut host,
        &as_tenant(TENANT_A, "POST", "/v1/sandboxes", &create_b),
    );
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["result"]["extra_volumes"][0]["slot"], 2);
    assert_eq!(body["result"]["extra_volumes"][0]["device"], "vdf");
    assert_eq!(
        body["result"]["extra_volumes"][0]["mount_point"],
        "/mnt/volumes/2"
    );
    assert_eq!(body["result"]["extra_volumes"][0]["read_only"], true);
    assert_eq!(body["result"]["extra_volumes"][0]["size_bytes"], SIZE_16MIB);

    // GET /v1/volumes/{volume} reflects the attached portable data volume.
    let (status, body) = call(
        &mut host,
        &as_tenant(TENANT_A, "GET", &format!("/v1/volumes/{vol_id}"), ""),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["kind"], "data");
    assert_eq!(body["result"]["slot"], 2);

    // DELETE while attached returns 409 volume_already_attached.
    let (status, body) = call(
        &mut host,
        &as_tenant(TENANT_A, "DELETE", &format!("/v1/volumes/{vol_id}"), ""),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "volume_already_attached");

    // Stop sandbox B releases the data volume WITHOUT deleting it.
    let (status, body) = call(
        &mut host,
        &as_tenant(
            TENANT_A,
            "POST",
            &format!("/v1/sandboxes/{inst_b}/stop"),
            "{}",
        ),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["extra_volumes"][0]["volume_id"], vol_id);
    assert_eq!(body["result"]["extra_volumes"][0]["state"], "detached");

    // Now DELETE /v1/volumes/{volume} with empty body succeeds.
    let (status, body) = call(
        &mut host,
        &as_tenant(TENANT_A, "DELETE", &format!("/v1/volumes/{vol_id}"), ""),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["kind"], "data");
}

#[test]
fn create_extra_volumes_rolls_back_attached_volumes_and_sandbox_on_failure() {
    let mut host = DataVolumeHost::new();
    let v0 = "cc".repeat(16);
    let v1 = "dd".repeat(16);
    host.fail_attach_slot = Some((1, ExtraVolumeFailure::SlotsUnavailable));

    let body = format!(
        r#"{{"image":"alpine:3.20","instance_id":"{FIXTURE_INSTANCE_ID}","extra_volumes":[{{"volume_id":"{v0}","slot":0,"size_bytes":{SIZE_16MIB}}},{{"volume_id":"{v1}","slot":1,"size_bytes":{SIZE_16MIB}}}]}}"#
    );
    let (status, resp) = call(
        &mut host,
        &as_tenant(TENANT_A, "POST", "/v1/sandboxes", &body),
    );
    assert_eq!(status, 409, "{resp}");
    assert_eq!(resp["error"]["code"], "extra_volume_slots_unavailable");
    assert!(
        host.destroyed_instances
            .iter()
            .any(|id| id == FIXTURE_INSTANCE_ID),
        "launched sandbox must be destroyed on extra_volumes rollback"
    );
    let sidecar = host
        .store
        .inspect(VolumeId::from_hex(&v0).unwrap())
        .expect("v0 exists");
    assert_eq!(sidecar.state, soma_hostd::VolumeState::Detached);
}

#[test]
fn invalid_slot_and_size_fail_with_400_before_launch() {
    let mut host = DataVolumeHost::new();
    let vol = "ee".repeat(16);
    let bad_slot = format!(
        r#"{{"image":"alpine:3.20","extra_volumes":[{{"volume_id":"{vol}","slot":4,"size_bytes":{SIZE_16MIB}}}]}}"#
    );
    let (status, resp) = call(
        &mut host,
        &as_tenant(TENANT_A, "POST", "/v1/sandboxes", &bad_slot),
    );
    assert_eq!(status, 400, "{resp}");
    assert_eq!(resp["error"]["code"], "invalid_volume_slot");

    let bad_size = format!(
        r#"{{"image":"alpine:3.20","extra_volumes":[{{"volume_id":"{vol}","slot":0,"size_bytes":4096}}]}}"#
    );
    let (status, resp) = call(
        &mut host,
        &as_tenant(TENANT_A, "POST", "/v1/sandboxes", &bad_size),
    );
    assert_eq!(status, 400, "{resp}");
    assert_eq!(resp["error"]["code"], "invalid_volume_request");
}
