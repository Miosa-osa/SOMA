use std::{thread, time::Instant};

use crate::{
    ControlFailureClass, ControlStage, ExtraVolumeAction, ExtraVolumeOutcome, ExtraVolumeRequest,
    ExtraVolumeStatus, FLUSH_BUDGET, FileOutcome, GuestApi, GuestControl, GuestRequest,
    HostControl,
};

use super::support::{deadline, launch, pair};

#[test]
fn level_seven_guest_refuses_extra_volumes_without_losing_control() {
    roundtrip(7);
}

#[test]
fn level_eight_guest_serves_mount_rw_ro_and_unmount_over_the_same_session() {
    roundtrip(8);
}

fn roundtrip(level: u8) {
    let (host_material, guest_material) = launch();
    let (host_io, guest_io, host_observed, guest_observed) = pair();
    let guest_thread = thread::spawn(move || {
        let guest =
            GuestControl::connect(guest_material, guest_io, deadline()).expect("guest connect");
        let (guest, _) = guest.next_request(deadline()).expect("prepare");
        let guest = guest.repair_complete(deadline()).expect("repair");
        let (guest, probe) = guest.next_request(deadline()).expect("level probe");
        assert!(matches!(probe, GuestRequest::File { .. }));
        let guest = guest
            .file_outcome(
                &FileOutcome::Read {
                    bytes: format!("{level} nonce\n").into_bytes().into(),
                    end: true,
                },
                deadline(),
            )
            .expect("probe outcome");
        let mut guest = guest;
        if level >= 8 {
            for (expected, status) in [
                (
                    ExtraVolumeRequest::mount(0, false).expect("slot 0"),
                    ExtraVolumeStatus::Done,
                ),
                (
                    ExtraVolumeRequest::mount(1, true).expect("slot 1"),
                    ExtraVolumeStatus::InvalidFilesystem,
                ),
                (
                    ExtraVolumeRequest::unmount(0).expect("slot 0"),
                    ExtraVolumeStatus::Busy,
                ),
                (
                    ExtraVolumeRequest::unmount(0).expect("slot 0"),
                    ExtraVolumeStatus::Done,
                ),
            ] {
                let (next, request) = guest
                    .next_request(deadline())
                    .expect("extra volume request");
                assert!(
                    matches!(request, GuestRequest::ExtraVolume { request, .. } if request == expected),
                    "expected {expected:?}, got {request:?}"
                );
                let outcome = ExtraVolumeOutcome::new(expected.slot(), status).expect("outcome");
                guest = next
                    .extra_volume_outcome(outcome, deadline())
                    .expect("extra volume answer");
            }
        }
        let (guest, request) = guest.next_request(deadline()).expect("shutdown");
        assert!(matches!(request, GuestRequest::Shutdown { .. }));
        guest.shutdown_ack(deadline()).expect("shutdown answer");
    });

    let host = HostControl::connect(host_material, host_io).expect("host connect");
    let host = host.prepare().expect("ready host");
    let (host, api) = host.probe_guest_api(b"nonce").expect("capability");
    assert_eq!(api, GuestApi::Level(level));
    assert_eq!(api.has_extra_volumes(), level >= 8);

    // Out-of-range slot is rejected locally before touching the wire on every API level.
    let (host, invalid) = host.mount_extra_volume(4, false).expect("invalid slot");
    assert_eq!(invalid, ExtraVolumeStatus::InvalidSlot);
    let (host, invalid) = host.unmount_extra_volume(9).expect("invalid slot");
    assert_eq!(invalid, ExtraVolumeStatus::InvalidSlot);

    let asked = Instant::now();
    let (host, status) = host.mount_extra_volume(0, false).expect("mount rw");
    let flushed = |since| host_observed.awaited_until() >= Some(since + FLUSH_BUDGET);
    assert_eq!(flushed(asked), level >= 8);

    let host = if level >= 8 {
        assert_eq!(status, ExtraVolumeStatus::Done);
        let (host, ro_status) = host.mount_extra_volume(1, true).expect("mount ro");
        assert_eq!(ro_status, ExtraVolumeStatus::InvalidFilesystem);
        let (host, busy) = host.unmount_extra_volume(0).expect("unmount busy");
        assert_eq!(busy, ExtraVolumeStatus::Busy);
        let (host, done) = host.unmount_extra_volume(0).expect("unmount done");
        assert_eq!(done, ExtraVolumeStatus::Done);
        host
    } else {
        assert_eq!(status, ExtraVolumeStatus::Unsupported);
        host
    };

    host.shutdown(super::host_file::operation(11))
        .expect("shutdown");
    guest_thread.join().expect("guest thread");
    assert_eq!(host_observed.poison(), 0);
    assert_eq!(guest_observed.poison(), 0);
}

#[test]
fn mismatched_slot_in_guest_outcome_poisons_the_session() {
    let (host_material, guest_material) = launch();
    let (host_io, guest_io, host_observed, _guest_observed) = pair();
    let guest_thread = thread::spawn(move || {
        let guest =
            GuestControl::connect(guest_material, guest_io, deadline()).expect("guest connect");
        let (guest, _) = guest.next_request(deadline()).expect("prepare");
        let guest = guest.repair_complete(deadline()).expect("repair");
        let (guest, _) = guest.next_request(deadline()).expect("probe");
        let guest = guest
            .file_outcome(
                &FileOutcome::Read {
                    bytes: b"8 mismatch\n".as_slice().into(),
                    end: true,
                },
                deadline(),
            )
            .expect("probe answer");
        let (guest, req) = guest.next_request(deadline()).expect("extra volume");
        assert!(matches!(
            req,
            GuestRequest::ExtraVolume { request, .. }
                if request.slot() == 0 && request.action() == ExtraVolumeAction::Mount { read_only: false }
        ));
        // Deliberately answer with slot 2 instead of slot 0.
        let wrong = ExtraVolumeOutcome::new(2, ExtraVolumeStatus::Done).expect("outcome");
        let _ = guest.extra_volume_outcome(wrong, deadline());
    });

    let host = HostControl::connect(host_material, host_io)
        .expect("connect")
        .prepare()
        .expect("prepare");
    let (host, _) = host.probe_guest_api(b"mismatch").expect("probe");
    let Err(error) = host.mount_extra_volume(0, false) else {
        panic!("slot mismatch must fail protocol");
    };
    assert_eq!(error.stage(), ControlStage::ExtraVolume);
    assert_eq!(error.class(), ControlFailureClass::Protocol);
    assert_eq!(host_observed.poison(), 1);
    guest_thread.join().expect("guest thread");
}
