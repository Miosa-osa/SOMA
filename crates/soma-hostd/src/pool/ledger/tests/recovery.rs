//! What a stopped process may leave behind, who may pick it up, and what is let go over time.

use super::*;
use crate::{LeaseGeneration, ReconcileDisposition};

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
    files::intend_retirement(dir.path(), &[worker]).expect("decision");
    fs::remove_file(dir.path().join(format!("{:016x}.rec", doomed[4]))).expect("first unlink");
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

/// What a build from before retirement does on start: every record file, in order, folded.
fn folded_without_the_decision(root: &Path) -> Result<Vec<u64>, LedgerError> {
    let mut entries = BTreeMap::new();
    let sequences = files::sequences(root).expect("sequences");
    for seq in &sequences {
        let bytes = fs::read(root.join(format!("{seq:016x}.rec"))).expect("record");
        let record = Record::decode(&bytes).expect("whole record");
        fold(&mut entries, *seq, &record)?;
    }
    Ok(sequences)
}

#[test]
fn an_interrupted_retirement_is_finished_after_an_earlier_build_ran_in_between() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    // Two workers whose records alternate, as those of concurrent launches do.
    for (kind, generation) in [
        (RecordKind::Constructing, LeaseGeneration::FIRST),
        (RecordKind::Sterile, LeaseGeneration::FIRST),
        (RecordKind::Claiming, claimed()),
        (RecordKind::Destroying, claimed()),
        (RecordKind::Dead, claimed()),
    ] {
        for worker in [1, 2] {
            ledger
                .append(&record_at(kind, worker, generation).operation(operation(worker)))
                .expect("append");
        }
    }
    drop(ledger);
    let retired = [1, 2].map(|worker| record(RecordKind::Dead, worker).worker);
    files::intend_retirement(dir.path(), &retired).expect("decision");
    // The pass stops at record six: a directory under its name cannot be unlinked as a file.
    // The records are handed over one worker after the other, which is how the index lists them.
    let stopped_at = dir.path().join(format!("{:016x}.rec", 6));
    let sixth = fs::read(&stopped_at).expect("record");
    fs::remove_file(&stopped_at).expect("remove");
    fs::create_dir(&stopped_at).expect("obstruction");
    files::remove_retired(dir.path(), vec![1, 3, 5, 7, 9, 2, 4, 6, 8, 10])
        .expect_err("the pass is interrupted");
    assert!(
        matches!(Ledger::open(dir.path()).err(), Some(LedgerError::Open(_))),
        "a record that cannot be read stops the restart before it removes anything"
    );
    fs::remove_dir(&stopped_at).expect("remove obstruction");
    fs::write(&stopped_at, sixth).expect("the record the pass never reached");
    assert_eq!(
        folded_without_the_decision(dir.path()),
        Ok(vec![1, 2, 3, 4, 5, 6]),
        "only the newest records are gone, so no worker is left without its beginning"
    );

    // The earlier build starts here. It numbers from the highest record it finds, so it uses
    // again the sequences the pass freed: for a worker of its own, and for the reconciliation of
    // the two it took for open, whose last record lands on a sequence no decision ever named.
    let fresh = record(RecordKind::Constructing, 3);
    let released = ReconcileDisposition::Released as u8;
    for (seq, appended) in [
        (7, fresh),
        (8, record_at(RecordKind::Suspect, 1, claimed())),
        (
            9,
            record_at(RecordKind::Reconciled, 1, claimed()).detail(released),
        ),
        (10, record_at(RecordKind::Suspect, 2, claimed())),
        (
            11,
            record_at(RecordKind::Reconciled, 2, claimed()).detail(released),
        ),
    ] {
        files::append(dir.path(), seq, &appended).expect("the earlier build appends");
    }
    assert_eq!(
        folded_without_the_decision(dir.path()).map(|sequences| sequences.len()),
        Ok(11),
        "these are records the earlier build accepts as its own"
    );

    let ledger = Ledger::open(dir.path()).expect("this build finishes the retirement");
    let entries = ledger.entries().expect("no half of a history is folded");
    assert_eq!(
        entries.keys().copied().collect::<Vec<_>>(),
        [fresh.worker],
        "every record of a retired worker is gone, and the other build's own worker is kept"
    );
    assert_eq!(ledger.has_nonterminal(), Ok(true));
    assert_eq!(files::sequences(dir.path()), Ok(vec![7]));
}
