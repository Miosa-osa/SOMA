//! The disk a volume-declaring Generation gets when its launch names no volume (SOMA#262).
//!
//! Every Generation declares the durable volume, and the platform always attaches one. A caller
//! that launches without one still gets a machine: the device stands on a sparse all-zero file
//! under the head root, which the guest reads as "no volume for this Instance" and serves the
//! persistent paths from its private overlay instead. A volume that is present but damaged is
//! never mistaken for this, because only a superblock that is all zeros reads as no volume.
//!
//! The file belongs to the machine: it is made at launch, made again if a stopped host left it,
//! kept while the machine's own guest restarts it, and removed with the machine. A launch that
//! does not stand on it removes one a stopped host left, so the file is there only while the
//! machine runs on it. The file of a machine that was lost with its host is removed at the next
//! start of the service ([`orphans`]).

use std::fs::{DirBuilder, OpenOptions};
use std::os::fd::AsFd as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use soma::{BackendFailureKind, InstanceId, OperationId, VolumeAttachment};
use soma_generation::generation_manifest::PersistenceBinding;

use super::boot::head::head_root;
use super::lifecycle::LaunchExtras;

mod held;
mod orphans;
pub(super) use held::exists;
use held::refuse_held;
pub(super) use orphans::sweep;

/// Free bytes a launch leaves on the head root for the heads and scratch disks already there.
///
/// They are sparse and all grow into it. The volume store keeps as much on its own root.
const HEAD_ROOT_RESERVE: u64 = 1 << 30;

/// Removes a newly created scratch disk if the launch fails before owning the machine.
pub(super) struct Guard<'a> {
    instance: &'a InstanceId,
    armed: bool,
}

impl Guard<'_> {
    /// Hands ownership of the scratch disk to the live machine; `cleanup_resident` will remove it.
    pub(super) const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if self.armed {
            remove(self.instance);
        }
    }
}

/// The volume a launch serves: the one it names, a scratch disk when the Generation declares a
/// volume and the launch names none, and nothing otherwise.
///
/// A restore and a resume bring their own disk state, so they are never given a scratch disk.
pub(super) fn resolve<'a>(
    extras: &LaunchExtras<'_>,
    instance: &'a InstanceId,
    persistence: &PersistenceBinding,
) -> Result<(Option<VolumeAttachment>, Guard<'a>), BackendFailureKind> {
    let restoring = extras.checkpoint.is_some() || extras.resume.is_some();
    let path = path(instance);
    if extras.volume.is_some() || restoring || !persistence.enabled {
        // A machine its guest restarted names the scratch disk it already had.
        let armed = extras
            .volume
            .as_ref()
            .is_some_and(|volume| volume.path == path);
        if !armed {
            refuse_held(&path)?;
            remove(instance);
        }
        return Ok((extras.volume.clone(), Guard { instance, armed }));
    }
    refuse_held(&path)?;
    create_empty(&path, persistence.size_class_gib, HEAD_ROOT_RESERVE)?;
    let guard = Guard {
        instance,
        armed: true,
    };
    let id = super::identity::instance_bytes(instance)?;
    Ok((Some(VolumeAttachment::new(id, path)), guard))
}

/// Makes an all-zero disk at `path`, on a root that has `reserve` bytes free.
fn create_empty(path: &Path, size_class_gib: u32, reserve: u64) -> Result<(), BackendFailureKind> {
    // Removed first, so a file a stopped host left neither counts as used nor keeps its bytes.
    let _ = std::fs::remove_file(path);
    require_room(path, reserve)?;
    let file = std::fs::File::create(path).map_err(unavailable)?;
    file.set_len(u64::from(size_class_gib) << 30)
        .map_err(unavailable)
}

/// Makes the directory of `path`, and refuses as a full host when its filesystem has fewer than
/// `bytes` free.
fn require_room(path: &Path, bytes: u64) -> Result<(), BackendFailureKind> {
    let directory = path.parent().ok_or(BackendFailureKind::Unavailable)?;
    create_private_dir(directory)?;
    let disk = rustix::fs::statvfs(directory).map_err(unavailable)?;
    if disk.f_bavail.saturating_mul(disk.f_frsize) < bytes {
        return Err(BackendFailureKind::CapacityExhausted);
    }
    Ok(())
}

/// The scratch disk `instance` already has, with what is on it.
pub(super) fn current(instance: &InstanceId) -> Result<VolumeAttachment, BackendFailureKind> {
    let id = super::identity::instance_bytes(instance)?;
    Ok(VolumeAttachment::new(id, path(instance)))
}

