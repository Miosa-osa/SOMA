//! Readback verification of cgroup v2 leaf limits.

use super::{
    CgroupError, CgroupLeaf, CgroupReadback,
    files::{io_max_line, parse_max, readback},
};
use crate::spec::{CgroupLimits, CpuMax};

/// The kernel holds `memory.max` in whole pages and rounds what it is given down to one.
const PAGE: u64 = 4096;

impl CgroupLeaf {
    /// Reads every limit back from the kernel.
    ///
    /// # Errors
    ///
    /// Returns [`CgroupError::Read`] or [`CgroupError::Readback`] for an unparsable value.
    pub fn readback(&self) -> Result<CgroupReadback, CgroupError> {
        let cpu = self.read("cpu.max")?;
        let (quota, period) = cpu
            .split_once(' ')
            .ok_or_else(|| readback("cpu.max", "quota period", &cpu))?;
        let io_max = self.read("io.max").ok().filter(|value| !value.is_empty());
        let cpu_max_burst_us = self
            .read("cpu.max.burst")
            .ok()
            .and_then(|value| value.parse().ok());
        let cpu_weight = self
            .read("cpu.weight")
            .ok()
            .and_then(|value| value.parse().ok());
        Ok(CgroupReadback {
            memory_max: parse_max("memory.max", &self.read("memory.max")?)?,
            swap_max: parse_max("memory.swap.max", &self.read("memory.swap.max")?)?,
            oom_group: self.read("memory.oom.group")? == "1",
            cpu_max: CpuMax {
                quota_us: parse_max("cpu.max", quota)?,
                period_us: parse_max("cpu.max", period)?,
            },
            cpu_max_burst_us,
            cpu_weight,
            pids_max: u32::try_from(parse_max("pids.max", &self.read("pids.max")?)?)
                .map_err(|_| readback("pids.max", "u32", "overflow"))?,
            io_max,
        })
    }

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
        let memory = limits.memory_max_bytes - limits.memory_max_bytes % PAGE;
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
            let expected = io_max_line(io);
            let present = found
                .io_max
                .as_deref()
                .is_some_and(|held| held.lines().any(|line| line == expected));
            expect(
                "io.max",
                present,
                expected,
                found.io_max.clone().unwrap_or_default(),
            )?;
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests;
