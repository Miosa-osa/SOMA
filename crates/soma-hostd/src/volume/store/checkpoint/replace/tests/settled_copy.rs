//! A restore that is settled while the store still copies its checkpoint.

use super::{
    unanswered::{Host, ORIGINAL, operation},
    *,
};

/// A copy outlives the worker that asked for it. Its restore was settled while it ran, and the
/// stage it left afterwards kept the volume busy although nobody would ever finish it.
#[test]
fn a_restore_settled_while_its_checkpoint_is_copied_leaves_the_volume_free() {
    let mut host = Host::new();
    drop(private(&host.directory().join(VOLUME_FILE), ORIGINAL));
    let saved = host.root.path().join("saved.img");
    private(&saved, b"").set_len(1 << 30).unwrap();
    // The digest of a saved disk nothing was written to.
    let mut digest = Sha256::new();
    digest.update(b"soma.sparse.sha256.v1\0");
    digest.update((1_u64 << 30).to_le_bytes());
    host.request.checkpoint.digest = RequestFingerprint::new(digest.finalize().into()).unwrap();
    let (store, instance) = (host.open(), host.request.checkpoint.source);
    let settlements: [&dyn Fn(); 2] = [
        &|| {
            store
                .settle_workspace_restore(instance, host.request.operation)
                .unwrap();
        },
        &|| store.reconcile_workspace_restore(&host.request).unwrap(),
    ];
    for settle in settlements {
        let staged = store.stage_workspace_from(&host.request, || {
            settle();
            private_file(&saved, false)
        });
        assert_eq!(staged.err(), Some(VolumeError::ChangedIntent));
        assert!(!host.restore().exists());
        store.binding(instance).unwrap();
        host.detach(&store, 21);
    }
    // The settled restore may be sent again, and one that is not settled is staged as ever.
    store
        .stage_workspace_from(&host.request, || {
            store
                .settle_workspace_restore(instance, operation(9))
                .unwrap();
            private_file(&saved, false)
        })
        .unwrap();
    assert!(host.restore().join(VOLUME_FILE).is_file());
}
