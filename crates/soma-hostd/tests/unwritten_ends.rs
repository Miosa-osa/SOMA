//! What becomes of a teardown whose end the ledger could not take.

#![cfg(unix)]

mod support;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use soma_hostd::{Phase, Runtime, testing::ProcessTable};
use support::{admission, instance, intent, ledger_dir, limits, open_with};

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

/// The machine is gone after the first destroy, so only the record is left to write.
#[test]
fn an_end_the_ledger_could_not_take_is_written_when_it_can_again() {
    type Prompt = fn(&support::TestRuntime);
    let prompts: [Prompt; 3] = [
        |runtime| assert!(runtime.destroy(instance(1)).expect("repeat").complete),
        |runtime| {
            let _ = runtime.pool().replenish();
        },
        |runtime| {
            let report = runtime.pool().reconcile().expect("reconcile");
            assert!(report.findings.is_empty(), "{report}");
        },
    ];
    for prompt in prompts {
        let dir = ledger_dir();
        let pool = open_with(dir.path(), &ProcessTable::new(), limits(1, 2), &admission());
        pool.replenish_blocking().expect("replenish");
        let runtime = Runtime::new(Arc::clone(&pool));
        runtime.launch(&intent(1)).expect("launch");

        let blocks = refuse_appends(dir.path(), 3);
        let receipt = runtime.destroy(instance(1)).expect("destroy");
        assert!(!receipt.complete);
        for block in blocks {
            std::fs::remove_dir(block).expect("out of the way");
        }

        prompt(&runtime);
        pool.wait_replenishment();
        let phase = pool.ledger().entries().expect("entries")[&receipt.worker].phase;
        assert_eq!(phase, Phase::Dead);
    }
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
