//! The sizing decision: given what a sandbox uses and what it has, what it should have next.
//!
//! Pure, so every rule is a test. It grows at once when the guest is short and shrinks only after
//! the guest has stayed well under its size for a while, so a build that pauses between steps does
//! not lose the room it is about to need again.
//!
//! Memory use is what the host sees the guest has touched. While there is room left, a rise says
//! that the guest needs more. A guest that has touched all it has shows no rise, whatever it
//! needs, so then its work decides: one that is computing is given one step, and one at rest is
//! only holding what it once used. A step it does not touch leaves room, where the first rule
//! holds again, so a guest that merely holds page cache is not grown twice. One that goes on
//! filling its page cache looks like one that needs memory, and may grow to its maximum.

use serde::{Deserialize, Serialize};

/// The range one sandbox is kept within.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub min_cpu: u16,
    pub max_cpu: u16,
    pub min_memory_mb: u64,
    pub max_memory_mb: u64,
}

/// The device changes memory in blocks of this size, counted from what the machine booted with.
const BLOCK_MB: u64 = 2;

/// The size a machine has, and what it can have.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Size {
    pub(super) cpu_limit: u16,
    pub(super) booted_cpu: u16,
    pub(super) memory_mb: u64,
    pub(super) booted_mb: u64,
    pub(super) ceiling_mb: u64,
}

impl Size {
    /// The nearest total not above `mb` that the machine can have.
    fn fit(&self, mb: u64) -> u64 {
        let plugged = mb.min(self.ceiling_mb).saturating_sub(self.booted_mb);
        self.booted_mb + plugged / BLOCK_MB * BLOCK_MB
    }

    /// The part of `policy` the machine can have. A range is kept as its owner set it, and one
    /// that ends between two blocks or past what the machine has is served up to there.
    fn within(&self, policy: &Policy) -> Policy {
        let booted = self.booted_cpu.max(1);
        let max_memory_mb = self.fit(policy.max_memory_mb);
        Policy {
            min_cpu: policy.min_cpu.min(booted),
            max_cpu: policy.max_cpu.min(booted),
            min_memory_mb: self
                .fit(policy.min_memory_mb.saturating_add(BLOCK_MB - 1))
                .min(max_memory_mb),
            max_memory_mb,
        }
    }
}

/// One reading of a running sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Sample {
    /// Processors busy over the last interval, in whole-processor units.
    pub cpu_used: f64,
    /// Processors the sandbox may use now.
    pub cpu_limit: u16,
    /// Memory the guest is using: total less what it reports available.
    pub memory_used_mb: u64,
    /// Memory the guest has now.
    pub memory_total_mb: u64,
}

/// What the controller remembers between readings.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Calm {
    /// Readings in a row with the processors mostly idle.
    pub cpu: u32,
    /// Readings in a row with memory well under its size, or with the processors idle and memory
    /// no longer rising.
    pub memory: u32,
    /// Memory used at the first reading after the last memory change. A host reading counts every
    /// page the guest ever touched and does not fall when the guest frees memory, so growth needs
    /// use to have risen since then, not only a high share.
    pub baseline_mb: Option<u64>,
    /// The size the last shrink started from, kept until the next reading shows whether the guest
    /// gave anything back.
    pub shrink_from_mb: Option<u64>,
    /// Readings left before a shrink is asked again, after the guest gave nothing back on the last
    /// one (it held every block). A host reading does not fall when the guest frees memory, so the
    /// wait also ends on its own.
    pub refused: u32,
    /// The size the last growth started from, kept until the next reading shows whether the guest
    /// took any of it.
    pub grow_from_mb: Option<u64>,
    /// Readings left before a full guest is grown again, after it took nothing of the last growth.
    pub untaken: u32,
}

/// Readings in a row (at the controller's two-second interval: thirty seconds) before anything
/// shrinks.
pub const CALM_READINGS: u32 = 15;
/// Readings (two minutes) before a shrink or a growth the guest refused is asked again.
pub const REFUSED_READINGS: u32 = 60;
/// Memory is changed in whole blocks of this size.
pub const MEMORY_STEP_MB: u64 = 512;

/// Processors kept busy, whatever the sandbox may use, from which its guest counts as at work: a
/// single process that fills the memory of a sandbox with many processors keeps one busy.
const WORKING_CPU: f64 = 0.5;

/// What a machine of `size` is asked to change to, or `None` for a dimension that stays as it is.
pub(super) fn next(
    policy: &Policy,
    size: &Size,
    sample: &Sample,
    calm: &mut Calm,
) -> (Option<u16>, Option<u64>) {
    let policy = size.within(policy);
    (
        cpu(&policy, sample, calm).filter(|count| *count != sample.cpu_limit),
        memory(&policy, sample, calm)
            .map(|mb| size.fit(mb))
            .filter(|mb| *mb != sample.memory_total_mb),
    )
}

