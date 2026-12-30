//! The durable data volume, for a machine that declared one.
//!
//! Captures reach the repair point with an empty volume slot and no filesystem mounted from it.
//! The guest first reads the assigned device after it accepts fresh launch authority.
//! Every persistent path must be mounted before the guest can report readiness.

use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{fd::AsRawFd as _, unix::fs::OpenOptionsExt as _},
};

mod extra;
mod live;
mod mountinfo;

pub use extra::ExtraVolumes;
pub use live::Workspace;

use soma_guest::{ExtraVolumeOutcome, ExtraVolumeRequest, WorkspaceAction, WorkspaceOutcome};

use crate::mounts;

use super::superblock::{ext4_superblock_ok, verify_superblock};
use super::{BootFailure, BootStep, Declared, VOLUME_DEVICE, failure};

/// Combined guest ownership of the slot-6 workspace volume and extra slots `0..4`.
pub struct Storage {
    workspace: Workspace,
    extra_volumes: ExtraVolumes,
}

impl Storage {
    /// Creates storage state from the immutable Generation declaration.
    #[must_use]
    pub fn new(declared: Declared) -> Self {
        Self {
            workspace: Workspace::new(declared.volume),
            extra_volumes: ExtraVolumes::new(declared.extra_volumes),
        }
    }

    /// Mounts the workspace (if declared) and claims exclusive offline leases on extra slots.
    ///
    /// # Errors
    ///
    /// Returns the first failed device, mount, or lease check.
    pub fn boot(&mut self) -> Result<(), BootFailure> {
        self.workspace.boot()?;
        self.extra_volumes.boot()
    }

    /// Applies one authenticated workspace mount transition.
    pub fn perform_workspace(&mut self, action: WorkspaceAction) -> WorkspaceOutcome {
        self.workspace.perform(action)
    }

    /// Applies one authenticated extra data-volume mount transition.
    pub fn perform_extra_volume(&mut self, request: ExtraVolumeRequest) -> ExtraVolumeOutcome {
        self.extra_volumes.perform(request)
    }
}

/// Where the durable volume is mounted for the composed root to bind from.
const VOLUME_MOUNT: &str = "/mnt/volume";

/// The persistent paths a Step A volume carries, in the order ADR 0053 declares them.
///
/// `/var/lib/docker` is here so container images and containers survive a stop. Nothing else is
/// persistent in Step A: `/etc`, package state and `/usr` wait for ADR 0053 Step B.
pub const PERSISTENCE_PATHS: [&str; 4] = [
    "/home/sandbox",
    "/workspace",
    "/var/lib/docker",
    "/opt/user",
];

/// The mount flag that defers timestamp updates to memory; Linux 4.0 and later.
///
/// Spelled here rather than taken from `libc`, whose `MS_*` set stops short of it.
const MS_LAZYTIME: libc::c_ulong = 1 << 25;

/// Verifies the volume, mounts it, and binds its paths into the composed root, and answers
/// whether this Instance has a volume at all.
///
/// A device whose superblock region is all zeros is the host's empty scratch disk for a launch
/// that named no volume: the persistent paths then stay on the private head, a container engine's
/// data root on the directory early init bound there. Anything else that is not a valid ext4
/// filesystem still fails the boot, so a damaged volume is never served as an empty one (SOMA#262).
///
/// # Errors
///
/// Returns the first failed step; the caller reports it and powers off.
pub(super) fn compose() -> Result<bool, BootFailure> {
    // Read only after the cache of the capture's empty placeholder is dropped, or a real volume
    // would read as blank.
    flush_device()?;
    if super::superblock::superblock_is_blank(VOLUME_DEVICE).map_err(|errno| BootFailure {
        step: BootStep::VolumeIdentity,
        errno,
    })? {
        crate::console::report("no volume for this instance; persistent paths stay on the overlay");
        return Ok(false);
    }
    mount_device()?;
    // The head's data root must not stay under the volume's: while the volume is detached it would
    // show again, and an engine started then would write to the ephemeral head and keep doing so
    // after the volume is back. An image without an engine has no such mount, hence the ignored
    // error.
    let _ = mounts::unmount(super::docker::DATA_ROOT);
    for path in PERSISTENCE_PATHS {
        bind_path(path)?;
    }
    Ok(true)
}

