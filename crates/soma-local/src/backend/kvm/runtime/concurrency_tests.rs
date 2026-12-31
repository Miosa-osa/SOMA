//! High worker-pool counts and concurrent fork/launch bursts do not exhaust `soma-hostd`.
//!
//! Previously each `Ownership::HostRuntime` held an idle persistent `HostClient` connection for
//! the lifetime of its facade worker or primed machine host. With `--workers 1024` plus a primed
//! pool, `soma-hostd`'s 1024-connection ceiling was saturated at startup, leaving the top of the
//! LIFO facade pool with dead sockets and failing concurrent `fork()` launches and rollbacks with
//! `Unavailable` and `CleanupFailure`.

use std::{
    fs,
    sync::{Arc, Barrier},
    thread,
    time::Duration,
};

use super::*;

fn numbered_instance(index: usize) -> InstanceId {
    InstanceId::new(format!("{index:08x}{index:024x}")).expect("hex instance id")
}

fn burst_limits() -> Limits {
    Limits {
        min: 4,
        target: 32,
        max: 64,
        replenish_concurrency: 32,
        claim_deadline: Duration::from_secs(5),
        construction_deadline: Duration::from_secs(5),
        exhausted: ExhaustedBehavior::ConstructInline,
        binding_limit: 256,
    }
}

#[test]
fn resolved_ownerships_beyond_old_connection_ceiling_serve_concurrent_launches() {
    let host = Host::serve_with_limits(burst_limits());
    // Exceed the former 1024-connection ceiling (1024 API workers + 64 primed hosts + live VMs).
    let total_handles = 1100;
    let handles: Vec<Ownership> = (0..total_handles).map(|_| host.connect()).collect();

    let open_fds = fs::read_dir("/proc/self/fd")
        .expect("read /proc/self/fd")
        .count();
    assert!(
        open_fds < total_handles / 2,
        "resolved Ownership handles must not hold persistent hostd sockets (open_fds={open_fds})"
    );

    // Exercise the tail handles (the exact LIFO top-of-pool slots that previously held closed
    // sockets) under a simultaneous 16-way burst simulating parallel fork() launches + cleanup.
    let workers = 16;
    let rounds = 2;
    let handles = Arc::new(handles);
    let barrier = Arc::new(Barrier::new(workers));
    let mut joins = Vec::with_capacity(workers);

    for worker in 0..workers {
        let handles = Arc::clone(&handles);
        let barrier = Arc::clone(&barrier);
        joins.push(thread::spawn(move || {
            let owner = &handles[total_handles - 1 - worker];
            for round in 0..rounds {
                let id = numbered_instance(0x1000 + round * workers + worker);
                barrier.wait();
                owner.register(&id, attempt(&id)).unwrap_or_else(|kind| {
                    panic!("worker {worker} round {round} register: {kind:?}")
                });
                assert!(
                    owner.is_live(&id),
                    "worker {worker} round {round} expected live"
                );
                assert_eq!(
                    owner.release(&id),
                    Ok(true),
                    "worker {worker} round {round} release failed"
                );
                assert!(
                    !owner.is_live(&id),
                    "worker {worker} round {round} still live after release"
                );
            }
        }));
    }

    for join in joins {
        join.join().expect("worker thread completed");
    }
    // Keep every resolved handle live for the full concurrent burst.
    assert_eq!(handles.len(), total_handles);
}
