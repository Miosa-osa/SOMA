//! Identity repair: hostname, machine identity, session state, and wall clock.
//!
//! Every value derives from the fresh `InstanceId` or the launch-page time sample so a
//! restored clone never presents the captured identity.

#![allow(unsafe_code)]

use std::fmt::Write;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::boot::Declared;
use crate::contained_read;
use crate::mounts;
use crate::processes;
use crate::sizing::{SHM_DIRECTORY, scratch_tmpfs_options, shm_options};
use crate::tuning;

const HOSTNAME_SYSCTL: &str = "/proc/sys/kernel/hostname";
const IDENTITY_DIRECTORY: &str = "/etc";
const HOSTNAME_PREFIX: &str = "soma-";
// The session filesystems carry only option strings: `nosuid` and `nodev` are mount flags, not
// parameters, and the new mount API rejects them inside the option string.

/// Process state, never a workload, so its 16 MiB has never needed to move.
const RUN_DIRECTORY: &str = "/run";
/// The agent's directory under `/run`.
const AGENT_RUN_DIRECTORY: &str = "/run/soma";
/// The options `/run` is mounted with.
const RUN_OPTIONS: &str = "mode=0755,size=16m";
/// The shared scratch filesystem, where a workload writes its workspace.
const SCRATCH_DIRECTORY: &str = "/tmp";
/// The permissions the scratch directory is given.
const SCRATCH_MODE: u32 = 0o1777;
const MOUNTINFO: &str = "/proc/self/mountinfo";
/// Upper bound on stacked mounts unmounted from `/tmp` before failing closed.
const MAX_STACKED_MOUNTS: usize = 16;
const NANOS_PER_SECOND: u64 = 1_000_000_000;

/// What this machine is known by: its session, and the network and name in its hosts file.
pub struct Known {
    pub binding: soma_guest::SessionBinding,
    pub network: Option<soma_guest::LaunchNetwork>,
    pub hostname: String,
}

/// Redacted identity-repair failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdentityError {
    /// The kernel hostname could not be replaced.
    Hostname(i32),
    /// The machine identity file could not be replaced atomically.
    MachineId(i32),
    /// A captured session directory could not be replaced by a fresh tmpfs.
    SessionState(i32),
    /// The wall clock could not be set from the launch sample.
    Clock(i32),
}

/// Derives the guest hostname from the Instance identity.
#[must_use]
pub fn hostname(instance: &[u8; 16]) -> String {
    let mut name = String::from(HOSTNAME_PREFIX);
    for byte in &instance[..6] {
        let _ = write!(name, "{byte:02x}");
    }
    name
}

/// The hostname of a machine that becomes `instance`, having been `parked` with one or not.
///
/// A resumed machine keeps its kernel hostname, so its hosts file has to go on naming that one.
#[must_use]
pub fn hostname_after(parked: Option<&str>, instance: &[u8; 16]) -> String {
    parked.map_or_else(|| hostname(instance), str::to_owned)
}

/// Derives the 32-character machine identity from the Instance identity.
#[must_use]
pub fn machine_id(instance: &[u8; 16]) -> String {
    let mut id = String::with_capacity(33);
    for byte in instance {
        let _ = write!(id, "{byte:02x}");
    }
    id.push('\n');
    id
}

/// Splits a Unix-nanosecond sample into a `timespec` pair.
#[must_use]
pub fn timespec(nanos: u64) -> (i64, i64) {
    let seconds = i64::try_from(nanos / NANOS_PER_SECOND).unwrap_or(i64::MAX);
    let remainder = i64::try_from(nanos % NANOS_PER_SECOND).unwrap_or(0);
    (seconds, remainder)
}

