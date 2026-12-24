//! The two directions of a memory resize, and the jail limit that follows each.
//!
//! A grow raises the limit before it asks for memory and puts it back when the device refuses;
//! a request whose answer was lost leaves it raised, since the device may have taken the size.
//! A shrink lowers the limit only after the guest gave memory back, and only to what it holds.

use std::time::Duration;

use soma_vmm::sandbox::MemoryLevel;

use super::{HOST_OVERHEAD_BYTES, LinkError, MIB, MemoryLink, Timing, answer, failed};
use crate::{DimensionState, MemoryResize};

/// Polls the device until `done` holds or the allowance runs out, and returns the last level.
fn settle(
    link: &mut impl MemoryLink,
    allowance: Duration,
    timing: &Timing,
    sleep: &mut dyn FnMut(Duration),
    done: impl Fn(&MemoryLevel) -> bool,
) -> Result<MemoryLevel, LinkError> {
    let mut level = link.level()?;
    let polls = allowance.as_millis() / timing.interval.as_millis().max(1);
    for _ in 0..polls {
        if done(&level) {
            break;
        }
        sleep(timing.interval);
        level = link.level()?;
    }
    Ok(level)
}

pub(super) fn grow(
    link: &mut impl MemoryLink,
    sizes: (u64, u64, u64, u64),
    wait: (&Timing, &mut dyn FnMut(Duration)),
    before: (u64, u64),
) -> MemoryResize {
    let (booted_mb, ceiling_mb, wanted_mb, target_mb) = sizes;
    let (timing, sleep) = wait;
    let (before_mb, covered_mb) = before;
    let say = |state, plugged: u64, reason: Option<&str>| {
        answer(
            state,
            booted_mb,
            ceiling_mb,
            plugged,
            Some(wanted_mb),
            reason,
        )
    };
    // The limit goes up first: plugged pages must never meet the old one. Until the device takes
    // this request the guest may still be plugging toward an earlier, larger one, so the limit
    // never starts below what covers that.
    let covering_mb = wanted_mb.max(booted_mb + covered_mb);
    let limit = |total_mb: u64| total_mb * MIB + HOST_OVERHEAD_BYTES;
    if link.set_memory_max(limit(covering_mb)).is_err() {
        return say(
            DimensionState::Failed,
            before_mb,
            Some("cgroup_write_failed"),
        );
    }
    if let Err(error) = link.set_requested(target_mb * MIB) {
        // A device that answered with a refusal took nothing, so nothing new will be plugged and
        // the limit goes back to what covered the machine before: a jail is not left with room it
        // was refused. A limit that cannot be written back stays above what the guest holds, which
        // harms nothing, so the answer keeps the device's own reason.
        // A lost or unusable answer proves nothing: the device may hold the new size and the guest
        // may be plugging toward it, so the raised limit stays rather than meet those pages.
        if matches!(error, LinkError::Device(_)) {
            let _still_raised = link.set_memory_max(limit(booted_mb + covered_mb));
        }
        return failed(booted_mb, ceiling_mb, before_mb, Some(wanted_mb), error);
    }
    let goal = target_mb * MIB;
    let settled = settle(link, timing.grow, timing, sleep, |level| {
        level.plugged_bytes >= goal
    });
    // The device plugs nothing past what it was last asked for, so the room an earlier request
    // needed comes back down to this one, or to what the guest had already plugged.
    let lowered = match &settled {
        Ok(level) if covering_mb > wanted_mb => link
            .set_memory_max(limit(wanted_mb.max(booted_mb + level.plugged_bytes / MIB)))
            .is_ok(),
        _ => true,
    };
    match settled {
        Ok(level) if level.plugged_bytes >= goal => say(
            DimensionState::AppliedLive,
            level.plugged_bytes / MIB,
            (!lowered).then_some("memory_limit_not_lowered"),
        ),
        Ok(level) => say(
            DimensionState::Partial,
            level.plugged_bytes / MIB,
            Some("guest_did_not_plug"),
        ),
        Err(error) => failed(booted_mb, ceiling_mb, before_mb, Some(wanted_mb), error),
    }
}

pub(super) fn shrink(
    link: &mut impl MemoryLink,
    sizes: (u64, u64, u64, u64),
    wait: (&Timing, &mut dyn FnMut(Duration)),
    before_mb: u64,
) -> MemoryResize {
    let (booted_mb, ceiling_mb, wanted_mb, target_mb) = sizes;
    let (timing, sleep) = wait;
    let say = |state, plugged: u64, reason: Option<&str>| {
        answer(
            state,
            booted_mb,
            ceiling_mb,
            plugged,
            Some(wanted_mb),
            reason,
        )
    };
    if let Err(error) = link.set_requested(target_mb * MIB) {
        return failed(booted_mb, ceiling_mb, before_mb, Some(wanted_mb), error);
    }
    let goal = target_mb * MIB;
    let level = match settle(link, timing.shrink, timing, sleep, |level| {
        level.plugged_bytes <= goal
    }) {
        Ok(level) => level,
        Err(error) => return failed(booted_mb, ceiling_mb, before_mb, Some(wanted_mb), error),
    };
    // The limit comes down only to what the guest really holds, and only now.
    let held_mb = level.plugged_bytes / MIB;
    let lowered = link
        .set_memory_max((booted_mb + held_mb) * MIB + HOST_OVERHEAD_BYTES)
        .is_ok();
    match (level.plugged_bytes <= goal, lowered) {
        (true, true) => say(DimensionState::AppliedLive, held_mb, None),
        (true, false) => say(
            DimensionState::AppliedLive,
            held_mb,
            Some("memory_limit_not_lowered"),
        ),
        (false, _) => say(
            DimensionState::Partial,
            held_mb,
            Some("guest_could_not_offline"),
        ),
    }
}
