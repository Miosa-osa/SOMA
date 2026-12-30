//! A machine that outlives the process which asked for it.
//!
//! A KVM sandbox is a set of descriptors, a guest memory mapping, a vCPU thread, and an
//! authenticated session. All four belong to one process, so a machine can only survive its
//! launching command if some other process is holding them. That process is what this module
//! starts and addresses.
//!
//! One host serves one Instance for its whole life. It binds the socket named by that Instance
//! before it builds anything, launches exactly the machine the client asked for, reports the
//! facts of that launch on its standard output, and then answers execute, inspect, and cleanup
//! over the socket until the machine is released. Nothing about the machine changes: the host
//! runs the same resident lifecycle the one-shot path runs, so the per-Instance identity, the
//! sterile assignment, and the Noise session are established exactly once, by the process that
//! holds them.

mod bootstrap;
pub(super) mod channel;
mod client_launch;
mod command;
mod control;
pub(in crate::backend::kvm) mod jail_record;
mod live_cgroup;
mod reaper;
mod serve;
mod sterile;
mod transport;
mod tunnel;
mod warm;
mod warm_gate;
mod window;
mod wire;
pub(crate) use control::{
    attach_extra_volume, checkpoint, detach_extra_volume, pause, resize, resume, set_egress,
    workspace,
};

#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use soma::{
    BackendFailureKind, CleanupEvidence, CommandStatus, EffectiveNetwork, FileAnswer, FileCaller,
    FileOperation, InstanceId, MachineState, PtyAnswer, PtyOperation, SandboxLiveness,
};
use soma_vmm::sandbox::ceiling;

pub(crate) use bootstrap::host_machine;
pub(in crate::backend) use client_launch::LaunchHandoff;
pub(super) use client_launch::{HostedLaunch, launch};
pub(super) use command::{execute, execute_streaming};
pub(in crate::backend::kvm) use live_cgroup::{under_root_lock, vacate::vacate};
pub(in crate::backend::kvm) use serve::worker_is_running;
pub(crate) use sterile::{
    PrewarmPlan, TargetPlan, install_sets, prewarm as prewarm_machine_hosts, snapshot,
};
use transport::{ask, ask_for, await_close, open, read_answer};
pub(crate) use tunnel::open_tunnel;
use wire::{Answer, Call};
pub(in crate::backend::kvm) use wire::{HeadSpanWire, Launched};

/// Who holds the machines this Backend launches.
pub(super) enum Role {
    /// This process does, for as long as it runs. That is the one-shot lifecycle `soma run`
    /// needs, and it is measured without a second process anywhere in the path.
    Resident,
    /// A process that holds exactly one requested Instance and exits with it.
    MachineHost,
    /// A host process does, addressed by Instance identity under this directory.
    Hosted(PathBuf),
}

/// How long a request that does real work waits for its host to begin with it.
///
/// It outlasts a checkpoint, the longest thing a healthy host does for another caller of this
/// Instance without the Instance turn. It need not outlast everything that can be in front, such
/// as a recursive remove whose caller died: a request whose turn does not come was never sent, so
/// giving up is a refusal that changed nothing. Every ceiling below starts when the turn has come.
const TURN_CEILING: Duration =
    super::checkpoint::CHECKPOINT_CEILING.saturating_add(Duration::from_mins(2));
/// The same for every other request.
pub(super) const CONTROL_TURN: Duration = Duration::from_mins(2);
/// How long a caller waits for one filesystem operation, without its
/// [`file_work`](soma_vmm::control::file_work).
const FILE_CEILING: Duration = ceiling::behind_own_request(Duration::from_secs(330));
/// How long a caller waits for a workspace change, and for a release that asks the guest to leave.
/// Both wait until the guest has written what it holds.
pub(super) const WORKSPACE_CEILING: Duration =
    ceiling::WORKSPACE.saturating_add(Duration::from_mins(2));
