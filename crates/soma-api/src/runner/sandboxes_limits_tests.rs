//! The registry at its limits: a deadline that has passed, a lifetime too long to count, a
//! create that gave its sandbox up, and a ledger entry that cannot or must not be written.

use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use super::{Sandboxes, Unavailable, tests::owner};
use crate::runner::{idle::Lifetime, ids::SandboxId, journal::tests::scratch, ledger::Ledger};

fn confirmed(sandboxes: &Sandboxes, created: Instant, lifetime: Lifetime) -> SandboxId {
    let id = SandboxId::mint('3');
    let slot = Arc::new(AtomicI64::new(1));
    sandboxes.reserve(id.clone(), &owner("t-1", created, &slot), lifetime);
    assert!(sandboxes.confirm(&id));
    id
}

/// The reaper does not end a sandbox under a command, so the deadline has to stop the next one.
#[test]
fn nothing_starts_on_a_sandbox_past_its_hard_deadline_but_its_destroy() {
    let sandboxes = Arc::new(Sandboxes::new());
    let now = Instant::now();
    let capped = Lifetime::from_seconds(0, Some(60));
    let created = now.checked_sub(Duration::from_secs(120)).expect("uptime");
    let overdue = confirmed(&sandboxes, created, capped);

    assert_eq!(
        sandboxes.begin_command(&overdue, "t-1"),
        Err(Unavailable::Overdue),
        "commands run back to back would otherwise keep it from the reaper for good"
    );
    assert_eq!(
        sandboxes.hold(&overdue, "t-1").err(),
        Some(Unavailable::Overdue)
    );
    // Nor does an extend move a deadline that has passed, or the sandbox would come back.
    let hour = Some(Duration::from_secs(3_600));
    assert_eq!(
        sandboxes.extend(&overdue, "t-1", hour),
        Err(Unavailable::Overdue)
    );
    assert_eq!(
        sandboxes.begin_command(&overdue, "t-1"),
        Err(Unavailable::Overdue)
    );
    assert!(sandboxes.begin_destroy(&overdue, "t-1").is_ok());

    // A command that started in time is not cut off; the sweep after it ends the sandbox.
    let running = confirmed(&sandboxes, now, capped);
    assert!(sandboxes.begin_command(&running, "t-1").is_ok());
    let later = now + Duration::from_secs(1_000);
    assert!(sandboxes.claim_expired(later, |_| None).is_empty());
    sandboxes.release(&running);
    let claimed = sandboxes.claim_expired(later, |_| None);
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].0, running);
}

#[test]
fn a_lifetime_too_long_to_count_is_one_that_never_ends() {
    let sandboxes = Arc::new(Sandboxes::new());
    let now = Instant::now();
    let forever = Lifetime {
        idle: Some(Duration::MAX),
        max: Some(Duration::MAX),
        tenant_max: Some(Duration::MAX),
    };
    let id = confirmed(&sandboxes, now, forever);
    assert_eq!(sandboxes.extend(&id, "t-1", Some(Duration::MAX)), Ok(None));

    let slot = Arc::new(AtomicI64::new(0));
    let adopted = SandboxId::mint('3');
    sandboxes.recover(
        adopted,
        owner("t-1", now, &slot),
        Lifetime::from_seconds(0, None),
        || (),
    );
    sandboxes.cap_unrecorded(|_| Some(Some(Duration::MAX)));
    let later = now + Duration::from_secs(1_000_000);
    assert!(sandboxes.claim_expired(later, |_| None).is_empty());
}

/// A recovery that runs while the runner serves reads a listing a moment old.
#[test]
fn a_recovery_does_not_adopt_a_sandbox_this_process_created_and_gave_up() {
    let sandboxes = Arc::new(Sandboxes::new());
    let slot = Arc::new(AtomicI64::new(0));
    let id = SandboxId::mint('3');
    let creator = owner("t-1", Instant::now(), &slot);
    sandboxes.reserve(id.clone(), &creator, Lifetime::from_seconds(60, None));
    sandboxes.abandon(&id);
    let after_abandon = slot.load(Ordering::Acquire);

    // The listing still held the machine the failed create was taking down.
    sandboxes.recover(
        id.clone(),
        creator.clone(),
        Lifetime::from_seconds(60, None),
        || (),
    );
    assert_eq!(sandboxes.live(), 0, "no sandbox exists to be counted");
    assert_eq!(slot.load(Ordering::Acquire), after_abandon);
    assert_eq!(
        sandboxes.begin_command(&id, "t-1"),
        Err(Unavailable::NotFound)
    );

    // A sandbox of an earlier run is still adopted.
    sandboxes.recover(
        SandboxId::mint('3'),
        creator,
        Lifetime::from_seconds(60, None),
        || (),
    );
    assert_eq!(sandboxes.live(), 1);
}

