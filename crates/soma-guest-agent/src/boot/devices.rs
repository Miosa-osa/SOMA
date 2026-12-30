//! Waiting for exactly the virtio block devices this Generation declared.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use super::{
    BootFailure, BootStep, Declared, EXTRA_VOLUME_DEVICES, OVERLAY_DEVICE, ROOT_DEVICE,
    VOLUME_DEVICE,
};

const EXTRA_VOLUME_NAMES: [&str; 4] = ["vdd", "vde", "vdf", "vdg"];

const DEVICE_POLL: Duration = Duration::from_millis(5);
/// FUSE control device created by `devtmpfs` when `CONFIG_FUSE_FS=y`.
const FUSE_DEVICE: &str = "/dev/fuse";
/// World read/write mode matching standard `udev` rules for `/dev/fuse`.
const USER_DEVICE_MODE: u32 = 0o666;

/// Opens user-facing character devices in `/dev` to non-root workloads.
///
/// Linux `fs/fuse/dev.c` registers `fuse_miscdevice` with no explicit `.mode`, so `devtmpfs`
/// creates `/dev/fuse` as `0600` (`root:root`). Because guests run without `udev` to apply
/// `KERNEL=="fuse", MODE="0666"`, early init adjusts `/dev/fuse` before moving `/dev` into the
/// composed root so unprivileged workloads can use FUSE and `fuse-overlayfs` natively.
///
/// Best-effort: if `/dev/fuse` is absent (for example on a kernel built without `CONFIG_FUSE_FS`),
/// boot continues unchanged.
pub(super) fn prepare_user_devices() {
    allow_user_device(Path::new(FUSE_DEVICE));
}

/// Sets `path` to [`USER_DEVICE_MODE`] when it exists and is not a symlink.
fn allow_user_device(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && !metadata.file_type().is_symlink()
    {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(USER_DEVICE_MODE));
    }
}

/// Waits until the declared block devices, and no others, exist.
///
/// The count comes from the declaration rather than from a constant, so a machine built with no
/// private head stops waiting as soon as its single root device appears instead of timing out
/// on a second device nobody built, and a machine that was given one still refuses to boot
/// until it has both.
pub(super) fn wait_for_devices(deadline: Instant, declared: Declared) -> Result<(), BootFailure> {
    let expected = expected_block_devices(declared);
    loop {
        let names = block_device_names().unwrap_or_default();
        if names == expected && present(declared) {
            return Ok(());
        }
        if names.len() > declared.block_devices() || Instant::now() >= deadline {
            return Err(BootFailure {
                step: BootStep::Devices,
                errno: libc::ETIMEDOUT,
            });
        }
        thread::sleep(DEVICE_POLL);
    }
}

/// Whether every declared device node is a block device.
fn present(declared: Declared) -> bool {
    is_block_device(ROOT_DEVICE)
        && (!declared.overlay || is_block_device(OVERLAY_DEVICE))
        && (!declared.volume || is_block_device(VOLUME_DEVICE))
        && EXTRA_VOLUME_DEVICES[..usize::from(declared.extra_volumes)]
            .iter()
            .all(|path| is_block_device(path))
}

/// The names of the guest's virtio block devices under `/sys/block`.
///
/// Only `vd`-prefixed names count. The machine contract names its virtio block devices `vda`,
/// `vdb` and `vdc`, and a kernel also carrying a compressed swap device or a loop device is not a machine
/// with an extra disk: `zram0` and `loop0` are kernel-internal block devices, not virtio ones.
/// Counting them would refuse to boot a tuned guest the moment the kernel registered its own
/// device. Measured 2026-10-08: a kernel built with `CONFIG_ZRAM=y` adds `zram0` at boot, which
/// the unfiltered count read as an undeclared disk and failed the boot at this step.
fn block_device_names() -> std::io::Result<BTreeSet<String>> {
    Ok(fs::read_dir("/sys/block")?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("vd"))
        .collect())
}

/// The exact device names this machine was built with.
///
/// It is built from the declared flags rather than from a count, because a machine can carry the
/// volume without the overlay and then the second device is `vdc`, which a count could not name.
fn expected_block_devices(declared: Declared) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    names.insert("vda".to_owned());
    if declared.overlay {
        names.insert("vdb".to_owned());
    }
    if declared.volume {
        names.insert("vdc".to_owned());
    }
    for name in &EXTRA_VOLUME_NAMES[..usize::from(declared.extra_volumes)] {
        names.insert((*name).to_owned());
    }
    names
}

fn is_block_device(path: &str) -> bool {
    use std::os::unix::fs::FileTypeExt;
    fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_block_device())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_declared_set_decides_how_many_block_devices_are_expected() {
        assert_eq!(ROOT_DEVICE, "/dev/vda");
        assert_eq!(OVERLAY_DEVICE, "/dev/vdb");
        let writable = Declared {
            overlay: true,
            net: true,
            volume: false,
            extra_volumes: 0,
        };
        assert_eq!(expected_block_devices(writable).len(), 2);
        assert_eq!(expected_block_devices(Declared::default()).len(), 1);
        assert!(
            expected_block_devices(Declared::default()).contains("vda"),
            "the immutable root is never optional"
        );
        assert!(!is_block_device("/proc/self/exe"));
    }

    #[test]
    fn a_declared_volume_names_vdc_even_without_an_overlay() {
        let with_volume = Declared {
            overlay: true,
            net: false,
            volume: true,
            extra_volumes: 0,
        };
        let names = expected_block_devices(with_volume);
        assert_eq!(names.len(), 3);
        assert!(names.contains("vda") && names.contains("vdb") && names.contains("vdc"));

        // The volume without the overlay is a two-device machine whose second device is vdc, not
        // vdb, which is why the set is built from the flags rather than from a count.
        let volume_only = Declared {
            overlay: false,
            net: false,
            volume: true,
            extra_volumes: 0,
        };
        let names = expected_block_devices(volume_only);
        assert_eq!(names.len(), 2);
        assert!(names.contains("vdc") && !names.contains("vdb"));
        assert_eq!(volume_only.block_devices(), 2);

        let with_extra = Declared {
            overlay: true,
            net: true,
            volume: true,
            extra_volumes: 4,
        };
        let names = expected_block_devices(with_extra);
        assert_eq!(names.len(), 7);
        for dev in ["vda", "vdb", "vdc", "vdd", "vde", "vdf", "vdg"] {
            assert!(names.contains(dev), "missing {dev}");
        }
        assert_eq!(with_extra.block_devices(), 7);
    }

    #[test]
    fn fuse_device_mode_matches_unprivileged_fuse_contract() {
        assert_eq!(FUSE_DEVICE, "/dev/fuse");
        assert_eq!(USER_DEVICE_MODE, 0o666);
    }

    #[test]
    fn allow_user_device_opens_existing_node_and_skips_missing_or_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");

        let fuse = dir.path().join("fuse");
        fs::write(&fuse, b"").expect("seed fuse node");
        fs::set_permissions(&fuse, fs::Permissions::from_mode(0o600)).expect("restrict mode");
        allow_user_device(&fuse);
        let mode = fs::symlink_metadata(&fuse)
            .expect("stat fuse node")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o666);

        let missing = dir.path().join("absent");
        allow_user_device(&missing);
        assert!(!missing.exists());

        let target = dir.path().join("target");
        fs::write(&target, b"").expect("seed target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).expect("restrict target");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");
        allow_user_device(&link);
        let target_mode = fs::symlink_metadata(&target)
            .expect("stat target")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(target_mode, 0o600);
    }
}
