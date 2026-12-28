//! One cgroup v2 leaf per jail: creation, limits, membership, kill, and removal.
//!
//! Every failure is typed; an unavailable or undelegated controller is an error, never a skip.
//!
//! A created leaf holds an exclusive advisory lock on its own directory for as long as its
//! owner lives, in whichever process that is, and the kernel drops the lock when the owner
//! dies.
//! Interface files are reached through that directory descriptor and the leaf is removed only
//! while its name still resolves to that directory, so a stale owner can never kill or remove
//! a successor that reused the name.

mod error;
mod files;
mod live;
mod verify;

use std::{
    fs, io,
    os::fd::{AsFd, BorrowedFd},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub use error::CgroupError;
pub use files::NameState;

use self::files::{
    errno_of, io_max_line, name_state, parse_max, read, read_in, require_cgroup2, write_in,
};
use crate::spec::{CgroupLimits, CpuMax, LeafName};

const REMOVE_BACKOFF: Duration = Duration::from_millis(5);

/// What the leaf reports after the limits were written.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CgroupReadback {
    pub memory_max: u64,
    pub swap_max: u64,
    pub oom_group: bool,
    pub cpu_max: CpuMax,
    pub cpu_max_burst_us: Option<u64>,
    pub cpu_weight: Option<u32>,
    pub pids_max: u32,
    pub io_max: Option<String>,
}

/// One owned leaf directory under the caller-provided cgroup2 root.
#[derive(Debug)]
pub struct CgroupLeaf {
    path: PathBuf,
    leaf: String,
    dir: fs::File,
}

impl CgroupLeaf {
    /// Creates the leaf and writes every limit before any process joins it.
    ///
    /// # Errors
    ///
    /// Returns a [`CgroupError`] when the root is not cgroup2, a needed controller is missing or
    /// undelegated, the leaf exists, or a limit cannot be written or reads back differently; a
    /// leaf without its limits is removed again before the error is returned.
    pub fn create(
        root: &Path,
        leaf: &LeafName,
        limits: &CgroupLimits,
    ) -> Result<Self, CgroupError> {
        let created = Self::make(root, leaf, limits)?;
        if let Err(error) = created.write_limits(limits) {
            // Nothing joined the leaf, so it is empty and the kernel removes it at once.
            let _ = fs::remove_dir(&created.path);
            return Err(error);
        }
        Ok(created)
    }

