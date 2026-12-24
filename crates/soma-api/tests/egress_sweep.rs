//! The sweep that closes egress windows, as the service runs it (ADR 0096).
//!
//! The service builds one [`Sweep`] on the pool its requests lease from, asks it to recover
//! before a listener accepts anything, and then runs it once a second. These tests build it the
//! same way, on a pool of one facade that plays the host, so what is proved is what is shipped.
//! They are a binary of their own because the window table is the process's: a sweep closes
//! whatever is due, on the host of the test that runs it.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    convert::Infallible,
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use serde_json::json;
use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::{FacadePool, SandboxFacade, egress::Sweep};
use soma_local::{EgressSetFailure, EgressSetRequest};
use support::{FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "wl-agent-run";
const OPEN: EgressSetRequest = EgressSetRequest {
    open: true,
    dns: true,
};
const CLOSED: EgressSetRequest = EgressSetRequest {
    open: false,
    dns: false,
};
/// Longer than any deny here takes, and short enough for a test that waits it out.
const IMPATIENT: Duration = Duration::from_millis(300);
const PATIENT: Duration = Duration::from_secs(10);

/// One test at a time: each leaves no window due for the next one's sweep to close.
static HOST: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    HOST.lock().unwrap_or_else(PoisonError::into_inner)
}

fn instance(tag: char) -> InstanceId {
    InstanceId::new(tag.to_string().repeat(32)).expect("an id")
}

/// A host whose one windowed sandbox a previous process left open, and the service's sweep on
/// it.
fn left_open(id: &InstanceId) -> (FacadePool<FakeFacade>, Sweep) {
    let entry = SandboxEntry::new(
        id.clone(),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Live,
    );
    let mut host = Some(FakeFacade::new(Mode::Succeed).holding(vec![entry]));
    let pool = FacadePool::open(1, || Ok::<_, Infallible>(host.take().expect("one facade")))
        .unwrap_or_else(|never| match never {});
    {
        let mut host = pool.acquire_timeout(PATIENT).expect("the host");
        host.egress.windowed = true;
        host.egress.open = true;
    }
    let sweep = sweep_on(&pool);
    (pool, sweep)
}

/// The sweep as `main` builds it: each close on a lease of its own from the request pool.
fn sweep_on(pool: &FacadePool<FakeFacade>) -> Sweep {
    let pool = pool.clone();
    Sweep::new(move || {
        pool.acquire_timeout(Duration::from_secs(1))
            .map(|lease| Box::new(lease) as Box<dyn SandboxFacade>)
    })
}

/// Runs the sweep as its thread does, a pass at a time, until `done` says so of the host.
fn sweep_until(sweep: &Sweep, pool: &FacadePool<FakeFacade>, done: impl Fn(&FakeFacade) -> bool) {
    let deadline = Instant::now() + PATIENT;
    loop {
        sweep.pass(Instant::now());
        thread::sleep(Duration::from_millis(10));
        if done(&pool.acquire_timeout(PATIENT).expect("the host")) {
            return;
        }
        assert!(Instant::now() < deadline, "the sweep never got there");
    }
}

/// A restart loses every timer, so the service asks each sandbox to deny before it serves, and
/// says that all are denied only once each has answered.
#[test]
fn a_restart_has_closed_every_window_by_the_time_it_says_so() {
    let _alone = alone();
    let id = instance('3');
    let (pool, sweep) = left_open(&id);
    // The host takes its time: an answer given before it finished would be given too early.
    pool.acquire_timeout(PATIENT)
        .expect("the host")
        .egress
        .meanwhile = Some(Box::new(|| thread::sleep(Duration::from_millis(100))));

    assert!(sweep.recover(PATIENT), "every sandbox confirmed its deny");

    let host = pool.acquire_timeout(PATIENT).expect("the host");
    assert_eq!(host.egress.requests, vec![CLOSED]);
    assert!(
        !host.egress.open,
        "the window a previous process left is shut"
    );
}

/// A sandbox that does not answer is still owed the deny: the start says so, and the sweep
/// keeps asking until the host confirms.
#[test]
fn a_restart_does_not_say_denied_for_a_sandbox_that_did_not_answer() {
    let _alone = alone();
    let id = instance('4');
    let (pool, sweep) = left_open(&id);
    {
        let mut host = pool.acquire_timeout(PATIENT).expect("the host");
        host.egress.failures = std::iter::repeat_n(EgressSetFailure::Unavailable, 10_000).collect();
    }

    assert!(!sweep.recover(IMPATIENT), "nothing confirmed the deny");
    {
        let mut host = pool.acquire_timeout(PATIENT).expect("the host");
        assert_eq!(
            host.egress.requests,
            vec![CLOSED],
            "the wait looks many times and asks once: the next ask is a sweep interval on"
        );
        assert!(host.egress.open, "the host did not answer");
        host.egress.failures.clear();
    }

    sweep_until(&sweep, &pool, |host| !host.egress.open);
    assert!(
        sweep.recover(PATIENT),
        "nothing is owed once the host confirmed"
    );
}

