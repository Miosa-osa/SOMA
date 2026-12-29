//! The volume of a launch, opened and locked before its machine exists, in a jail or not.

use std::{
    fs::{File, OpenOptions},
    num::NonZeroU64,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use soma::{BackendFailureKind, InstanceId};
use soma_generation::generation_manifest::PersistenceBinding;
use soma_hostd::{FailureCode, Reply, Request, client::HostClient};

use super::super::{runtime::SOCKET_VARIABLE, scratch_volume};

/// How long a launch goes on asking a store that cannot be reached, as while it is restarted.
const STORE_BACK_WITHIN: Duration = Duration::from_secs(5);

/// The volume of a machine this process holds itself, which has no jail to hand it to.
///
/// # Errors
///
/// Refuses a volume that is not the Instance's any more, and one its Generation has no device for.
pub(in crate::backend::kvm) fn open_resident(
    instance: &InstanceId,
    volume: Option<&soma::VolumeAttachment>,
    persistence: &PersistenceBinding,
) -> Result<Option<File>, BackendFailureKind> {
    match volume {
        None => Ok(None),
        Some(_) if !persistence.enabled => Err(BackendFailureKind::WorkloadRejected),
        Some(volume) => open_for(instance, volume, persistence).map(|(file, _)| Some(file)),
    }
}

/// Opens and locks `volume` for a launch of `instance`, and says how large it is.
pub(super) fn open_for(
    instance: &InstanceId,
    volume: &soma::VolumeAttachment,
    persistence: &PersistenceBinding,
) -> Result<(File, NonZeroU64), BackendFailureKind> {
    let rejected = BackendFailureKind::WorkloadRejected;
    let capacity = NonZeroU64::new(u64::from(persistence.size_class_gib) << 30).ok_or(rejected)?;
    // The disk made with the machine is no volume of the store.
    let scratch = *volume == scratch_volume::current(instance)?;
    let store = std::env::var_os(SOCKET_VARIABLE)
        .filter(|_| !scratch)
        .map(PathBuf::from);
    let instance = soma_hostd::InstanceId::from_hex(instance.as_str()).map_err(|_| rejected)?;
    let file = open_owned(store.as_deref(), instance, volume, capacity)?;
    Ok((file, capacity))
}

/// Opens and locks the volume the store at `store` handed out for `instance`, if it is still its.
///
/// The store hands out a path, and gives a volume that no machine holds to the next Instance of
/// its tenant that attaches it, also in the moment before this machine opens it. It moves none
/// whose lock is held, so what it says once the lock is taken stays true. A caller that named a
/// file with no store to ask has the file alone.
pub(in crate::backend::kvm) fn open_owned(
    store: Option<&Path>,
    instance: soma_hostd::InstanceId,
    volume: &soma::VolumeAttachment,
    capacity: NonZeroU64,
) -> Result<File, BackendFailureKind> {
    let file = open_locked(&volume.path, capacity)?;
    let Some(store) = store else {
        return Ok(file);
    };
    match asked(store, &Request::VolumeOwned { instance })? {
        Reply::VolumeOwned { volume: owned, .. } if *owned.as_bytes() == volume.id => Ok(file),
        Reply::VolumeOwned { .. } => Err(BackendFailureKind::ResourceConflict),
        Reply::Failed(code) if code == FailureCode::VolumeMissing as u16 => {
            Err(BackendFailureKind::ResourceConflict)
        }
        refused => Err(super::refusal(&refused)),
    }
}

fn open_locked(path: &Path, capacity: NonZeroU64) -> Result<File, BackendFailureKind> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| BackendFailureKind::Unavailable)?;
    let info = file
        .metadata()
        .map_err(|_| BackendFailureKind::Unavailable)?;
    if !info.is_file() || info.len() != capacity.get() {
        return Err(BackendFailureKind::WorkloadRejected);
    }
    // A store operation holds the lock for a moment; a live machine holds it for good (SOMA#234).
    match soma_vmm::sandbox::lock_volume(&file, path, soma_vmm::sandbox::VOLUME_LOCK_WAIT) {
        Ok(()) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            Err(BackendFailureKind::ResourceConflict)
        }
        Err(_) => Err(BackendFailureKind::Unavailable),
    }
}

/// The store's answer to a question that changes nothing, so that it can be asked again.
fn asked(store: &Path, question: &Request) -> Result<Reply, BackendFailureKind> {
    let began = Instant::now();
    loop {
        match HostClient::connect(store).and_then(|client| client.call(question)) {
            Ok(reply) => return Ok(reply),
            Err(_) if began.elapsed() < STORE_BACK_WITHIN => {
                thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return Err(BackendFailureKind::Unavailable),
        }
    }
}
