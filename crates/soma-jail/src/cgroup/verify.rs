//! Readback verification of cgroup v2 leaf limits.

use std::str::FromStr;

use super::{
    CgroupError, CgroupLeaf, CgroupReadback,
    files::{io_max_line, parse_max, readback},
};
use crate::spec::{CgroupLimits, CpuMax};

/// The kernel holds `memory.max` in whole pages and rounds what it is given down to one.
const PAGE: u64 = 4096;

impl CgroupReadback {
    /// The optional limits of `limits` that the kernel has no file for, so that nothing holds them.
    pub(super) fn skipped(&self, limits: &CgroupLimits) -> Vec<&'static str> {
        let burst = limits.cpu_max_burst_us.is_some() && self.cpu_max_burst_us.is_none();
        let weight = limits.cpu_weight.is_some() && self.cpu_weight.is_none();
        let cpuset = limits.cpuset_cpus.is_some() && self.cpuset_cpus.is_none();
        [
            (burst, "cpu.max.burst"),
            (weight, "cpu.weight"),
            (cpuset, "cpuset.cpus"),
        ]
        .into_iter()
        .filter_map(|(skipped, file)| skipped.then_some(file))
        .collect()
    }
}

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
        let cpu_max_burst_us = self.read_optional("cpu.max.burst")?;
        let cpu_weight = self.read_optional("cpu.weight")?;
        let cpuset_cpus = self.read_optional_string("cpuset.cpus")?;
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
            cpuset_cpus,
            pids_max: u32::try_from(parse_max("pids.max", &self.read("pids.max")?)?)
                .map_err(|_| readback("pids.max", "u32", "overflow"))?,
            io_max,
        })
    }

    /// Reads an optional limit, or nothing on a kernel without its file.
    fn read_optional<T: FromStr>(&self, file: &'static str) -> Result<Option<T>, CgroupError> {
        match self.read(file) {
            Ok(value) => value
                .parse()
                .map(Some)
                .map_err(|_| readback(file, "integer", &value)),
            Err(CgroupError::Read { errno, .. }) if errno == libc::ENOENT => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Reads an optional string limit, or nothing when the controller file is absent (`ENOENT`).
    fn read_optional_string(&self, file: &'static str) -> Result<Option<String>, CgroupError> {
        match self.read(file) {
            Ok(value) => Ok(Some(value)),
            Err(CgroupError::Read { errno, .. }) if errno == libc::ENOENT => Ok(None),
            Err(error) => Err(error),
        }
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
        if let (Some(requested), Some(actual)) =
            (limits.cpuset_cpus.as_deref(), found.cpuset_cpus.as_deref())
        {
            expect(
                "cpuset.cpus",
                actual == requested,
                requested.to_owned(),
                actual.to_owned(),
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
