//! Serializes the volume store and live worker changes through the sole owner of the Instance.

use std::{
    num::NonZeroU64,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use soma::{BackendFailureKind, InstanceId, VolumeAttachment};
use soma_guest::WorkspaceOutcome;
use soma_hostd::{
    AttachFrame, DetachFrame, FailureCode, Reply, Request, client::HostClient, volume::VolumeState,
};
use soma_vmm::sandbox::WorkspaceChange;

use crate::backend::kvm::{
    KvmBackend, held, jailed_volume::open_owned, runtime::SOCKET_VARIABLE, scratch_volume,
};

use super::Live;

type Transition = Result<Reply, BackendFailureKind>;

/// How long a restart waits for the store in all: to say what the Instance owns, and to open that
/// volume, which checks and may repair its filesystem first. Either question also waits for a
/// check of the same volume that another request started, so they share one limit. The host
/// answers nobody meanwhile, so it is not longer.
const CONFIRMED_WITHIN: Duration = Duration::from_secs(120);

/// How long a restart leaves the store alone after an answer that the volume is busy.
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(1);

/// What a machine's workspace device stands on, read when its guest ends it to start again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::backend::kvm) enum Workspace {
    /// The disk made with the machine, whatever is on it by now.
    Scratch,
    /// A volume of the host's store, whichever one the store says the Instance owns.
    Durable,
    /// Nothing: the volume was detached while the machine ran.
    Detached,
}

impl Workspace {
    /// The disk to start `instance` again with, once its machine is released.
    ///
    /// The request the machine was first launched with does not say it: a restore and a fork name
    /// no volume there, and a live detach does not change it. The host's store is asked instead,
    /// at `socket`, and must say that the Instance owns an attached volume. It is given a bounded
    /// time, because the thread that waits is the only one that answers for the Instance.
    ///
    /// # Errors
    ///
    /// Refuses a detached workspace, and a durable one the store does not confirm. An empty disk
    /// in its place would take writes that are lost with the machine.
    pub(in crate::backend::kvm) fn attachment(
        self,
        instance: &InstanceId,
        size_class_gib: u32,
        socket: Option<&Path>,
    ) -> Result<VolumeAttachment, BackendFailureKind> {
        match self {
            Self::Scratch => return scratch_volume::current(instance),
            Self::Detached => return Err(BackendFailureKind::ResourceConflict),
            Self::Durable => {}
        }
        let socket = socket.ok_or(BackendFailureKind::Unavailable)?;
        // The store opens no volume a machine this process aborted still holds.
        held::finish_released();
        owned_volume(instance, size_class_gib, socket, CONFIRMED_WITHIN)
    }
}

/// The attached volume the store at `socket` says `instance` owns, asked for and then opened
/// before `limit` is over.
fn owned_volume(
    instance: &InstanceId,
    size_class_gib: u32,
    socket: &Path,
    limit: Duration,
) -> Result<VolumeAttachment, BackendFailureKind> {
    let instance = soma_hostd::InstanceId::from_hex(instance.as_str())
        .map_err(|_| BackendFailureKind::WorkloadRejected)?;
    let asked = Instant::now();
    // The store refuses a request that waited for another one's check as busy, sooner than this
    // limit and having changed nothing, so it is asked again for as long as there is time.
    let ask = |request| -> Transition {
        loop {
            let reply = HostClient::connect_within(socket, limit.saturating_sub(asked.elapsed()))
                .and_then(|host| host.call(&request))
                .map_err(|_| BackendFailureKind::Unavailable)?;
            let busy =
                matches!(reply, Reply::Failed(code) if code == FailureCode::VolumeBusy as u16);
            if !busy || asked.elapsed() + ASK_AGAIN_AFTER >= limit {
                return Ok(reply);
            }
            thread::sleep(ASK_AGAIN_AFTER);
        }
    };
    // Opening a volume attaches it, so whether it is attached is read before.
    let owned = match ask(Request::VolumeOwned { instance })? {
        Reply::VolumeOwned { volume, state } if state == VolumeState::Attached.code() => volume,
        _ => return Err(BackendFailureKind::ResourceConflict),
    };
    match ask(Request::VolumeOpen { instance })? {
        Reply::VolumeOpened {
            volume,
            size_class_gib: opened,
            path,
            ..
        } if volume == owned && opened == size_class_gib => {
            Ok(VolumeAttachment::new(*volume.as_bytes(), path))
        }
        _ => Err(BackendFailureKind::ResourceConflict),
    }
}

impl KvmBackend {
    /// The workspace the machine this process holds for `instance` has now.
    pub(in crate::backend::kvm) fn current_workspace(&self, instance: &InstanceId) -> Workspace {
        let live = self.live.as_ref();
        if live.is_some_and(|live| live.workspace_offline.is_some()) {
            Workspace::Detached
        } else if scratch_volume::exists(instance) {
            Workspace::Scratch
        } else {
            Workspace::Durable
        }
    }

