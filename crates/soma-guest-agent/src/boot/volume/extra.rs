//! Mount transitions and exclusive offline leases for extra data-volume slots (`0..4`).
//!
//! Each declared slot maps strictly to a fixed virtio-blk device (`/dev/vdd` through `/dev/vdg`)
//! and a fixed host-controlled mountpoint (`/mnt/volumes/0` through `/mnt/volumes/3`). No guest
//! path ever crosses the wire.

use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::FileTypeExt as _;
use std::thread;
use std::time::{Duration, Instant};

use soma_guest::{
    EXTRA_VOLUME_SLOT_COUNT, ExtraVolumeAction, ExtraVolumeOutcome, ExtraVolumeRequest,
    ExtraVolumeStatus,
};

use crate::mounts::{self, Errno};

use super::super::superblock::{ext4_superblock_ok, verify_superblock};
use super::super::{BootFailure, BootStep, EXTRA_VOLUME_DEVICES, EXTRA_VOLUME_MOUNT_ROOT, failure};
use super::{MS_LAZYTIME, claim_block_device, discard_placeholder_cache, mountinfo};

/// Placeholder capacity installed by `soma-kvm` while an extra volume slot is detached.
const PLACEHOLDER_BYTES: u64 = 4096;
/// Upper bound to wait for Linux `virtblk_config_changed_work` to publish the resized capacity.
const CAPACITY_WAIT_BUDGET: Duration = Duration::from_secs(5);
const CAPACITY_POLL_INTERVAL: Duration = Duration::from_millis(5);
const MOUNTINFO_PATH: &str = "/proc/self/mountinfo";

enum SlotState {
    Undeclared,
    Declared,
    Offline(File),
    Mounted { read_only: bool },
    Inconsistent,
}

/// Guest ownership of all declared extra data-volume slots (`0..4`) across the machine's life.
pub struct ExtraVolumes {
    declared_count: u8,
    slots: [SlotState; EXTRA_VOLUME_SLOT_COUNT as usize],
}

impl ExtraVolumes {
    /// Creates slot states from the immutable Generation declaration (`soma.extra_volumes=N`).
    #[must_use]
    pub fn new(declared_count: u8) -> Self {
        let count = declared_count.min(EXTRA_VOLUME_SLOT_COUNT);
        let slots = std::array::from_fn(|index| {
            if index < usize::from(count) {
                SlotState::Declared
            } else {
                SlotState::Undeclared
            }
        });
        Self {
            declared_count: count,
            slots,
        }
    }

    /// Acquires exclusive `O_EXCL` offline leases on every declared extra slot at boot/restore.
    ///
    /// When `soma.extra_volumes` is absent or `0`, performs zero device or filesystem operations.
    /// Slots already holding an offline lease across Suspend/Resume are left untouched.
    ///
    /// # Errors
    ///
    /// Returns [`BootFailure`] at [`BootStep::ExtraVolumeLease`] if a declared slot cannot be
    /// exclusively claimed before workloads start.
    pub fn boot(&mut self) -> Result<(), BootFailure> {
        for (slot, device) in self
            .slots
            .iter_mut()
            .zip(EXTRA_VOLUME_DEVICES)
            .take(usize::from(self.declared_count))
        {
            if matches!(slot, SlotState::Declared) {
                let lease = claim_block_device(device)
                    .map_err(|error| failure(BootStep::ExtraVolumeLease, &error))?;
                *slot = SlotState::Offline(lease);
            }
        }
        Ok(())
    }

    /// Performs one authenticated mount or unmount transition on the addressed slot.
    pub fn perform(&mut self, request: ExtraVolumeRequest) -> ExtraVolumeOutcome {
        let status = self.perform_slot(request.slot(), request.action());
        request.outcome(status)
    }

    fn perform_slot(&mut self, slot: u8, action: ExtraVolumeAction) -> ExtraVolumeStatus {
        if self.declared_count == 0 {
            return ExtraVolumeStatus::Unsupported;
        }
        if slot >= self.declared_count {
            return ExtraVolumeStatus::InvalidSlot;
        }
        let index = usize::from(slot);
        match (&self.slots[index], action) {
            (SlotState::Undeclared | SlotState::Declared, _) => ExtraVolumeStatus::InvalidSlot,
            (SlotState::Inconsistent, _) => ExtraVolumeStatus::Inconsistent,
            (SlotState::Mounted { .. }, ExtraVolumeAction::Mount { .. }) => {
                ExtraVolumeStatus::AlreadyMounted
            }
            (SlotState::Offline(_), ExtraVolumeAction::Unmount) => ExtraVolumeStatus::NotMounted,
            (SlotState::Offline(_), ExtraVolumeAction::Mount { read_only }) => {
                self.mount(slot, read_only)
            }
            (SlotState::Mounted { read_only }, ExtraVolumeAction::Unmount) => {
                let was_read_only = *read_only;
                self.unmount(slot, was_read_only)
            }
        }
    }