fn mount_device() -> Result<(), BootFailure> {
    flush_device()?;
    verify_superblock(BootStep::VolumeIdentity, VOLUME_DEVICE, ext4_superblock_ok)?;
    mount_ext4()
}

/// Drops what Linux buffered from early boot's empty device, now that the worker has assigned
/// this Instance's backing file.
fn flush_device() -> Result<(), BootFailure> {
    let file =
        fs::File::open(VOLUME_DEVICE).map_err(|error| failure(BootStep::VolumeIdentity, &error))?;
    discard_placeholder_cache(&file).map_err(|error| failure(BootStep::VolumeIdentity, &error))
}

fn mount_ext4() -> Result<(), BootFailure> {
    fs::create_dir_all(VOLUME_MOUNT).map_err(|error| failure(BootStep::VolumeMount, &error))?;
    mounts::mount(
        VOLUME_DEVICE,
        VOLUME_MOUNT,
        "ext4",
        libc::MS_NOSUID | libc::MS_NODEV | MS_LAZYTIME,
        "",
    )
    .map_err(|errno| BootFailure {
        step: BootStep::VolumeMount,
        errno: errno.0,
    })?;
    crate::hold::VOLUME.mounted(VOLUME_MOUNT);
    Ok(())
}

fn unmount_ext4() -> Result<(), mounts::Errno> {
    crate::hold::VOLUME.unmount(VOLUME_MOUNT, || mounts::unmount(VOLUME_MOUNT))
}

/// Binds one persistent path from the volume onto the composed root.
///
/// Both ends are created when they are absent rather than assumed, because an OCI image is not
/// required to carry `/workspace` or `/opt/user`; a target that cannot be created fails the boot
/// rather than silently leaving the path on the ephemeral root.
fn bind_path(path: &str) -> Result<(), BootFailure> {
    let step = BootStep::VolumeBind;
    let source = format!("{VOLUME_MOUNT}{path}");
    fs::create_dir_all(&source).map_err(|error| failure(step, &error))?;
    fs::create_dir_all(path).map_err(|error| failure(step, &error))?;
    mounts::bind(&source, path).map_err(|errno| BootFailure {
        step,
        errno: errno.0,
    })
}

pub(super) fn claim_block_device(path: &str) -> io::Result<File> {
    // Linux's exclusive block open also detects filesystem holders in other mount namespaces.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_EXCL | libc::O_NOFOLLOW)
        .open(path)
}

#[allow(unsafe_code)]
pub(super) fn discard_placeholder_cache(device: &fs::File) -> io::Result<()> {
    const BLKFLSBUF: libc::c_ulong = 0x1261;
    // SAFETY: BLKFLSBUF takes no pointer or other argument and the open file owns the fd.
    let result = unsafe { libc::ioctl(device.as_raw_fd(), crate::ioctl::request(BLKFLSBUF)) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_persistent_paths_are_the_four_adr_paths_in_order() {
        assert_eq!(
            PERSISTENCE_PATHS,
            [
                "/home/sandbox",
                "/workspace",
                "/var/lib/docker",
                "/opt/user"
            ]
        );
        assert_eq!(VOLUME_DEVICE, "/dev/vdc");
        // The device root is where the binds come from, so a path inside it must never be the
        // mount point itself.
        assert!(PERSISTENCE_PATHS.iter().all(|path| path.starts_with('/')));
        assert!(!PERSISTENCE_PATHS.contains(&VOLUME_MOUNT));
    }
}