/// Materializes an ephemeral scratch disk for `destination` from a published checkpoint's
/// saved `volume.raw`, using `FICLONE` when available and falling back to sparse extent copy.
pub(super) fn clone_from_checkpoint(
    destination: &InstanceId,
    source: &InstanceId,
    checkpoint: &OperationId,
    size_class_gib: u32,
) -> Result<VolumeAttachment, BackendFailureKind> {
    let expected = u64::from(size_class_gib) << 30;
    let mut saved = super::checkpoint::open_volume(source, checkpoint).map_err(unavailable)?;
    let disk = saved.metadata().map_err(unavailable)?;
    if disk.len() != expected {
        return Err(BackendFailureKind::WorkloadRejected);
    }
    let dest_path = path(destination);
    let written = disk.blocks().saturating_mul(512);
    require_room(&dest_path, HEAD_ROOT_RESERVE.saturating_add(written))?;
    // Always create a fresh inode so a restored scratch volume can never alias a prior run.
    let _absent = std::fs::remove_file(&dest_path);
    if let Err(refused) = clone_or_copy_to(&mut saved, &dest_path, expected) {
        let _ = std::fs::remove_file(&dest_path);
        return Err(refused);
    }
    let id = super::identity::instance_bytes(destination)?;
    Ok(VolumeAttachment::new(id, dest_path))
}

fn clone_or_copy_to(
    saved: &mut std::fs::File,
    dest_path: &Path,
    expected: u64,
) -> Result<(), BackendFailureKind> {
    let mut dest = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dest_path)
        .map_err(unwritten)?;
    let cloned = match soma_storage::reflink_file(saved.as_fd(), dest.as_fd()) {
        Ok(soma_storage::ReflinkOutcome::Cloned) => {
            dest.metadata().map_err(unavailable)?.len() == expected
        }
        Ok(soma_storage::ReflinkOutcome::Unsupported) => false,
        Err(error) => return Err(unwritten(error)),
    };
    if !cloned {
        super::boot::head::copy_template(saved, &mut dest).map_err(unwritten)?;
    }
    Ok(())
}

#[cfg(test)]
fn copy_to(saved: &mut std::fs::File, path: &Path) -> Result<(), BackendFailureKind> {
    let mut dest = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(unwritten)?;
    super::boot::head::copy_template(saved, &mut dest).map_err(unwritten)
}

/// A copy that ran out of room says so, as a copy the volume store refuses for that reason does.
#[allow(
    clippy::needless_pass_by_value,
    reason = "the signature `Result::map_err` hands an error to"
)]
fn unwritten(error: std::io::Error) -> BackendFailureKind {
    use std::io::ErrorKind;

    match error.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => BackendFailureKind::CapacityExhausted,
        _ => BackendFailureKind::Unavailable,
    }
}

/// Whether both the head root and its `scratch-volumes` directory are private to this broker.
pub(super) fn scratch_root_is_private() -> bool {
    if !super::boot::head::head_root_is_private() {
        return false;
    }
    let dir = head_root().join("scratch-volumes");
    std::fs::symlink_metadata(dir).is_ok_and(|metadata| {
        let shared = metadata.mode() & 0o077 != 0;
        metadata.is_dir() && !shared && metadata.uid() == rustix::process::geteuid().as_raw()
    })
}

fn create_private_dir(directory: &Path) -> Result<(), BackendFailureKind> {
    if directory.exists() {
        return Ok(());
    }
    if let Some(root) = directory.parent() {
        if let Some(parent) = root.parent() {
            std::fs::create_dir_all(parent).map_err(unwritten)?;
        }
        match DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => {}
            Err(_) if root.is_dir() => {}
            Err(error) => return Err(unwritten(error)),
        }
    }
    match DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(unwritten(error)),
    }
}

/// Removes `instance`'s scratch disk, if it has one.
pub(super) fn remove(instance: &InstanceId) {
    let _ = std::fs::remove_file(path(instance));
}

fn unavailable<E>(_: E) -> BackendFailureKind {
    BackendFailureKind::Unavailable
}

pub(super) fn path(instance: &InstanceId) -> PathBuf {
    directory().join(format!("{}.img", instance.as_str()))
}

fn directory() -> PathBuf {
    head_root().join("scratch-volumes")
}

#[cfg(test)]
mod tests;