    /// Creates the leaf without writing a limit, so a launch records ownership of it before
    /// any later step can fail.
    pub(crate) fn make(
        root: &Path,
        leaf: &LeafName,
        limits: &CgroupLimits,
    ) -> Result<Self, CgroupError> {
        require_cgroup2(root)?;
        let mut needed = vec!["cpu", "memory", "pids"];
        if limits.io_max.is_some() {
            needed.push("io");
        }
        let controllers = read(root, "cgroup.controllers")?;
        let delegated = read(root, "cgroup.subtree_control")?;
        for name in needed {
            if !controllers.split_whitespace().any(|found| found == name) {
                return Err(CgroupError::ControllerUnavailable(name));
            }
            if !delegated.split_whitespace().any(|found| found == name) {
                return Err(CgroupError::ControllerNotDelegated(name));
            }
        }
        let path = root.join(leaf.as_str());
        fs::create_dir(&path).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                CgroupError::AlreadyExists
            } else {
                CgroupError::Create(errno_of(&error))
            }
        })?;
        // The directory is never removed on these failures: without the lock nothing proves the
        // name still belongs to this call, and an empty unowned leaf is reclaimed by the next
        // launch of the same name.
        let made = Self::open_at(path, leaf.as_str().to_owned())?;
        if made.claim() {
            Ok(made)
        } else {
            Err(CgroupError::AlreadyExists)
        }
    }

    /// Takes sole ownership of the leaf this value was opened on.
    ///
    /// Returns whether no live owner, in this process or any other, holds the leaf and its name
    /// still resolves to it. Ownership lasts until this value is dropped.
    pub(crate) fn claim(&self) -> bool {
        self.dir.try_lock().is_ok() && self.exists()
    }

    /// Opens an existing leaf for recovery without touching its limits.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Open`] when the leaf does not exist.
    pub fn open_existing(root: &Path, leaf: &str) -> Result<Self, CgroupError> {
        Self::open_at(root.join(leaf), leaf.to_owned())
    }

    fn open_at(path: PathBuf, leaf: String) -> Result<Self, CgroupError> {
        let dir = fs::File::open(&path).map_err(|error| CgroupError::Open(errno_of(&error)))?;
        Ok(Self { path, leaf, dir })
    }

    /// Writes every limit, proves by reading them back that the kernel holds them, and returns the
    /// optional ones this kernel has no file for.
    pub(crate) fn write_limits(
        &self,
        limits: &CgroupLimits,
    ) -> Result<Vec<&'static str>, CgroupError> {
        self.write("memory.max", &limits.memory_max_bytes.to_string())?;
        self.write("memory.swap.max", "0")?;
        self.write("memory.oom.group", "1")?;
        let CpuMax {
            quota_us,
            period_us,
        } = limits.cpu_max;
        self.write("cpu.max", &format!("{quota_us} {period_us}"))?;
        if let Some(burst_us) = limits.cpu_max_burst_us {
            // Linux cgroup v2 enforces `cpu.max.burst <= quota_us` (EINVAL otherwise).
            let clamped = burst_us.min(quota_us);
            self.write_optional("cpu.max.burst", &clamped.to_string())?;
        }
        if let Some(weight) = limits.cpu_weight {
            self.write_optional("cpu.weight", &weight.to_string())?;
        }
        self.write("pids.max", &limits.pids_max.to_string())?;
        if let Some(io) = limits.io_max {
            self.write("io.max", &io_max_line(io))?;
        }
        Ok(self.verify(limits)?.skipped(limits))
    }

    fn write(&self, file: &'static str, value: &str) -> Result<(), CgroupError> {
        write_in(self.dir.as_fd(), file, value).map_err(|error| CgroupError::Write {
            file,
            errno: errno_of(&error),
        })
    }

    /// Writes an optional cgroup v2 interface file, ignoring `ENOENT` on kernels without it.
    fn write_optional(&self, file: &'static str, value: &str) -> Result<(), CgroupError> {
        match write_in(self.dir.as_fd(), file, value) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(CgroupError::Write {
                file,
                errno: errno_of(&error),
            }),
        }
    }

    fn read(&self, file: &'static str) -> Result<String, CgroupError> {
        read_in(self.dir.as_fd(), file).map_err(|error| CgroupError::Read {
            file,
            errno: errno_of(&error),
        })
    }

    /// Whether `pid` (as seen by this process) is listed in `cgroup.procs`.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Read`] if the file cannot be read.
    pub fn contains(&self, pid: i32) -> Result<bool, CgroupError> {
        Ok(self
            .read("cgroup.procs")?
            .lines()
            .any(|line| line.trim() == pid.to_string()))
    }

    /// `memory.events` `oom_kill` count.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Read`] if the file cannot be read.
    pub fn oom_kills(&self) -> Result<u64, CgroupError> {
        let events = self.read("memory.events")?;
        Ok(events
            .lines()
            .find_map(|line| line.strip_prefix("oom_kill "))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0))
    }

    /// Whether any process remains in the leaf.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Read`] if `cgroup.events` cannot be read.
    pub fn populated(&self) -> Result<bool, CgroupError> {
        Ok(self
            .read("cgroup.events")?
            .lines()
            .any(|line| line.trim() == "populated 1"))
    }

    /// Kills every process in the leaf through `cgroup.kill`.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Write`] if the kernel rejects the write.
    pub fn kill_all(&self) -> Result<(), CgroupError> {
        self.write("cgroup.kill", "1")
    }

    /// Removes the leaf, retrying `EBUSY` until `deadline` while the kernel drains it.
    ///
    /// A name that no longer resolves to this leaf's own directory is left alone: this leaf is
    /// already gone, and whatever now holds the name belongs to someone else.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Remove`] with the last errno if the leaf still exists at the
    /// deadline, or if its name cannot be examined: a leaf that cannot be seen is not gone.
    pub fn remove(&self, deadline: Instant) -> Result<(), CgroupError> {
        loop {
            match self.name_state() {
                NameState::Held => {}
                NameState::Gone => return Ok(()),
                NameState::Unknown(errno) => return Err(CgroupError::Remove(errno)),
            }
            match fs::remove_dir(&self.path) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => {
                    let errno = errno_of(&error);
                    if Instant::now() >= deadline || errno != libc::EBUSY {
                        return Err(CgroupError::Remove(errno));
                    }
                    thread::sleep(REMOVE_BACKOFF);
                }
            }
        }
    }

    /// What the leaf's name resolves to now: this leaf, nothing or a successor, or unknown.
    #[must_use]
    pub fn name_state(&self) -> NameState {
        name_state(&self.path, &self.dir)
    }

    /// Whether the leaf's name is proven to still resolve to this leaf's own directory.
    ///
    /// `false` covers a name that could not be examined as well as one that is gone, so it does
    /// not prove the leaf was released; [`Self::name_state`] tells the two apart.
    #[must_use]
    pub fn exists(&self) -> bool {
        self.name_state() == NameState::Held
    }

    #[must_use]
    pub fn dir_fd(&self) -> BorrowedFd<'_> {
        self.dir.as_fd()
    }

    #[must_use]
    pub fn leaf_name(&self) -> &str {
        &self.leaf
    }
}