/// Replaces hostname, machine identity, session directories, and the wall clock.
///
/// # Errors
///
/// Returns the first failed step with its errno.
pub fn repair(
    instance: &[u8; 16],
    time_sample_nanos: u64,
    declared: Declared,
) -> Result<(), IdentityError> {
    repair_hostname(instance, declared.overlay)?;
    // `/run` is a tmpfs either way: process state, never a workload, and it is what gives a
    // read-only sandbox a writable `/run` at all.
    reset_session_directory(RUN_DIRECTORY, RUN_OPTIONS)?;
    // The agent's own directory under `/run`, where a command can name the processes it means to
    // leave behind (see `survivors`). Its presence is also how a command learns it is running
    // under this agent, whatever PID 1's name happens to be.
    fs::create_dir_all(AGENT_RUN_DIRECTORY)
        .map_err(|error| IdentityError::SessionState(errno(&error)))?;
    // `/tmp` is where a workload writes its workspace, so any machine with a writable root keeps
    // it on disk; only a read-only machine needs a tmpfs. See [`scratch_on_disk`].
    let total_memory = tuning::total_memory_bytes();
    if scratch_on_disk(declared.overlay, total_memory) {
        reset_scratch_directory(SCRATCH_DIRECTORY)?;
    } else {
        reset_session_directory(SCRATCH_DIRECTORY, &scratch_tmpfs_options(total_memory))?;
    }
    // Shared memory is a tmpfs on every machine, whatever the root is made of, and it is
    // mounted per Instance for the same reason `/run` is: a captured one would hand every clone
    // the files of the machine that was captured.
    reset_session_directory(SHM_DIRECTORY, &shm_options(total_memory))?;
    // Memory plugged in later joins the movable zone, which is the only zone that can be given
    // back. A kernel without hotplug has no such file, and that is not a failure.
    let _policy = crate::hotplug::online_movable(std::path::Path::new(crate::hotplug::AUTO_ONLINE));
    set_clock(time_sample_nanos)
}

/// Refreshes the wall clock while preserving a suspended Instance's process state and mounts.
pub fn repair_resumed(time_sample_nanos: u64) -> Result<(), IdentityError> {
    set_clock(time_sample_nanos)
}

/// Repairs the kernel and on-disk identity without replacing resident workload mounts.
pub(crate) fn repair_hostname(
    instance: &[u8; 16],
    writable_root: bool,
) -> Result<(), IdentityError> {
    let name = hostname(instance);
    // The kernel hostname lives in procfs and is replaced whatever the root is made of; it is
    // what every process actually reads through `uname` and `gethostname`.
    fs::write(HOSTNAME_SYSCTL, name.as_bytes())
        .map_err(|error| IdentityError::Hostname(errno(&error)))?;
    // The two files under `/etc` are copies of identity the kernel already holds, and a machine
    // with no writable root has nowhere to put them. They are written when there is a private
    // overlay to write them to and skipped when there is not, rather than failing a boot over a
    // file the Generation deliberately made unwritable.
    if writable_root {
        write_identity_files(Path::new(IDENTITY_DIRECTORY), instance)?;
    }
    Ok(())
}

/// Writes `hostname` and `machine-id` in `directory`, where a workload may have put anything.
fn write_identity_files(directory: &Path, instance: &[u8; 16]) -> Result<(), IdentityError> {
    let name = format!("{}\n", hostname(instance));
    contained_read::replace(&directory.join("hostname"), name.as_bytes(), 0o644)
        .map_err(|error| IdentityError::Hostname(errno(&error)))?;
    let id = machine_id(instance);
    contained_read::replace(&directory.join("machine-id"), id.as_bytes(), 0o444)
        .map_err(|error| IdentityError::MachineId(errno(&error)))
}

/// Whether this machine keeps `/tmp` on its writable root rather than in RAM.
///
/// A tmpfs is charged to guest RAM and capped well below the writable overlay's capacity. Base
/// snapshots are also captured at boot memory (often 1 GiB) and grown later via virtio-mem after
/// identity repair has already run, so gating `/tmp` on `MemTotal` left resized large shapes with
/// a small tmpfs on `/tmp` (causing ENOSPC on builds and EXDEV across `/tmp` and `/`).
///
/// Every machine with a writable root overlay keeps `/tmp` on that overlay so `/tmp` shares the
/// root device and full overlay capacity without consuming guest RAM. A read-only machine
/// (`overlay == false`) has no writable root, so it still gets a writable tmpfs on `/tmp`.
#[must_use]
pub const fn scratch_on_disk(overlay: bool, _total_bytes: Option<u64>) -> bool {
    overlay
}

