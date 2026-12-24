//! The memory leg of a live resize: the order things happen in, and what is reported.
//!
//! Memory is added by asking the device to plug blocks and waiting for the guest to do it, and
//! given back by asking it to unplug and waiting again. The guest may plug less than asked, or
//! refuse to give memory back, so the answer is the plugged amount the device reports after the
//! wait, never the amount requested. A jailed machine also has a `memory.max` that must sit above
//! the new total before a plug and may only come down after the memory is really gone.

use std::time::Duration;

use soma_vmm::sandbox::{MemoryError, MemoryLevel, Session, SessionError};

use crate::{DimensionState, MemoryResize};

const MIB: u64 = 1024 * 1024;

/// How often the device is read, and how long each direction may take.
pub(super) struct Timing {
    pub(super) interval: Duration,
    pub(super) grow: Duration,
    pub(super) shrink: Duration,
}

/// The timings a real resize waits with.
pub(super) const REAL: Timing = Timing {
    interval: Duration::from_millis(50),
    grow: Duration::from_secs(10),
    shrink: Duration::from_secs(30),
};

/// Memory the machine host needs beyond the guest's own RAM, for a jailed machine's `memory.max`.
pub(super) const HOST_OVERHEAD_BYTES: u64 = 512 * MIB;

/// Why the memory device could not be reached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LinkError {
    Device(MemoryError),
    Session,
}

impl From<SessionError> for LinkError {
    fn from(_: SessionError) -> Self {
        Self::Session
    }
}

/// What a resize needs from a machine: its memory device and, if it has one, its cgroup limit.
pub(super) trait MemoryLink {
    fn set_requested(&mut self, bytes: u64) -> Result<MemoryLevel, LinkError>;
    fn level(&mut self) -> Result<MemoryLevel, LinkError>;
    /// Sets the machine's `memory.max`. A machine with no such leaf accepts and does nothing.
    fn set_memory_max(&mut self, bytes: u64) -> Result<(), ()>;
}

/// A machine this process holds on its own sandbox thread.
pub(super) struct ResidentLink<'a>(&'a mut Session);

impl<'a> ResidentLink<'a> {
    pub(super) fn new(session: &'a mut Session) -> Self {
        Self(session)
    }
}

impl MemoryLink for ResidentLink<'_> {
    fn set_requested(&mut self, bytes: u64) -> Result<MemoryLevel, LinkError> {
        self.0
            .set_requested_memory(bytes)?
            .map_err(LinkError::Device)
    }

    fn level(&mut self) -> Result<MemoryLevel, LinkError> {
        self.0.memory()?.map_err(LinkError::Device)
    }

    // An unjailed host has no memory leaf; its machine is bounded by the host's own cgroup.
    fn set_memory_max(&mut self, _bytes: u64) -> Result<(), ()> {
        Ok(())
    }
}

/// What a requested total means for a machine.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum Plan {
    NoDevice,
    Reject(&'static str),
    Same,
    Grow { plugged_mb: u64 },
    Shrink { plugged_mb: u64 },
}

/// Decides, before anything is written, what `wanted_mb` total means.
///
/// Only a machine that holds the target and was asked for nothing else stays as it is. One the
/// guest is still moving away from the target is asked for it again, or it would move on past an
/// answer that said it was unchanged.
pub(super) fn plan(
    booted_mb: u64,
    ceiling_mb: u64,
    (plugged_mb, requested_mb): (u64, u64),
    wanted_mb: u64,
) -> Plan {
    if ceiling_mb <= booted_mb {
        return Plan::NoDevice;
    }
    if wanted_mb < booted_mb {
        return Plan::Reject("below_booted");
    }
    if wanted_mb > ceiling_mb {
        return Plan::Reject("above_ceiling");
    }
    let target = wanted_mb - booted_mb;
    match target.cmp(&plugged_mb).then(target.cmp(&requested_mb)) {
        std::cmp::Ordering::Equal => Plan::Same,
        std::cmp::Ordering::Greater => Plan::Grow { plugged_mb: target },
        std::cmp::Ordering::Less => Plan::Shrink { plugged_mb: target },
    }
}

pub(super) fn answer(
    state: DimensionState,
    booted_mb: u64,
    ceiling_mb: u64,
    plugged_mb: u64,
    requested_mb: Option<u64>,
    reason: Option<&str>,
) -> MemoryResize {
    MemoryResize {
        state,
        requested_mb,
        plugged_mb,
        total_mb: booted_mb + plugged_mb,
        booted_mb,
        ceiling_mb,
        reason: reason.map(ToOwned::to_owned),
    }
}

