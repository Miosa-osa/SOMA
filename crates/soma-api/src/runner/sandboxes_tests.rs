use std::{
    sync::{Arc, atomic::AtomicI64},
    time::{Duration, Instant},
};

use super::{Owner, Sandboxes, TOMBSTONE_RETENTION, Unavailable};
use crate::runner::{
    idle::Lifetime,
    ids::SandboxId,
    journal::ExpireReason,
    principal::{PlanLimits, Tenant, TenantPolicy},
};

pub(super) fn owner(tenant: &str, created: Instant, slot: &Arc<AtomicI64>) -> Owner {
    Owner {
        tenant_id: tenant.to_owned(),
        key_id: Some("k-1".to_owned()),
        project_id: None,
        scope_id: None,
        created,
        slot: Arc::clone(slot),
    }
}

fn ready(sandboxes: &Sandboxes, tenant: &str, now: Instant) -> SandboxId {
    ready_counted(sandboxes, tenant, now, &Arc::new(AtomicI64::new(1)))
}

fn ready_counted(
    sandboxes: &Sandboxes,
    tenant: &str,
    now: Instant,
    slot: &Arc<AtomicI64>,
) -> SandboxId {
    let id = SandboxId::mint('3');
    let minute = Lifetime::from_seconds(60, None);
    sandboxes.reserve(id.clone(), &owner(tenant, now, slot), minute);
    assert!(sandboxes.confirm(&id));
    id
}

#[test]
fn only_the_owning_tenant_reaches_a_sandbox() {
    let sandboxes = Arc::new(Sandboxes::new());
    let id = ready(&sandboxes, "t-1", Instant::now());

    assert_eq!(
        sandboxes.begin_command(&id, "t-2"),
        Err(Unavailable::NotFound)
    );
    assert_eq!(
        sandboxes.hold(&id, "t-2").map(|held| held.owner.clone()),
        Err(Unavailable::NotFound)
    );
    assert!(sandboxes.hold(&id, "t-1").is_ok());
    assert_eq!(sandboxes.owned_by("t-1"), vec![id.clone()]);
    assert!(sandboxes.owned_by("t-2").is_empty());
    assert!(sandboxes.begin_command(&id, "t-1").is_ok());
}

#[test]
fn one_lifecycle_call_runs_at_a_time() {
    let sandboxes = Arc::new(Sandboxes::new());
    let id = ready(&sandboxes, "t-1", Instant::now());

    sandboxes.begin_command(&id, "t-1").expect("first command");
    assert_eq!(sandboxes.begin_command(&id, "t-1"), Err(Unavailable::Busy));
    assert_eq!(sandboxes.begin_destroy(&id, "t-1"), Err(Unavailable::Busy));
    assert!(
        sandboxes.hold(&id, "t-1").is_ok(),
        "file and terminal calls do not wait"
    );
    sandboxes.release(&id);
    assert!(sandboxes.begin_destroy(&id, "t-1").is_ok());
}

