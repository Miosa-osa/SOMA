use std::{
    fs::{self, File, OpenOptions},
    path::Path,
};

use soma::StateStoreFailure;

use super::{
    failure::{corrupt, unavailable},
    filesystem::{reject_unsafe_existing_file, set_create_file_mode, set_file_permissions},
};

/// Holds `instance` for one restore until every copy of the returned file is closed.
///
/// Instances share 4,096 files, so that the files stay bounded, and each locks its own byte of
/// one. The shared lock on the whole file is for a process of an older release, which holds the
/// file exclusively for one Instance: each of the two refuses the other.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) fn restore_lease(
    state_root: &Path,
    instance: &soma::InstanceId,
) -> Result<File, soma::BackendFailureKind> {
    use std::os::fd::AsFd as _;

    use soma::BackendFailureKind;

    let unavailable = BackendFailureKind::Unavailable;
    let locks = state_root.join(super::layout::LOCK_DIRECTORY);
    let (id, shard) = (instance.as_str(), &instance.as_str()[..3]);
    // The kernel's offsets are signed.
    let byte = u64::from_str_radix(&id[id.len() - 16..], 16)
        .ok()
        .and_then(|low| i64::try_from(low >> 1).ok())
        .ok_or(unavailable)?;
    let file = open_lock(&locks.join(format!("restore-{shard}.lock"))).map_err(|_| unavailable)?;
    match file.try_lock_shared() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(BackendFailureKind::ResourceConflict),
        Err(std::fs::TryLockError::Error(_)) => return Err(unavailable),
    }
    match soma_supervise::try_lock_byte(file.as_fd(), byte) {
        Ok(true) => Ok(file),
        Ok(false) => Err(BackendFailureKind::ResourceConflict),
        Err(_) => Err(unavailable),
    }
}

/// Holds the published checkpoints of `instance` until the returned file is closed, waiting for
/// whoever holds them. Instances share 4,096 files, as they do for the restore lease.
pub(crate) fn publication_lock(
    state_root: &Path,
    instance: &soma::InstanceId,
) -> Result<File, StateStoreFailure> {
    let shard = &instance.as_str()[..3];
    let locks = state_root.join(super::layout::LOCK_DIRECTORY);
    let file = open_lock(&locks.join(format!("publication-{shard}.lock")))?;
    file.lock().map_err(|_| unavailable())?;
    Ok(file)
}

pub(super) fn open_lock(path: &Path) -> Result<File, StateStoreFailure> {
    reject_unsafe_existing_file(path)?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    set_create_file_mode(&mut options);
    let file = options.open(path).map_err(|_| unavailable())?;
    let metadata = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(corrupt());
    }
    set_file_permissions(&file)?;
    Ok(file)
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use soma::{BackendFailureKind, InstanceId};

    use super::*;

    /// Two restores ran into each other when their Instances shared three digits.
    #[test]
    fn a_restore_lease_refuses_its_own_instance_and_no_other() {
        let root = tempfile::tempdir().expect("directory");
        let locks = root.path().join(super::super::layout::LOCK_DIRECTORY);
        fs::create_dir_all(&locks).expect("locks");
        let id = |last: char| InstanceId::new(format!("abc{}{last}", "0".repeat(28))).expect("id");
        let (one, other) = (id('2'), id('4'));
        let refused = Some(BackendFailureKind::ResourceConflict);

        let lease = restore_lease(root.path(), &one).expect("free");
        let _other = restore_lease(root.path(), &other).expect("another Instance");
        assert_eq!(restore_lease(root.path(), &one).err(), refused);
        // The machine host holds a copy of the lease after the caller closed its own.
        let copy = lease.try_clone().expect("copy");
        drop(lease);
        assert_eq!(restore_lease(root.path(), &one).err(), refused);
        drop(copy);
        drop(restore_lease(root.path(), &one).expect("free again"));
    }

    /// Both releases run on a host while it is upgraded.
    #[test]
    fn a_restore_lease_and_the_one_an_older_release_takes_refuse_each_other() {
        let root = tempfile::tempdir().expect("directory");
        let locks = root.path().join(super::super::layout::LOCK_DIRECTORY);
        fs::create_dir_all(&locks).expect("locks");
        let instance = InstanceId::new("f".repeat(32)).expect("id");

        let older = open_lock(&locks.join("restore-fff.lock")).expect("lock file");
        older.try_lock().expect("free");
        assert_eq!(
            restore_lease(root.path(), &instance).err(),
            Some(BackendFailureKind::ResourceConflict)
        );
        older.unlock().expect("unlocked");
        let _lease = restore_lease(root.path(), &instance).expect("free");
        assert!(older.try_lock().is_err());
    }
}