/// Nothing was asked: the machine as it is.
pub(super) fn report_unchanged(booted_mb: u64, ceiling_mb: u64, plugged_mb: u64) -> MemoryResize {
    answer(
        DimensionState::Unchanged,
        booted_mb,
        ceiling_mb,
        plugged_mb,
        None,
        None,
    )
}

/// Nothing was asked: the memory the device holds now.
///
/// A launch may have plugged memory beyond the Generation's boot size, so a machine that was never
/// resized live can still hold more than it booted with. The answer is the device's level, never
/// the boot size assumed.
pub(super) fn current(link: &mut impl MemoryLink, booted_mb: u64) -> MemoryResize {
    match link.level() {
        Ok(level) => answer(
            DimensionState::Unchanged,
            booted_mb,
            booted_mb + level.region_bytes / MIB,
            level.plugged_bytes / MIB,
            None,
            None,
        ),
        Err(LinkError::Device(MemoryError::NoDevice)) => report_unchanged(booted_mb, booted_mb, 0),
        Err(error) => failed(booted_mb, booted_mb, 0, None, error),
    }
}

/// The machine cannot do it live, for a reason that does not depend on the request.
pub(super) fn unsupported(booted_mb: u64, requested_mb: Option<u64>, reason: &str) -> MemoryResize {
    answer(
        DimensionState::Unsupported,
        booted_mb,
        booted_mb,
        0,
        requested_mb,
        Some(reason),
    )
}

/// Resizes the machine's memory to `wanted_mb` in total and says what the device then holds.
pub(super) fn resize(
    link: &mut impl MemoryLink,
    booted_mb: u64,
    wanted_mb: u64,
    timing: &Timing,
    sleep: &mut dyn FnMut(Duration),
) -> MemoryResize {
    let wanted = Some(wanted_mb);
    let start = match link.level() {
        Ok(level) => level,
        Err(LinkError::Device(MemoryError::NoDevice)) => {
            return unsupported(booted_mb, wanted, "generation_without_virtio_mem");
        }
        Err(error) => return failed(booted_mb, booted_mb, 0, wanted, error),
    };
    let ceiling_mb = booted_mb + start.region_bytes / MIB;
    let plugged_mb = start.plugged_bytes / MIB;
    let say = |state, plugged: u64, reason: Option<&str>| {
        answer(state, booted_mb, ceiling_mb, plugged, wanted, reason)
    };
    let requested_mb = start.requested_bytes / MIB;
    match plan(booted_mb, ceiling_mb, (plugged_mb, requested_mb), wanted_mb) {
        Plan::NoDevice => say(
            DimensionState::Unsupported,
            0,
            Some("generation_without_virtio_mem"),
        ),
        Plan::Reject(reason) => say(DimensionState::Unsupported, plugged_mb, Some(reason)),
        Plan::Same => say(DimensionState::Unchanged, plugged_mb, None),
        // The limit a refused plug goes back to covers what the device was last asked for, which
        // an earlier grow the guest has not finished may still be plugging.
        Plan::Grow { plugged_mb: target } => grow(
            link,
            (booted_mb, ceiling_mb, wanted_mb, target),
            (timing, sleep),
            (plugged_mb, plugged_mb.max(requested_mb)),
        ),
        Plan::Shrink { plugged_mb: target } => shrink(
            link,
            (booted_mb, ceiling_mb, wanted_mb, target),
            (timing, sleep),
            plugged_mb,
        ),
    }
}

pub(super) fn failed(
    booted_mb: u64,
    ceiling_mb: u64,
    plugged_mb: u64,
    requested_mb: Option<u64>,
    error: LinkError,
) -> MemoryResize {
    let reason = match error {
        LinkError::Device(MemoryError::Busy) => "checkpoint_in_flight",
        LinkError::Device(MemoryError::BadSize) => "bad_size",
        LinkError::Device(MemoryError::NoDevice) => "generation_without_virtio_mem",
        LinkError::Session => "session_ended",
    };
    answer(
        DimensionState::Failed,
        booted_mb,
        ceiling_mb,
        plugged_mb,
        requested_mb,
        Some(reason),
    )
}

#[path = "memory/moves.rs"]
mod moves;
use moves::{grow, shrink};

#[cfg(test)]
#[path = "memory/tests.rs"]
mod tests;
