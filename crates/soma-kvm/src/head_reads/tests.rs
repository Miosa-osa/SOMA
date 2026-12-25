//! Which ranges a recorder keeps, joins and refuses.

use super::*;

#[test]
fn a_walk_forward_through_one_region_is_a_single_span() {
    let mut reads = HeadReads::default();
    for page in 0..8 {
        reads.record(4096 * page, 4096);
    }
    assert_eq!(
        reads.spans(),
        &[HeadSpan {
            offset: 0,
            len: 4096 * 8
        }]
    );
    assert_eq!(reads.total_bytes(), 4096 * 8);
}

#[test]
fn separate_regions_stay_separate() {
    let mut reads = HeadReads::default();
    reads.record(0x8000_0000, 4096);
    reads.record(0x8000_f000, 4096);
    assert_eq!(reads.spans().len(), 2);
    assert_eq!(reads.spans()[0].offset, 0x8000_0000);
    assert_eq!(reads.spans()[1].offset, 0x8000_f000);
}

#[test]
fn a_read_below_the_last_range_is_kept_and_absorbing_the_set_again_changes_nothing() {
    let mut reads = HeadReads::default();
    reads.record(0x8000_0000, 4096);
    reads.record(0x1000, 4096);
    let spans = [
        HeadSpan {
            offset: 0x8000_0000,
            len: 4096,
        },
        HeadSpan {
            offset: 0x1000,
            len: 4096,
        },
    ];
    assert_eq!(reads.spans(), &spans);
    assert_eq!(reads.total_bytes(), 8192);

    // Each launch of a Generation absorbs what it read, in whatever order it read it.
    reads.absorb(&spans);
    reads.absorb(&[spans[1], spans[0]]);
    assert_eq!(reads.spans(), &spans);
    assert_eq!(reads.total_bytes(), 8192);
}

#[test]
fn a_reread_of_the_same_page_does_not_grow_the_set() {
    let mut reads = HeadReads::default();
    reads.record(0, 4096);
    reads.record(0, 4096);
    assert_eq!(reads.total_bytes(), 4096);
}

#[test]
fn the_byte_bound_drops_a_range_rather_than_shortening_it() {
    let mut reads = HeadReads::default();
    reads.record(0, MAX_WARM_BYTES);
    let before = reads.clone();
    reads.record(MAX_WARM_BYTES * 4, 4096);
    assert_eq!(reads, before, "an over-bound read is refused whole");
    assert_eq!(reads.total_bytes(), MAX_WARM_BYTES);
}

#[test]
fn the_span_bound_stops_the_set_growing() {
    let mut reads = HeadReads::default();
    for span in 0..MAX_WARM_SPANS {
        reads.record(span as u64 * 1_000_000, 512);
    }
    assert_eq!(reads.spans().len(), MAX_WARM_SPANS);
    let before = reads.clone();
    reads.record(1 << 40, 512);
    assert_eq!(reads, before);
}

#[test]
fn sealing_closes_the_window_and_keeps_what_it_held() {
    let mut reads = HeadReads::default();
    reads.record(0, 4096);
    let taken = reads.seal();
    assert_eq!(taken.len(), 1);
    assert!(reads.is_sealed());
    reads.record(8192, 4096);
    assert_eq!(
        reads.spans().len(),
        0,
        "a read after Ready is a request, not a cost of the launch"
    );
}

#[test]
fn a_shared_recorder_is_reachable_from_both_ends() {
    let handle = recording();
    record(&handle, 0, 4096);
    assert_eq!(
        seal(&handle),
        vec![HeadSpan {
            offset: 0,
            len: 4096
        }]
    );
    record(&handle, 8192, 4096);
    assert!(
        seal(&handle).is_empty(),
        "the second seal sees a closed set"
    );
}

#[test]
fn a_zero_length_read_records_nothing() {
    let mut reads = HeadReads::default();
    reads.record(0, 0);
    assert!(reads.spans().is_empty());
}

#[test]
fn an_offset_that_would_wrap_records_nothing() {
    let mut reads = HeadReads::default();
    reads.record(u64::MAX, 4096);
    assert!(reads.spans().is_empty());
}
