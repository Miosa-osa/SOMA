//! Reading, parsing, and encoding cgroup v2 interface files.

use std::{
    ffi::CString,
    fs,
    io::{self, Read as _, Write as _},
    os::{
        fd::{AsRawFd as _, BorrowedFd, FromRawFd as _},
        unix::{ffi::OsStrExt, fs::MetadataExt as _},
    },
    path::Path,
};

use super::CgroupError;
use crate::spec::IoMax;

/// `CGROUP2_SUPER_MAGIC` from `linux/magic.h`: the bytes `cgrp`.
const CGROUP2_MAGIC: i64 = 0x6367_7270;

pub(super) fn errno_of(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(0)
}

pub(super) fn readback(file: &'static str, expected: &str, found: &str) -> CgroupError {
    CgroupError::Readback {
        file,
        expected: expected.to_owned(),
        found: found.to_owned(),
    }
}

/// Parses a cgroup limit, where `max` means unbounded.
pub(super) fn parse_max(file: &'static str, value: &str) -> Result<u64, CgroupError> {
    if value == "max" {
        return Ok(u64::MAX);
    }
    value
        .parse()
        .map_err(|_| readback(file, "integer or max", value))
}

/// Reads one interface file and trims it.
pub(super) fn read(root: &Path, file: &'static str) -> Result<String, CgroupError> {
    fs::read_to_string(root.join(file))
        .map(|value| value.trim().to_owned())
        .map_err(|error| CgroupError::Read {
            file,
            errno: errno_of(&error),
        })
}

/// Opens one interface file relative to a leaf's own directory descriptor.
///
/// A leaf is addressed through the descriptor its owner holds, never through its name, so a
/// directory that later appears under the same name is out of reach.
#[allow(unsafe_code)]
fn open_in(dir: BorrowedFd<'_>, file: &str, flags: libc::c_int) -> io::Result<fs::File> {
    let name = CString::new(file).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    // SAFETY: `dir` is a live borrowed descriptor and `name` is a valid NUL-terminated string
    // that outlives the call; `openat` has no other memory precondition.
    let descriptor = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` just returned this descriptor, so nothing else owns it.
    Ok(unsafe { fs::File::from_raw_fd(descriptor) })
}

/// Reads one interface file of the leaf behind `dir` and trims it.
pub(super) fn read_in(dir: BorrowedFd<'_>, file: &str) -> io::Result<String> {
    let mut value = String::new();
    open_in(dir, file, libc::O_RDONLY)?.read_to_string(&mut value)?;
    Ok(value.trim().to_owned())
}

/// Writes one interface file of the leaf behind `dir` in a single write.
///
/// Without `O_CREAT`, for which the kernel answers `EACCES` in place of `ENOENT` when it has no
/// such file, so that a limit it does not know can be told from one it refuses.
pub(super) fn write_in(dir: BorrowedFd<'_>, file: &str, value: &str) -> io::Result<()> {
    open_in(dir, file, libc::O_WRONLY | libc::O_TRUNC)?.write_all(value.as_bytes())
}

/// What the name of a leaf resolves to, compared with the directory its owner holds open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameState {
    /// The name still resolves to the held directory.
    Held,
    /// The name is absent, or resolves to a successor with a different inode.
    Gone,
    /// The name or the held directory could not be examined; the errno is the reason.
    ///
    /// Nothing is proven either way, so a caller neither removes through the name nor treats
    /// the leaf as released.
    Unknown(i32),
}

/// Compares what `path` names now with the directory `dir` was opened on.
pub(super) fn name_state(path: &Path, dir: &fs::File) -> NameState {
    let held = match dir.metadata() {
        Ok(held) => held,
        Err(error) => return NameState::Unknown(errno_of(&error)),
    };
    match fs::symlink_metadata(path) {
        Ok(named) if named.dev() == held.dev() && named.ino() == held.ino() => NameState::Held,
        Ok(_) => NameState::Gone,
        Err(error) if error.kind() == io::ErrorKind::NotFound => NameState::Gone,
        Err(error) => NameState::Unknown(errno_of(&error)),
    }
}

/// The `io.max` line for one device; a zero dimension is written as `max`.
pub(super) fn io_max_line(io: IoMax) -> String {
    let bound = |value: u64| {
        if value == 0 {
            "max".to_owned()
        } else {
            value.to_string()
        }
    };
    format!(
        "{}:{} rbps={} wbps={} riops={} wiops={}",
        io.major,
        io.minor,
        bound(io.read_bytes_per_second),
        bound(io.write_bytes_per_second),
        bound(io.read_iops),
        bound(io.write_iops)
    )
}

/// Fails unless `root` sits on a cgroup2 filesystem.
#[allow(unsafe_code)]
pub(super) fn require_cgroup2(root: &Path) -> Result<(), CgroupError> {
    let path = CString::new(root.as_os_str().as_bytes()).map_err(|_| CgroupError::NotCgroup2)?;
    // SAFETY: `statfs` is zeroed storage the kernel fills on success.
    let mut statfs: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a valid NUL-terminated string and `statfs` is valid writable storage.
    let result = unsafe { libc::statfs(path.as_ptr(), &raw mut statfs) };
    #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
    let kind = i64::try_from(statfs.f_type).unwrap_or(-1);
    if result != 0 || kind != CGROUP2_MAGIC {
        return Err(CgroupError::NotCgroup2);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_max_uses_max_for_unbounded_dimensions() {
        let line = io_max_line(IoMax {
            major: 8,
            minor: 16,
            read_bytes_per_second: 1_000_000,
            write_bytes_per_second: 0,
            read_iops: 0,
            write_iops: 500,
        });
        assert_eq!(line, "8:16 rbps=1000000 wbps=max riops=max wiops=500");
    }

    /// Checks the real cgroup2 mount when `/proc/self/mounts` proves one exists at the
    /// conventional path; a host without one cannot make this claim either way.
    #[test]
    fn the_cgroup2_mount_is_recognized() {
        let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
        let mounted = mounts.lines().any(|line| {
            let mut fields = line.split_whitespace();
            fields.next();
            fields.next() == Some("/sys/fs/cgroup") && fields.next() == Some("cgroup2")
        });
        if mounted {
            assert_eq!(require_cgroup2(Path::new("/sys/fs/cgroup")), Ok(()));
        }
    }

    #[test]
    fn a_plain_directory_is_not_cgroup2() {
        let root = std::env::temp_dir();
        assert_eq!(require_cgroup2(&root), Err(CgroupError::NotCgroup2));
        assert_eq!(parse_max("memory.max", "max"), Ok(u64::MAX));
        assert!(parse_max("memory.max", "lots").is_err());
    }
}
