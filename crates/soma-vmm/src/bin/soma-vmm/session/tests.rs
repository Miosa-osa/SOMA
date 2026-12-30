//! The session loop, driven over a socket pair the way a supervisor drives it.

use std::{
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    time::Duration,
};

use soma_jail::{DescriptorManifest, DescriptorRole};
use soma_vmm::{InstanceId, MAX_OPERATION_RECEIPTS, control::Request};

use super::serve;
use crate::channel::Channel;

/// A sandbox that is polled for days sends far more packets than the Machine keeps receipts,
/// and the worker holding it must still be there to answer the next one.
#[test]
fn a_session_outlives_the_receipt_window_and_ends_only_when_told() {
    // A datagram pair stands in for the sealed `SOCK_SEQPACKET` socket: one send is one packet.
    let (supervisor, worker) = UnixDatagram::pair().expect("control pair");
    supervisor
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let served = std::thread::spawn(move || {
        let slot = u32::try_from(worker.as_raw_fd()).expect("slot");
        let manifest = DescriptorManifest::new(vec![DescriptorRole::Control]).expect("manifest");
        serve(&Channel::open(slot).expect("channel"), &manifest)
    });
    // No machine was launched, so each of these is refused, and each refusal is one reply.
    let poll = Request::Pause(InstanceId::new([2; 16]).expect("instance")).encode();
    let mut reply = [0u8; 512];
    for packet in 0..MAX_OPERATION_RECEIPTS + 8 {
        supervisor.send(poll.as_bytes()).expect("request");
        let count = supervisor
            .recv(&mut reply)
            .unwrap_or_else(|error| panic!("packet {packet} was never answered: {error}"));
        assert!(reply[..count].starts_with(b"failure "), "packet {packet}");
    }
    supervisor
        .send(Request::Shutdown(41).encode().as_bytes())
        .expect("shutdown");
    assert_eq!(served.join().expect("served"), 41);
}

/// The host starts a rebooted guest again and marks a shut down one by this status alone.
#[test]
fn a_worker_whose_operation_met_the_guests_own_end_exits_as_the_guest_ended_it() {
    use soma_kvm::x86_64::GuestEnd;

    use crate::exit;

    assert_eq!(super::lost_status(None), exit::MACHINE_LOST);
    assert_eq!(
        super::lost_status(Some(GuestEnd::Reboot)),
        exit::GUEST_REBOOT
    );
    assert_eq!(
        super::lost_status(Some(GuestEnd::PowerOff)),
        exit::GUEST_POWER_OFF
    );
}

#[test]
fn extra_volume_attach_without_descriptor_is_rejected_without_ending_session() {
    let (supervisor, worker) = UnixDatagram::pair().expect("control pair");
    supervisor
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let served = std::thread::spawn(move || {
        let slot = u32::try_from(worker.as_raw_fd()).expect("slot");
        let manifest = DescriptorManifest::new(vec![DescriptorRole::Control]).expect("manifest");
        serve(&Channel::open(slot).expect("channel"), &manifest)
    });
    let instance = InstanceId::new([2; 16]).expect("instance");
    let attach = Request::AttachExtraVolume {
        instance,
        slot: 0,
        read_only: false,
    }
    .encode();
    let mut reply = [0u8; 512];
    supervisor.send(attach.as_bytes()).expect("attach");
    let count = supervisor.recv(&mut reply).expect("reply");
    assert_eq!(
        std::str::from_utf8(&reply[..count]).expect("utf8"),
        "rejected missing extra volume descriptor"
    );

    let detach = Request::DetachExtraVolume { instance, slot: 0 }.encode();
    supervisor.send(detach.as_bytes()).expect("detach");
    let count = supervisor.recv(&mut reply).expect("reply");
    assert!(reply[..count].starts_with(b"failure "));

    supervisor
        .send(Request::Shutdown(0).encode().as_bytes())
        .expect("shutdown");
    assert_eq!(served.join().expect("served"), 0);
}
