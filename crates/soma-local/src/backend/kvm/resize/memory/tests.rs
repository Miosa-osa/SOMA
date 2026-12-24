//! The order and the answers of a memory resize, against a device that plugs in steps.

use super::*;

#[test]
fn a_total_between_boot_and_ceiling_is_a_grow_or_a_shrink_of_the_plugged_part() {
    assert_eq!(plan(512, 2048, 0, 1024), Plan::Grow { plugged_mb: 512 });
    assert_eq!(
        plan(512, 2048, 1024, 1024),
        Plan::Shrink { plugged_mb: 512 }
    );
    assert_eq!(plan(512, 2048, 512, 1024), Plan::Same);
    assert_eq!(plan(512, 2048, 0, 512), Plan::Same);
    assert_eq!(plan(512, 2048, 0, 511), Plan::Reject("below_booted"));
    assert_eq!(plan(512, 2048, 0, 2049), Plan::Reject("above_ceiling"));
    assert_eq!(plan(512, 512, 0, 1024), Plan::NoDevice);
}

/// A device whose guest plugs `step` bytes per read until it reaches what was asked.
struct Fake {
    region: u64,
    requested: u64,
    plugged: u64,
    step: u64,
    stuck_above: Option<u64>,
    refuse: Option<MemoryError>,
    max_writes: Vec<u64>,
    order: Vec<&'static str>,
    max_fails: bool,
}

impl Fake {
    fn new(region_mb: u64, plugged_mb: u64) -> Self {
        Self {
            region: region_mb * MIB,
            requested: plugged_mb * MIB,
            plugged: plugged_mb * MIB,
            step: 64 * MIB,
            stuck_above: None,
            refuse: None,
            max_writes: Vec::new(),
            order: Vec::new(),
            max_fails: false,
        }
    }

    fn level_now(&self) -> MemoryLevel {
        MemoryLevel {
            requested_bytes: self.requested,
            plugged_bytes: self.plugged,
            region_bytes: self.region,
        }
    }
}

#[test]
fn an_untouched_machine_reports_what_the_device_holds_not_what_it_booted_with() {
    // A launch that plugged memory leaves a machine that was never resized live holding more
    // than it booted with, and the answer must say so.
    let mut link = Fake::new(8192, 8192);
    let held = current(&mut link, 8192);
    assert_eq!(held.state, DimensionState::Unchanged);
    assert_eq!(
        (
            held.booted_mb,
            held.plugged_mb,
            held.total_mb,
            held.ceiling_mb
        ),
        (8192, 8192, 16384, 16384)
    );
    assert_eq!(held.requested_mb, None);
}

impl MemoryLink for Fake {
    fn set_requested(&mut self, bytes: u64) -> Result<MemoryLevel, LinkError> {
        if let Some(error) = self.refuse {
            return Err(LinkError::Device(error));
        }
        self.order.push("request");
        self.requested = bytes;
        Ok(self.level_now())
    }

    fn level(&mut self) -> Result<MemoryLevel, LinkError> {
        if let Some(error) = self.refuse {
            return Err(LinkError::Device(error));
        }
        let floor = self.stuck_above.unwrap_or(0);
        if self.plugged < self.requested {
            self.plugged = (self.plugged + self.step).min(self.requested);
        } else if self.plugged > self.requested {
            self.plugged = self
                .plugged
                .saturating_sub(self.step)
                .max(self.requested)
                .max(floor);
        }
        Ok(self.level_now())
    }

    fn set_memory_max(&mut self, bytes: u64) -> Result<(), ()> {
        self.order.push("limit");
        if self.max_fails {
            return Err(());
        }
        self.max_writes.push(bytes);
        Ok(())
    }
}

const FAST: Timing = Timing {
    interval: Duration::from_millis(50),
    grow: Duration::from_millis(500),
    shrink: Duration::from_millis(1500),
};

fn run(fake: &mut Fake, booted: u64, wanted: u64) -> MemoryResize {
    resize(fake, booted, wanted, &FAST, &mut |_| {})
}

#[test]
fn a_grow_raises_the_limit_first_then_asks_then_reports_the_plugged_amount() {
    let mut fake = Fake::new(1024, 0);
    let answer = run(&mut fake, 512, 768);
    assert_eq!(answer.state, DimensionState::AppliedLive);
    assert_eq!((answer.plugged_mb, answer.total_mb), (256, 768));
    assert_eq!(
        fake.order,
        vec!["limit", "request"],
        "the limit goes up before the plug"
    );
    assert_eq!(fake.max_writes, vec![768 * MIB + HOST_OVERHEAD_BYTES]);
}

#[test]
fn a_guest_that_plugs_less_than_asked_is_reported_as_what_it_plugged() {
    let mut fake = Fake::new(1024, 0);
    fake.step = 0;
    let answer = run(&mut fake, 512, 768);
    assert_eq!(answer.state, DimensionState::Partial);
    assert_eq!(answer.plugged_mb, 0, "never the requested number");
    assert_eq!(answer.reason.as_deref(), Some("guest_did_not_plug"));
}

#[test]
fn a_shrink_lowers_the_limit_only_after_the_guest_gave_the_memory_back() {
    let mut fake = Fake::new(1024, 512);
    let answer = run(&mut fake, 512, 768);
    assert_eq!(answer.state, DimensionState::AppliedLive);
    assert_eq!(answer.plugged_mb, 256);
    assert_eq!(
        fake.order,
        vec!["request", "limit"],
        "the limit comes down after"
    );
    assert_eq!(
        fake.max_writes,
        vec![(512 + 256) * MIB + HOST_OVERHEAD_BYTES]
    );
}

