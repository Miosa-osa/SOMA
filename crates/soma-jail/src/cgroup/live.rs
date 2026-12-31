//! Changing a running machine's CPU share, and giving a machine that was not built inside a jail
//! a leaf of its own to be limited in.
//!
//! The jail writes every limit before a process joins its leaf and never writes them again. A
//! live resize writes `cpu.max` alone, reads it back, and reports what the kernel holds, so the
//! caller never claims a share the kernel did not accept.

use std::{fs, path::Path};

use super::{CgroupError, CgroupLeaf, errno_of, parse_max, read, require_cgroup2};
use crate::{
    burst::{CPU_WEIGHT_MAX, CPU_WEIGHT_MIN},
    spec::CpuMax,
};

impl CgroupLeaf {
    /// Creates, or reopens, a leaf that limits CPU and nothing else.
    ///
    /// A machine host that was not started inside a jail has no leaf, so a live CPU change gives
    /// it one: the host moves itself in, and every thread it runs follows. No other limit is
    /// written, so the leaf cannot make the machine worse off than it was.
    ///
    /// # Errors
    ///
    /// Returns a [`CgroupError`] when the root is not cgroup2, the cpu controller is missing or
    /// undelegated, or the leaf cannot be created or opened.
    pub fn create_cpu_only(root: &Path, leaf: &str) -> Result<Self, CgroupError> {
        require_cgroup2(root)?;
        let controllers = read(root, "cgroup.controllers")?;
        let delegated = read(root, "cgroup.subtree_control")?;
        if !controllers.split_whitespace().any(|name| name == "cpu") {
            return Err(CgroupError::ControllerUnavailable("cpu"));
        }
        if !delegated.split_whitespace().any(|name| name == "cpu") {
            return Err(CgroupError::ControllerNotDelegated("cpu"));
        }
        match fs::create_dir(root.join(leaf)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(CgroupError::Create(errno_of(&error))),
        }
        Self::open_existing(root, leaf)
    }

    /// Moves a process, with every thread it has, into this leaf.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Write`] when the kernel refuses the move.
    pub fn attach(&self, pid: u32) -> Result<(), CgroupError> {
        self.write("cgroup.procs", &pid.to_string())
    }

    /// Sets `cpu.max` and returns what the kernel reports afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Readback`] for a quota or period the kernel would not accept, and
    /// a write or read failure otherwise.
    pub fn set_cpu_max(&self, cpu: CpuMax) -> Result<CpuMax, CgroupError> {
        if !cpu.is_valid() {
            return Err(CgroupError::Readback {
                file: "cpu.max",
                expected: "quota >= 1000 and period 1000..=1000000".to_owned(),
                found: format!("{} {}", cpu.quota_us, cpu.period_us),
            });
        }
        // Linux cgroup v2 enforces `cpu.max.burst <= quota_us`: shrink burst before lowering
        // `cpu.max`, then align `cpu.max.burst` to the new quota when the interface is present.
        let has_burst = self.path.join("cpu.max.burst").exists();
        if has_burst
            && self
                .read("cpu.max.burst")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .is_some_and(|current| current > cpu.quota_us)
        {
            let _ignored = self.write("cpu.max.burst", &cpu.quota_us.to_string());
        }
        self.write("cpu.max", &format!("{} {}", cpu.quota_us, cpu.period_us))?;
        if has_burst {
            let _ignored = self.write("cpu.max.burst", &cpu.quota_us.to_string());
        }
        self.cpu_max()
    }

    /// Reads `cpu.max` back from the kernel.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Read`] or [`CgroupError::Readback`] for an unparsable value.
    pub fn cpu_max(&self) -> Result<CpuMax, CgroupError> {
        let text = self.read("cpu.max")?;
        let bad = || CgroupError::Readback {
            file: "cpu.max",
            expected: "quota period".to_owned(),
            found: text.clone(),
        };
        let (quota, period) = text.split_once(' ').ok_or_else(bad)?;
        Ok(CpuMax {
            quota_us: parse_max("cpu.max", quota)?,
            period_us: parse_max("cpu.max", period)?,
        })
    }