/// Whether `directory` appears as a mount point in a Linux `/proc/self/mountinfo` table.
fn is_mountpoint_in(mountinfo: &str, directory: &str) -> bool {
    let target = directory.trim_end_matches('/');
    let target = if target.is_empty() { "/" } else { target };
    mountinfo
        .lines()
        .any(|line| line.split(' ').nth(4) == Some(target))
}

/// Unmounts any filesystem already stacked on `directory` (such as a stale tmpfs) so the
/// writable root beneath it is exposed before the directory is emptied and recreated.
fn unmount_existing(directory: &str) -> Result<(), IdentityError> {
    unmount_existing_with(
        directory,
        || processes::text(MOUNTINFO).map(|info| is_mountpoint_in(&info, directory)),
        mounts::unmount,
    )
}

fn unmount_existing_with(
    directory: &str,
    mut is_mounted: impl FnMut() -> io::Result<bool>,
    mut unmount: impl FnMut(&str) -> Result<(), mounts::Errno>,
) -> Result<(), IdentityError> {
    for _ in 0..MAX_STACKED_MOUNTS {
        if matches!(is_mounted(), Ok(false)) {
            return Ok(());
        }
        match unmount(directory) {
            Ok(()) => {}
            Err(mounts::Errno(libc::EINVAL | libc::ENOENT | libc::ENOTDIR)) => return Ok(()),
            Err(error) => return Err(IdentityError::SessionState(error.0)),
        }
    }
    if is_mounted().unwrap_or(false) {
        return Err(IdentityError::SessionState(libc::EBUSY));
    }
    Ok(())
}

/// Empties the scratch directory and gives it back at the mode a tmpfs would have had.
///
/// Any stale mount stacked over `directory` (such as a tmpfs left by an earlier step or a
/// hot-resized guest) is unmounted first so the writable root directory underneath is exposed.
/// A tmpfs mounted over `/tmp` hid whatever the image and the Generation's warm commands left
/// there, so no Instance ever saw it. A directory on the writable root has to be emptied for the
/// same reason, or a warmed file becomes captured state that every Instance inherits.
fn reset_scratch_directory(directory: &str) -> Result<(), IdentityError> {
    unmount_existing(directory)?;
    match fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(directory)
            .map_err(|error| IdentityError::SessionState(errno(&error)))?,
        Ok(_) => fs::remove_file(directory)
            .map_err(|error| IdentityError::SessionState(errno(&error)))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(IdentityError::SessionState(errno(&error))),
    }
    fs::create_dir_all(directory).map_err(|error| IdentityError::SessionState(errno(&error)))?;
    fs::set_permissions(directory, fs::Permissions::from_mode(SCRATCH_MODE))
        .map_err(|error| IdentityError::SessionState(errno(&error)))
}

fn reset_session_directory(directory: &str, options: &str) -> Result<(), IdentityError> {
    if fs::symlink_metadata(directory).is_ok_and(|metadata| !metadata.is_dir()) {
        fs::remove_file(directory).map_err(|error| IdentityError::SessionState(errno(&error)))?;
    }
    fs::create_dir_all(directory).map_err(|error| IdentityError::SessionState(errno(&error)))?;
    mounts::mount(
        "tmpfs",
        directory,
        "tmpfs",
        libc::MS_NOSUID | libc::MS_NODEV,
        options,
    )
    .map_err(|error| IdentityError::SessionState(error.0))
}

pub(crate) fn set_clock(time_sample_nanos: u64) -> Result<(), IdentityError> {
    let (seconds, nanos) = timespec(time_sample_nanos);
    let time = libc::timespec {
        tv_sec: seconds,
        tv_nsec: nanos,
    };
    // SAFETY: `clock_settime` reads one valid `timespec` local for the real-time clock.
    let result = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &raw const time) };
    if result == 0 {
        Ok(())
    } else {
        Err(IdentityError::Clock(errno(&io::Error::last_os_error())))
    }
}

fn errno(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(0)
}

#[cfg(test)]
mod tests;
