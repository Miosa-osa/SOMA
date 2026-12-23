//! What a stopped process may leave behind, who may pick it up, and what is let go over time.

use super::*;

/// One worker's whole life under its own operation, from construction to teardown.
fn close(ledger: &Ledger, worker: u8) {
    for (kind, generation) in [
        (RecordKind::Constructing, LeaseGeneration::FIRST),
        (RecordKind::Sterile, LeaseGeneration::FIRST),
        (RecordKind::Claiming, claimed()),
        (RecordKind::Destroying, claimed()),
        (RecordKind::Dead, claimed()),
    ] {
        ledger
            .append(&record_at(kind, worker, generation).operation(operation(worker)))
            .expect("append");
    }
}

fn operation(worker: u8) -> OperationId {
    OperationId::new([worker; 16]).expect("operation")
}

#[test]
fn a_record_cut_short_at_the_end_is_set_aside_and_one_in_the_middle_fails_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = |seq: u64| dir.path().join(format!("{seq:016x}.rec"));
    let ledger = Ledger::open(dir.path()).expect("ledger");
    for kind in [RecordKind::Constructing, RecordKind::Sterile] {
        ledger.append(&record(kind, 1)).expect("append");
    }
    drop(ledger);

    for torn in [Vec::new(), vec![7; 9], vec![0; RECORD_LEN]] {
        fs::write(path(3), torn).expect("torn tail");
        let ledger = Ledger::open(dir.path()).expect("a torn tail does not stop a restart");
        assert_eq!(ledger.records().expect("records").len(), 2);
    }

    let whole = fs::read(path(2)).expect("record");
    let mut damaged = whole.clone();
    damaged[40] ^= 1;
    fs::write(path(2), &damaged).expect("damage");
    assert_eq!(
        Ledger::open(dir.path()).err(),
        Some(LedgerError::Corrupt { seq: 2 }),
        "a whole record that does not verify was not merely interrupted"
    );
    fs::write(path(2), whole).expect("restore");
    fs::write(path(1), b"short").expect("damage");
    assert_eq!(
        Ledger::open(dir.path()).err(),
        Some(LedgerError::Corrupt { seq: 1 })
    );
}

#[test]
fn a_ledger_has_one_owner_at_a_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = Ledger::open(dir.path()).expect("ledger");
    assert_eq!(Ledger::open(dir.path()).err(), Some(LedgerError::Owned));
    drop(first);
    Ledger::open(dir.path()).expect("a stopped owner leaves the ledger free");
}

#[test]
fn old_closed_workers_are_retired_and_open_ones_never_are() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open_retaining(dir.path(), 1).expect("ledger");
    let open = 200;
    ledger
        .append(&record(RecordKind::Constructing, open))
        .expect("append");
    let last = 150;
    for worker in 1..=last {
        close(&ledger, worker);
    }
    let kept = ledger.records().expect("records").len();
    assert!(kept <= 1 + 5 * (1 + RETIRE_BATCH), "{kept} records kept");
    assert_eq!(ledger.claim_of(operation(1)), Ok(None));
    assert!(ledger.claim_of(operation(last)).expect("claim").is_some());
    assert!(ledger.is_retired(operation(1)), "it was used once");
    assert!(!ledger.is_retired(operation(last)));

    // A crash part way through a retirement leaves the decision and some of the records.
    let worker = record(RecordKind::Dead, last).worker;
    let doomed: Vec<u64> = ledger
        .records()
        .expect("records")
        .into_iter()
        .filter(|(_, record)| record.worker == worker)
        .map(|(seq, _)| seq)
        .collect();
    drop(ledger);
    files::intend_retirement(dir.path(), &doomed).expect("decision");
    fs::remove_file(dir.path().join(format!("{:016x}.rec", doomed[0]))).expect("first unlink");
    let tombstones = dir.path().join("operations.retired");
    let mut torn = fs::read(&tombstones).expect("tombstones");
    torn.extend(&operation(open).as_bytes()[..9]);
    fs::write(&tombstones, torn).expect("an append cut short");

    let ledger = Ledger::open_retaining(dir.path(), 1).expect("the restart finishes it");
    assert!(ledger.is_retired(operation(1)), "a restart remembers it");
    assert!(!ledger.is_retired(operation(open)));
    let entries = ledger.entries().expect("no half of a history is folded");
    assert!(!entries.contains_key(&worker));
    assert!(entries.contains_key(&record(RecordKind::Constructing, open).worker));
}
