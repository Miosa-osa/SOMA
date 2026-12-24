//! A resize of a machine whose guest has not finished an earlier one.

use super::*;

/// The total was compared with what is plugged alone, so the answer said "unchanged" and the
/// guest then went on to the size the earlier resize had asked for.
#[test]
fn the_total_a_machine_passes_through_is_asked_for_and_not_reported_as_unchanged() {
    for asked_before in [0, 512] {
        let mut fake = Fake::new(1024, 256);
        fake.requested = asked_before * MIB;
        // The guest stands still, so the resize finds it at the total that is wanted.
        fake.step = 0;
        let answer = run(&mut fake, 512, 768);
        assert_eq!(answer.state, DimensionState::AppliedLive);
        assert_eq!(fake.requested, 256 * MIB, "asked for {asked_before} before");
        fake.step = 64 * MIB;
        assert_eq!(fake.level().expect("level").plugged_bytes, 256 * MIB);
    }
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