#[test]
fn a_creating_sandbox_is_not_yet_addressable() {
    let sandboxes = Arc::new(Sandboxes::new());
    let slot = Arc::new(AtomicI64::new(1));
    let id = SandboxId::mint('3');
    sandboxes.reserve(
        id.clone(),
        &owner("t-1", Instant::now(), &slot),
        Lifetime::from_seconds(60, None),
    );

    assert_eq!(
        sandboxes.begin_command(&id, "t-1"),
        Err(Unavailable::NotFound)
    );
    sandboxes.abandon(&id);
    assert_eq!(sandboxes.live(), 0);
    assert_eq!(slot.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[test]
fn a_destroyed_sandbox_is_remembered_then_forgotten() {
    let sandboxes = Arc::new(Sandboxes::new());
    let now = Instant::now();
    let id = ready(&sandboxes, "t-1", now);
    sandboxes.begin_destroy(&id, "t-1").expect("destroy starts");
    sandboxes.destroyed(&id, now);

    assert!(matches!(
        sandboxes.begin_destroy(&id, "t-1"),
        Err(Unavailable::Destroyed(..))
    ));
    assert_eq!(sandboxes.live(), 0);
    sandboxes.sweep(now + TOMBSTONE_RETENTION);
    assert_eq!(
        sandboxes.begin_destroy(&id, "t-1"),
        Err(Unavailable::NotFound)
    );
}

#[test]
fn the_tenant_share_is_a_counter_given_back_once_per_sandbox() {
    let sandboxes = Arc::new(Sandboxes::new());
    let now = Instant::now();
    let policy = TenantPolicy {
        soma: true,
        suspended: false,
        max_concurrent_share: Some(1),
        default_timeout_seconds: None,
        max_lifetime_seconds: None,
        plan: PlanLimits::default(),
    };
    let tenant = Tenant::new(policy, Arc::new(AtomicI64::new(0)));

    assert!(tenant.admit());
    let first = ready_counted(&sandboxes, "t-1", now, &tenant.counter());
    assert!(!tenant.admit(), "the share is full");
    assert_eq!(tenant.live(), 1);

    sandboxes.destroyed(&first, now);
    sandboxes.destroyed(&first, now);
    assert_eq!(tenant.live(), 0, "a second destroy gives nothing back");
    assert!(tenant.admit());
}

#[test]
fn expired_or_suspended_ready_sandboxes_are_claimed_once() {
    let sandboxes = Arc::new(Sandboxes::new());
    let now = Instant::now();
    let id = ready(&sandboxes, "t-1", now);
    let suspended = ready(&sandboxes, "t-2", now);

    assert!(sandboxes.claim_expired(now, |_| None).is_empty());
    let reaped = sandboxes.claim_expired(now, |tenant| {
        (tenant == "t-2").then_some(ExpireReason::Suspended)
    });
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].0, suspended);
    assert_eq!(reaped[0].2, ExpireReason::Suspended);
    // Idle for the whole minute since the launch confirmed them, which was a moment after `now`.
    let idle = Instant::now() + Duration::from_secs(60);
    let expired = sandboxes.claim_expired(idle, |_| None);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].0, id);
    assert_eq!(expired[0].2, ExpireReason::Timeout);
    assert!(
        sandboxes
            .claim_expired(idle, |_| { Some(ExpireReason::SomaDisabled) })
            .is_empty()
    );
}

/// A call that holds a sandbox keeps it from ending for being idle, and from nothing else.
#[test]
fn a_held_sandbox_still_ends_at_its_hard_deadline_and_on_suspension() {
    let sandboxes = Arc::new(Sandboxes::new());
    let now = Instant::now();
    let id = SandboxId::mint('3');
    sandboxes.reserve(
        id.clone(),
        &owner("t-1", now, &Arc::new(AtomicI64::new(1))),
        Lifetime::from_seconds(10, Some(60)),
    );
    assert!(sandboxes.confirm(&id));
    let held = sandboxes.hold(&id, "t-1").expect("held");

    let capped = sandboxes.claim_expired(now + Duration::from_secs(1_000), |_| None);
    assert_eq!(capped.len(), 1, "past its cap, a reader does not keep it");
    sandboxes.release(&id);
    assert!(
        sandboxes
            .claim_expired(now + Duration::from_secs(30), |_| None)
            .is_empty(),
        "past its idle timeout only, the reader does"
    );
    let suspended = sandboxes.claim_expired(now, |_| Some(ExpireReason::Suspended));
    assert_eq!(suspended.len(), 1, "a suspended tenant's sandbox ends");
    drop(held);
}

