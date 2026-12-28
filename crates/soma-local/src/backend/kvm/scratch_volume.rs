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

use std::fs::OpenOptions;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use soma::{BackendFailureKind, InstanceId, OperationId, VolumeAttachment};
use soma_generation::generation_manifest::PersistenceBinding;

use super::boot::head::head_root;
use super::lifecycle::LaunchExtras;

mod orphans;
pub(super) use orphans::sweep;

/// Free bytes a launch leaves on the head root for the heads and scratch disks already there.
///
/// They are sparse and grow into the same free space, so on a root below this one more machine
/// would fail the writes of others. The volume store keeps as much on its own root.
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
            remove(instance);
        }
        return Ok((extras.volume.clone(), Guard { instance, armed }));
    }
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
    std::fs::create_dir_all(directory).map_err(unwritten)?;
    let disk = rustix::fs::statvfs(directory).map_err(unavailable)?;
    if disk.f_bavail.saturating_mul(disk.f_frsize) < bytes {
        return Err(BackendFailureKind::CapacityExhausted);
    }
    Ok(())
}

/// Returns whether `instance` currently owns an ephemeral scratch disk on this host.
pub(super) fn exists(instance: &InstanceId) -> bool {
    path(instance).is_file()
}

/// The scratch disk `instance` already has, with what is on it.
pub(super) fn current(instance: &InstanceId) -> Result<VolumeAttachment, BackendFailureKind> {
    let id = super::identity::instance_bytes(instance)?;
    Ok(VolumeAttachment::new(id, path(instance)))
}

/// Materializes an ephemeral scratch disk for `destination` from a published checkpoint's
/// saved `volume.raw`, preserving sparse holes so unused gigabytes cost neither I/O nor blocks.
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
    if let Err(refused) = copy_to(&mut saved, &dest_path) {
        let _ = std::fs::remove_file(&dest_path);
        return Err(refused);
    }
    let id = super::identity::instance_bytes(destination)?;
    Ok(VolumeAttachment::new(id, dest_path))
}

fn copy_to(saved: &mut std::fs::File, path: &Path) -> Result<(), BackendFailureKind> {
    let mut dest = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .mode(0o600)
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

/// Removes `instance`'s scratch disk, if it has one.
pub(super) fn remove(instance: &InstanceId) {
    let _ = std::fs::remove_file(path(instance));
}

fn unavailable<E>(_: E) -> BackendFailureKind {
    BackendFailureKind::Unavailable
}

fn path(instance: &InstanceId) -> PathBuf {
    directory().join(format!("{}.img", instance.as_str()))
}

fn directory() -> PathBuf {
    head_root().join("scratch-volumes")
}

#[cfg(test)]
mod tests {
    use soma::InstanceId;

    use super::{
        Guard, LaunchExtras, copy_to, create_empty, current, exists, path, remove, resolve,
    };
    use crate::backend::kvm::lifecycle::LaunchTuning;

    /// A launch keeps the scratch disk it names, which is how a restart names its own, and no
    /// other launch finds one a stopped host left.
    #[test]
    fn only_the_launch_that_names_the_scratch_disk_keeps_what_is_on_it() {
        let id = InstanceId::new("d4".repeat(16)).expect("id");
        let file = path(&id);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        let binding = |enabled| soma_generation::generation_manifest::PersistenceBinding {
            enabled,
            size_class_gib: 1,
            ..Default::default()
        };
        let launch = |volume| LaunchExtras {
            volume,
            windowed: false,
            checkpoint: None,
            resume: None,
            tuning: LaunchTuning::default(),
        };

        std::fs::write(&file, b"saved").expect("scratch disk");
        let own = current(&id).expect("name");
        let (volume, guard) =
            resolve(&launch(Some(own.clone())), &id, &binding(true)).expect("its own disk");
        assert_eq!(volume, Some(own));
        assert_eq!(std::fs::read(&file).expect("kept"), b"saved");
        drop(guard);
        assert!(!exists(&id), "a launch that failed leaves none");

        let durable = soma::VolumeAttachment::new([7; 16], "/volumes/seven");
        for (named, enabled) in [(Some(durable), true), (None, false)] {
            std::fs::write(&file, b"stale").expect("stale disk");
            let (volume, _guard) =
                resolve(&launch(named.clone()), &id, &binding(enabled)).expect("resolved");
            assert_eq!(volume, named);
            assert!(!exists(&id), "the machine does not stand on it");
        }
    }

    /// It was answered as a host that can never serve the restore, which is not retried.
    #[test]
    fn a_copy_that_runs_out_of_room_says_that_the_host_is_full() {
        let mut saved = tempfile::tempfile().expect("a saved disk");
        std::io::Write::write_all(&mut saved, &[7; 4096]).expect("written");
        assert_eq!(
            copy_to(&mut saved, std::path::Path::new("/dev/full")),
            Err(soma::BackendFailureKind::CapacityExhausted)
        );
        assert_eq!(
            copy_to(&mut saved, std::path::Path::new("/dev/null/disk")),
            Err(soma::BackendFailureKind::Unavailable)
        );
    }

    /// Every launch was given a disk of its whole size class, however little was left to write to.
    #[test]
    fn a_root_below_its_reserve_gives_no_scratch_disk() {
        let root = tempfile::tempdir().expect("root");
        let disk = root.path().join("scratch-volumes").join("one.img");
        create_empty(&disk, 1, 0).expect("a root with room");
        assert_eq!(std::fs::metadata(&disk).expect("made").len(), 1 << 30);
        assert_eq!(
            create_empty(&disk, 1, u64::MAX),
            Err(soma::BackendFailureKind::CapacityExhausted)
        );
        assert!(!disk.exists(), "nothing is left on the full root");
    }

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
