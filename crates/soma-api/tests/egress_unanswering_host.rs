//! The egress sweep beside a machine host that does not answer (ADR 0096).
//!
//! The service leases a facade from its request pool for each close, so these tests build the
//! sweep on a pool of several facades that all reach one host of several sandboxes. The host is a
//! double: what is proved is what this service does about a host that is slow, busy or silent,
//! and nothing about how a real machine host comes to be so.
//! They are a binary of their own because the window table is the process's.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use serde_json::json;
use soma::InstanceId;
use soma_api::egress::SWEEP_INTERVAL;
use soma_local::EgressSetFailure;
use support::{
    call,
    egress_host::{Host, service, sweep_until},
    identified,
};

const IMPATIENT: Duration = Duration::from_millis(300);
const PATIENT: Duration = Duration::from_secs(20);

/// One test at a time: each leaves no window due for the next one's sweep to close.
static ALONE: Mutex<()> = Mutex::new(());

fn instance(tag: char) -> InstanceId {
    InstanceId::new(tag.to_string().repeat(32)).expect("an id")
}

/// A sandbox whose host stopped answering holds one worker, and the close another sandbox is
/// owed is retried beside it: the second sandbox's egress does not stay open for as long as the
/// first is stuck.
#[test]
fn an_unanswering_host_does_not_hold_another_sandboxes_unconfirmed_close() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let (stuck, other) = (instance('a'), instance('b'));
    let host = Arc::new(Host::default());
    {
        let mut state = host.lock();
        state.open.extend([stuck.clone(), other.clone()]);
        // The stuck sandbox fails its first close and answers nothing from the second on.
        state.refusing.insert(stuck.clone(), 1);
        state.silent.insert(stuck.clone());
        // The other fails the caller's close and the sweep's first, both with an answer.
        state.refusing.insert(other.clone(), 2);
    }
    let (pool, sweep) = service(&host, 4, std::slice::from_ref(&stuck));
    assert!(!sweep.recover(IMPATIENT), "the stuck sandbox is still owed");
    sweep_until(&sweep, "the retry of the stuck sandbox", || {
        host.asks_of(&stuck) == 2
    });

    // A caller's close of the other sandbox fails, which leaves it owed to the sweep.
    {
        let mut facade = pool.acquire_timeout(PATIENT).expect("a facade");
        let refused = soma_api::egress::deny(&mut *facade, &other);
        assert_eq!(refused, Err(EgressSetFailure::Unavailable));
    }
    sweep_until(&sweep, "the other sandbox denied", || !host.is_open(&other));

    assert_eq!(
        host.asks_of(&other),
        3,
        "the sweep's own first close failed, and its retry is what closed it"
    );
    assert_eq!(host.asks_of(&stuck), 2, "still waiting for its host");
    assert!(host.is_open(&stuck));
    host.release();
    assert!(sweep.recover(PATIENT), "nothing is owed once it answered");
}

/// Sandboxes whose hosts are slow take turns: one whose close held its worker for longer than a
/// sweep interval is not closed again until an interval after that close ended, none is asked a
/// third time before each was asked twice, and together they hold at most two workers.
#[test]
fn slow_hosts_take_turns_and_leave_workers_free() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let slow = [instance('c'), instance('d'), instance('e')];
    let host = Arc::new(Host::default());
    {
        let mut state = host.lock();
        state.open.extend(slow.iter().cloned());
        for id in &slow {
            state
                .slow
                .insert(id.clone(), SWEEP_INTERVAL + Duration::from_millis(50));
        }
    }
    let (_pool, sweep) = service(&host, 4, &slow);
    assert!(!sweep.recover(IMPATIENT), "none of them confirmed");

    sweep_until(&sweep, "a second close of each", || {
        slow.iter().all(|id| host.asks_of(id) >= 2)
    });

    let mut state = host.lock();
    for id in &slow {
        let asks = state
            .asks
            .iter()
            .filter(|ask| &ask.instance == id)
            .collect::<Vec<_>>();
        assert_eq!(asks.len(), 2, "no third close before each had its second");
        let ended = asks[0].ended.expect("the first close ended");
        assert!(
            asks[1].began.saturating_duration_since(ended) >= SWEEP_INTERVAL,
            "the next close waits an interval from the end of the last"
        );
    }
    // After the first round every one of them is known to be slow.
    let first_round = state
        .asks
        .iter()
        .filter_map(|ask| ask.ended)
        .min()
        .expect("a close ended");
    let later = state
        .asks
        .iter()
        .filter(|ask| ask.began > first_round)
        .collect::<Vec<_>>();
    for ask in &later {
        let beside = later
            .iter()
            .filter(|other| {
                other.began <= ask.began && other.ended.is_none_or(|ended| ended > ask.began)
            })
            .count();
        assert!(beside <= 2, "known slow sandboxes held {beside} workers");
    }
    // Let the closes in flight end, and leave nothing due for the next test.
    state.slow.clear();
    drop(state);
    assert!(sweep.recover(PATIENT));
}

