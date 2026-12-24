//! What the transport does when there is no machine behind it.
//!
//! Every case here is about the seam rather than the sandbox: a name with nothing serving it, a
//! socket something already answers on, a line that will not fit, and a refusal that has to mean
//! the same thing on both sides of a process boundary. None of it needs KVM, which is the point:
//! these are the paths a caller reaches when the machine is exactly what is missing.

use std::{io::BufReader, os::unix::net::UnixListener};

use soma::{BackendFailureKind, GenerationId, InstanceId, MachineShape, OperationId};

use super::{
    channel,
    wire::{Call, LaunchWire, Refusal},
};

fn instance(value: &str) -> InstanceId {
    InstanceId::new(value).expect("a 32 character lowercase hexadecimal identity")
}

const ONE: &str = "0123456789abcdef0123456789abcdef";
const TWO: &str = "fedcba9876543210fedcba9876543210";

#[test]
fn every_refusal_means_the_same_kind_on_both_sides() {
    let kinds = [
        BackendFailureKind::Unsupported,
        BackendFailureKind::Unavailable,
        BackendFailureKind::ResourceConflict,
        BackendFailureKind::WorkloadRejected,
        BackendFailureKind::GuestAgentOutdated,
        BackendFailureKind::SandboxPaused,
        BackendFailureKind::IsolationFailure,
        BackendFailureKind::GuestFailure,
        BackendFailureKind::Timeout,
        BackendFailureKind::OutputLimit,
        BackendFailureKind::CleanupFailure,
    ];
    for kind in kinds {
        let encoded = serde_json::to_vec(&Refusal::from(kind)).expect("a refusal encodes");
        let decoded: Refusal = serde_json::from_slice(&encoded).expect("a refusal decodes");
        assert_eq!(
            BackendFailureKind::from(decoded),
            kind,
            "a refusal must not change kind on the way across"
        );
    }
}

#[test]
fn an_instance_with_no_host_is_absent_rather_than_broken() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    assert!(
        channel::connect(directory.path(), &instance(ONE)).is_err(),
        "nothing serves this Instance, so no connection may be reported"
    );
}

#[test]
fn a_socket_nothing_answers_on_is_removed_by_the_lookup_that_finds_it() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let socket = channel::socket_path(directory.path(), &instance(ONE));
    // A host that was killed leaves its socket behind; the next lookup must not report it as one.
    abandoned::abandon(UnixListener::bind(&socket).expect("a socket to abandon"));
    assert!(socket.exists(), "the abandoned socket exists to begin with");

    assert!(channel::connect(directory.path(), &instance(ONE)).is_err());
    assert!(
        !socket.exists(),
        "a socket no process answers on must not survive the lookup that found it"
    );
}

#[test]
fn binding_refuses_a_socket_something_already_answers_on() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let socket = channel::socket_path(directory.path(), &instance(TWO));
    let held = channel::bind(&socket).expect("the first host binds");

    assert!(
        channel::bind(&socket).is_err(),
        "a second host must not take over an Instance another is serving"
    );
    let _probe = held
        .accept()
        .expect("the first host drains the liveness probe");
    abandoned::abandon(held);

    // Once the first host is gone the name is free again, which is what makes a killed host
    // recoverable rather than a permanently poisoned identity.
    assert!(channel::bind(&socket).is_ok());
}

#[test]
fn one_line_carries_one_call() {
    let mut written = Vec::new();
    let call = Call::Cleanup {
        instance_id: instance(ONE),
        forced: true,
    };
    channel::write_line(&mut written, &call).expect("a call encodes");
    let (terminator, body) = written.split_last().expect("an encoded call is not empty");
    assert_eq!(*terminator, b'\n', "a call ends at a newline");
    assert!(
        !body.contains(&b'\n'),
        "a call is exactly one line, because the reader stops at the first newline"
    );

    let mut reader = BufReader::new(written.as_slice());
    let decoded = channel::read_line::<Call>(&mut reader).expect("a call decodes");
    assert!(matches!(
        decoded,
        Call::Cleanup { forced: true, .. } // the release method has to survive the crossing
    ));
}

#[test]
fn a_line_that_is_not_a_call_is_refused_rather_than_guessed_at() {
    let mut reader = BufReader::new(&b"{\"execute\":{}}\n"[..]);
    assert!(
        channel::read_line::<Call>(&mut reader).is_none(),
        "a malformed line must not become some other call"
    );

    let mut empty = BufReader::new(&b""[..]);
    assert!(
        channel::read_line::<Call>(&mut empty).is_none(),
        "a peer that is gone says nothing rather than something"
    );
}

/// A directory one byte too deep to name a socket in cannot hold a host, and the whole point of
/// asking is that `bind` reports that as an ordinary failure to start. This pins the boundary at
/// the byte, because a check that is nearly right refuses launches that would have worked.
#[test]
fn a_directory_too_deep_to_name_a_socket_in_is_not_addressable() {
    let name = InstanceId::LENGTH + ".sock".len() + 1 + 1;
    let longest = std::path::PathBuf::from("/".repeat(108 - name));
    let one_too_long = std::path::PathBuf::from("/".repeat(108 - name + 1));

    assert!(channel::addressable(&longest));
    assert!(!channel::addressable(&one_too_long));
    assert!(
        channel::socket_path(&longest, &instance(ONE))
            .as_os_str()
            .len()
            < 108
    );
}

fn launch_wire(skip_warm: bool) -> LaunchWire {
    launch_wire_with(skip_warm, false)
}