fn cpu(policy: &Policy, sample: &Sample, calm: &mut Calm) -> Option<u16> {
    let limit = f64::from(sample.cpu_limit.max(1));
    let floor = policy.min_cpu.max(1);
    let ceiling = policy.max_cpu.max(floor);
    // Out of range, as after the policy changed: bring it back first.
    if sample.cpu_limit < floor || sample.cpu_limit > ceiling {
        calm.cpu = 0;
        return Some(sample.cpu_limit.clamp(floor, ceiling));
    }
    if sample.cpu_used >= limit * 0.85 && sample.cpu_limit < ceiling {
        calm.cpu = 0;
        // Jump straight to observed burst demand when it already exceeds doubling, otherwise
        // double so a hard-capped sandbox reaches its real need in a few readings.
        let target = cores(sample.cpu_used).max(sample.cpu_limit.saturating_mul(2));
        return Some(target.clamp(floor, ceiling));
    }
    if sample.cpu_used < limit * 0.35 && sample.cpu_limit > floor {
        calm.cpu += 1;
        if calm.cpu >= CALM_READINGS {
            calm.cpu = 0;
            let wanted = cores(sample.cpu_used * 2.0).max(sample.cpu_limit / 2);
            return Some(wanted.clamp(floor, ceiling)).filter(|next| *next < sample.cpu_limit);
        }
        return None;
    }
    calm.cpu = 0;
    None
}

fn memory(policy: &Policy, sample: &Sample, calm: &mut Calm) -> Option<u64> {
    let floor = policy.min_memory_mb;
    let ceiling = policy.max_memory_mb.max(floor);
    let total = sample.memory_total_mb.max(1);
    let used = sample.memory_used_mb;
    let baseline = *calm.baseline_mb.get_or_insert(used);
    let rising = used >= baseline + MEMORY_STEP_MB / 2;
    calm.refused = calm.refused.saturating_sub(1);
    if calm.shrink_from_mb.take().is_some_and(|from| total >= from) {
        calm.refused = REFUSED_READINGS;
    }
    calm.untaken = calm.untaken.saturating_sub(1);
    if calm.grow_from_mb.take().is_some_and(|from| total <= from) {
        calm.untaken = REFUSED_READINGS;
    }
    if rising || used + MEMORY_STEP_MB / 2 < baseline {
        calm.refused = 0;
    }
    let wanted = round_up(used.saturating_mul(8) / 5).clamp(floor, ceiling);
    let limit = f64::from(sample.cpu_limit.max(1));
    let working = sample.cpu_used >= (limit * 0.35).min(WORKING_CPU);
    // The room left is less than a rise, so none can be seen.
    let full = used + MEMORY_STEP_MB / 2 > total;
    let quarter = (total / 4).max(MEMORY_STEP_MB);
    // Growing waits for nothing and starts early: memory can fill faster than one reading apart,
    // and a guest that runs out kills what it is building.
    let grown = if rising {
        Some(wanted.max(round_up(total + 1)))
    } else if full && working && calm.untaken == 0 {
        Some(round_up(total + quarter))
    } else {
        None
    };
    if let Some(grown) = grown
        && used * 100 >= total * 65
        && total < ceiling
    {
        calm.memory = 0;
        calm.baseline_mb = None;
        calm.grow_from_mb = Some(total);
        return Some(grown.min(ceiling));
    }
    let low = used * 100 < total * 45;
    let idle = !working && !rising;
    if (low || idle) && total > floor && calm.refused == 0 {
        calm.memory += 1;
        if calm.memory >= CALM_READINGS {
            calm.memory = 0;
            // A guest reading says what is used, so the size goes straight to it with room. A host
            // reading cannot tell freed memory from used, so the size steps down a quarter at a
            // time and the guest gives back only blocks nothing holds.
            let target = if low {
                wanted
            } else {
                (total.saturating_sub(quarter) / MEMORY_STEP_MB * MEMORY_STEP_MB).max(floor)
            };
            let next = Some(target).filter(|next| *next + MEMORY_STEP_MB <= total);
            if next.is_some() {
                calm.shrink_from_mb = Some(total);
                calm.baseline_mb = None;
            }
            return next;
        }
        return None;
    }
    calm.memory = 0;
    None
}

fn round_up(mb: u64) -> u64 {
    mb.div_ceil(MEMORY_STEP_MB) * MEMORY_STEP_MB
}

fn cores(used: f64) -> u16 {
    if used.is_finite() && used > 0.0 {
        // Bounded above by the cast: a sandbox has at most u16::MAX processors.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let whole = used.ceil().min(f64::from(u16::MAX)) as u16;
        whole.max(1)
    } else {
        1
    }
}

#[cfg(test)]
mod tests;
