//! What a restarted daemon concludes from the boot and the shape its Instances were launched under.

#![cfg(unix)]

mod support;

use std::{path::Path, sync::Arc};

use soma_hostd::{
    Admission, BootMark, CapacityRejection, ClaimError, Gate, InstanceError, Launched, Liveness,
    MachineShape, Pool, PoolAdmission, PoolKey, ReconcileDisposition, Runtime,
    testing::{InProcessBroker, InProcessLauncher, ProcessTable},
};
use support::{
    TestPool, admission, harness, host_profile, instance, intent, key, limits, op, shape,
};

/// A daemon of a fresh process: its launcher knows no worker of the one before it.
fn restarted(
    dir: &Path,
    boot: Option<BootMark>,
    memory: u64,
    admission: &Arc<Admission>,
) -> Arc<TestPool> {
    let mut key: PoolKey = key();
    key.memory.guest_bytes = memory;
    let shape = MachineShape {
        guest_memory_bytes: memory,
        ..shape().into_shape()
    };
    Arc::new(
        Pool::open(
            key,
            limits(1, 4),
            InProcessLauncher::new(ProcessTable::new()).booted(boot),
            InProcessBroker::new(),
            PoolAdmission::new(Arc::clone(admission), shape.validate().expect("shape")),
            dir,
        )
        .expect("pool"),
    )
}

const MEMORY: u64 = 512 << 20;

/// No machine survives a reboot, so its Instances may be started again; within one boot, or when a
/// boot cannot be named, an Instance nothing proves dead keeps its owner.
#[test]
fn a_reboot_ends_every_running_instance_and_a_restart_within_the_boot_ends_none() {
    let (first, other) = (BootMark::of("first"), BootMark::of("other"));
    for (launched, now, gone) in [
        (Some(first), Some(first), false),
        (Some(first), None, false),
        (None, Some(other), false),
        (Some(first), Some(other), true),
    ] {
        let dir = support::ledger_dir();
        let pool = restarted(dir.path(), launched, MEMORY, &admission());
        pool.replenish_blocking().expect("replenish");
        let runtime = Runtime::new(Arc::clone(&pool));
        assert!(matches!(
            runtime.launch(&intent(1)).expect("launch"),
            Launched::Live(_)
        ));
        drop((runtime, pool));

        let counted = admission();
        let pool = restarted(dir.path(), now, MEMORY, &counted);
        let report = pool.reconcile().expect("reconcile");
        assert_eq!(report.counts().2, usize::from(!gone), "{report}");
        assert_eq!(counted.usage().residents, u64::from(!gone));
        pool.replenish_blocking().expect("replenish");
        let runtime = Runtime::new(Arc::clone(&pool));
        let mut again = intent(1);
        again.operation = op(2);
        let started = runtime.launch(&again);
        if gone {
            assert!(
                report
                    .findings
                    .iter()
                    .any(|finding| finding.liveness == Some(Liveness::Gone) && finding.complete)
            );
            assert!(matches!(started, Ok(Launched::Live(_))));
            assert_eq!(runtime.list(None).instances, vec![instance(1)]);
        } else {
            assert!(matches!(started, Err(InstanceError::Occupied { .. })));
        }
    }
}

/// An Instance launched with much memory is not counted at the little a restart was configured
/// with, and one the smaller profile has no room for is counted all the same.
#[test]
fn a_kept_instance_is_counted_at_the_shape_it_was_launched_with() {
    const LARGE: u64 = 8 << 30;
    let dir = support::ledger_dir();
    let first = restarted(dir.path(), None, LARGE, &admission());
    for n in 1..=2 {
        first.replenish_blocking().expect("replenish");
        Runtime::new(Arc::clone(&first))
            .launch(&intent(n))
            .expect("launch");
    }
    drop(first);

    let mut profile = host_profile();
    let overhead = profile.memory.overhead.bytes_per_instance;
    // Room for one of the two and, beside it, for many of the small ones.
    profile.memory.total_bytes = profile.memory.reserved_bytes + LARGE + (4 << 30);
    let counted = Arc::new(Admission::new(
        profile.validate().expect("profile"),
        soma_hostd::SingleNode,
    ));
    let second = restarted(dir.path(), None, MEMORY, &counted);
    let report = second.reconcile().expect("reconcile");
    let kept = report
        .findings
        .iter()
        .filter(|finding| finding.disposition == ReconcileDisposition::Retained);
    assert!(kept.clone().all(|finding| finding.capacity_restored));
    assert_eq!(kept.count(), 2);
    assert_eq!(counted.usage().guaranteed_bytes, 2 * (LARGE + overhead));
    assert_eq!(counted.usage().launches, 0);

    second.replenish_blocking().expect("replenish");
    let refused = second
        .claim(op(3), intent(3).fingerprint())
        .err()
        .expect("no room beside the two");
    assert!(
        matches!(
            refused,
            ClaimError::Capacity(CapacityRejection {
                gate: Gate::HostMemory,
                ..
            })
        ),
        "{refused:?}"
    );
    let runtime = Runtime::new(Arc::clone(&second));
    runtime.destroy(instance(1)).expect("destroy");
    let claim = second
        .claim(op(4), intent(4).fingerprint())
        .expect("room beside one");
    let small = MEMORY + overhead;
    assert_eq!(counted.usage().guaranteed_bytes, LARGE + overhead + small);
    runtime.destroy(instance(2)).expect("destroy");
    assert_eq!(counted.usage().guaranteed_bytes, small);
    drop(claim);
    assert_eq!(counted.usage().guaranteed_bytes, 0);
}

/// A ledger with no shape for a kept Instance, or one that cannot be read, says so instead of
/// claiming to have sized it, and stops nothing.
#[test]
fn a_kept_instance_of_unknown_size_is_reported_as_such() {
    for damaged in [false, true] {
        let first = harness(limits(1, 2));
        first.pool.replenish_blocking().expect("replenish");
        first.runtime.launch(&intent(1)).expect("launch");
        let dir = first.dir;
        drop((first.runtime, first.pool));
        for entry in std::fs::read_dir(dir.path()).expect("ledger") {
            let path = entry.expect("entry").path();
            if path.extension().is_some_and(|kind| kind == "shape") {
                if damaged {
                    std::fs::write(path, b"cut").expect("a damaged shape");
                } else {
                    std::fs::remove_file(path).expect("a ledger of a build that kept no shapes");
                }
            }
        }

        let counted = admission();
        let second = restarted(dir.path(), BootMark::current(), 2 * MEMORY, &counted);
        let report = second.reconcile().expect("reconcile");
        assert!(report.findings.iter().any(|finding| {
            finding.disposition == ReconcileDisposition::Retained && !finding.capacity_restored
        }));
        assert!(report.to_string().contains("unknown size"), "{report}");
        assert_eq!(counted.usage().residents, 1);
    }
}
