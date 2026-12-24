use super::{
    record::tests::{claimed, record, record_at},
    *,
};
use crate::{InstanceId, Phase, TransferStep};

#[test]
fn appends_are_durable_sequenced_and_replayed_in_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    assert_eq!(
        ledger
            .append(&record(RecordKind::Constructing, 1))
            .expect("append"),
        1
    );
    assert_eq!(
        ledger
            .append(&record(RecordKind::Sterile, 1))
            .expect("append"),
        2
    );
    drop(ledger);
    let reopened = Ledger::open(dir.path()).expect("reopen");
    assert_eq!(
        reopened
            .append(&record_at(RecordKind::Claiming, 1, claimed()).detail(1))
            .expect("append"),
        3
    );
    let records = reopened.records().expect("records");
    assert_eq!(records.len(), 3);
    assert_eq!(records[2].1.kind, RecordKind::Claiming);
    let entries = reopened.entries().expect("entries");
    let entry = &entries[&record(RecordKind::Sterile, 1).worker];
    assert_eq!(entry.phase, Phase::Claiming);
    assert_eq!(entry.records, 3);
    assert!(entry.operation.is_some());
    let claims = reopened.claims().expect("claims");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].class, 1);
}

#[test]
fn corrupt_and_contended_records_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    ledger
        .append(&record(RecordKind::Constructing, 1))
        .expect("append");
    fs::write(dir.path().join("0000000000000001.rec"), b"junk").expect("overwrite");
    assert_eq!(ledger.records(), Err(LedgerError::Corrupt { seq: 1 }));
    assert_eq!(ledger.entries(), Err(LedgerError::Corrupt { seq: 1 }));
    fs::write(dir.path().join("0000000000000002.rec"), b"foreign").expect("foreign");
    assert_eq!(
        ledger.append(&record(RecordKind::Sterile, 1)),
        Err(LedgerError::Contended { seq: 2 })
    );
}

#[test]
fn projection_rejects_sterile_after_assignment_and_records_after_death() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = Ledger::open(dir.path()).expect("ledger");
    let worker = record(RecordKind::Constructing, 1).worker;
    for kind in [RecordKind::Constructing, RecordKind::Sterile] {
        ledger.append(&record(kind, 1).detail(1)).expect("append");
    }
    for kind in [RecordKind::Claiming, RecordKind::TransferStep] {
        ledger
            .append(&record_at(kind, 1, claimed()).detail(1))
            .expect("append");
    }
    ledger
        .append(
            &record_at(RecordKind::Assigned, 1, claimed())
                .instance(InstanceId::new([9; 16]).expect("id")),
        )
        .expect("append");
    let entry = ledger.entries().expect("entries")[&worker].clone();
    assert!(entry.was_assigned);
    assert_eq!(entry.last_step, Some(TransferStep::Identity));
    assert_eq!(entry.phase, Phase::Assigned);
    assert_eq!(
        ledger.append(&record_at(RecordKind::Sterile, 1, claimed())),
        Err(LedgerError::Invariant {
            worker,
            kind: RecordKind::Sterile,
        })
    );
    assert!(matches!(
        ledger.append(&record(RecordKind::Sterile, 2)),
        Err(LedgerError::Invariant { .. })
    ));
    for kind in [RecordKind::Constructing, RecordKind::ConstructFailed] {
        ledger.append(&record(kind, 3)).expect("append");
    }
    let dead = ledger.entry(record(RecordKind::Dead, 3).worker);
    assert!(matches!(
        ledger.append(&record(RecordKind::Suspect, 3)),
        Err(LedgerError::Invariant {
            kind: RecordKind::Suspect,
            ..
        })
    ));
    assert_eq!(ledger.entry(record(RecordKind::Dead, 3).worker), dead);
    // What was refused was not written, so the ledger still opens and still serves.
    let entries = ledger.entries().expect("entries");
    drop(ledger);
    let reopened = Ledger::open(dir.path()).expect("reopen");
    assert_eq!(reopened.records().expect("records").len(), 7);
    assert_eq!(reopened.entries(), Ok(entries));
}

#[test]
fn projection_rejects_records_that_skip_a_phase_or_move_the_lease_generation() {
    let append = |records: &[Record]| {
        let dir = tempfile::tempdir().expect("tempdir");
        let ledger = Ledger::open(dir.path()).expect("ledger");
        for record in records {
            ledger.append(record)?;
        }
        ledger.entries().map(|entries| entries.len())
    };
    let worker = record(RecordKind::Constructing, 4).worker;
    let sterile = [
        record(RecordKind::Constructing, 4),
        record(RecordKind::Sterile, 4),
    ];
    assert_eq!(append(&sterile), Ok(1));

    let mut running_without_a_claim = sterile.to_vec();
    running_without_a_claim.push(record(RecordKind::Running, 4));
    assert_eq!(
        append(&running_without_a_claim),
        Err(LedgerError::Invariant {
            worker,
            kind: RecordKind::Running,
        }),
        "a worker can never run without being claimed and assigned"
    );

    let mut claimed_twice = sterile.to_vec();
    claimed_twice.push(record_at(RecordKind::Claiming, 4, claimed()));
    claimed_twice.push(record_at(RecordKind::Assigned, 4, claimed()));
    claimed_twice.push(record_at(RecordKind::Claiming, 4, claimed()));
    assert_eq!(
        append(&claimed_twice),
        Err(LedgerError::Invariant {
            worker,
            kind: RecordKind::Claiming,
        }),
        "an assigned worker can never be claimed again"
    );

    let mut unbumped_claim = sterile.to_vec();
    unbumped_claim.push(record(RecordKind::Claiming, 4));
    assert_eq!(
        append(&unbumped_claim),
        Err(LedgerError::Invariant {
            worker,
            kind: RecordKind::Claiming,
        }),
        "a claim always bumps the lease generation"
    );

    let mut moved_generation = sterile.to_vec();
    moved_generation.push(record_at(RecordKind::Destroying, 4, claimed()));
    assert_eq!(
        append(&moved_generation),
        Err(LedgerError::Invariant {
            worker,
            kind: RecordKind::Destroying,
        }),
        "nothing but a claim moves the lease generation"
    );
}

mod recovery;
