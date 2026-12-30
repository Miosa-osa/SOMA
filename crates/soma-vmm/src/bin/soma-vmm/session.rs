//! The bounded lifecycle the worker serves over its control descriptor.
//!
//! One packet is one request and one reply, served in arrival order on the only thread the
//! worker has. Two things bound the session: a packet may not exceed [`MAX_REQUEST_BYTES`],
//! and every request that decodes is one the [`Machine`] itself admits or refuses, so a
//! supervisor cannot spend the worker's memory or drive it outside its own state machine.
//! The number of packets is not bounded: the worker holds a tenant's machine, every packet is
//! served and forgotten, and the Machine evicts its own oldest receipts, so a count would only
//! end a long-lived sandbox that is polled or driven through a terminal.
//!
//! The session always ends, and its exit status says which way: on a stop the Machine
//! completed, on a shutdown request, once an operation ended the machine and that was answered
//! (the supervisor reads this process as the machine it holds), or when the control socket reaches end of stream because
//! the supervisor is gone.

use soma_jail::{DescriptorManifest, DescriptorRole, Phase, attest, install_filter};
use soma_vmm::{
    Machine,
    control::{MAX_REQUEST_BYTES, Reply, Request},
};

use crate::{channel::Channel, exit};

mod checkpoint;
mod claim;
mod file;
mod recovery;
#[cfg(test)]
mod tests;
mod workspace;

/// Serves requests until the lifecycle ends, and returns the worker's exit status.
pub fn serve(control: &Channel, manifest: &DescriptorManifest) -> i32 {
    // A manifest that names a hypervisor is a machine this worker is expected to hold, so a
    // table that names one and is then missing a piece of it refuses service rather than
    // quietly serving the contract with nothing behind it. A manifest that names no hypervisor
    // is the jail's own containment shape, which has no machine to hold and never asks for one.
    let mut machine = if manifest.roles().contains(&DescriptorRole::Kvm) {
        match Machine::on_jailed_kvm(manifest) {
            Some(machine) => machine,
            None => return exit::NO_MANIFEST,
        }
    } else {
        Machine::new()
    };
    let mut buffer = vec![0u8; MAX_REQUEST_BYTES];
    // The broker's attestations, held only for the recovery that follows them.
    let mut attested = soma_kvm::snapshot::RestoreAttestations::default();
    loop {
        if machine.is_lost() {
            return lost_status(soma_vmm::sandbox::guest_end::peek_observed());
        }
        let (count, descriptors) = match control.receive(&mut buffer) {
            Ok((0, _)) => return exit::SUPERVISOR_GONE,
            Ok(packet) => packet,
            Err(soma_supervise::DescriptorHandoffError::Protocol) => {
                control.send(&Reply::Rejected("invalid control packet").encode());
                continue;
            }
            Err(_) => return exit::SUPERVISOR_GONE,
        };
        let packet = String::from_utf8_lossy(&buffer[..count]).into_owned();
        let request = match Request::decode(&packet) {
            Ok(request) => request,
            Err(error) => {
                let reason = error.to_string();
                control.send(&Reply::Rejected(&reason).encode());
                continue;
            }
        };
        if let Request::Claim {
            launch,
            has_network,
        } = request
        {
            claim::reply(&mut machine, control, launch, has_network, descriptors);
            continue;
        }
        if let Request::File(instance) = request {
            file::reply(&mut machine, control, instance, descriptors);
            continue;
        }
        if let Request::Workspace { instance, attach } = request {
            workspace::reply(&mut machine, control, instance, attach, descriptors);
            continue;
        }
        if let Request::Checkpoint(source, flush_millis) = request {
            checkpoint::reply(&mut machine, control, (source, flush_millis), descriptors);
            continue;
        }
        if let Request::AttestArtifact((kind, record)) = request {
            let reply = if descriptors.is_empty() {
                attested.set(kind, record);
                Reply::ArtifactAttested
            } else {
                Reply::Rejected("unexpected control descriptors")
            };
            control.send(&reply.encode());
            continue;
        }
        if let Request::Recover(launch, digest) = request {
            let memory = std::mem::take(&mut attested);
            recovery::reply(
                &mut machine,
                control,
                (launch, digest, memory),
                descriptors,
                None,
            );
            continue;
        }
        if let Request::Fork(launch, digest, source) = request {
            let memory = std::mem::take(&mut attested);
            let checkpoint = (launch, digest, memory);
            recovery::reply(&mut machine, control, checkpoint, descriptors, Some(source));
            continue;
        }
        if !descriptors.is_empty() {
            control.send(&Reply::Rejected("unexpected control descriptors").encode());
            continue;
        }
        if let Some(status) = perform(&mut machine, control, manifest, request) {
            return status;
        }
    }
}

