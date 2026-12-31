//! Concurrency, burst speedup, cancellation, and cleanup tests for bounded parallel sterile refill.

use std::{
    os::unix::net::UnixStream,
    process::{Command, Stdio},
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    Builder, PrimedKey, SterileHost, Wanted, locked, pool,
    refill::{
        DEFAULT_REFILL_CONCURRENCY, MAX_REFILL_CONCURRENCY, parse_concurrency, refill_pass_with,
        request_shutdown,
    },
    set_desired,
    spawn::terminate,
    tests::SERIAL,
};

fn key(reference: &str) -> PrimedKey {
    PrimedKey {
        reference: reference.to_owned(),
        generation_id: soma::GenerationId::new(format!("sha256:{}", "cd".repeat(32)))
            .expect("canonical generation id"),
        memory_mib: 2048,
    }
}

fn stand_in_host(primed: Option<PrimedKey>) -> SterileHost {
    let (handoff, _peer) = UnixStream::pair().expect("socket pair");
    let child = Command::new("sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("sleep starts");
    SterileHost {
        child,
        handoff,
        output: None,
        primed,
    }
}

fn fresh_pool() -> std::sync::MutexGuard<'static, ()> {
    let guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    request_shutdown();
    for mut stale in std::mem::take(&mut *locked(&pool().available)) {
        terminate(&mut stale.child);
    }
    *locked(&pool().desired) = super::Desired::default();
    guard
}

fn drain_pool() {
    for mut host in std::mem::take(&mut *locked(&pool().available)) {
        terminate(&mut host.child);
    }
}

#[test]
fn concurrency_configuration_defaults_and_clamps_bounds() {
    assert_eq!(parse_concurrency(None), DEFAULT_REFILL_CONCURRENCY);
    assert_eq!(parse_concurrency(Some("")), DEFAULT_REFILL_CONCURRENCY);
    assert_eq!(parse_concurrency(Some("abc")), DEFAULT_REFILL_CONCURRENCY);
    assert_eq!(parse_concurrency(Some("0")), 1);
    assert_eq!(parse_concurrency(Some("1")), 1);
    assert_eq!(parse_concurrency(Some("4")), 4);
    assert_eq!(parse_concurrency(Some("999")), MAX_REFILL_CONCURRENCY);
}

#[test]
fn parallel_refill_respects_max_concurrency_and_fills_faster_under_burst() {
    const TOTAL: usize = 9; // 1 initial probe + 8 burst builds (2 waves of 4)
    const MAX_CONC: usize = 4;
    const BUILD_DELAY: Duration = Duration::from_millis(60);
    let _serial = fresh_pool();

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let builder: Builder = {
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        Arc::new(move || {
            let now_active = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now_active, Ordering::SeqCst);
            thread::sleep(BUILD_DELAY);
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(stand_in_host(Some(key("burst:1"))))
        })
    };

    set_desired(
        vec![Wanted {
            key: key("burst:1"),
            build: builder,
            count: TOTAL,
        }],
        0,
    );

    let cancel = AtomicBool::new(false);
    let began = Instant::now();
    let kept = refill_pass_with(MAX_CONC, &cancel);
    let parallel_elapsed = began.elapsed();

    assert_eq!(kept, TOTAL);
    assert_eq!(locked(&pool().available).len(), TOTAL);
    let observed_peak = peak.load(Ordering::SeqCst);
    assert!(
        observed_peak >= 2,
        "expected parallel refill to overlap builds, observed peak={observed_peak}"
    );
    assert!(
        observed_peak <= MAX_CONC,
        "observed peak={observed_peak} exceeded concurrency bound {MAX_CONC}"
    );
    // Sequential 9 * 60ms = 540ms; parallel 1 probe + 2 waves of 4 = ~180ms.
    let threshold = BUILD_DELAY.saturating_mul(u32::try_from(TOTAL).expect("fits u32") - 2);
    assert!(
        parallel_elapsed < threshold,
        "parallel burst refill ({parallel_elapsed:?}) was not faster than sequential"
    );
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(locked(&pool().desired).targets[0].in_flight, 0);
    drain_pool();
}

#[test]
fn cancellation_mid_burst_stops_claiming_and_leaks_zero_processes() {
    const TARGET: usize = 12;
    const CONCURRENCY: usize = 3;
    let _serial = fresh_pool();

    // Pre-mark the shape as already proven so all 3 workers launch concurrently on wave 1.
    let started = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Barrier::new(CONCURRENCY + 1));
    let (done_tx, done_rx) = mpsc::channel::<u32>();
    let done_tx = Arc::new(Mutex::new(done_tx));
    let cancel = Arc::new(AtomicBool::new(false));
    let pids = Arc::new(Mutex::new(Vec::<u32>::new()));

    let builder: Builder = {
        let started = Arc::clone(&started);
        let gate = Arc::clone(&gate);
        let done_tx = Arc::clone(&done_tx);
        let pids = Arc::clone(&pids);
        Arc::new(move || {
            let host = stand_in_host(Some(key("cancel:1")));
            let pid = host.child.id();
            pids.lock().expect("pids").push(pid);
            if started.fetch_add(1, Ordering::SeqCst) < CONCURRENCY {
                let _ = done_tx.lock().expect("tx").send(pid);
                gate.wait();
            }
            Ok(host)
        })
    };

    set_desired(
        vec![Wanted {
            key: key("cancel:1"),
            build: builder,
            count: TARGET,
        }],
        0,
    );
    locked(&pool().desired).targets[0].ever_succeeded = true;

    let pass = {
        let cancel = Arc::clone(&cancel);
        thread::spawn(move || refill_pass_with(CONCURRENCY, &cancel))
    };

    // Wait until all 3 concurrent workers are actively inside wave 1.
    for _ in 0..CONCURRENCY {
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("wave-1 worker started");
    }

    // Cancel and shrink target to 0 while wave 1 is in flight.
    cancel.store(true, Ordering::Release);
    set_desired(vec![], 0);
    gate.wait();

    let kept = pass.join().expect("refill pass joins cleanly");
    assert_eq!(kept, 0, "shrunk builds must not be admitted");
    assert!(locked(&pool().available).is_empty());
    assert_eq!(
        started.load(Ordering::SeqCst),
        CONCURRENCY,
        "cancelled refill must not claim additional waves beyond the in-flight wave"
    );
    for pid in pids.lock().expect("pids").iter() {
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "late host pid={pid} must be terminated and reaped"
        );
    }
}