/// A host that can hold no window is owed no deny: its sandboxes could never confirm one, and
/// the start would wait out its whole patience for them at every start.
#[test]
fn a_restart_on_a_host_that_holds_no_window_asks_nothing_and_does_not_wait() {
    let _alone = alone();
    let id = instance('7');
    let (pool, sweep) = left_open(&id);
    {
        let mut host = pool.acquire_timeout(PATIENT).expect("the host");
        host.egress.windows = support::egress::Windows::Never;
        host.egress.failures = std::iter::repeat_n(EgressSetFailure::Unavailable, 10_000).collect();
    }

    let asked = Instant::now();
    assert!(
        sweep.recover(PATIENT),
        "nothing is owed, so nothing is left"
    );

    assert!(asked.elapsed() < PATIENT / 2, "the start did not wait");
    let host = pool.acquire_timeout(PATIENT).expect("the host");
    assert!(host.egress.requests.is_empty(), "no sandbox was asked");
    drop(host);
    sweep.pass(Instant::now());
    thread::sleep(Duration::from_millis(50));
    let host = pool.acquire_timeout(PATIENT).expect("the host");
    assert!(
        host.egress.requests.is_empty(),
        "and none is asked by the sweep"
    );
}

/// A host that answers the deny and is still open has confirmed nothing.
#[test]
fn a_restart_does_not_say_denied_for_a_host_that_answered_and_stayed_open() {
    let _alone = alone();
    let id = instance('5');
    let (pool, sweep) = left_open(&id);
    pool.acquire_timeout(PATIENT)
        .expect("the host")
        .egress
        .stuck = true;

    assert!(
        !sweep.recover(IMPATIENT),
        "an open host is not a denied one"
    );
    {
        let mut host = pool.acquire_timeout(PATIENT).expect("the host");
        assert!(
            host.egress.requests.contains(&CLOSED),
            "the sandbox was asked"
        );
        assert!(host.egress.open);
        host.egress.stuck = false;
    }

    assert!(
        sweep.recover(PATIENT),
        "the deny was still owed, and is asked again"
    );
    assert!(!pool.acquire_timeout(PATIENT).expect("the host").egress.open);
}

/// A window is closed when it runs out whether or not its caller returns, and a close the host
/// does not confirm stays due.
#[test]
fn a_window_that_ran_out_is_closed_without_its_caller() {
    let _alone = alone();
    let id = instance('6');
    let mut host = Some(FakeFacade::new(Mode::Succeed));
    let pool = FacadePool::open(1, || Ok::<_, Infallible>(host.take().expect("one facade")))
        .unwrap_or_else(|never| match never {});
    let sweep = sweep_on(&pool);
    let egress = format!("/v1/sandboxes/{}/network/egress", id.as_str());
    {
        let mut host = pool.acquire_timeout(PATIENT).expect("the host");
        let create = json!({"image": "node:22", "instance_id": id.as_str(),
            "network": {"egress": "denied", "windowed": true}});
        let created = as_tenant(OWNER, "POST", "/v1/sandboxes", &create.to_string());
        assert_eq!(call(&mut host, &created).0, 201);
        let open = json!({"egress": "internet", "ttl_ms": 1, "window_id": "call-1"});
        let opened = as_tenant(OWNER, "POST", &egress, &open.to_string());
        assert_eq!(call(&mut host, &opened).0, 200);
        host.egress
            .failures
            .push_back(EgressSetFailure::Unavailable);
    }
    thread::sleep(Duration::from_millis(5));

    sweep_until(&sweep, &pool, |host| !host.egress.open);

    let mut host = pool.acquire_timeout(PATIENT).expect("the host");
    assert_eq!(
        host.egress.requests,
        vec![OPEN, CLOSED, CLOSED],
        "the close the host did not confirm was asked once more, and no more than that"
    );
    let read = as_tenant(OWNER, "GET", &egress.replace("/egress", ""), "");
    let (status, body) = call(&mut host, &read);
    assert_eq!((status, &body["result"]["window_id"]), (200, &json!(null)));
}