/// A restart must not forget when a sandbox was due to end, or who created it.
#[test]
fn a_recovered_sandbox_keeps_the_lifetime_and_owner_it_was_created_with() {
    use crate::runner::ledger::Ledger;
    let directory = crate::runner::journal::tests::scratch("ledger");
    let slot = Arc::new(AtomicI64::new(0));
    let now = Instant::now();
    let id = SandboxId::mint('3');
    let before = Sandboxes::persisted(Ledger::open(&directory).expect("ledger"));
    let mut creator = owner("t-1", now, &slot);
    creator.project_id = Some("project-a".to_owned());
    // No idle timeout, and a cap an hour away.
    before.reserve(id.clone(), &creator, Lifetime::from_seconds(0, Some(3_600)));
    assert!(before.confirm(&id));
    drop(before);

    let after = Ledger::open(&directory).expect("ledger");
    let after = Arc::new(Sandboxes::persisted(after));
    // What recovery knows without the ledger: the tenant label and a default idle timeout.
    let mut labelled = owner("t-1", Instant::now(), &slot);
    labelled.key_id = None;
    let idle = Lifetime::from_seconds(300, None);
    after.recover(id.clone(), labelled, idle, || ());

    let recovered = after.hold(&id, "t-1").expect("adopted").owner.clone();
    assert_eq!(recovered.key_id.as_deref(), Some("k-1"));
    assert_eq!(recovered.project_id.as_deref(), Some("project-a"));
    let later = |seconds| Instant::now() + Duration::from_secs(seconds);
    assert!(
        after.claim_expired(later(3_000), |_| None).is_empty(),
        "the idle timeout the create turned off stays off"
    );
    assert_eq!(
        after.claim_expired(later(3_700), |_| None).len(),
        1,
        "and the cap it was given still ends it"
    );
}

/// A sandbox recovered with no entry owes its tenant's cap until the cap is known, however many
/// restarts happen first.
#[test]
fn an_unrecorded_sandbox_still_owes_its_cap_after_a_second_restart() {
    use crate::runner::ledger::Ledger;
    let directory = crate::runner::journal::tests::scratch("ledger-owed");
    let slot = Arc::new(AtomicI64::new(0));
    let id = SandboxId::mint('3');
    let open = || Sandboxes::persisted(Ledger::open(&directory).expect("ledger"));
    let adopt = |sandboxes: &Sandboxes| {
        let mut labelled = owner("t-1", Instant::now(), &slot);
        labelled.key_id = None;
        sandboxes.recover(id.clone(), labelled, Lifetime::from_seconds(0, None), || ());
    };

    // The first start after the upgrade finds no entry, and ends before the feed says anything.
    let first = open();
    adopt(&first);
    first.cap_unrecorded(|_| None);
    drop(first);

    let second = open();
    adopt(&second);
    second.prune_ledger(&std::collections::HashSet::new());
    let later = |seconds| Instant::now() + Duration::from_secs(seconds);
    assert!(second.claim_expired(later(7_200), |_| None).is_empty());
    second.cap_unrecorded(|_| Some(Some(Duration::from_secs(3_600))));
    assert_eq!(
        second.claim_expired(later(3_700), |_| None).len(),
        1,
        "the cap is applied by whichever start learns it"
    );
    drop(second);

    // And once applied it is an ordinary deadline in the entry, owed by nobody.
    let third = open();
    adopt(&third);
    third.cap_unrecorded(|_| Some(None));
    assert_eq!(third.claim_expired(later(3_700), |_| None).len(), 1);
}

/// An entry is written with its record, so a prune running beside a create removes neither.
#[test]
fn a_prune_keeps_the_entry_of_every_sandbox_the_registry_holds() {
    use crate::runner::ledger::Ledger;
    let directory = crate::runner::journal::tests::scratch("ledger-prune");
    let sandboxes = Arc::new(Sandboxes::persisted(
        Ledger::open(&directory).expect("ledger"),
    ));
    let pruning = {
        let sandboxes = Arc::clone(&sandboxes);
        std::thread::spawn(move || {
            for _ in 0..200 {
                sandboxes.prune_ledger(&std::collections::HashSet::new());
            }
        })
    };
    let ids: Vec<_> = (0..200)
        .map(|_| ready(&sandboxes, "t-1", Instant::now()))
        .collect();
    pruning.join().expect("prune");
    let ledger = Ledger::open(&directory).expect("ledger");
    assert!(ids.iter().all(|id| ledger.load(id).is_some()));
}
