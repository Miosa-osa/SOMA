//! Asking a guest to suspend, and reading the suspended machine into the three plaintext members
//! of a Suspension (ADR 0034).
//!
//! Whether the machine can be read at all is settled first, by [`admit`]: a guest that has
//! acknowledged Suspend cannot be given back, so a capture that must fail is never asked for.
//!
//! When the read starts the guest agent has acknowledged Suspend: it took the link down, flushed the overlay,
//! and retired the session before it answered. What is left is the host's half, which is the same
//! quiesce and read a Generation capture performs, started from that acknowledgement instead of
//! from a console line. The members are written plaintext into the staging directory the owner
//! named; sealing them under the Suspension's data key and removing the plaintext is the store's
//! job, on the host's encrypted data mount.
//!
//! A captured machine is never resumed in place: it is released here, after the read, and a
//! resume restores a new machine from the sealed Suspension.

use std::fs::File;
use std::sync::mpsc::Sender;
use std::time::Instant;

use soma_guest::{GuestApi, HostControlIo, OperationId, RepairedHostControl};
use soma_kvm::x86_64::{
    CaptureOutcome, CapturePoint, CaptureRequest, CaptureTargets, SandboxMachine, SnapshotError,
    SnapshotPaths, SuspendAdmission, capture,
};

use super::super::ceiling::{LAST_PAUSE_GRACE, SUSPEND_CAPTURE};
use super::super::identity::fresh16;
use super::super::session::{Response, SessionError, SuspendTarget};
use super::files::nonce_text;

/// The console line a suspended agent prints, recorded as the state member's marker so a
/// Suspension's state can never be mistaken for a Generation's.
pub const SUSPENSION_POINT_LINE: &[u8] = b"suspended, awaiting launch material";

/// The disk handles a suspension reads, duplicated when the machine was built.
pub struct SuspendDisks {
    pub root: File,
    pub overlay: Option<File>,
}

/// What asking a session to suspend left.
pub(super) enum Step<I: HostControlIo> {
    /// The owner was told of the refusal and the guest was told nothing.
    Refused(Box<RepairedHostControl<I>>),
    /// The guest retired its session and is parked; the machine may be read.
    Acknowledged(SuspendAdmission),
}

/// Whether a capture of `machine` into `target` could succeed, or the answer of its refusal, whose
/// reason goes to the log. One that `may` not be suspended at all is refused without looking.
pub(super) fn admit(
    may: bool,
    extra_attached: bool,
    machine: &SandboxMachine,
    target: &SuspendTarget,
) -> Result<SuspendAdmission, Response> {
    if machine.any_extra_volume_attached() || extra_attached {
        return Err(Response::SuspendExtraVolumesAttached);
    }
    if !may {
        return Err(Response::SuspendRefused);
    }
    machine
        .admit_suspension(&target.directory, target.available_bytes)
        .map_err(|error| {
            eprintln!("soma: suspension refused, the sandbox runs on: {error}");
            if matches!(error, SnapshotError::NoRoom { .. }) {
                Response::SuspendNoRoom
            } else {
                Response::SuspendRefused
            }
        })
}

/// Runs suspend admission and the guest suspend exchange in one step.
pub(super) fn serve<I: HostControlIo>(
    may: bool,
    extra_attached: bool,
    machine: &SandboxMachine,
    target: &SuspendTarget,
    (repaired, guest_api): (RepairedHostControl<I>, &mut Option<GuestApi>),
    responses: &Sender<Response>,
) -> Result<Step<I>, SessionError> {
    let admission = admit(may, extra_attached, machine, target);
    ask(repaired, admission, guest_api, responses)
}

/// Asks the guest to suspend, or refuses with nothing sent and hands the untouched session back.
///
/// `admission` holds the answer for a machine that cannot be read into a Suspension. A guest
/// without the integrated suspension capability could poison its session, and is answered
/// `SuspendRefused`.
pub(super) fn ask<I: HostControlIo>(
    repaired: RepairedHostControl<I>,
    admission: Result<SuspendAdmission, Response>,
    guest_api: &mut Option<GuestApi>,
    responses: &Sender<Response>,
) -> Result<Step<I>, SessionError> {
    let refuse = |repaired, answer| {
        responses.send(answer).map_err(|_| SessionError::Gone)?;
        Ok(Step::Refused(Box::new(repaired)))
    };
    let admission = match admission {
        Ok(admission) => admission,
        Err(answer) => return refuse(repaired, answer),
    };
    let (repaired, level) = repaired
        .ensure_guest_api(guest_api, || nonce_text(&fresh16()).into_bytes())
        .map_err(|_| SessionError::Execute)?;
    if !level.has_suspend() {
        return refuse(repaired, Response::SuspendRefused);
    }
    let operation = OperationId::new(fresh16()).map_err(|_| SessionError::Execute)?;
    repaired
        .suspend(operation)
        .map_err(|_| SessionError::Suspend)?;
    Ok(Step::Acknowledged(admission))
}

/// Reads the paused machine into `target`.
///
/// # Errors
///
/// Returns [`SessionError::Suspend`] when the machine could not be quiesced or read; nothing
/// complete is published then.
pub fn read(
    machine: &mut SandboxMachine,
    disks: &mut SuspendDisks,
    (target, admission): (&SuspendTarget, SuspendAdmission),
    generation: [u8; 32],
    contract: soma_kvm::contract::MachineContract,
) -> Result<CaptureOutcome, SessionError> {
    let request = CaptureRequest {
        targets: CaptureTargets::Directory(SnapshotPaths::new(target.directory.clone())),
        candidate_id: generation,
        root: &mut disks.root,
        overlay: disks.overlay.as_mut(),
        repair_point_line: SUSPENSION_POINT_LINE.to_vec(),
        // The guest retired its session, so there is no machine to run on instead.
        grace: LAST_PAUSE_GRACE,
        contract,
        point: CapturePoint::Acknowledged(admission),
    };
    let started = Instant::now();
    let captured = capture(
        machine,
        request,
        Instant::now() + LAST_PAUSE_GRACE + SUSPEND_CAPTURE,
    );
    eprintln!(
        "soma: suspension capture took {} ms",
        started.elapsed().as_millis()
    );
    captured.map_err(|error| {
        // The typed answer carries no detail, so the reason is written where the machine host's
        // log goes (SOMA_MACHINE_HOST_LOG), for the operator who has to explain a lost machine.
        eprintln!("soma: suspension capture failed: {error}");
        SessionError::Suspend
    })
}

#[cfg(test)]
pub(super) mod tests;
