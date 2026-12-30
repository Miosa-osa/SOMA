use soma_hostd::FailureCode;

use super::refusal::refusal_for;
use super::*;

fn hex(fill: u8, len: usize) -> String {
    std::iter::repeat_n(format!("{fill:02x}"), len).collect()
}

fn body() -> VolumeBody {
    VolumeBody {
        operation_id: hex(0xa1, 16),
        instance_id: hex(0xb2, 16),
        volume_id: hex(0xc3, 16),
        request_fingerprint: hex(0xd4, 32),
        size_class_gib: 10,
        generation_id: Some(hex(0xe5, 32)),
        tenant: Some("tenant-alpha".to_owned()),
        ..VolumeBody::default()
    }
}

fn failure_code_of(code: FailureCode) -> u16 {
    soma_hostd::failure_code(code)
}

#[test]
fn an_unconfigured_client_reports_the_missing_capability() {
    let client = VolumeClient::at(None);
    assert!(!client.configured());
    assert_eq!(
        client.call(VolumeOperation::Read, &body()).unwrap_err(),
        VolumeFailure::Unconfigured
    );
    assert_eq!(VolumeFailure::Unconfigured.refusal().status(), 501);
}

#[test]
fn the_environment_selects_the_socket_and_a_blank_value_is_unset() {
    assert!(socket_from(Some("/run/soma-hostd/allocator.sock".into())).is_some());
    assert!(socket_from(Some("   ".into())).is_some());
    assert!(socket_from(Some("".into())).is_none());
    assert!(socket_from(None).is_none());
    assert!(VolumeClient::at(Some("/sock".into())).configured());
}

#[test]
fn every_operation_builds_the_frame_the_daemon_reads() {
    let body = body();
    assert!(matches!(
        request_for(VolumeOperation::Attach, &body),
        Ok(Request::VolumeAttach(_))
    ));
    assert!(matches!(
        request_for(VolumeOperation::Detach, &body),
        Ok(Request::VolumeDetach(_))
    ));
    assert!(matches!(
        request_for(VolumeOperation::Destroy, &body),
        Ok(Request::VolumeDestroy(_))
    ));
    let read = VolumeBody {
        operation_id: String::new(),
        instance_id: String::new(),
        request_fingerprint: String::new(),
        ..body
    };
    assert!(matches!(
        request_for(VolumeOperation::Read, &read),
        Ok(Request::VolumeRead { .. })
    ));
}

#[test]
fn a_frame_whose_fields_do_not_decode_is_malformed() {
    let mut broken = body();
    broken.volume_id = "not-hex".to_owned();
    assert_eq!(
        request_for(VolumeOperation::Detach, &broken).unwrap_err(),
        VolumeFailure::Malformed
    );
    let mut missing = body();
    missing.generation_id = None;
    assert_eq!(
        request_for(VolumeOperation::Attach, &missing).unwrap_err(),
        VolumeFailure::Malformed
    );
}

#[test]
fn every_stable_daemon_code_maps_to_the_status_the_interface_fixes() {
    let cases = [
        (FailureCode::VolumeMissing, 404),
        (FailureCode::VolumeBusy, 409),
        (FailureCode::Conflict, 409),
        (FailureCode::VolumeFsckFailed, 409),
        (FailureCode::VolumeRepairRefused, 409),
        (FailureCode::VolumeEncryption, 409),
        (FailureCode::VolumeGeometry, 409),
        (FailureCode::Exhausted, 507),
        (FailureCode::Capacity, 507),
        (FailureCode::Ledger, 500),
    ];
    for (code, status) in cases {
        assert_eq!(refusal_for(failure_code_of(code)).status(), status);
    }
    // A code this build does not know is a refusal, never an invented success.
    assert_eq!(refusal_for(9999).status(), 500);
}

/// SOMA#268: a destroy naming an Instance the volume is not bound to is a typed conflict.
#[test]
fn a_destroy_for_the_wrong_instance_is_a_typed_conflict_and_not_a_busy_volume() {
    let refused = Reply::Failed(failure_code_of(FailureCode::VolumeInstanceMismatch));
    let failure = report_for(VolumeOperation::Destroy, &body(), &refused).unwrap_err();
    let refusal = failure.refusal();
    assert_eq!(refusal.status(), 409);
    assert_eq!(refusal.body().code, "VolumeInstanceMismatch");
}

