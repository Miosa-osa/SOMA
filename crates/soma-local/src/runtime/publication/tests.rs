use std::sync::atomic::{AtomicBool, Ordering};

use soma::{
    GenerationId, LaunchMachineRequest, MachineName, MachineShape, OciImage, OperationId,
    TerminalStatus,
};

use super::*;
use crate::{
    CheckpointFailure, CheckpointReceipt, FileStateStore,
    test_support::{
        TempRoot,
        engine::{Mode, TestBackend},
    },
};

type Runtime = Engine<TestBackend, FileStateStore>;

fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

fn owner() -> MachineName {
    MachineName::parse("owner").expect("name")
}

/// A runtime of its own on `root`, as each process of a host has.
fn runtime(root: &TempRoot) -> Runtime {
    Engine::with_state_store(
        TestBackend::new(Mode::Happy).0,
        FileStateStore::open(root.path()).expect("store"),
    )
}

/// A running Instance that `owner` owns, and the receipt of a backup of it.
fn owned(root: &TempRoot) -> CheckpointReceipt {
    let instance_id = InstanceId::new("2".repeat(32)).expect("instance");
    let request = LaunchMachineRequest::new(
        operation('1'),
        instance_id.clone(),
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    )
    .with_name(owner());
    runtime(root).launch_machine(request).expect("launch");
    let digest = format!("sha256:{}", "ab".repeat(32));
    CheckpointReceipt {
        instance_id,
        checkpoint_id: operation('c'),
        generation_id: GenerationId::new(digest.clone()).expect("generation"),
        state_digest: digest.clone(),
        memory_digest: digest,
        memory_bytes: 1,
        overlay_bytes: 0,
        overlay_digest: None,
        volume: None,
    }
}

fn destroy(receipt: &CheckpointReceipt) -> DestroyMachineRequest {
    DestroyMachineRequest::new(operation('d'), receipt.instance_id.clone())
}

/// Between the last look of the destroy and the record it writes, an import used to publish for
/// an Instance that was then gone.
#[test]
fn an_import_that_commits_as_its_instance_is_destroyed_publishes_nothing() {
    let root = TempRoot::new("import-destroy");
    let receipt = owned(&root);
    let published = AtomicBool::new(false);
    let last_look = std::sync::Barrier::new(2);

    let (destroyed, imported) = std::thread::scope(|scope| {
        let import = scope.spawn(|| {
            last_look.wait();
            publish_owned(&mut runtime(&root), root.path(), &owner(), &receipt, || {
                published.store(true, Ordering::SeqCst);
                Ok(())
            })
        });
        let mut looks = 0;
        let destroyed = destroy_unless_published(
            &mut runtime(&root),
            Some(root.path()),
            destroy(&receipt),
            || {
                looks += 1;
                let kept = published.load(Ordering::SeqCst);
                if looks == 2 {
                    last_look.wait();
                    // Long enough for an import that nothing holds back to publish.
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
                Ok(kept)
            },
        );
        (destroyed, import.join().expect("the import ends"))
    });

    let destroyed = destroyed.expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Destroyed
    );
    assert_eq!(imported, Err(CheckpointFailure::NotFound));
    assert!(!published.load(Ordering::SeqCst));
}

#[test]
fn an_import_that_commits_before_the_destroy_looks_keeps_the_record() {
    let root = TempRoot::new("import-before-destroy");
    let receipt = owned(&root);
    let mut published = false;
    publish_owned(&mut runtime(&root), root.path(), &owner(), &receipt, || {
        published = true;
        Ok(())
    })
    .expect("its owner is recorded");
    let destroyed = destroy_unless_published(
        &mut runtime(&root),
        Some(root.path()),
        destroy(&receipt),
        || Ok(published),
    )
    .expect("destroy");
    assert_eq!(
        destroyed.receipt().terminal_status(),
        &TerminalStatus::Stopped
    );
    assert_eq!(
        runtime(&root).restore_owner(&receipt.instance_id),
        Ok(Some(owner()))
    );
}