/// The exit status of a worker whose machine an operation ended: the guest's own end, when that is
/// what the operation met.
const fn lost_status(guest: Option<soma_kvm::x86_64::GuestEnd>) -> i32 {
    match guest {
        Some(end) => soma_vmm::sandbox::guest_end::status(end),
        None => exit::MACHINE_LOST,
    }
}

/// Performs one request, replying exactly once, and returns the exit status when it ends the
/// session.
fn perform(
    machine: &mut Machine,
    control: &Channel,
    manifest: &DescriptorManifest,
    request: Request,
) -> Option<i32> {
    match request {
        Request::Attest => control.send(&attest(manifest).encode()),
        Request::Prepare(generation) => match machine.prepare(generation) {
            Ok(()) => control.send(&Reply::Prepared.encode()),
            Err(failure) => control.send(&Reply::Failure(&failure).encode()),
        },
        Request::Launch(launch) => match machine.launch(launch) {
            Ok(ready) => control.send(&Reply::Ready(&ready).encode()),
            Err(failure) => control.send(&Reply::Failure(&failure).encode()),
        },
        Request::Execute(execute) => match machine.execute(execute) {
            Ok(executed) => control.send(&Reply::Executed(&executed).encode()),
            Err(failure) => control.send(&Reply::Failure(&failure).encode()),
        },
        Request::ExecuteStreaming(execute) => {
            // Every chunk is its own reply packet, sent while the command runs; the one final
            // reply that ends the request follows them.
            let outcome = machine.execute_streaming(execute, &mut |stream, bytes| {
                control.send(&Reply::Chunk(stream, bytes).encode());
            });
            match outcome {
                Ok(executed) => control.send(&Reply::Executed(&executed).encode()),
                Err(failure) => control.send(&Reply::Failure(&failure).encode()),
            }
        }
        Request::Pause(instance) => match machine.pause(instance) {
            Ok(()) => control.send(&Reply::Paused(instance).encode()),
            Err(failure) => control.send(&Reply::Failure(&failure).encode()),
        },
        Request::Resume(instance) => match machine.resume(instance) {
            Ok(()) => control.send(&Reply::Resumed(instance).encode()),
            Err(failure) => control.send(&Reply::Failure(&failure).encode()),
        },
        Request::Memory(instance, requested) => match machine.memory(instance, requested) {
            Ok(answer) => control.send(&Reply::Memory(answer).encode()),
            Err(failure) => control.send(&Reply::Failure(&failure).encode()),
        },
        Request::Stop(stop) => match machine.stop(stop) {
            Ok(stopped) => {
                control.send(&Reply::Stopped(&stopped).encode());
                // The Machine proved its cleanup, so this worker has nothing left to own.
                return Some(exit::OK);
            }
            Err(failure) => control.send(&Reply::Failure(&failure).encode()),
        },
        Request::Output(window) => {
            let bytes = machine.output(&window).unwrap_or_default();
            control.send(&Reply::Output(bytes).encode());
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        Request::Pty(request) => match machine.pty(&request) {
            Ok(answer) => control.send(&Reply::Pty(&answer).encode()),
            Err(failure) => control.send(&Reply::Failure(&failure).encode()),
        },
        Request::Workspace { .. } => unreachable!("descriptor requests are handled at receive"),
        Request::Claim { .. }
        | Request::File(_)
        | Request::Checkpoint(..)
        | Request::AttestArtifact(..)
        | Request::Recover(..)
        | Request::Fork(..) => {
            unreachable!("descriptor requests are handled at receive")
        }
        Request::Capture(_) => control.send(&Reply::Rejected("no kernel to boot").encode()),
        Request::Seal => control.send(&seal().encode()),
        Request::Shutdown(status) => return Some(status),
    }
    None
}

/// Narrows the filter to its steady-state phase, after which the startup-only syscalls that
/// attestation and setup need are seccomp kills rather than errors.
fn seal<'a>() -> Reply<'a> {
    match install_filter(Phase::SteadyState) {
        Ok(()) => {
            soma_kvm::x86_64::retain_watchdog_handler_until_process_exit();
            Reply::Sealed
        }
        // A failed transition leaves the startup filter in place; the kernel installs a filter
        // atomically, so nothing partial can be running.
        Err(_) => Reply::Rejected("the steady-state filter could not be installed"),
    }
}
