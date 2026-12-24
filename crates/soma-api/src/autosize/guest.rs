//! Reading what a sandbox uses, from the process that holds its machine.
//!
//! The host reads that process: its CPU time and its resident memory, which is the guest memory
//! the machine has touched plus the monitor's own. That needs nothing from the guest or from the
//! machine's host, so it works while a long command holds both, and it counts as nobody's use of
//! the sandbox. A change of size still needs the machine's host, which begins with it only when
//! that command has ended.
//!
//! Resident memory says what was touched and not what is needed: it does not fall when the guest
//! frees memory, and page cache counts in it. [`super::decide`] allows for that.

use std::time::Instant;

/// A process, told from a later one that was given the same number by when it started.
pub(super) type Process = (u32, u64);

/// One reading of the process that holds a machine.
#[derive(Clone, Copy, Debug)]
pub(super) struct Reading {
    pub(super) process: Process,
    /// CPU time it has used, in clock ticks.
    busy: u64,
    at: Instant,
    pub(super) memory_used_mb: u64,
}

/// Clock ticks per second in `/proc/<pid>/stat`; every Linux target SOMA runs on uses 100.
const CLOCK_TICKS: f64 = 100.0;
/// What the monitor process holds besides guest memory, left out of what the guest uses.
const MONITOR_OVERHEAD_MB: u64 = 48;

impl Reading {
    /// Processors kept busy since `previous`, a reading of the same process.
    ///
    /// The time between the two is read off a clock that nothing sets, so a correction of the
    /// host's date is not taken for a sandbox at rest or at work.
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn cores_since(&self, previous: &Self) -> f64 {
        let busy = self.busy.saturating_sub(previous.busy) as f64 / CLOCK_TICKS;
        let elapsed = self.at.saturating_duration_since(previous.at);
        busy / elapsed.as_secs_f64().max(0.01)
    }
}

/// Reads the process `pid`, or nothing when this host cannot see it.
pub(super) fn measure(pid: u32) -> Option<Reading> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    parse(pid, &stat, &status, Instant::now())
}

fn parse(pid: u32, stat: &str, status: &str, at: Instant) -> Option<Reading> {
    // The command name may hold spaces; the fields after its closing parenthesis are fixed.
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let field = |index: usize| fields.get(index)?.parse::<u64>().ok();
    let rss_kb: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(Reading {
        process: (pid, field(19)?),
        busy: field(11)?.checked_add(field(12)?)?,
        at,
        memory_used_mb: (rss_kb / 1024).saturating_sub(MONITOR_OVERHEAD_MB),
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_reading_captures_the_machines_cpu_and_its_memory_above_monitor_overhead() {
        let stat = |user, system| {
            format!(
                "4242 (soma vmm) S 100 4242 4242 0 -1 4194304 10 0 0 0 {user} {system} 0 0 20 0 4 0 777\n"
            )
        };
        let status = "Name:\tsoma-vmm\nVmRSS:\t  524288 kB\n";
        let begun = Instant::now();
        let first = parse(4242, &stat(250, 50), status, begun).expect("first reading");
        let later = begun + Duration::from_secs(1);
        let second = parse(4242, &stat(400, 100), status, later).expect("second reading");

        assert_eq!(first.process, (4242, 777));
        assert_eq!(first.memory_used_mb, 512 - MONITOR_OVERHEAD_MB);
        let cores = second.cores_since(&first);
        assert!(
            (cores - 2.0).abs() < 1e-6,
            "200 ticks across 1s is 2.0 cores, got {cores}"
        );

        let supervisor = "Name:\tsoma-api\nVmRSS:\t    7168 kB\n";
        let supervisor = parse(4242, &stat(0, 0), supervisor, begun).expect("supervisor");
        assert_eq!(
            supervisor.memory_used_mb, 0,
            "a 7 MiB supervisor saturates below MONITOR_OVERHEAD_MB"
        );
    }
}