fn entry(directory: &std::path::Path, id: &SandboxId) -> std::path::PathBuf {
    directory.join("lifetimes").join(format!("{id}.json"))
}

/// An entry longer than one can be is read back as no entry, so writing it only hides the loss.
#[test]
fn an_entry_too_long_to_read_back_is_not_written() {
    let directory = scratch("ledger-long");
    let sandboxes = Sandboxes::persisted(Ledger::open(&directory).expect("ledger"));
    let slot = Arc::new(AtomicI64::new(0));
    let mut long = owner("t-1", Instant::now(), &slot);
    long.scope_id = Some("s".repeat(5_000));
    let id = SandboxId::mint('3');
    sandboxes.reserve(id.clone(), &long, Lifetime::from_seconds(60, None));
    assert!(!entry(&directory, &id).exists());

    let short = SandboxId::mint('3');
    let plain = owner("t-1", Instant::now(), &slot);
    sandboxes.reserve(short.clone(), &plain, Lifetime::from_seconds(60, None));
    assert!(entry(&directory, &short).exists());

    // A later start restores that sandbox under an owner whose entry cannot be written. The
    // entry of the earlier run must not survive to be recovered as the truth.
    drop(sandboxes);
    let restarted = Sandboxes::persisted(Ledger::open(&directory).expect("ledger"));
    assert!(restarted.reserve_restore(short.clone(), long, Lifetime::from_seconds(60, None)));
    assert!(restarted.confirm(&short));
    assert!(!entry(&directory, &short).exists());
}

/// A sandbox the store holds but a recovery could not adopt keeps its entry for the next start.
#[test]
fn a_prune_keeps_the_entries_a_recovery_says_are_still_owed() {
    let directory = scratch("ledger-owed");
    let before = Sandboxes::persisted(Ledger::open(&directory).expect("ledger"));
    let unreadable = confirmed(&before, Instant::now(), Lifetime::from_seconds(60, None));
    let gone = confirmed(&before, Instant::now(), Lifetime::from_seconds(60, None));
    drop(before);

    let after = Arc::new(Sandboxes::persisted(
        Ledger::open(&directory).expect("ledger"),
    ));
    after.prune_ledger(&HashSet::from([unreadable.clone()]));
    assert!(entry(&directory, &unreadable).exists());
    assert!(!entry(&directory, &gone).exists());
}

/// A runner stopped while it restores a sandbox the ledger knows nothing of finds the key, project
/// and lifetime at its next start, and a refused restore leaves nothing to find.
#[test]
fn a_restore_of_a_sandbox_with_no_entry_is_on_record_while_it_is_under_way() {
    let directory = scratch("ledger-restore");
    let open = || {
        Arc::new(Sandboxes::persisted(
            Ledger::open(&directory).expect("ledger"),
        ))
    };
    let slot = Arc::new(AtomicI64::new(0));
    let mut scoped = owner("t-1", Instant::now(), &slot);
    scoped.project_id = Some("project-a".to_owned());
    let id = SandboxId::mint('3');
    let lifetime = || Lifetime::from_seconds(60, Some(3_600));
    assert!(open().reserve_restore(id.clone(), scoped.clone(), lifetime()));

    let restarted = open();
    let mut labelled = owner("t-1", Instant::now(), &slot);
    labelled.key_id = None;
    assert!(restarted.recover(id.clone(), labelled, Lifetime::from_seconds(0, None), || ()));
    let recovered = restarted.hold(&id, "t-1").expect("adopted").owner.clone();
    assert_eq!(recovered.project_id.as_deref(), Some("project-a"));

    let refused = SandboxId::mint('3');
    let sandboxes = open();
    assert!(sandboxes.reserve_restore(refused.clone(), scoped, lifetime()));
    assert!(entry(&directory, &refused).exists());
    sandboxes.abandon(&refused);
    assert!(!entry(&directory, &refused).exists());
}

/// The idle timer used to run while the machine was built, so a sandbox whose launch outlasted it
/// was ended before its owner could use it.
#[test]
fn the_idle_timer_starts_when_the_machine_is_up() {
    let sandboxes = Sandboxes::new();
    let reserved = Instant::now()
        .checked_sub(Duration::from_secs(120))
        .expect("a clock that old");
    confirmed(&sandboxes, reserved, Lifetime::from_seconds(60, None));

    let ended = sandboxes.claim_expired(Instant::now(), |_| None);

    assert!(ended.is_empty(), "{ended:?}");
}
