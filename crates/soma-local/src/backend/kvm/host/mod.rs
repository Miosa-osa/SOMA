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
pub(crate) use control::{checkpoint, pause, resize, resume, set_egress, workspace};

#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use soma::{
    BackendFailureKind, CleanupEvidence, CommandStatus, EffectiveNetwork, FileAnswer,
    FileOperation, InstanceId, MachineState, PtyAnswer, PtyOperation, SandboxLiveness,
};

pub(crate) use bootstrap::host_machine;
pub(in crate::backend) use client_launch::LaunchHandoff;
pub(super) use client_launch::{HostedLaunch, launch};
pub(super) use command::{execute, execute_streaming};
pub(in crate::backend::kvm) use live_cgroup::{under_root_lock, vacate::vacate};
pub(in crate::backend::kvm) use serve::worker_is_running;
pub(crate) use sterile::{
    PrewarmPlan, TargetPlan, install_sets, prewarm as prewarm_machine_hosts, snapshot,
};
use transport::{ask, await_close, exchange, open};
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

/// How long a caller waits for the answer to one bounded command.
///
/// It exceeds the ceiling the host itself puts on a command, so a host that answers late is
/// still heard rather than reported as broken by the process that asked it.
const EXECUTE_CEILING: Duration = Duration::from_secs(330);
/// How long a caller waits for an inspection or a release.
pub(super) const CONTROL_CEILING: Duration = Duration::from_secs(120);
/// How long a caller waits for one terminal operation.
///
/// A read states the longest it will wait for its first byte, so the ceiling is that bound with
/// room for the exchange around it.
const PTY_CEILING: Duration = Duration::from_millis(soma::MAX_PTY_WAIT_MILLIS as u64 + 60_000);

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
/// A whole-file transfer is several guest records, so it is given the command ceiling rather
/// than the control one: it can take about as long as a command and for the same reason, which
/// is that the guest is doing real work for the whole of it.
pub(super) fn file(
    directory: &Path,
    instance: &InstanceId,
    operation: &FileOperation,
) -> Result<FileAnswer, HostFailure> {
    let call = Call::File {
        instance_id: instance.clone(),
        operation: operation.clone(),
    };
    match ask(directory, instance, &call, EXECUTE_CEILING)? {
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
    match ask(directory, instance, &call, PTY_CEILING)? {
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
    match ask(directory, instance, &call, CONTROL_CEILING)? {
        Answer::Inspected { state, network } => Ok((state, network)),
        Answer::Refused(refusal) => Err(HostFailure::Refused(refusal.into())),
        _ => Err(HostFailure::Refused(BackendFailureKind::Unavailable)),
    }
}

/// How long a suspension may take: reading every byte of guest memory and the private head.
const SUSPEND_CEILING: Duration = Duration::from_mins(11);

/// Asks the host holding `instance` to suspend it into `staging`; `false` is a refusal.
pub(super) fn suspend(
    directory: &Path,
    instance: &InstanceId,
    staging: std::path::PathBuf,
) -> Result<bool, HostFailure> {
    let call = Call::Suspend {
        instance_id: instance.clone(),
        staging,
    };
    match ask(directory, instance, &call, SUSPEND_CEILING)? {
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
/// that command, and this caller gives up after [`CONTROL_CEILING`]. So a destroy does not end a
/// command that is running on a hosted machine: it fails, and succeeds when sent again once the
/// command has ended. Ending it sooner needs a way into the host that does not wait for the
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
    let mut stream = open(directory, instance, CONTROL_CEILING)?;
    let evidence = match exchange(&mut stream, &call)? {
        Answer::Cleaned { evidence } => evidence,
        Answer::Refused(refusal) => return Err(HostFailure::Refused(refusal.into())),
        _ => return Err(HostFailure::Refused(BackendFailureKind::CleanupFailure)),
    };
    await_close(&mut stream)?;
    live_cgroup::remove_leaf(instance);
    Ok(evidence)
}