#[test]
fn a_reply_renders_the_report_the_control_plane_reads() {
    let body = body();
    let attached = Reply::VolumeAttached {
        volume: HostVolume::from_hex(&body.volume_id).expect("hex"),
        state: 1,
        repair: 2,
        exit_code: 0,
    };
    let report = report_for(VolumeOperation::Attach, &body, &attached).expect("renders");
    assert_eq!(report.state, "attached");
    assert_eq!(report.device, VOLUME_DEVICE);
    assert!(report.ready);
    let fsck = report.fsck.expect("a receipt");
    assert!(fsck.repaired);
    assert_eq!(fsck.tool, "e2fsck");

    let read = Reply::VolumeInspected {
        volume: HostVolume::from_hex(&body.volume_id).expect("hex"),
        state: 1,
        size_class_gib: 40,
    };
    let read = report_for(VolumeOperation::Read, &body, &read).expect("renders");
    assert_eq!(read.size_class_gib, Some(40), "the volume's own size");

    let refused = Reply::Failed(failure_code_of(FailureCode::VolumeBusy));
    assert_eq!(
        report_for(VolumeOperation::Detach, &body, &refused).unwrap_err(),
        VolumeFailure::Refused(15)
    );
}

#[test]
fn the_store_readiness_reply_is_reported_as_the_daemon_decided_it() {
    const GIB: u64 = 1 << 30;
    let report = |encrypted, free_bytes, reserve_bytes| {
        store_report_for(&Reply::VolumeStore {
            encrypted,
            free_bytes,
            reserve_bytes,
        })
        .expect("a readiness reply")
    };
    let roomy = report(true, Some(60 * GIB), GIB);
    assert_eq!(
        (roomy.available_mib, roomy.reserve_mib),
        (Some(61_440), 1024)
    );
    assert!(roomy.accepts_new_volumes);
    assert!(!report(false, Some(60 * GIB), GIB).accepts_new_volumes);
    assert!(!report(true, Some(GIB - 1), GIB).accepts_new_volumes);
    // The daemon admits a create on a root it could not measure, and the report says the same.
    let unmeasured = report(true, None, GIB);
    assert_eq!(unmeasured.available_mib, None);
    assert!(unmeasured.accepts_new_volumes);
    assert_eq!(
        serde_json::to_value(roomy).expect("json"),
        serde_json::json!({
            "encrypted": true,
            "available_mib": 61_440,
            "reserve_mib": 1024,
            "accepts_new_volumes": true
        })
    );
    // A daemon built before the read answers the frame as malformed, which is a refusal here and
    // a null `volume_store` in the capacity report.
    assert_eq!(
        store_report_for(&Reply::Failed(1)).unwrap_err(),
        VolumeFailure::Refused(1)
    );
    assert_eq!(
        VolumeClient::at(None).store_readiness().unwrap_err(),
        VolumeFailure::Unconfigured
    );
}

/// Who owns a volume is forgotten on this answer, so nothing short of it may read as one.
#[test]
fn a_volume_is_gone_only_when_a_mounted_store_does_not_have_it() {
    let failed = |code: FailureCode| Reply::Failed(failure_code_of(code));
    let there = |state| Reply::VolumeInspected {
        volume: HostVolume::new([7; 16]).expect("volume"),
        size_class_gib: 1,
        state,
    };
    let refused = |code: FailureCode| Err(VolumeFailure::Refused(code as u16));
    for (read, mounted, gone) in [
        (failed(FailureCode::VolumeMissing), true, Ok(true)),
        (
            failed(FailureCode::VolumeMissing),
            false,
            refused(FailureCode::VolumeEncryption),
        ),
        (
            failed(FailureCode::VolumeBusy),
            true,
            refused(FailureCode::VolumeBusy),
        ),
        (there(2), true, Ok(false)),
        (there(3), true, refused(FailureCode::VolumeBusy)),
    ] {
        assert_eq!(binding::says_gone(&read, || Ok(mounted)), gone, "{read:?}");
    }
}
