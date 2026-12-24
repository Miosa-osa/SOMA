//! Pool lifecycle, burst fallback, and graceful EOF retirement tests for primed jailed hosts.

use std::{
    io::BufReader,
    os::fd::OwnedFd,
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Barrier},
    thread,
};

use super::{
    Desired, PrimedKey, SterileHost, locked, pool, refill::admit, retire::retire_surplus,
    set_desired, spawn::retire, take, tests::SERIAL,
};

fn key(reference: &str) -> PrimedKey {
    PrimedKey {
        reference: reference.to_owned(),
        generation_id: soma::GenerationId::new(format!("sha256:{}", "cd".repeat(32)))
            .expect("canonical generation id"),
        memory_mib: 2048,
    }
}

fn fresh() -> std::sync::MutexGuard<'static, ()> {
    let guard = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for stale in std::mem::take(&mut *locked(&pool().available)) {
        retire(stale);
    }
    *locked(&pool().desired) = Desired::default();
    guard
}

/// Spawns a stand-in primed machine-host whose stdin is `child_input`, stdout is piped (`output:
/// Some(...)`), and which removes `sentinel` on stdin EOF (modeling `Drop for PrimedJailed`
/// reconciling a jail cgroup leaf and empty jail root).
fn primed_stand_in(sentinel: &PathBuf, primed: Option<PrimedKey>) -> SterileHost {
    std::fs::write(sentinel, b"live-jail-leaf").expect("create sentinel");
    let (handoff, child_input) = UnixStream::pair().expect("socket pair");
    let mut child = Command::new("sh")
        .args(["-c", "cat >/dev/null; rm -f \"$1\"", "sh"])
        .arg(sentinel)
        .stdin(Stdio::from(OwnedFd::from(child_input)))
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn stand-in");
    let output = BufReader::new(child.stdout.take().expect("piped stdout"));
    SterileHost {
        child,
        handoff,
        output: Some(output),
        primed,
    }
}

#[test]
fn retiring_a_primed_host_closes_handoff_for_clean_jail_teardown_before_kill() {
    let _serial = fresh();
    let sentinel = std::env::temp_dir().join(format!(
        "soma-jailed-retire-sentinel-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    locked(&pool().available).push(primed_stand_in(&sentinel, Some(key("node:22"))));
    assert!(
        sentinel.exists(),
        "sentinel exists while primed host is parked"
    );

    // Shrinking the desired set to empty must retire the primed host via stdin EOF so its Drop
    // handler removes the sentinel (jail cgroup leaf / root) rather than dying abruptly to SIGKILL.
    set_desired(Vec::new(), 0);
    assert_eq!(retire_surplus(), 1);
    assert!(
        !sentinel.exists(),
        "primed host must receive stdin EOF and complete cleanup before any SIGKILL"
    );
}

#[test]
fn rejecting_a_late_primed_build_in_admit_performs_clean_teardown() {
    let _serial = fresh();
    let sentinel = std::env::temp_dir().join(format!(
        "soma-jailed-admit-sentinel-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let k = key("ubuntu:24.04");
    set_desired(Vec::new(), 0);
    let built = primed_stand_in(&sentinel, Some(k.clone()));
    assert!(!admit(built, Some(&k)), "unwanted target must be rejected");
    assert!(
        !sentinel.exists(),
        "rejected primed build must clean up gracefully on EOF"
    );
}

#[test]
fn burst_exceeding_primed_pool_depth_claims_all_primed_and_cleanly_misses_excess() {
    const PRIMED: usize = 4;
    const BURST: usize = 12;
    let _serial = fresh();
    let k = key("node:22");

    let sentinels: Vec<PathBuf> = (0..PRIMED)
        .map(|i| {
            std::env::temp_dir().join(format!(
                "soma-burst-sentinel-{i}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ))
        })
        .collect();
    {
        let mut available = locked(&pool().available);
        for sentinel in &sentinels {
            available.push(primed_stand_in(sentinel, Some(k.clone())));
        }
    }

    let start = Arc::new(Barrier::new(BURST));
    let workers: Vec<_> = (0..BURST)
        .map(|_| {
            let start = Arc::clone(&start);
            let k = k.clone();
            thread::spawn(move || {
                start.wait();
                let claimed = take(&k, false);
                let hit = claimed.as_ref().is_some_and(|host| host.primed.is_some());
                if let Some(host) = claimed {
                    retire(host);
                }
                hit
            })
        })
        .collect();

    let mut hits = 0_usize;
    let mut misses = 0_usize;
    for worker in workers {
        if worker
            .join()
            .expect("burst claimer finishes without deadlock")
        {
            hits += 1;
        } else {
            misses += 1;
        }
    }
    assert_eq!(hits, PRIMED, "all primed slots are claimed exactly once");
    assert_eq!(
        misses,
        BURST - PRIMED,
        "slots beyond pool depth cleanly fall back to cold launch"
    );
    assert!(locked(&pool().available).is_empty());
    for sentinel in &sentinels {
        assert!(!sentinel.exists(), "every claimed stand-in cleaned up");
    }
}