/// A window that runs out while its sandbox runs a command is asked for at its time, on a facade
/// other than the command's. The command is what keeps the machine host from answering: while
/// it runs, the service keeps the window on record as open and due, and the deny the host
/// answers once the command ends is what ends the record.
#[test]
fn a_window_that_runs_out_during_a_command_is_asked_for_and_stays_on_record_until_answered() {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let id = instance('f');
    let host = Arc::new(Host::default());
    let (pool, sweep) = service(&host, 3, &[]);
    let network = format!("/v1/sandboxes/{}/network", id.as_str());
    {
        let mut facade = pool.acquire_timeout(PATIENT).expect("a facade");
        let create = json!({"image": "node:22", "instance_id": id.as_str(),
            "network": {"egress": "denied", "windowed": true}});
        let created = identified("POST", "/v1/sandboxes", &create.to_string());
        assert_eq!(call(&mut facade, &created).0, 201);
        let open = json!({"egress": "internet", "ttl_ms": 50, "window_id": "call-1"});
        let opened = identified("POST", &format!("{network}/egress"), &open.to_string());
        assert_eq!(call(&mut facade, &opened).0, 200);
    }
    assert!(host.is_open(&id));

    // The command starts inside the window and outlasts it. Its machine host answers nothing
    // else from the moment the command runs until the test lets the command end.
    let (started, running) = mpsc::channel();
    let command = {
        let (pool, host, id) = (pool.clone(), Arc::clone(&host), id.clone());
        let path = format!("/v1/sandboxes/{}/commands", id.as_str());
        thread::spawn(move || {
            let mut facade = pool.acquire_timeout(PATIENT).expect("a facade");
            let serving = facade.egress.facade;
            facade.command_running = Some(Box::new(move |_| {
                host.lock().silent.insert(id.clone());
                started
                    .send(serving)
                    .expect("the test waits for the command");
                let deadline = Instant::now() + PATIENT;
                while host.lock().silent.contains(&id) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
            }));
            call(
                &mut facade,
                &identified("POST", &path, r#"{"executable":"/bin/true"}"#),
            )
            .0
        })
    };
    let commanded = running
        .recv_timeout(PATIENT)
        .expect("the command is running");
    assert_eq!(
        host.asks_of(&id),
        1,
        "only the open was asked before the command ran"
    );
    sweep_until(&sweep, "the deny of the lapsed window", || {
        host.asks_of(&id) == 2
    });

    {
        let state = host.lock();
        let deny = &state.asks[1];
        assert!(deny.ended.is_none(), "the busy host has not answered");
        assert_ne!(
            deny.facade, commanded,
            "the deny was asked on a facade the command does not hold"
        );
    }
    assert!(!command.is_finished(), "the command is still running");
    let read = || {
        let mut facade = pool.acquire_timeout(PATIENT).expect("a facade");
        let (status, body) = call(&mut facade, &identified("GET", &network, ""));
        assert_eq!(status, 200);
        body["result"].clone()
    };
    let during = read();
    assert_eq!(
        (&during["window_id"], &during["current"]["egress"]),
        (&json!("call-1"), &json!("internet")),
        "an unanswered deny is not reported as a closed window"
    );

    host.release();
    assert_eq!(command.join().expect("the command's thread"), 200);
    sweep_until(&sweep, "the record of the answered deny", || {
        read()["window_id"].is_null()
    });
    assert!(!host.is_open(&id));
    assert_eq!(read()["current"]["egress"], json!("denied"));
}