#[test]
fn a_guest_that_cannot_give_memory_back_keeps_its_limit_above_what_it_holds() {
    let mut fake = Fake::new(1024, 512);
    fake.stuck_above = Some(384 * MIB);
    let answer = run(&mut fake, 512, 640);
    assert_eq!(answer.state, DimensionState::Partial);
    assert_eq!(answer.plugged_mb, 384);
    assert_eq!(answer.reason.as_deref(), Some("guest_could_not_offline"));
    assert_eq!(
        fake.max_writes,
        vec![(512 + 384) * MIB + HOST_OVERHEAD_BYTES],
        "the limit follows what is really plugged, not what was asked"
    );
}

#[test]
fn the_same_total_again_changes_nothing_and_touches_nothing() {
    let mut fake = Fake::new(1024, 256);
    let answer = run(&mut fake, 512, 768);
    assert_eq!(answer.state, DimensionState::Unchanged);
    assert!(fake.order.is_empty());
}

#[test]
fn totals_outside_the_machine_are_refused_before_anything_is_written() {
    let mut fake = Fake::new(1024, 0);
    let below = run(&mut fake, 512, 256);
    assert_eq!(below.state, DimensionState::Unsupported);
    assert_eq!(below.reason.as_deref(), Some("below_booted"));
    let above = run(&mut fake, 512, 4096);
    assert_eq!(above.reason.as_deref(), Some("above_ceiling"));
    assert_eq!(above.ceiling_mb, 1536);
    assert!(fake.order.is_empty());
}

#[test]
fn a_machine_without_the_device_says_so_and_keeps_the_answer() {
    let mut fake = Fake::new(1024, 0);
    fake.refuse = Some(MemoryError::NoDevice);
    let answer = run(&mut fake, 512, 768);
    assert_eq!(answer.state, DimensionState::Unsupported);
    assert_eq!(
        answer.reason.as_deref(),
        Some("generation_without_virtio_mem")
    );
}

#[test]
fn a_checkpoint_in_flight_fails_the_resize_with_that_reason() {
    let mut fake = Fake::new(1024, 0);
    // The level read works; the request is what is refused.
    let mut link = RequestFails(&mut fake, BUSY);
    let answer = resize(&mut link, 512, 768, &FAST, &mut |_| {});
    assert_eq!(answer.state, DimensionState::Failed);
    assert_eq!(answer.reason.as_deref(), Some("checkpoint_in_flight"));
}

#[test]
fn a_refused_plug_puts_the_limit_back_to_what_covered_the_machine_before() {
    // 256 MiB is plugged and a grow to 1024 MiB in total is refused by the device.
    let mut fake = Fake::new(1024, 256);
    let mut link = RequestFails(&mut fake, BUSY);
    let answer = resize(&mut link, 512, 1024, &FAST, &mut |_| {});
    assert_eq!(answer.state, DimensionState::Failed);
    assert_eq!(answer.reason.as_deref(), Some("checkpoint_in_flight"));
    assert_eq!((answer.plugged_mb, answer.total_mb), (256, 768));
    assert_eq!(
        fake.max_writes,
        vec![
            1024 * MIB + HOST_OVERHEAD_BYTES,
            (512 + 256) * MIB + HOST_OVERHEAD_BYTES
        ],
        "raised for the plug, then back to boot plus what is plugged"
    );
}

#[test]
fn a_refused_plug_keeps_the_limit_above_an_earlier_grow_the_guest_has_not_finished() {
    // The device was asked for 512 MiB and the guest has plugged 128 MiB of it so far.
    let mut fake = Fake::new(1024, 128);
    fake.requested = 512 * MIB;
    fake.step = 0;
    let mut link = RequestFails(&mut fake, BUSY);
    let answer = resize(&mut link, 512, 1536, &FAST, &mut |_| {});
    assert_eq!(answer.state, DimensionState::Failed);
    assert_eq!(
        fake.max_writes.last(),
        Some(&((512 + 512) * MIB + HOST_OVERHEAD_BYTES)),
        "the guest may still plug what it was asked for before"
    );
}

#[test]
fn a_request_whose_answer_was_lost_leaves_the_limit_raised() {
    // No usable answer came back, so the device may hold the new size and the guest may be
    // plugging toward it: the limit must not come back down under those pages.
    let mut fake = Fake::new(1024, 256);
    let mut link = RequestFails(&mut fake, LinkError::Session);
    let answer = resize(&mut link, 512, 1024, &FAST, &mut |_| {});
    assert_eq!(answer.state, DimensionState::Failed);
    assert_eq!(answer.reason.as_deref(), Some("session_ended"));
    assert_eq!(
        fake.max_writes,
        vec![1024 * MIB + HOST_OVERHEAD_BYTES],
        "only the raise"
    );
}

/// A link whose level reads work and whose request fails with the given error.
struct RequestFails<'a>(&'a mut Fake, LinkError);

const BUSY: LinkError = LinkError::Device(MemoryError::Busy);

impl MemoryLink for RequestFails<'_> {
    fn set_requested(&mut self, _bytes: u64) -> Result<MemoryLevel, LinkError> {
        Err(self.1)
    }
    fn level(&mut self) -> Result<MemoryLevel, LinkError> {
        self.0.level()
    }
    fn set_memory_max(&mut self, bytes: u64) -> Result<(), ()> {
        self.0.set_memory_max(bytes)
    }
}

#[test]
fn a_limit_that_cannot_be_raised_stops_the_grow_before_any_memory_is_asked_for() {
    let mut fake = Fake::new(1024, 0);
    fake.max_fails = true;
    let answer = run(&mut fake, 512, 768);
    assert_eq!(answer.state, DimensionState::Failed);
    assert_eq!(answer.reason.as_deref(), Some("cgroup_write_failed"));
    assert!(!fake.order.contains(&"request"));
}
