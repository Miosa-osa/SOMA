//! What a teardown leaves to the ledger, to a reconciliation beside it, and to host capacity.

#![cfg(unix)]

mod support;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use soma_hostd::{
    Admission, AssignedResources, AssignmentIntent, BootMark, ConstructFault, DestroyOutcome,
    Liveness, Phase, Pool, PoolAdmission, PoolKey, ResourceBroker, ResourceFault, ResourceLiveness,
    ResourceRefs, ResourceRelease, Runtime, SingleNode, WorkerId, WorkerIdentity, WorkerLauncher,
    testing::{
        InProcessBroker, InProcessHandle, InProcessLauncher, ProcessTable, SterileResources,
    },
};
use support::{
    admission, host_profile, instance, intent, key, ledger_dir, limits, op, open_with, shape,
};

type Interruption = Box<dyn FnOnce() + Send>;

/// A launcher that runs one closure when a reconciliation asks for the boot, which it does after
/// it listed the ledger and before it decides about any worker.
struct Interrupted {
    inner: InProcessLauncher,
    next: Arc<Mutex<Option<Interruption>>>,
}

impl WorkerLauncher for Interrupted {
    type Handle = InProcessHandle;

    fn construct(
        &self,
        key: &PoolKey,
        worker: WorkerId,
        budget: Duration,
    ) -> Result<Self::Handle, ConstructFault> {
        self.inner.construct(key, worker, budget)
    }

    fn probe(&self, identity: WorkerIdentity) -> Liveness {
        self.inner.probe(identity)
    }

    fn boot(&self) -> Option<BootMark> {
        let interruption = self.next.lock().expect("lock").take();
        if let Some(run) = interruption {
            run();
        }
        self.inner.boot()
    }

    fn terminate(&self, identity: WorkerIdentity) -> DestroyOutcome {
        self.inner.terminate(identity)
    }
}

#[test]
fn a_destroy_during_a_reconciliation_leaves_a_ledger_every_later_start_reads() {
    let dir = ledger_dir();
    let table = ProcessTable::new();
    let next = Arc::new(Mutex::new(None));
    let pool = Arc::new(
        Pool::open(
            key(),
            limits(1, 2),
            Interrupted {
                inner: InProcessLauncher::new(Arc::clone(&table)),
                next: Arc::clone(&next),
            },
            InProcessBroker::new(),
            PoolAdmission::new(admission(), shape()),
            dir.path(),
        )
        .expect("pool"),
    );
    pool.replenish_blocking().expect("replenish");
    let runtime = Arc::new(Runtime::new(Arc::clone(&pool)));
    runtime.launch(&intent(1)).expect("launch");

    let (destroying, replenishing) = (Arc::clone(&runtime), Arc::clone(&pool));
    let interruption: Interruption = Box::new(move || {
        destroying.destroy(instance(1)).expect("destroy");
        // Building the next workers drops the slot of the one that is gone.
        replenishing.replenish_blocking().expect("replenish");
    });
    *next.lock().expect("lock") = Some(interruption);
    let report = pool.reconcile().expect("reconcile");
    assert!(next.lock().expect("lock").is_none(), "the destroy ran");
    assert!(report.findings.is_empty(), "{report}");
    assert!(pool.ledger().entries().is_ok());

    drop((runtime, pool));
    let restarted = open_with(dir.path(), &table, limits(1, 2), &admission());
    restarted.reconcile().expect("the next start reads it");
}

/// A broker that notes the memory still counted while it releases, and may fail to finish.
struct Witness {
    inner: InProcessBroker,
    admission: Arc<Admission>,
    counted: Arc<AtomicU64>,
    leaves: Arc<AtomicBool>,
}

impl ResourceBroker for Witness {
    type Sterile = SterileResources;

    fn prepare(
        &self,
        key: &PoolKey,
        worker: WorkerId,
        budget: Duration,
    ) -> Result<(Self::Sterile, ResourceRefs), ResourceFault> {
        self.inner.prepare(key, worker, budget)
    }

    fn assign(
        &self,
        sterile: Self::Sterile,
        intent: &AssignmentIntent,
    ) -> Result<AssignedResources, ResourceFault> {
        self.inner.assign(sterile, intent)
    }

    fn release_sterile(&self, sterile: Self::Sterile) -> ResourceRelease {
        ResourceRelease {
            complete: !self.leaves.load(Ordering::Acquire),
            ..self.inner.release_sterile(sterile)
        }
    }

    fn release(&self, refs: &ResourceRefs) -> ResourceRelease {
        self.counted
            .store(self.admission.usage().residents, Ordering::Release);
        ResourceRelease {
            complete: !self.leaves.load(Ordering::Acquire),
            ..self.inner.release(refs)
        }
    }

