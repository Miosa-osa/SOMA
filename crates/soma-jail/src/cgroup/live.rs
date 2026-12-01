//! Changing a running machine's CPU share, and giving a machine that was not built inside a jail
//! a leaf of its own to be limited in.
//!
//! The jail writes every limit before a process joins its leaf and never writes them again. A
//! live resize writes `cpu.max` alone, reads it back, and reports what the kernel holds, so the
//! caller never claims a share the kernel did not accept.

use std::{fs, path::Path};

use super::{CgroupError, CgroupLeaf, errno_of, parse_max, read, require_cgroup2};
use crate::spec::CpuMax;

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
mod tests {
    use super::*;

    fn leaf() -> (tempfile::TempDir, CgroupLeaf) {
        let root = tempfile::tempdir().expect("root");
        fs::create_dir(root.path().join("soma-x")).expect("leaf");
        fs::write(root.path().join("soma-x/cpu.max"), "100000 100000").expect("seed");
        let leaf = CgroupLeaf::open_existing(root.path(), "soma-x").expect("open");
        (root, leaf)
    }

    #[test]
    fn a_cpu_change_is_written_and_read_back() {
        let (_root, leaf) = leaf();
        let applied = leaf
            .set_cpu_max(CpuMax {
                quota_us: 50_000,
                period_us: 100_000,
            })
            .expect("set");
        assert_eq!(applied.quota_us, 50_000);
        assert_eq!(leaf.cpu_max().expect("read"), applied);
    }

    #[test]
    fn cpu_max_burst_tracks_quota_changes_when_present() {
        let (root, leaf) = leaf();
        let burst_path = root.path().join("soma-x/cpu.max.burst");
        fs::write(&burst_path, "400000").expect("seed burst");
        let lowered = leaf
            .set_cpu_max(CpuMax {
                quota_us: 100_000,
                period_us: 100_000,
            })
            .expect("lower");
        assert_eq!(lowered.quota_us, 100_000);
        assert_eq!(
            fs::read_to_string(&burst_path).expect("read burst"),
            "100000"
        );
        let raised = leaf
            .set_cpu_max(CpuMax {
                quota_us: 200_000,
                period_us: 100_000,
            })
            .expect("raise");
        assert_eq!(raised.quota_us, 200_000);
        assert_eq!(
            fs::read_to_string(&burst_path).expect("read burst"),
            "200000"
        );
    }

    #[test]
    fn a_quota_or_period_the_kernel_would_refuse_never_reaches_it() {
        let (root, leaf) = leaf();
        for (quota_us, period_us) in [(0, 100_000), (999, 100_000), (50_000, 999), (1, 2_000_000)] {
            assert!(
                leaf.set_cpu_max(CpuMax {
                    quota_us,
                    period_us
                })
                .is_err()
            );
        }
        let kept = fs::read_to_string(root.path().join("soma-x/cpu.max")).expect("file");
        assert_eq!(
            kept, "100000 100000",
            "a refused change must not be written"
        );
    }

    #[test]
    fn a_leaf_without_a_cpu_file_is_a_read_failure_not_a_panic() {
        let root = tempfile::tempdir().expect("root");
        fs::create_dir(root.path().join("soma-y")).expect("leaf");
        let leaf = CgroupLeaf::open_existing(root.path(), "soma-y").expect("open");
        assert!(leaf.cpu_max().is_err());
    }

    fn memory_leaf(memory: &str, current: &str) -> (tempfile::TempDir, CgroupLeaf) {
        let root = tempfile::tempdir().expect("root");
        fs::create_dir(root.path().join("soma-m")).expect("leaf");
        fs::write(root.path().join("soma-m/memory.max"), memory).expect("memory.max");
        fs::write(root.path().join("soma-m/memory.current"), current).expect("memory.current");
        let leaf = CgroupLeaf::open_existing(root.path(), "soma-m").expect("open");
        (root, leaf)
    }

    #[test]
    fn memory_is_raised_before_a_plug_and_lowered_only_after_an_unplug() {
        let (root, leaf) = memory_leaf("2000", "1500");
        assert_eq!(leaf.raise_memory_max(4000), Ok(4000));
        assert_eq!(
            leaf.raise_memory_max(3000),
            Err(CgroupError::InvalidResize("raise would lower memory.max"))
        );
        assert_eq!(
            leaf.lower_memory_max(5000),
            Err(CgroupError::InvalidResize("lower would raise memory.max"))
        );
        assert_eq!(
            leaf.lower_memory_max(1000),
            Err(CgroupError::InvalidResize(
                "memory.max would sit below memory.current"
            )),
            "a limit under the live usage must be refused, not written"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("soma-m/memory.max")).expect("read"),
            "4000"
        );
        fs::write(root.path().join("soma-m/memory.current"), "800").expect("unplugged");
        assert_eq!(leaf.lower_memory_max(1000), Ok(1000));
    }
}
