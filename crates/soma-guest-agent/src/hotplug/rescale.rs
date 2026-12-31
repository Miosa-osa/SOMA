//! Post-hotplug memory scaling for writeback caps and OOM-safe `/tmp` sizing.
//!
//! When `virtio-mem` grows or shrinks a running guest, kernel page-cache writeback caps
//! (`vm.dirty_bytes` / `vm.dirty_background_bytes`) scale proportionally to the new `MemTotal`
//! (25% / 18.75%, capped at 4 GiB / 3 GiB) so large builds stay buffered in reclaimable page
//! cache.
//!
//! `/tmp` remount safety rule (empirically verified on 16 GiB / 0-swap `G40-v12` boxes):
//! NEVER remount `/tmp` to `tmpfs size=50%` on `>= 8 GiB` guests without swap, because
//! un-evictable `tmpfs` pages + zero swap OOM-kill parallel compilers (`tsgo`). Instead, when a
//! `>= 8 GiB` swapless guest still has an empty `tmpfs` on `/tmp`, unmount it (failing safe on
//! `EBUSY` if any open file or cwd holds it) and set `01777` on the exposed overlay `/tmp` so
//! large builds get disk-backed capacity and reclaimable page cache. Only remount `/tmp` when
//! `/tmp` is already `tmpfs` AND either swap is present (`size=50%`) OR `MemTotal` is below
//! `8 GiB` (`size=min(MemTotal/2, 2 GiB)`). When `/tmp` is already on `overlay`, skip.

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::{mounts, tuning};

