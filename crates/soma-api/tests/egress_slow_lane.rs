//! The workers of the egress sweep beside machine hosts that answer slowly (ADR 0096).
//!
//! The sweep is built as `main` builds it, on a pool of four facades that all reach one stand-in
//! host of several sandboxes. What is proved is which closes this service starts beside which,
//! and nothing about how a real machine host comes to be slow.
//! They are a binary of their own because the window table is the process's.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use soma::InstanceId;
use soma_api::egress::SWEEP_INTERVAL;
use soma_local::EgressSetFailure;
use support::egress_host::{Host, service, sweep_until};

const IMPATIENT: Duration = Duration::from_millis(300);
const PATIENT: Duration = Duration::from_secs(20);
/// Longer than a close may take before its sandbox counts as slow.
const SLOWLY: Duration = SWEEP_INTERVAL.saturating_add(Duration::from_millis(100));

/// One test at a time: each leaves no window due for the next one's sweep to close.
static ALONE: Mutex<()> = Mutex::new(());

fn instance(tag: char) -> InstanceId {
    InstanceId::new(tag.to_string().repeat(32)).expect("an id")
}

/// A sandbox whose deny comes late is remembered as slow although the deny was confirmed, so
/// its next windows are closed on the two workers the slow share. Asked for the first time,
/// such sandboxes hold three workers and leave the fourth to the ones already known.
#[test]
fn a_sandbox_that_confirmed_late_is_closed_in_the_slow_lane_from_then_on() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let late = ['1', '2', '3', '4'].map(instance);
    let host = Arc::new(Host::default());
    {
        let mut state = host.lock();
        state.open.extend(late.iter().cloned());
        for id in &late {
            state.late.insert(id.clone(), SLOWLY);
        }
    }
    let (pool, sweep) = service(&host, 4, &late);
    assert!(sweep.recover(PATIENT), "each confirmed its deny, late");
    assert_eq!(
        host.most_at_once(|_| true),
        3,
        "sandboxes not known to be slow leave one worker to the known ones"
    );

    // Each has a window again, as a caller's failed close leaves it.
    let again = Instant::now();
    for id in &late {
        let mut state = host.lock();
        state.open.insert(id.clone());
        state.refusing.insert(id.clone(), 1);
        drop(state);
        let mut facade = pool.acquire_timeout(PATIENT).expect("a facade");
        let refused = soma_api::egress::deny(&mut *facade, id);
        assert_eq!(refused, Err(EgressSetFailure::Unavailable));
    }
    sweep_until(&sweep, "the second deny of each", || {
        late.iter().all(|id| !host.is_open(id))
    });

    assert_eq!(
        host.most_at_once(|ask| ask.began > again),
        2,
        "a confirmed deny does not make a slow sandbox new again"
    );
    assert!(sweep.recover(PATIENT));
}

/// Closes that are in flight for a long time on sandboxes not known to be slow do not shut the
/// known ones out: a sandbox whose last close was a slow failure is asked again beside them.
#[test]
fn long_first_closes_do_not_keep_a_known_slow_sandbox_from_its_retry() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let (known, first, second) = (instance('5'), instance('6'), instance('7'));
    let host = Arc::new(Host::default());
    {
        let mut state = host.lock();
        state
            .open
            .extend([known.clone(), first.clone(), second.clone()]);
        state.slow.insert(known.clone(), SLOWLY);
        state.silent.extend([first.clone(), second.clone()]);
    }
    let all = [known.clone(), first.clone(), second.clone()];
    let (_pool, sweep) = service(&host, 4, &all);
    assert!(!sweep.recover(IMPATIENT), "none of them confirmed");
    sweep_until(&sweep, "the slow failure of the first close", || {
        let state = host.lock();
        state
            .asks
            .iter()
            .any(|ask| ask.instance == known && ask.ended.is_some())
    });
    // Its egress is open and its host would deny it now, if asked.
    host.lock().slow.remove(&known);

    sweep_until(&sweep, "the retry of the known slow sandbox", || {
        !host.is_open(&known)
    });

    {
        let state = host.lock();
        let unanswered = state.asks.iter().filter(|ask| ask.ended.is_none());
        assert_eq!(
            unanswered.count(),
            2,
            "both long closes were still in flight when it was denied"
        );
    }
    host.release();
    assert!(sweep.recover(PATIENT), "nothing is owed once they answered");
}

/// A retry that fell due waits behind no window that ran out after it: sandboxes whose windows
/// keep running out are not picked ahead of the one still owed its deny.
#[test]
fn a_retry_goes_ahead_of_the_windows_that_ran_out_after_it_fell_due() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let (owed, others) = (instance('8'), ['9', 'a'].map(instance));
    let host = Arc::new(Host::default());
    {
        let mut state = host.lock();
        state.open.insert(owed.clone());
        state.open.extend(others.iter().cloned());
        state.slow.insert(owed.clone(), SLOWLY);
        for id in &others {
            state.late.insert(id.clone(), SLOWLY);
        }
    }
    let all = [owed.clone(), others[0].clone(), others[1].clone()];
    let (pool, sweep) = service(&host, 4, &all);
    assert!(!sweep.recover(IMPATIENT), "none of them confirmed");
    sweep_until(&sweep, "the first close of each", || {
        others.iter().all(|id| !host.is_open(id))
            && host.lock().asks.iter().all(|ask| ask.ended.is_some())
    });
    // All three are known to be slow now, and share two workers. The one still owed its deny
    // would get it if asked; its retry falls due, and only then do the others' windows run out.
    host.lock().slow.remove(&owed);
    std::thread::sleep(SLOWLY);
    for id in &others {
        let mut state = host.lock();
        state.open.insert(id.clone());
        state.refusing.insert(id.clone(), 1);
        drop(state);
        let mut facade = pool.acquire_timeout(PATIENT).expect("a facade");
        let refused = soma_api::egress::deny(&mut *facade, id);
        assert_eq!(refused, Err(EgressSetFailure::Unavailable));
    }
    let swept = Instant::now();
    sweep_until(&sweep, "every deny", || {
        all.iter().all(|id| !host.is_open(id))
    });

    {
        let state = host.lock();
        let later = state.asks.iter().filter(|ask| ask.began > swept);
        let retry = later.clone().find(|ask| ask.instance == owed);
        let retry = retry.expect("the retry").began;
        assert!(
            later
                .clone()
                .all(|ask| ask.ended.is_some_and(|ended| ended > retry)),
            "the retry did not wait for a window that ran out after it fell due"
        );
    }
    assert!(sweep.recover(PATIENT));
}