pub(super) const STOP_CEILING: Duration = ceiling::STOP.saturating_add(Duration::from_mins(2));
// A workspace change takes no Instance turn either, so a command may find one in front of it.
const _: () = assert!(WORKSPACE_CEILING.as_secs() < TURN_CEILING.as_secs());
/// How long a caller waits for an inspection, a forced release or any other request with no wait of
/// its own, which includes the worker's own request to its guest that may be in front of it.
pub(super) const CONTROL_CEILING: Duration = ceiling::behind_own_request(Duration::from_secs(120));
/// How long a caller waits for one terminal operation.
///
/// A read states the longest it will wait for its first byte, so the ceiling is that bound with
/// room for the exchange around it.
const PTY_CEILING: Duration = ceiling::PTY.saturating_add(Duration::from_secs(30));

/// One completed command as it crossed back from the host.
pub(super) struct Executed {
    pub(super) status: CommandStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

/// Whether nothing is left on this host of an Instance no host answers for.
///
/// Its host's own cgroup leaf is waited for and removed as [`vacate`] says, the jail an earlier
/// host recorded and could not prove gone is reclaimed with `jail`, and the socket name a killed
/// host left is removed. `false` is a release that must be asked for again: a process of the
/// Instance, or a jail it was held in, may still be there.
pub(super) fn gone(
    directory: &Path,
    instance: &InstanceId,
    forced: bool,
    jail: Option<&super::jailed::Anchors>,
) -> bool {
    let socket = channel::socket_path(directory, instance);
    if !vacate(directory, instance, forced)
        || !jail_record::settled(&socket, jail, jail_record::Asked::ToRelease)
    {
        return false;
    }
    channel::forget_abandoned(&window::door_path(&socket));
    channel::forget_abandoned(&socket);
    true
}

/// Why an operation against a hosted Instance produced no answer.
#[derive(Clone, Copy, Debug)]
pub(super) enum HostFailure {
    /// No host here serves this Instance.
    Absent,
    /// A host answered with a refusal, or the exchange with it broke or could not be started.
    Refused(BackendFailureKind),
}

/// Asks the host holding this Instance for one bounded filesystem operation.
///
/// A whole-file transfer is several guest records, so it is given longer than the control ceiling:
/// the guest is doing real work for the whole of it. One that may copy a whole file or remove a
/// tree adds the budget the guest has for it, as every wait inside this one does. It is not sent
/// when `caller` goes away before the host's turn comes.
pub(super) fn file(
    directory: &Path,
    instance: &InstanceId,
    operation: &FileOperation,
    caller: Option<&FileCaller>,
) -> Result<FileAnswer, HostFailure> {
    let call = Call::File {
        instance_id: instance.clone(),
        operation: operation.clone(),
    };
    let ceiling = FILE_CEILING + soma_vmm::control::file_work(operation);
    match ask_for(caller, directory, instance, &call, TURN_CEILING, ceiling)? {
        Answer::FileAnswered { answer } => Ok(answer),
        Answer::Refused(refusal) => Err(HostFailure::Refused(refusal.into())),
        _ => Err(HostFailure::Refused(BackendFailureKind::GuestFailure)),
    }
}

/// Asks the host holding this Instance for one bounded terminal operation.
///
/// The control ceiling is not enough here: a read may ask the guest to wait a minute for its
/// first byte, and the caller has to outwait what it asked for or it would report a host as
/// broken for doing exactly what the request said.
pub(super) fn pty(
    directory: &Path,
    instance: &InstanceId,
    operation: &PtyOperation,
) -> Result<PtyAnswer, HostFailure> {
    let call = Call::Pty {
        instance_id: instance.clone(),
        operation: operation.clone(),
    };
    match ask(directory, instance, &call, TURN_CEILING, PTY_CEILING)? {
        Answer::PtyAnswered { answer } => Ok(answer),
        Answer::Refused(refusal) => Err(HostFailure::Refused(refusal.into())),
        _ => Err(HostFailure::Refused(BackendFailureKind::GuestFailure)),
    }
}

/// Whether a host serves this Instance; `Absent` only when that is proven.
pub(super) fn liveness(directory: &Path, instance: &InstanceId) -> SandboxLiveness {
    match channel::connect(directory, instance) {
        Ok(_) => SandboxLiveness::Live,
        Err(HostFailure::Absent) => SandboxLiveness::Absent,
        Err(HostFailure::Refused(_)) => SandboxLiveness::Unknown,
    }
}

pub(super) fn inspect(
    directory: &Path,
    instance: &InstanceId,
) -> Result<(MachineState, EffectiveNetwork), HostFailure> {
    let call = Call::Inspect {
        instance_id: instance.clone(),
    };
    match ask(directory, instance, &call, CONTROL_TURN, CONTROL_CEILING)? {
        Answer::Inspected { state, network } => Ok((state, network)),
        Answer::Refused(refusal) => Err(HostFailure::Refused(refusal.into())),
        _ => Err(HostFailure::Refused(BackendFailureKind::Unavailable)),
    }
}

/// How long a suspension may take: reading every byte of guest memory and the private head.
///
/// The host gives the machine a time for it, and this caller has to outwait that.
const SUSPEND_CEILING: Duration = ceiling::SUSPEND.saturating_add(Duration::from_mins(2));

/// Asks the host holding `instance` to suspend it into `staging`; `false` is a refusal.
///
/// A suspension that was never sent, because its turn never came or the host could not be reached
/// for a reason of this process's own, fails with [`BackendFailureKind::MachineBusy`], and the
/// machine runs on. So it does after [`BackendFailureKind::CapacityExhausted`], which says that the
/// disk may have no room for the Suspension; a host built before that check makes none.
///
/// `begin` is called once the host listens to this caller, and nothing is sent when it fails or
/// takes so long that the host may stop listening.
pub(super) fn suspend(
    directory: &Path,
    instance: &InstanceId,
    staging: std::path::PathBuf,
    begin: &dyn Fn() -> Result<(), BackendFailureKind>,
) -> Result<bool, HostFailure> {
    let call = Call::Suspend {
        instance_id: instance.clone(),
        staging,
        knows_no_room: true,
    };
    let (turn, within) = (TURN_CEILING, SUSPEND_CEILING);
    match transport::ask_once(begin, directory, instance, &call, turn, within)? {
        Answer::Suspended => Ok(true),
        Answer::SuspendRefused => Ok(false),
        Answer::Refused(refusal) => Err(HostFailure::Refused(refusal.into())),
        _ => Err(HostFailure::Refused(BackendFailureKind::Unavailable)),
    }
}

/// Releases the hosted machine, and waits for the host to close the connection.
///
/// The host removes its socket and releases the guest before closing the connection.
///
/// The host answers one caller at a time. A release sent while it serves a command waits behind
/// that command, and this caller gives up after [`CONTROL_TURN`] without having sent it. So a
/// destroy does not end a command that is running on a hosted machine: it fails, and succeeds
/// when sent again once the command has ended. Ending it sooner needs a way into the host that does not wait for the
/// command. The host has one, its door, and it takes an egress close and nothing else.
pub(super) fn cleanup(
    directory: &Path,
    instance: &InstanceId,
    forced: bool,
) -> Result<CleanupEvidence, HostFailure> {
    let call = Call::Cleanup {
        instance_id: instance.clone(),
        forced,
    };
    let within = if forced {
        CONTROL_CEILING
    } else {
        STOP_CEILING
    };
    let mut stream = open(directory, instance, &call, CONTROL_TURN, within)
        // Whoever asked for the release may have run something, so its failure must not be read
        // as one of an operation that did nothing.
        .map_err(|failure| match failure {
            HostFailure::Refused(BackendFailureKind::MachineBusy) => {
                HostFailure::Refused(BackendFailureKind::Unavailable)
            }
            other => other,
        })?;
    let evidence = match read_answer(&stream)? {
        Answer::Cleaned { evidence } => evidence,
        Answer::Refused(refusal) => return Err(HostFailure::Refused(refusal.into())),
        _ => return Err(HostFailure::Refused(BackendFailureKind::CleanupFailure)),
    };
    await_close(&mut stream)?;
    live_cgroup::remove_leaf(instance);
    Ok(evidence)
}
