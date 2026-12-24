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

/// Only the intent has a digest, so a record whose header was damaged was read as another bundle's.
#[test]
fn a_record_that_names_another_bundle_than_its_file_is_damaged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let first = record(4, 33);
    let path = ledger.path(first.bundle, first.generation, "assigned");
    let mut other_bundle = first.clone();
    other_bundle.bundle = BundleId::new([9; 16]).expect("id");
    let mut other_generation = first.clone();
    other_generation.generation = CleanupGeneration::new(2).expect("generation");
    let mut other_transit = first.clone();
    other_transit.transit_index += 1;
    for damaged in [other_bundle, other_generation, other_transit] {
        fs::write(&path, damaged.encode()).expect("overwrite");
        assert_eq!(ledger.unreleased(), Err(Error::LedgerCorrupt));
    }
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
    assert!(ledger.names_short(&short).expect("the names are read here"));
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

/// Kernel objects are named by the short form alone, and the answer is asked for every bundle
/// built, so it must not cost a listing of every record the host still holds.
#[test]
fn a_short_name_is_answered_from_the_names_the_ledger_wrote_after_one_listing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("ledger");
    let ledger = Ledger::open(&root).expect("ledger");
    let before = record(4, 33);
    ledger.record_assignment(&before).expect("recorded");
    assert!(
        ledger
            .names_short(&before.bundle.short_hex())
            .expect("read")
    );
    assert!(!ledger.names_short("0a0b0c0d").expect("unknown"));

    let mut after = record(5, 34);
    after.bundle = BundleId::new([9; 16]).expect("id");
    ledger.record_assignment(&after).expect("recorded");
    assert!(
        ledger
            .names_short(&after.bundle.short_hex())
            .expect("known"),
        "a record written after the listing is known the moment its file exists"
    );

    // With the directory out of reach a listing would fail, so these answers are not listings.
    fs::rename(&root, dir.path().join("moved")).expect("moved");
    assert_eq!(ledger.names_short(&before.bundle.short_hex()), Ok(true));
    assert_eq!(ledger.names_short(&after.bundle.short_hex()), Ok(true));
    assert_eq!(ledger.names_short("0a0b0c0d"), Ok(false));
}

#[test]
fn a_release_marker_an_interrupted_prune_left_alone_is_removed_by_the_next() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let released = record(4, 33);
    ledger.record_assignment(&released).expect("recorded");
    ledger
        .record_release(released.bundle, released.generation)
        .expect("released");
    let short = released.bundle.short_hex();
    assert!(ledger.names_short(&short).expect("read"));
    fs::remove_file(ledger.path(released.bundle, released.generation, "assigned"))
        .expect("assignment removed");
    assert_eq!(
        ledger.prune_released(std::time::Duration::ZERO, &|_| false),
        Ok(1)
    );
    assert_eq!(fs::read_dir(dir.path()).expect("dir").count(), 0);
    assert!(
        !ledger.names_short(&short).expect("answered"),
        "a pruned bundle's short name is free for a new bundle"
    );
}

/// A process id is used again after a reboot, and a file a killed broker left half written is
/// neither the record being written nor one to be read.
#[test]
fn a_file_left_by_a_killed_broker_is_neither_a_record_nor_in_the_way_of_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let first = record(4, 33);
    let assigned = ledger.path(first.bundle, first.generation, "assigned");
    let released = ledger.path(first.bundle, first.generation, "released");
    let pid = std::process::id();
    for path in [&assigned, &released] {
        let name = path.file_name().expect("name").to_string_lossy();
        for stale in [format!(".tmp-{pid}-{name}"), format!(".tmp-{pid}-0-{name}")] {
            fs::write(dir.path().join(stale), b"SOMA").expect("stale");
        }
    }

    assert_eq!(ledger.unreleased(), Ok(Vec::new()));
    assert_eq!(
        ledger.record_assignment(&first),
        Ok(RecordOutcome::Recorded)
    );
    assert_eq!(
        ledger.record_release(first.bundle, first.generation),
        Ok(ReleaseOutcome::Recorded)
    );
    assert!(released.exists(), "the release is on record");
}

#[cfg(unix)]
#[test]
fn a_release_record_that_is_not_durable_is_not_answered_as_present() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let first = record(4, 33);
    ledger.record_assignment(&first).expect("recorded");
    ledger.refuse_sync(true);
    for _ in 0..2 {
        assert!(
            ledger
                .record_release(first.bundle, first.generation)
                .is_err()
        );
    }
    ledger.refuse_sync(false);
    assert_eq!(
        ledger.record_release(first.bundle, first.generation),
        Ok(ReleaseOutcome::AlreadyPresent)
    );
}

#[cfg(unix)]
impl Ledger {
    /// Makes every directory sync fail, or lets them through again.
    pub(crate) fn refuse_sync(&self, refuse: bool) {
        let ordering = std::sync::atomic::Ordering::Relaxed;
        self.sync.refuse.store(refuse, ordering);
    }
}