    pub(in crate::backend::kvm) fn change_resident_workspace(
        &mut self,
        instance: &InstanceId,
        request: Request,
    ) -> Transition {
        let rejected = BackendFailureKind::WorkloadRejected;
        let host_instance =
            soma_hostd::InstanceId::from_hex(instance.as_str()).map_err(|_| rejected)?;
        let live = self.running_for(instance)?;
        if !live.checkpoint_source.has_volume {
            return Err(BackendFailureKind::Unsupported);
        }
        let socket = PathBuf::from(
            std::env::var_os(SOCKET_VARIABLE).ok_or(BackendFailureKind::Unavailable)?,
        );
        match request {
            Request::VolumeAttach(frame) if frame.instance == host_instance => {
                let generation = soma_hostd::GenerationId::from_hex(
                    live.generation.as_str().trim_start_matches("sha256:"),
                )
                .map_err(|_| rejected)?;
                if frame.generation != generation {
                    return Err(rejected);
                }
                attach(live, &socket, frame)
            }
            Request::VolumeDetach(frame) if frame.instance == host_instance => {
                detach(live, &socket, frame)
            }
            _ => Err(rejected),
        }
    }
}

fn attach(live: &mut Live, socket: &std::path::Path, frame: AttachFrame) -> Transition {
    if live.workspace_offline.is_some() {
        let binding = call(socket, &Request::WorkspaceStage(frame.clone()))?;
        let Reply::VolumeOpened {
            volume,
            size_class_gib,
            path,
            ..
        } = binding
        else {
            return fail_or_unavailable(binding);
        };
        if volume != frame.volume || size_class_gib != frame.size_class_gib {
            return Err(BackendFailureKind::WorkloadRejected);
        }
        let capacity = NonZeroU64::new(u64::from(size_class_gib) << 30)
            .ok_or(BackendFailureKind::WorkloadRejected)?;
        let disk = VolumeAttachment::new(*volume.as_bytes(), path);
        let file = open_owned(Some(socket), frame.instance, &disk, capacity)?;
        confirm_worker(live, WorkspaceChange::Attach(file))?;
        live.workspace_offline = None;
    }
    call(socket, &Request::WorkspaceCommit(frame))
}

fn detach(live: &mut Live, socket: &std::path::Path, frame: DetachFrame) -> Transition {
    let reply = release(live, socket, frame)?;
    // Once the machine has let go of the volume, another Instance may take it before the store
    // has recorded that. It is detached from this one all the same, and a repeat finds the same.
    let taken = matches!(reply, Reply::Failed(code) if code == FailureCode::VolumeBusy as u16)
        && live.workspace_offline == Some(frame.volume)
        && !owns(socket, frame)?;
    if taken {
        return Ok(Reply::VolumeDetached {
            volume: frame.volume,
            state: VolumeState::Detached.code(),
        });
    }
    Ok(reply)
}

/// Whether the store may still have the volume as this Instance's own.
fn owns(socket: &std::path::Path, frame: DetachFrame) -> Result<bool, BackendFailureKind> {
    let instance = frame.instance;
    Ok(match call(socket, &Request::VolumeOwned { instance })? {
        Reply::VolumeOwned { volume, .. } => volume == frame.volume,
        Reply::Failed(code) => code != FailureCode::VolumeMissing as u16,
        _ => return Err(BackendFailureKind::Unavailable),
    })
}

fn release(live: &mut Live, socket: &std::path::Path, frame: DetachFrame) -> Transition {
    let admitted = call(socket, &Request::WorkspaceAdmitDetach(frame))?;
    if !matches!(admitted, Reply::VolumeOwned { volume, .. } if volume == frame.volume) {
        return fail_or_unavailable(admitted);
    }
    if live.workspace_offline.is_none() {
        confirm_worker(live, WorkspaceChange::Detach)?;
        live.workspace_offline = Some(frame.volume);
    }
    call(socket, &Request::VolumeDetach(frame))
}

fn confirm_worker(live: &mut Live, change: WorkspaceChange) -> Result<(), BackendFailureKind> {
    match live.held.change_workspace(change)? {
        WorkspaceOutcome::Ready => Ok(()),
        WorkspaceOutcome::Refused => Err(BackendFailureKind::ResourceConflict),
        WorkspaceOutcome::Unsupported => Err(BackendFailureKind::Unsupported),
        WorkspaceOutcome::Inconsistent => Err(BackendFailureKind::GuestFailure),
    }
}

fn call(socket: &std::path::Path, request: &Request) -> Transition {
    HostClient::connect(socket)
        .and_then(|host| host.call(request))
        .map_err(|_| BackendFailureKind::Unavailable)
}

fn fail_or_unavailable(reply: Reply) -> Transition {
    if matches!(reply, Reply::Failed(_)) {
        Ok(reply)
    } else {
        Err(BackendFailureKind::Unavailable)
    }
}

#[cfg(test)]
pub(in crate::backend::kvm) mod restart_tests;
