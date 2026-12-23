use super::{record::tests::record, *};

#[test]
fn assignment_is_recorded_once_replayed_exactly_and_conflicts_otherwise() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let first = record(4, 33);
    assert_eq!(
        ledger.record_assignment(&first).expect("recorded"),
        RecordOutcome::Recorded
    );
    assert_eq!(
        ledger.record_assignment(&first).expect("replayed"),
        RecordOutcome::Replayed
    );
    assert_eq!(
        ledger
            .record_assignment(&record(4, 34))
            .expect_err("changed"),
        Error::ReplayMismatch
    );
    assert_eq!(
        ledger
            .record_assignment(&record(5, 33))
            .expect_err("other op"),
        Error::LedgerConflict
    );
    let entry = ledger
        .lookup(first.bundle, first.generation)
        .expect("present");
    assert_eq!(entry.record, first);
    assert!(!entry.released);
    assert_eq!(
        ledger.record_release(first.bundle, first.generation),
        Ok(ReleaseOutcome::Recorded)
    );
    assert_eq!(
        ledger.record_release(first.bundle, first.generation),
        Ok(ReleaseOutcome::AlreadyPresent),
        "only one release of an assignment may be the one that recycles"
    );
    assert!(ledger.entries().expect("list")[0].released);
    assert_eq!(
        ledger.record_release(first.bundle, CleanupGeneration::new(9).expect("g")),
        Err(Error::NotAssigned)
    );
    assert_eq!(fs::read_dir(dir.path()).expect("dir").count(), 2);
}

#[test]
fn corrupt_records_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let first = record(4, 33);
    ledger.record_assignment(&first).expect("recorded");
    let path = ledger.path(first.bundle, first.generation, "assigned");
    fs::write(&path, b"SOMANETLjunk").expect("overwrite");
    assert_eq!(
        ledger.lookup(first.bundle, first.generation),
        Err(Error::LedgerCorrupt)
    );
    assert_eq!(ledger.entries(), Err(Error::LedgerCorrupt));
    assert_eq!(
        ledger.record_assignment(&first).expect_err("cannot verify"),
        Error::LedgerCorrupt
    );
}

#[test]
fn a_released_pair_is_pruned_after_its_retention_unless_the_kernel_still_names_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let released = record(4, 33);
    let mut live = record(5, 34);
    live.bundle = BundleId::new([9; 16]).expect("id");
    ledger.record_assignment(&released).expect("recorded");
    ledger.record_assignment(&live).expect("recorded");
    ledger
        .record_ports(released.bundle, released.generation, &[8080, 41000])
        .expect("ports");
    ledger
        .record_release(released.bundle, released.generation)
        .expect("released");
    assert_eq!(
        ledger.ports(released.bundle, released.generation),
        Ok(Some(vec![8080, 41000]))
    );
    assert_eq!(ledger.unreleased().expect("live"), [live.clone()]);

    let hour = std::time::Duration::from_secs(3600);
    assert_eq!(ledger.prune_released(hour, &|_| false), Ok(0));
    assert!(
        ledger
            .lookup(released.bundle, released.generation)
            .expect("a fresh release still answers a replay")
            .released
    );
    let short = released.bundle.short_hex();
    let named = |name: &str| name == short;
    assert_eq!(
        ledger.prune_released(std::time::Duration::ZERO, &named),
        Ok(0),
        "a record whose kernel objects remain is evidence and stays"
    );
    assert_eq!(
        ledger.prune_released(std::time::Duration::ZERO, &|_| false),
        Ok(1)
    );
    assert_eq!(
        ledger.lookup(released.bundle, released.generation),
        Err(Error::NotAssigned)
    );
    assert!(!ledger.names_short(&short).expect("listing"));
    let entries = ledger.entries().expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].record, live);
    assert_eq!(fs::read_dir(dir.path()).expect("dir").count(), 1);
}

#[test]
fn a_pair_caught_half_pruned_is_never_seen_as_unreleased() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let released = record(4, 33);
    ledger.record_assignment(&released).expect("recorded");
    ledger
        .record_release(released.bundle, released.generation)
        .expect("released");
    // Pruning removes the assignment first and the marker last; this is the state between.
    fs::remove_file(ledger.path(released.bundle, released.generation, "assigned"))
        .expect("assignment removed");
    assert_eq!(
        ledger.lookup(released.bundle, released.generation),
        Err(Error::NotAssigned)
    );
    assert_eq!(ledger.entries(), Ok(Vec::new()));
    assert_eq!(ledger.unreleased(), Ok(Vec::new()));
    assert_eq!(
        ledger.record_release(released.bundle, released.generation),
        Err(Error::NotAssigned)
    );
}