    /// Sets `cpu.max.burst` in microseconds when the kernel exposes it, returning the value read
    /// back or `None` when `cpu.max.burst` is absent (`ENOENT`).
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Write`] or [`CgroupError::Readback`] if the file exists and refuses
    /// the write or returns an unparsable value.
    pub fn set_cpu_max_burst(&self, burst_us: u64) -> Result<Option<u64>, CgroupError> {
        if !self.path.join("cpu.max.burst").exists() {
            return Ok(None);
        }
        self.write_optional("cpu.max.burst", &burst_us.to_string())?;
        let text = self.read("cpu.max.burst")?;
        let parsed = text.parse::<u64>().map_err(|_| CgroupError::Readback {
            file: "cpu.max.burst",
            expected: "u64 microseconds".to_owned(),
            found: text,
        })?;
        Ok(Some(parsed))
    }

    /// Sets `cpu.weight` and returns what the kernel reports afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Readback`] for a weight outside `1..=10000`, and a write or read
    /// failure otherwise.
    pub fn set_cpu_weight(&self, weight: u32) -> Result<u32, CgroupError> {
        if !(CPU_WEIGHT_MIN..=CPU_WEIGHT_MAX).contains(&weight) {
            return Err(CgroupError::Readback {
                file: "cpu.weight",
                expected: format!("{CPU_WEIGHT_MIN}..={CPU_WEIGHT_MAX}"),
                found: weight.to_string(),
            });
        }
        self.write("cpu.weight", &weight.to_string())?;
        self.cpu_weight()
    }

    /// Reads `cpu.weight` back from the kernel.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Read`] or [`CgroupError::Readback`] for an unparsable value.
    pub fn cpu_weight(&self) -> Result<u32, CgroupError> {
        let text = self.read("cpu.weight")?;
        text.parse().map_err(|_| CgroupError::Readback {
            file: "cpu.weight",
            expected: format!("{CPU_WEIGHT_MIN}..={CPU_WEIGHT_MAX}"),
            found: text,
        })
    }

    /// Sets `cpuset.cpus` when the `cpuset` controller is delegated to this leaf, returning the
    /// readback value or `None` when `cpuset.cpus` is absent (`ENOENT`).
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Readback`] for an invalid CPU list, or a write/read failure when
    /// `cpuset.cpus` exists and rejects the update.
    pub fn set_cpuset_cpus(&self, cpus: &str) -> Result<Option<String>, CgroupError> {
        if !crate::spec::is_valid_cpuset_list(cpus) {
            return Err(CgroupError::Readback {
                file: "cpuset.cpus",
                expected: "valid CPU list such as 0-7,16-23".to_owned(),
                found: cpus.to_owned(),
            });
        }
        if !self.path.join("cpuset.cpus").exists() {
            return Ok(None);
        }
        self.write_optional("cpuset.cpus", cpus)?;
        match self.read("cpuset.cpus") {
            Ok(actual) => Ok(Some(actual)),
            Err(CgroupError::Read { errno, .. }) if errno == libc::ENOENT => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl CgroupLeaf {
    /// Raises `memory.max` to `bytes`. Run this BEFORE plugging memory into the guest, so the
    /// plugged pages never meet a limit that is still the old one.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::InvalidResize`] if `bytes` is below the current limit, or the write
    /// and readback failures of the underlying write.
    pub fn raise_memory_max(&self, bytes: u64) -> Result<u64, CgroupError> {
        let current = parse_max("memory.max", &self.read("memory.max")?)?;
        if bytes < current {
            return Err(CgroupError::InvalidResize("raise would lower memory.max"));
        }
        self.set_memory_max(bytes)
    }

    /// Lowers `memory.max` to `bytes`. Run this only AFTER the guest has unplugged the memory.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::InvalidResize`] if `bytes` is above the current limit or below
    /// `memory.current`, or the write and readback failures of the underlying write.
    pub fn lower_memory_max(&self, bytes: u64) -> Result<u64, CgroupError> {
        let current = parse_max("memory.max", &self.read("memory.max")?)?;
        if bytes > current {
            return Err(CgroupError::InvalidResize("lower would raise memory.max"));
        }
        let used = parse_max("memory.current", &self.read("memory.current")?)?;
        if bytes < used {
            return Err(CgroupError::InvalidResize(
                "memory.max would sit below memory.current",
            ));
        }
        self.set_memory_max(bytes)
    }

    /// Writes `memory.max` and returns what the kernel reports; zero is refused.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::InvalidResize`] for zero, a write failure, or a readback that
    /// differs.
    pub fn set_memory_max(&self, bytes: u64) -> Result<u64, CgroupError> {
        if bytes == 0 {
            return Err(CgroupError::InvalidResize("memory.max of zero"));
        }
        self.write("memory.max", &bytes.to_string())?;
        let found = parse_max("memory.max", &self.read("memory.max")?)?;
        if found == bytes {
            Ok(found)
        } else {
            Err(CgroupError::Readback {
                file: "memory.max",
                expected: bytes.to_string(),
                found: found.to_string(),
            })
        }
    }

    /// Reads `memory.current`: the bytes the leaf is using now.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Read`] or [`CgroupError::Readback`] for an unparsable value.
    pub fn memory_current(&self) -> Result<u64, CgroupError> {
        parse_max("memory.current", &self.read("memory.current")?)
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