const MEMINFO_PATH: &str = "/proc/meminfo";
const MOUNTINFO_PATH: &str = "/proc/self/mountinfo";
const TMP_DIR: &str = "/tmp";
const TMP_MODE: u32 = 0o1777;
const CHECK_INTERVAL: Duration = Duration::from_millis(250);
const DELTA_THRESHOLD_BYTES: u64 = 64 * 1024 * 1024;
const NO_SWAP_TMPFS_CEILING_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const NO_SWAP_TMPFS_MAX_MIB: u64 = 2048;
const MIB: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MemorySnapshot {
    mem_total: u64,
    swap_total: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum WritebackAction {
    SetCaps(u64),
    RestoreDefaults,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TmpAction {
    Skip,
    Remount(String),
    UnmountToOverlay,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RescalePlan {
    writeback: WritebackAction,
    tmp: TmpAction,
}

struct RescaleState {
    last_checked: Option<Instant>,
    last_mem_total: u64,
}

impl RescaleState {
    fn record_if_changed(
        &mut self,
        now: Instant,
        force: bool,
        read: impl FnOnce() -> Option<MemorySnapshot>,
    ) -> Option<MemorySnapshot> {
        if !force
            && let Some(last) = self.last_checked
            && now.saturating_duration_since(last) < CHECK_INTERVAL
        {
            return None;
        }
        self.last_checked = Some(now);
        let snapshot = read()?;
        if snapshot.mem_total.abs_diff(self.last_mem_total) < DELTA_THRESHOLD_BYTES {
            return None;
        }
        self.last_mem_total = snapshot.mem_total;
        Some(snapshot)
    }
}

static STATE: Mutex<RescaleState> = Mutex::new(RescaleState {
    last_checked: None,
    last_mem_total: 0,
});

/// Rate-limited check for `virtio-mem` memory changes; rescales writeback caps and OOM-safe
/// `/tmp` sizing whenever `MemTotal` shifts by at least 64 MiB.
pub fn rescale_if_memory_changed() {
    rescale_with(false);
}

/// Immediate check for `virtio-mem` memory changes that bypasses [`CHECK_INTERVAL`], so fast
/// primed claims and live resizes rescale before the first command or file call touches `/tmp`.
pub fn rescale_now() {
    rescale_with(true);
}

fn rescale_with(force: bool) {
    let now = Instant::now();
    let Ok(mut state) = STATE.lock() else {
        return;
    };
    let Some(snapshot) = state.record_if_changed(now, force, || read_meminfo(MEMINFO_PATH)) else {
        return;
    };
    drop(state);

    let tmp_is_tmpfs =
        fs::read_to_string(MOUNTINFO_PATH).is_ok_and(|text| is_tmp_mounted_tmpfs(&text));
    let tmp_is_empty = tmp_is_tmpfs && is_dir_empty(Path::new(TMP_DIR));
    let plan = plan_rescale(snapshot, tmp_is_tmpfs, tmp_is_empty);
    apply_plan(&plan);
}

fn plan_rescale(snapshot: MemorySnapshot, tmp_is_tmpfs: bool, tmp_is_empty: bool) -> RescalePlan {
    let writeback = if tuning::writeback_applies(snapshot.mem_total) {
        let nominal = tuning::nominal_ram_bytes(snapshot.mem_total);
        WritebackAction::SetCaps(tuning::dirty_cap(nominal))
    } else {
        WritebackAction::RestoreDefaults
    };
    let tmp = if !tmp_is_tmpfs {
        TmpAction::Skip
    } else if snapshot.swap_total > 0 {
        TmpAction::Remount("size=50%,mode=1777".to_owned())
    } else if snapshot.mem_total < NO_SWAP_TMPFS_CEILING_BYTES {
        let half_mib = (snapshot.mem_total / 2 / MIB).clamp(64, NO_SWAP_TMPFS_MAX_MIB);
        TmpAction::Remount(format!("size={half_mib}m,mode=1777"))
    } else if tmp_is_empty {
        TmpAction::UnmountToOverlay
    } else {
        TmpAction::Skip
    };
    RescalePlan { writeback, tmp }
}

fn apply_plan(plan: &RescalePlan) {
    match plan.writeback {
        WritebackAction::SetCaps(cap_bytes) => {
            let _ = tuning::apply_hotplug_caps(cap_bytes);
        }
        WritebackAction::RestoreDefaults => {
            let _ = tuning::restore_hotplug_defaults();
        }
    }
    match &plan.tmp {
        TmpAction::Skip => {}
        TmpAction::Remount(options) => {
            let _ = mounts::remount(TMP_DIR, libc::MS_NOSUID | libc::MS_NODEV, options);
        }
        TmpAction::UnmountToOverlay => {
            unmount_tmp_to_overlay(Path::new(TMP_DIR), mounts::unmount);
        }
    }
}

/// Returns `true` only when `path` can be read as a directory containing zero entries.
fn is_dir_empty(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

/// Unmounts an empty `/tmp` tmpfs back to the underlying overlay and ensures `01777` permissions.
///
/// Fails safe without touching permissions when `path` is non-empty or `umount2` returns `EBUSY`.
fn unmount_tmp_to_overlay(path: &Path, unmount: impl FnOnce(&str) -> Result<(), mounts::Errno>) {
    let Some(target) = path.to_str() else {
        return;
    };
    if !is_dir_empty(path) {
        return;
    }
    if unmount(target).is_ok() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(TMP_MODE));
    }
}

fn read_meminfo(path: &str) -> Option<MemorySnapshot> {
    parse_meminfo(&fs::read_to_string(path).ok()?)
}

fn parse_meminfo(text: &str) -> Option<MemorySnapshot> {
    let mut mem_total = None;
    let mut swap_total = 0_u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            mem_total = parse_kib(rest);
        } else if let Some(rest) = line.strip_prefix("SwapTotal:")
            && let Some(bytes) = parse_kib(rest)
        {
            swap_total = bytes;
        }
    }
    Some(MemorySnapshot {
        mem_total: mem_total?,
        swap_total,
    })
}

fn parse_kib(rest: &str) -> Option<u64> {
    rest.split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

/// Returns `true` when the active (last) mount on `/tmp` in `/proc/self/mountinfo` is `tmpfs`.
fn is_tmp_mounted_tmpfs(mountinfo: &str) -> bool {
    let mut active_fstype: Option<&str> = None;
    for line in mountinfo.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        if before.split(' ').nth(4) == Some("/tmp") {
            active_fstype = after.split(' ').next();
        }
    }
    active_fstype == Some("tmpfs")
}

#[cfg(test)]
mod tests;
