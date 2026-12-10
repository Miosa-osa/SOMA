//! Readback verification of cgroup v2 leaf limits.

use super::{CgroupError, CgroupLeaf, CgroupReadback, files::io_max_line};
use crate::spec::CgroupLimits;

impl CgroupLeaf {
    /// Reads the limits back and compares them with `limits`.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Readback`] naming the first mismatched file.
    pub fn verify(&self, limits: &CgroupLimits) -> Result<CgroupReadback, CgroupError> {
        let found = self.readback()?;
        let expect = |file: &'static str, ok: bool, expected: String, actual: String| {
            if ok {
                Ok(())
            } else {
                Err(CgroupError::Readback {
                    file,
                    expected,
                    found: actual,
                })
            }
        };
        let memory = limits.memory_max_bytes;
        expect(
            "memory.max",
            found.memory_max == memory,
            memory.to_string(),
            found.memory_max.to_string(),
        )?;
        expect(
            "memory.swap.max",
            found.swap_max == 0,
            "0".into(),
            found.swap_max.to_string(),
        )?;
        expect("memory.oom.group", found.oom_group, "1".into(), "0".into())?;
        let cpu = limits.cpu_max;
        expect(
            "cpu.max",
            found.cpu_max == cpu,
            format!("{cpu:?}"),
            format!("{:?}", found.cpu_max),
        )?;
        if let (Some(requested), Some(actual)) = (limits.cpu_max_burst_us, found.cpu_max_burst_us) {
            let expected_burst = requested.min(cpu.quota_us);
            expect(
                "cpu.max.burst",
                actual == expected_burst,
                expected_burst.to_string(),
                actual.to_string(),
            )?;
        }
        if let (Some(requested), Some(actual)) = (limits.cpu_weight, found.cpu_weight) {
            expect(
                "cpu.weight",
                actual == requested,
                requested.to_string(),
                actual.to_string(),
            )?;
        }
        let pids = limits.pids_max;
        expect(
            "pids.max",
            found.pids_max == pids,
            pids.to_string(),
            found.pids_max.to_string(),
        )?;
        if let Some(io) = limits.io_max {
            let device = format!("{}:{}", io.major, io.minor);
            let present = found
                .io_max
                .as_deref()
                .is_some_and(|line| line.starts_with(&device));
            expect(
                "io.max",
                present,
                io_max_line(io),
                found.io_max.clone().unwrap_or_default(),
            )?;
        }
        Ok(found)
    }
}