    fn mount(&mut self, slot: u8, read_only: bool) -> ExtraVolumeStatus {
        let index = usize::from(slot);
        let device = EXTRA_VOLUME_DEVICES[index];
        if !is_block_device(device) {
            return ExtraVolumeStatus::MissingDevice;
        }
        let previous = std::mem::replace(&mut self.slots[index], SlotState::Inconsistent);
        if let SlotState::Offline(lease) = previous {
            drop(lease);
        }
        if !wait_for_expanded_device(device, Instant::now() + CAPACITY_WAIT_BUDGET) {
            return self.reclaim(index, ExtraVolumeStatus::InvalidFilesystem);
        }
        let Ok(file) = File::open(device) else {
            return self.reclaim(index, ExtraVolumeStatus::MissingDevice);
        };
        if discard_placeholder_cache(&file).is_err() {
            drop(file);
            return self.reclaim(index, ExtraVolumeStatus::InvalidFilesystem);
        }
        drop(file);
        if verify_superblock(BootStep::VolumeIdentity, device, ext4_superblock_ok).is_err() {
            return self.reclaim(index, ExtraVolumeStatus::InvalidFilesystem);
        }
        let target = mount_point(slot);
        if fs::create_dir_all(&target).is_err() {
            return self.reclaim(index, ExtraVolumeStatus::MountFailed);
        }
        if mount_ext4(device, &target, read_only).is_err() {
            return self.reclaim(index, ExtraVolumeStatus::MountFailed);
        }
        crate::filesystem::invalidate_cache();
        self.slots[index] = SlotState::Mounted { read_only };
        ExtraVolumeStatus::Done
    }

    fn unmount(&mut self, slot: u8, read_only: bool) -> ExtraVolumeStatus {
        let index = usize::from(slot);
        let device = EXTRA_VOLUME_DEVICES[index];
        let target = mount_point(slot);
        crate::filesystem::invalidate_cache();
        if !read_only {
            let _ = mounts::syncfs(&target);
        }
        if let Ok(text) = fs::read_to_string(MOUNTINFO_PATH) {
            for child in mountinfo::extra_mounts_for(&text, &target) {
                match mounts::unmount(&child) {
                    Ok(()) => {}
                    Err(Errno(libc::EBUSY)) => return ExtraVolumeStatus::Busy,
                    Err(_) => return ExtraVolumeStatus::UnmountFailed,
                }
            }
        }
        match mounts::unmount(&target) {
            Ok(()) => {}
            Err(Errno(libc::EBUSY)) => return ExtraVolumeStatus::Busy,
            Err(_) => return ExtraVolumeStatus::UnmountFailed,
        }
        if let Ok(file) = File::open(device) {
            let _ = discard_placeholder_cache(&file);
        }
        match claim_block_device(device) {
            Ok(lease) => {
                self.slots[index] = SlotState::Offline(lease);
                ExtraVolumeStatus::Done
            }
            Err(_) => {
                if mount_ext4(device, &target, read_only).is_ok() {
                    self.slots[index] = SlotState::Mounted { read_only };
                    ExtraVolumeStatus::Busy
                } else {
                    self.slots[index] = SlotState::Inconsistent;
                    ExtraVolumeStatus::Inconsistent
                }
            }
        }
    }

    fn reclaim(&mut self, index: usize, refusal: ExtraVolumeStatus) -> ExtraVolumeStatus {
        if let Ok(lease) = claim_block_device(EXTRA_VOLUME_DEVICES[index]) {
            self.slots[index] = SlotState::Offline(lease);
            refusal
        } else {
            self.slots[index] = SlotState::Inconsistent;
            ExtraVolumeStatus::Inconsistent
        }
    }
}

/// Fixed host-controlled mountpoint for extra volume `slot` (`0..4`).
#[must_use]
pub(super) fn mount_point(slot: u8) -> String {
    format!("{EXTRA_VOLUME_MOUNT_ROOT}/{slot}")
}

fn mount_ext4(device: &str, target: &str, read_only: bool) -> Result<(), Errno> {
    let mut flags = libc::MS_NOSUID | libc::MS_NODEV | MS_LAZYTIME;
    let data = if read_only {
        flags |= libc::MS_RDONLY;
        "noload"
    } else {
        ""
    };
    mounts::mount(device, target, "ext4", flags, data)
}

fn is_block_device(path: &str) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_block_device())
}

fn wait_for_expanded_device(device: &str, deadline: Instant) -> bool {
    loop {
        if let Ok(file) = File::open(device)
            && block_device_size_bytes(&file).is_ok_and(|size| size > PLACEHOLDER_BYTES)
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(CAPACITY_POLL_INTERVAL);
    }
}

#[allow(unsafe_code)]
fn block_device_size_bytes(device: &File) -> io::Result<u64> {
    const BLKGETSIZE64: libc::c_ulong = 0x8008_1272;
    let mut size: u64 = 0;
    // SAFETY: `BLKGETSIZE64` writes one `u64` into `&mut size` and `device` owns the fd.
    let result = unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            crate::ioctl::request(BLKGETSIZE64),
            &raw mut size,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(size)
    }
}

#[cfg(test)]
mod tests;
