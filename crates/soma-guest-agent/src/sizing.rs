//! How big the guest's in-memory scratch filesystems are.
//!
//! `/tmp` and `/dev/shm` are tmpfs mounts charged to guest RAM as they fill, so the size is a
//! ceiling and never a reservation. `/tmp` is bounded to half of guest RAM (`size=50%,mode=1777`),
//! giving 1 GiB on a 2 GiB box and 8 GiB on a 16 GiB build box, while keeping scratch off the
//! root `OverlayFS` so nested overlay mounts and scratch SQLite workloads avoid `OverlayFS`
//! restrictions and read/write overhead.

/// The mount options of `/tmp`: bounded to half of guest RAM with sticky world-writable mode.
pub const SCRATCH_TMPFS_OPTIONS: &str = "size=50%,mode=1777";
/// Shared memory, `/dev/shm`: what a browser, a database, and anything built on POSIX shared
/// memory expects to find, and what the guest never mounted.
pub const SHM_DIRECTORY: &str = "/dev/shm";
/// The most `/dev/shm` is given. Like `/tmp` it is a tmpfs charged as it is used, so the size is
/// a ceiling and not a reservation.
const SHM_CEILING: u64 = GIB;
/// The least `/dev/shm` is given on any machine.
const SHM_FLOOR: u64 = 64 * MIB;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// The mount options of `/dev/shm`: half the machine's RAM, between 64 MiB and 1 GiB.
#[must_use]
pub fn shm_options(total_bytes: Option<u64>) -> String {
    let size = total_bytes.map_or(SHM_FLOOR, |total| (total / 2).clamp(SHM_FLOOR, SHM_CEILING));
    format!("mode=1777,size={}m", size / MIB)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_tmpfs_is_bounded_to_half_ram_with_sticky_mode() {
        assert_eq!(SCRATCH_TMPFS_OPTIONS, "size=50%,mode=1777");
    }

    #[test]
    fn shared_memory_is_half_the_ram_between_the_floor_and_one_gib() {
        let mib = |count: u64| Some(count * 1024 * 1024);
        assert_eq!(shm_options(mib(1000)), "mode=1777,size=500m");
        assert_eq!(shm_options(mib(2048)), "mode=1777,size=1024m");
        assert_eq!(shm_options(mib(16 * 1024)), "mode=1777,size=1024m");
        assert_eq!(shm_options(mib(64)), "mode=1777,size=64m");
        assert_eq!(shm_options(None), "mode=1777,size=64m");
    }
}