    fn verify(&self, refs: &ResourceRefs) -> ResourceLiveness {
        self.inner.verify(refs)
    }
}

#[test]
fn capacity_returns_only_after_a_teardown_that_left_nothing() {
    for leaves in [false, true] {
        let dir = ledger_dir();
        let host = admission();
        let (counted, incomplete) = (
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(leaves)),
        );
        let pool = Arc::new(
            Pool::open(
                key(),
                limits(1, 2),
                InProcessLauncher::new(ProcessTable::new()),
                Witness {
                    inner: InProcessBroker::new(),
                    admission: Arc::clone(&host),
                    counted: Arc::clone(&counted),
                    leaves: Arc::clone(&incomplete),
                },
                PoolAdmission::new(Arc::clone(&host), shape()),
                dir.path(),
            )
            .expect("pool"),
        );
        pool.replenish_blocking().expect("replenish");
        let runtime = Runtime::new(Arc::clone(&pool));
        runtime.launch(&intent(1)).expect("launch");

        let receipt = runtime.destroy(instance(1)).expect("destroy");
        assert_eq!(receipt.complete, !leaves);
        assert_eq!(
            counted.load(Ordering::Acquire),
            1,
            "a machine being torn down is still counted"
        );
        assert_eq!(host.usage().residents, u64::from(leaves));
    }
}

#[test]
fn a_claim_whose_teardown_left_something_gives_its_launch_slot_back() {
    let dir = ledger_dir();
    let mut profile = host_profile();
    profile.limits.concurrent_launches = 1;
    let host = Arc::new(Admission::new(
        profile.validate().expect("profile"),
        SingleNode,
    ));
    let pool = Pool::open(
        key(),
        limits(2, 3),
        InProcessLauncher::new(ProcessTable::new()),
        Witness {
            inner: InProcessBroker::new(),
            admission: Arc::clone(&host),
            counted: Arc::default(),
            leaves: Arc::new(AtomicBool::new(true)),
        },
        PoolAdmission::new(Arc::clone(&host), shape()),
        dir.path(),
    )
    .expect("pool");
    pool.replenish_blocking().expect("replenish");

    // A grant dropped before its transfer: its Launch never finished.
    drop(pool.claim(op(1), intent(1).fingerprint()).expect("claim"));
    let usage = host.usage();
    assert_eq!((usage.launches, usage.residents), (0, 1));
    pool.claim(op(2), intent(2).fingerprint())
        .expect("no Launch is in progress, so another one is admitted");
}

/// Makes the next `count` appends of the ledger in `dir` fail, until what it returns is removed.
fn refuse_appends(dir: &Path, count: u64) -> Vec<PathBuf> {
    let last = std::fs::read_dir(dir)
        .expect("ledger")
        .filter_map(|entry| {
            let name = entry.expect("entry").file_name();
            u64::from_str_radix(name.to_str()?.strip_suffix(".rec")?, 16).ok()
        })
        .max()
        .expect("records");
    (last + 1..=last + count)
        .map(|seq| {
            // A directory where the record is staged, which no privilege can write as a file.
            let staged = dir.join(format!("{seq:016x}.tmp"));
            std::fs::create_dir(&staged).expect("in the way");
            staged
        })
        .collect()
}

#[test]
fn a_destroyed_instance_stays_destroyed_across_a_restart_or_is_not_reported_complete() {
    // One append that fails, and then every one the destroy makes.
    for (failures, recorded) in [(1, true), (3, false)] {
        let dir = ledger_dir();
        let pool = open_with(dir.path(), &ProcessTable::new(), limits(1, 2), &admission());
        pool.replenish_blocking().expect("replenish");
        let runtime = Runtime::new(Arc::clone(&pool));
        runtime.launch(&intent(1)).expect("launch");

        let blocks = refuse_appends(dir.path(), failures);
        let receipt = runtime.destroy(instance(1)).expect("destroy");
        assert_eq!(receipt.complete, recorded);
        assert_eq!(runtime.destroy(instance(1)), Ok(receipt), "a repeat agrees");
        for block in blocks {
            std::fs::remove_dir(block).expect("out of the way");
        }

        // A restarted daemon has an empty process table, so it keeps whatever still runs on record.
        drop((runtime, pool));
        let restarted = open_with(dir.path(), &ProcessTable::new(), limits(1, 2), &admission());
        let report = restarted.reconcile().expect("reconcile");
        assert_eq!(report.findings.is_empty(), recorded, "{report}");
        let phase = restarted.ledger().entries().expect("entries")[&receipt.worker].phase;
        assert_eq!(phase == Phase::Dead, recorded);
    }
}
