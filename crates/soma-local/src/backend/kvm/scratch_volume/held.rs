//! Whether an Instance has a scratch disk, and whether a machine stands on it.
//!
//! A launch under the id of a running machine must not take that machine's disk.

use std::{fs::OpenOptions, io::ErrorKind, os::unix::fs::OpenOptionsExt as _, path::Path};

use soma::{BackendFailureKind, InstanceId};
use soma_vmm::sandbox::{VOLUME_LOCK_WAIT, lock_volume};

/// Returns whether `instance` currently owns an ephemeral scratch disk on this host.
pub(in crate::backend::kvm) fn exists(instance: &InstanceId) -> bool {
    super::path(instance).is_file()
}

/// Refuses while a machine holds the disk at `path`, which it does for as long as it runs.
///
/// A sweep holds the same lock for a moment, so it is waited for as any other volume's is.
pub(super) fn refuse_held(path: &Path) -> Result<(), BackendFailureKind> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    // Only a lock that is held says that a machine is there. What cannot be opened or locked for
    // another reason is a leftover, and the launch that replaces it reports what is wrong with it.
    let held = opened
        .and_then(|disk| lock_volume(&disk, path, VOLUME_LOCK_WAIT))
        .is_err_and(|error| error.kind() == ErrorKind::WouldBlock);
    if held {
        return Err(BackendFailureKind::ResourceConflict);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use soma::{BackendFailureKind, InstanceId};

    use super::super::{LaunchExtras, exists, path, remove, resolve};
    use crate::backend::kvm::lifecycle::LaunchTuning;

    /// The disk was emptied under the machine, and removed when the launch then failed.
    #[test]
    fn a_launch_does_not_touch_the_scratch_disk_of_a_running_machine() {
        let id = InstanceId::new("d5".repeat(16)).expect("id");
        let file = path(&id);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        std::fs::write(&file, b"saved").expect("scratch disk");
        let machine = std::fs::File::open(&file).expect("the machine's own");
        machine.try_lock().expect("held");

        let binding = soma_generation::generation_manifest::PersistenceBinding {
            enabled: true,
            size_class_gib: 1,
            ..Default::default()
        };
        let extras = LaunchExtras {
            volume: None,
            windowed: false,
            checkpoint: None,
            resume: None,
            tuning: LaunchTuning::default(),
        };
        assert_eq!(
            resolve(&extras, &id, &binding).err(),
            Some(BackendFailureKind::ResourceConflict)
        );
        assert_eq!(std::fs::read(&file).expect("kept"), b"saved");

        drop(machine);
        drop(resolve(&extras, &id, &binding).expect("the machine is gone"));
        assert!(!exists(&id));
        remove(&id);
    }
}
