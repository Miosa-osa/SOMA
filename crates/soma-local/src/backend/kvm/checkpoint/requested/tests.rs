use super::{super::usage::tests::publish, *};

const NONE: CheckpointLimits = CheckpointLimits {
    max_count: None,
    max_bytes: None,
};

fn request(
    root: &Path,
    digit: &str,
    checkpoint: &str,
    limits: CheckpointLimits,
) -> Result<(), TenantCheckpointFailure> {
    let name = format!("{}.{}", digit.repeat(32), checkpoint.repeat(32));
    if !admit_in(root, &name, "one", limits)? {
        publish(root, digit, checkpoint);
    }
    settle_in(root, &name, "one", limits)
}

#[test]
fn only_checkpoints_the_tenant_asked_for_count() {
    let root = tempfile::tempdir().expect("root");
    let two = CheckpointLimits {
        max_count: Some(2),
        ..NONE
    };
    for (digit, tenant) in [("a", "one"), ("b", "two")] {
        let path = publish(root.path(), digit, "9");
        tenant::record(&path, || Some(tenant.to_owned())).expect("the platform's own");
    }
    request(root.path(), "a", "1", two).expect("the first");
    request(root.path(), "b", "2", two).expect("the second");
    assert_eq!(
        request(root.path(), "c", "3", two),
        Err(TenantCheckpointFailure::TooMany(2))
    );
    assert_eq!(
        request(root.path(), "a", "1", two),
        Ok(()),
        "a repeat finds the checkpoint it made"
    );
    request(root.path(), "c", "3", NONE).expect("no limit was sent");
    assert_eq!(
        request(root.path(), "c", "4", two),
        Err(TenantCheckpointFailure::TooMany(2)),
        "one taken without a limit counts once there is one"
    );
}

/// Its size is only known once it is taken, so the capture runs and is refused after it.
#[test]
fn the_total_size_is_held_to_its_limit() {
    let root = tempfile::tempdir().expect("root");
    let limits = CheckpointLimits {
        max_bytes: Some(3 << 19),
        ..NONE
    };
    request(root.path(), "a", "1", limits).expect("one MiB fits");
    assert_eq!(
        request(root.path(), "a", "2", limits),
        Err(TenantCheckpointFailure::TooLarge(3 << 19))
    );
    let refused = root
        .path()
        .join(format!("{}.{}", "a".repeat(32), "2".repeat(32)));
    let directory = tenant::open(&refused).expect("opened").expect("there");
    assert!(!is_marked(&directory).expect("read"), "it does not count");
}

/// Two attempts of one request found nothing published. The first ends over the limit and lets the
/// lock go, a checkpoint is discarded, and the second finds room for what both captured.
#[test]
fn a_refused_attempt_leaves_a_checkpoint_the_next_one_answered_with() {
    let root = tempfile::tempdir().expect("root");
    let limits = CheckpointLimits {
        max_bytes: Some(3 << 19),
        ..NONE
    };
    request(root.path(), "a", "1", limits).expect("one MiB fits");
    for answered in [false, true] {
        let path = publish(root.path(), "a", "2");
        let receipt: CheckpointReceipt =
            serde_json::from_slice(&std::fs::read(path.join(RECEIPT)).expect("receipt"))
                .expect("JSON");
        let name = name(&receipt.instance_id, &receipt.checkpoint_id);
        let settle = || settle_in(root.path(), &name, "one", limits);
        assert_eq!(settle(), Err(TenantCheckpointFailure::TooLarge(3 << 19)));
        if answered {
            let other = format!("{}.{}", "a".repeat(32), "1".repeat(32));
            std::fs::remove_dir_all(root.path().join(other)).expect("discarded");
            settle().expect("the second attempt");
        }

        take_back_in(root.path(), &receipt).expect("taken back");

        assert_eq!(path.exists(), answered);
        let gone = settle_in(root.path(), &name, "one", NONE);
        let unconfirmed = Err(CheckpointFailure::Unconfirmed.into());
        assert_eq!(gone, if answered { Ok(()) } else { unconfirmed });
    }
}
