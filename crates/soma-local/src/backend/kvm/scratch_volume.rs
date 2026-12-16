//! The disk a volume-declaring Generation gets when its launch names no volume (SOMA#262).
//!
//! Every Generation declares the durable volume, and the platform always attaches one. A caller
//! that launches without one still gets a machine: the device stands on a sparse all-zero file
//! under the head root, which the guest reads as "no volume for this Instance" and serves the
//! persistent paths from its private overlay instead. A volume that is present but damaged is
//! never mistaken for this, because only a superblock that is all zeros reads as no volume.
//!
//! The file belongs to the machine: it is made at launch, made again if a stopped host left it,
//! and removed with the machine.

use std::fs::{DirBuilder, OpenOptions};
use std::os::fd::AsFd as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::PathBuf;

use soma::{BackendFailureKind, InstanceId, OperationId, VolumeAttachment};

use super::boot::head::head_root;
use super::lifecycle::LaunchExtras;
use super::prepared::PreparedGeneration;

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
    prepared: &PreparedGeneration,
) -> Result<(Option<VolumeAttachment>, Guard<'a>), BackendFailureKind> {
    let persistence = &prepared.manifest.persistence;
    let restoring = extras.checkpoint.is_some() || extras.resume.is_some();
    if extras.volume.is_some() || restoring || !persistence.enabled {
        return Ok((
            extras.volume.clone(),
            Guard {
                instance,
                armed: false,
            },
        ));
    }
    let path = path(instance);
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).map_err(unavailable)?;
    }
    // Emptied first, so a file a stopped host left is all zeros again before it is sized.
    let file = std::fs::File::create(&path).map_err(unavailable)?;
    file.set_len(u64::from(persistence.size_class_gib) << 30)
        .map_err(unavailable)?;
    let guard = Guard {
        instance,
        armed: true,
    };
    let id = super::identity::instance_bytes(instance)?;
    Ok((Some(VolumeAttachment::new(id, path)), guard))
}

/// Returns whether `instance` currently owns an ephemeral scratch disk on this host.
pub(super) fn exists(instance: &InstanceId) -> bool {
    path(instance).is_file()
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
    if saved.metadata().map_err(unavailable)?.len() != expected {
        return Err(BackendFailureKind::WorkloadRejected);
    }
    let dest_path = path(destination);
    if let Some(directory) = dest_path.parent() {
        create_private_dir(directory)?;
    }
    // Always create a fresh inode so a restored scratch volume can never alias a prior run.
    let _absent = std::fs::remove_file(&dest_path);
    let mut dest = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&dest_path)
        .map_err(unavailable)?;
    let cloned = match soma_storage::reflink_file(saved.as_fd(), dest.as_fd()) {
        Ok(soma_storage::ReflinkOutcome::Cloned) => {
            dest.metadata().map_err(unavailable)?.len() == expected
        }
        Ok(soma_storage::ReflinkOutcome::Unsupported) => false,
        Err(_) => {
            let _ = std::fs::remove_file(&dest_path);
            return Err(BackendFailureKind::Unavailable);
        }
    };
    if !cloned && super::boot::head::copy_template(&mut saved, &mut dest).is_err() {
        let _ = std::fs::remove_file(&dest_path);
        return Err(BackendFailureKind::Unavailable);
    }
    let id = super::identity::instance_bytes(destination)?;
    Ok(VolumeAttachment::new(id, dest_path))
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

fn create_private_dir(directory: &std::path::Path) -> Result<(), BackendFailureKind> {
    if directory.exists() {
        return Ok(());
    }
    if let Some(parent) = directory.parent() {
        std::fs::create_dir_all(parent).map_err(unavailable)?;
    }
    match DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) => Err(BackendFailureKind::Unavailable),
    }
}

/// Removes `instance`'s scratch disk, if it has one.
pub(super) fn remove(instance: &InstanceId) {
    let _ = std::fs::remove_file(path(instance));
}

fn unavailable<E>(_: E) -> BackendFailureKind {
    BackendFailureKind::Unavailable
}

fn path(instance: &InstanceId) -> PathBuf {
    head_root()
        .join("scratch-volumes")
        .join(format!("{}.img", instance.as_str()))
}

#[cfg(test)]
mod tests {
    use soma::InstanceId;

    use super::{Guard, exists, path, remove};

    #[test]
    fn guard_removes_scratch_disk_on_failed_launch_and_keeps_it_when_disarmed() {
        let id = InstanceId::new("a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6").expect("id");
        let file = path(&id);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).expect("dir");
        }
        assert!(!exists(&id));
        std::fs::write(&file, b"scratch").expect("create");
        assert!(exists(&id));
        {
            let _guard = Guard {
                instance: &id,
                armed: true,
            };
        }
        assert!(
            !exists(&id),
            "dropping an armed guard must remove the scratch disk"
        );

        std::fs::write(&file, b"scratch").expect("recreate");
        {
            let mut guard = Guard {
                instance: &id,
                armed: true,
            };
            guard.disarm();
        }
        assert!(
            exists(&id),
            "a disarmed guard hands ownership to the live machine"
        );
        remove(&id);
        assert!(!exists(&id));
    }
}
