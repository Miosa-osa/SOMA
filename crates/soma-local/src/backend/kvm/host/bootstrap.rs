//! Child-side admission of either an on-demand launch or a prepared machine assignment.

use std::{
    io::{self, BufReader},
    os::fd::{AsFd as _, OwnedFd},
    path::Path,
};

use soma::BackendFailureKind;

use super::{
    channel,
    serve::{refuse, serve_machine},
    wire::{InitialWire, LaunchWire, PrewarmReady},
};
use crate::backend::kvm::{KvmBackend, prepared};

const REFUSED: i32 = 1;

/// Waits for one launch capability, serves its machine until release, and returns process status.
pub(crate) fn host_machine(expected_socket: Option<&Path>) -> i32 {
    let input = io::stdin();
    let Ok(descriptors) = soma_supervise::receive_descriptors(input.as_fd()) else {
        return REFUSED;
    };
    let mut input = BufReader::new(input);
    let Some(initial) = channel::read_line::<InitialWire>(&mut input) else {
        return REFUSED;
    };
    match initial {
        InitialWire::Launch(request) => serve_on_demand(expected_socket, &request, descriptors),
        InitialWire::Prewarm(plan) => serve_primed(expected_socket, plan, descriptors, &mut input),
    }
}

fn serve_on_demand(
    expected_socket: Option<&Path>,
    request: &LaunchWire,
    mut descriptors: Vec<OwnedFd>,
) -> i32 {
    if expected_socket.is_some_and(|expected| expected != request.socket) {
        return REFUSED;
    }
    if request
        .fork_source
        .as_ref()
        .is_some_and(|source| request.checkpoint.is_none() || source == &request.instance_id)
    {
        return REFUSED;
    }
    // The handoff carries the duplicate of the caller's lease after the normal artifacts.
    let mut restore_lease = None;
    if request.checkpoint.is_some() || request.volume.is_some() {
        let Some(lease) = descriptors.pop() else {
            return REFUSED;
        };
        restore_lease = Some(lease);
    }
    // A stamp the parent sent that does not decode is no stamp: the root is then hashed.
    let root_stamp = request
        .root_stamp
        .as_deref()
        .and_then(|text| soma_kvm::snapshot::FileStamp::decode(&mut text.split(' ')));
    let Ok(prepared) = prepared::from_handoff(
        request.reference.clone(),
        &request.generation_id,
        &request.manifest,
        descriptors,
        root_stamp,
    ) else {
        return REFUSED;
    };
    let Ok(backend) = KvmBackend::machine_host() else {
        return refuse(BackendFailureKind::Unavailable);
    };
    let socket = request.socket.clone();
    let Ok(listener) = channel::bind(&socket) else {
        return REFUSED;
    };
    serve_machine(
        &listener,
        &socket,
        request,
        &prepared,
        backend,
        &mut restore_lease,
    )
}

fn serve_primed(
    expected_socket: Option<&Path>,
    plan: super::wire::PrewarmWire,
    descriptors: Vec<std::os::fd::OwnedFd>,
    input: &mut BufReader<io::Stdin>,
) -> i32 {
    if expected_socket.is_some() {
        return REFUSED;
    }
    let Ok(prepared) = prepared::from_handoff(
        plan.reference,
        &plan.generation_id,
        &plan.manifest,
        descriptors,
        None,
    ) else {
        return REFUSED;
    };
    let Ok(backend) = KvmBackend::primed_machine_host(&prepared, plan.memory_mib, &plan.warm)
    else {
        let _ignored = channel::write_line(&mut io::stdout(), &PrewarmReady::Refused);
        return REFUSED;
    };
    if channel::write_line(&mut io::stdout(), &PrewarmReady::Prepared).is_err() {
        return REFUSED;
    }
    // Leaving is how the pool learns that the worker died. Nothing is in `input` already: the
    // launch is sent only after the answer above, and nothing was read since.
    if let Some((_, primed)) = backend.primed_jailed.as_ref()
        && !primed.waits_for(input.get_ref().as_fd())
    {
        return REFUSED;
    }
    let Some(request) = channel::read_line::<LaunchWire>(input) else {
        return REFUSED;
    };
    let volume_refused =
        request.volume.is_some() && !crate::backend::kvm::jailed::Anchors::is_configured();
    if request.checkpoint.is_some()
        || request.fork_source.is_some()
        || request.resume.is_some()
        || volume_refused
    {
        return refuse(BackendFailureKind::Unsupported);
    }
    if request.reference != prepared.reference
        || request.generation_id != prepared.id
        || request.shape.memory_mib() < plan.memory_mib
    {
        return refuse(BackendFailureKind::WorkloadRejected);
    }
    let socket = request.socket.clone();
    let Ok(listener) = channel::bind(&socket) else {
        return REFUSED;
    };
    serve_machine(&listener, &socket, &request, &prepared, backend, &mut None)
}