fn launch_wire_with(skip_warm: bool, windowed: bool) -> LaunchWire {
    LaunchWire {
        checkpoint: None,
        fork_source: None,
        root_stamp: None,
        volume: None,
        socket: "/run/soma/one.sock".into(),
        operation_id: OperationId::new(ONE).expect("operation"),
        instance_id: instance(TWO),
        reference: "base".to_owned(),
        generation_id: GenerationId::new(format!("sha256:{}", "3".repeat(64)))
            .expect("canonical digest"),
        manifest: Vec::new(),
        shape: MachineShape::new(1, 512, 0).expect("shape"),
        skip_warm,
        windowed,
        resume: None,
        ephemeral_writeback: false,
        huge_pages: false,
        cpu_tier: soma::CpuTier::Shared,
        keep_alive: false,
    }
}

#[test]
fn a_root_stamp_crosses_only_when_set_and_decodes_on_the_other_side() {
    let plain = serde_json::to_value(launch_wire(false)).expect("encodes");
    assert!(plain.get("root_stamp").is_none(), "{plain}");
    let stamp = soma_kvm::snapshot::FileStamp::new(2049, 77, 4096, (1, 2), (3, 4));
    let mut wire = launch_wire(false);
    wire.root_stamp = Some(stamp.encode());
    let text = serde_json::to_string(&wire).expect("encodes");
    let read: LaunchWire = serde_json::from_str(&text).expect("decodes");
    let carried = read.root_stamp.expect("carried");
    assert_eq!(
        soma_kvm::snapshot::FileStamp::decode(&mut carried.split(' ')),
        Some(stamp)
    );
}

#[test]
fn a_launch_that_warms_is_written_exactly_as_before_the_skip_existed() {
    let written = serde_json::to_value(launch_wire(false)).expect("encodes");

    assert!(written.get("skip_warm").is_none(), "{written}");
}

#[test]
fn a_skipped_warm_crosses_the_launch_channel() {
    let written = serde_json::to_string(&launch_wire(true)).expect("encodes");
    let read: LaunchWire = serde_json::from_str(&written).expect("decodes");

    assert!(read.skip_warm);
}

#[test]
fn a_launch_from_a_parent_that_predates_the_skip_still_warms() {
    let mut written = serde_json::to_value(launch_wire(false)).expect("encodes");
    written
        .as_object_mut()
        .expect("an object")
        .remove("skip_warm");
    let read: LaunchWire = serde_json::from_value(written).expect("decodes");

    assert!(!read.skip_warm);
}

#[test]
fn an_ordinary_launch_is_written_exactly_as_before_windowed_egress_existed() {
    let written = serde_json::to_value(launch_wire_with(false, false)).expect("encodes");

    assert!(written.get("windowed").is_none(), "{written}");
}

#[test]
fn a_windowed_launch_crosses_the_launch_channel_with_its_flag() {
    let written = serde_json::to_string(&launch_wire_with(false, true)).expect("encodes");
    let read: LaunchWire = serde_json::from_str(&written).expect("decodes");

    assert!(
        read.windowed,
        "a host that strips the field would serve the machine ungated"
    );
}

/// What a host built before the flag looks like: the same frame with no `windowed` field known.
/// It must refuse a windowed launch, never read it as an ordinary one.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LaunchWireWithoutWindowed {
    socket: std::path::PathBuf,
    operation_id: OperationId,
    instance_id: InstanceId,
    reference: String,
    generation_id: GenerationId,
    manifest: Vec<u8>,
    shape: MachineShape,
    #[serde(default)]
    skip_warm: bool,
}

#[test]
fn a_host_that_predates_windowed_egress_refuses_a_windowed_launch() {
    let windowed = serde_json::to_string(&launch_wire_with(false, true)).expect("encodes");
    assert!(
        serde_json::from_str::<LaunchWireWithoutWindowed>(&windowed).is_err(),
        "an old host must not read a windowed launch"
    );
    let ordinary = serde_json::to_string(&launch_wire_with(false, false)).expect("encodes");
    assert!(
        serde_json::from_str::<LaunchWireWithoutWindowed>(&ordinary).is_ok(),
        "and an ordinary launch still reads"
    );
    let mut tuned = launch_wire_with(false, false);
    tuned.ephemeral_writeback = true;
    tuned.huge_pages = true;
    tuned.cpu_tier = soma::CpuTier::Dedicated;
    let encoded = serde_json::to_string(&tuned).expect("encodes tuned");
    assert!(serde_json::from_str::<LaunchWireWithoutWindowed>(&encoded).is_err());
    let decoded: LaunchWire = serde_json::from_str(&encoded).expect("decodes tuned");
    assert!(decoded.ephemeral_writeback && decoded.huge_pages && decoded.cpu_tier.is_dedicated());
}

#[test]
fn a_hosted_windowed_launch_is_only_served_attached_to_a_bundle() {
    use super::client_launch::honours_windowed;
    use soma::{NetworkAttachment, Observation, ObservationUnavailable};

    let attached = Observation::Observed(NetworkAttachment::Attached);
    let detached = Observation::Observed(NetworkAttachment::Detached);
    let unknown = Observation::Unavailable(ObservationUnavailable::NotVerified);

    assert!(honours_windowed(true, &attached));
    assert!(!honours_windowed(true, &detached));
    assert!(!honours_windowed(true, &unknown));
    // A launch that did not ask for a window is satisfied by anything.
    assert!(honours_windowed(false, &detached));
    assert!(honours_windowed(false, &attached));
}

mod abandoned;
mod cpu_tier;
mod keep_alive;
mod liveness;
mod streaming;
