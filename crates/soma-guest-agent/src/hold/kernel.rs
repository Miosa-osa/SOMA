//! The guest kernel's control group hierarchy, reached through a mount only the agent has.

#![allow(unsafe_code)]

use std::ffi::CStr;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::path::PathBuf;
use std::ptr;

use crate::processes;

use super::tree::Tree;

const FILESYSTEM: &CStr = c"cgroup2";
const FSOPEN_CLOEXEC: libc::c_uint = 1;
const FSCONFIG_CMD_CREATE: libc::c_uint = 6;
const FSMOUNT_CLOEXEC: libc::c_uint = 1;

/// The hierarchy as a detached mount: it has no path, so no workload can unmount or cover it.
pub(super) struct Hierarchy(OwnedFd);

impl Hierarchy {
    /// Mounts the hierarchy without attaching it anywhere.
    ///
    /// # Errors
    ///
    /// Returns the failure of a kernel that has no version 2 hierarchy.
    pub(super) fn open() -> io::Result<Self> {
        // SAFETY: `fsopen` reads the NUL-terminated name and takes one flags word.
        let context =
            owned(unsafe { libc::syscall(libc::SYS_fsopen, FILESYSTEM.as_ptr(), FSOPEN_CLOEXEC) })?;
        let none = ptr::null::<libc::c_char>();
        // SAFETY: the create command takes a live context, no key, no value and no auxiliary.
        let created = unsafe {
            libc::syscall(
                libc::SYS_fsconfig,
                context.as_raw_fd(),
                FSCONFIG_CMD_CREATE,
                none,
                none,
                0,
            )
        };
        if created != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fsmount` takes a live, created context and two flags words.
        let mount = owned(unsafe {
            libc::syscall(libc::SYS_fsmount, context.as_raw_fd(), FSMOUNT_CLOEXEC, 0)
        })?;
        Ok(Self(mount))
    }

    fn path(&self, group: &str) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}/{group}", self.0.as_raw_fd()))
    }
}

/// The descriptor a system call answered with.
fn owned(answer: libc::c_long) -> io::Result<OwnedFd> {
    match RawFd::try_from(answer) {
        // SAFETY: the kernel just made this descriptor for the caller, and nothing else owns it.
        Ok(fd) if fd >= 0 => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        _ => Err(io::Error::last_os_error()),
    }
}

impl Tree for Hierarchy {
    fn groups(&self) -> io::Result<Vec<String>> {
        let mut groups = Vec::new();
        for entry in fs::read_dir(self.path(""))? {
            let entry = entry?;
            // A name that is no text cannot be opened by one, which leaves the hold incomplete
            // rather than silently partial.
            if entry.file_type()?.is_dir() {
                groups.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        Ok(groups)
    }

    fn read(&self, group: &str, file: &str) -> io::Result<String> {
        fs::read_to_string(self.path(group).join(file))
    }

    fn write(&self, group: &str, file: &str, value: &str) -> io::Result<()> {
        // Never `fs::write`: it would ask to create the file, which this filesystem refuses.
        use std::io::Write as _;
        fs::OpenOptions::new()
            .write(true)
            .open(self.path(group).join(file))?
            .write_all(value.as_bytes())
    }

    fn make(&self, group: &str) -> io::Result<()> {
        fs::create_dir(self.path(group))
    }

    fn remove(&self, group: &str) -> io::Result<()> {
        fs::remove_dir(self.path(group))
    }

    fn is_program(&self, pid: i32) -> bool {
        processes::row(pid).is_some()
    }

    fn agent_group(&self) -> io::Result<String> {
        // The line of the version 2 hierarchy names no controllers.
        let groups = processes::text("/proc/self/cgroup")?;
        let group = groups.lines().find_map(|line| line.strip_prefix("0::/"));
        group
            .map(str::to_owned)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
}
