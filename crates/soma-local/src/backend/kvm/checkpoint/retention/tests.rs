use std::{fs, os::unix::fs::PermissionsExt as _};

use soma::{GenerationId, InstanceId, OperationId};

use super::{has_published_in, published_in};

fn publish(root: &std::path::Path, instance: &str, operation: &str, digest: &str) {
    let directory = root.join(format!("{instance}.{operation}"));
    fs::create_dir(&directory).expect("publication");
    let receipt = serde_json::json!({
        "instance_id": instance,
        "checkpoint_id": operation,
        "generation_id": format!("sha256:{}", "1".repeat(64)),
        "state_digest": digest,
        "memory_digest": format!("sha256:{}", "2".repeat(64)),
        "memory_bytes": 4096,
        "overlay_bytes": 0,
        "overlay_digest": null,
    });
    fs::write(
        directory.join("receipt.json"),
        serde_json::to_vec(&receipt).expect("receipt"),
    )
    .expect("receipt written");
    // Published checkpoints are private, and the reader refuses anything else.
    fs::set_permissions(
        directory.join("receipt.json"),
        fs::Permissions::from_mode(0o600),
    )
    .expect("private receipt");
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).expect("private dir");
}

#[test]
fn a_listing_holds_each_published_receipt_and_refuses_one_filed_under_another_name() {
    let root = tempfile::tempdir().expect("root");
    let mine = InstanceId::new("a".repeat(32)).expect("instance");
    let digest = format!("sha256:{}", "3".repeat(64));
    publish(root.path(), mine.as_str(), &"d".repeat(32), &digest);
    publish(root.path(), mine.as_str(), &"c".repeat(32), &digest);
    publish(root.path(), &"b".repeat(32), &"e".repeat(32), &digest);

    let listed = super::receipts_in(root.path(), &mine, true).expect("listed");
    let ids: Vec<&str> = listed.iter().map(|r| r.checkpoint_id.as_str()).collect();
    assert_eq!(ids, ["c".repeat(32), "d".repeat(32)]);
    assert!(listed.iter().all(|r| r.state_digest == digest));

    let misfiled = root
        .path()
        .join(format!("{}.{}", mine.as_str(), "f".repeat(32)));
    fs::rename(
        root.path()
            .join(format!("{}.{}", "b".repeat(32), "e".repeat(32))),
        misfiled,
    )
    .expect("a publication moved under another name");
    assert_eq!(
        super::receipts_in(root.path(), &mine, true),
        Err(crate::CheckpointFailure::Storage),
    );
}

#[test]
fn a_destroyed_instance_finds_every_checkpoint_it_published_and_no_other() {
    let root = tempfile::tempdir().expect("root");
    let mine = "a".repeat(32);
    let other = "b".repeat(32);
    let digest = |n: &str| format!("sha256:{}", n.repeat(64));
    publish(root.path(), &mine, &"c".repeat(32), &digest("3"));
    publish(root.path(), &mine, &"d".repeat(32), &digest("4"));
    publish(root.path(), &other, &"e".repeat(32), &digest("5"));
    fs::create_dir(root.path().join(".staging-0123")).expect("a stage is skipped");

    let mut found =
        published_in(root.path(), &InstanceId::new(&mine).expect("instance")).expect("listed");
    found.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    assert_eq!(
        found,
        vec![
            (
                OperationId::new("c".repeat(32)).expect("op"),
                GenerationId::new(digest("3")).expect("digest")
            ),
            (
                OperationId::new("d".repeat(32)).expect("op"),
                GenerationId::new(digest("4")).expect("digest")
            ),
        ]
    );
}

/// A destroy asks this before it decides to end an Instance for good, so nothing but this
/// Instance's own entries may decide the answer, and no failure may read as "none".
#[test]
fn a_destroy_is_told_of_its_checkpoints_past_foreign_entries_and_never_told_none_on_a_failure() {
    let root = tempfile::tempdir().expect("root");
    let mine = InstanceId::new("a".repeat(32)).expect("instance");
    let digest = format!("sha256:{}", "3".repeat(64));
    publish(root.path(), mine.as_str(), &"c".repeat(32), &digest);
    // What a filesystem or an operator leaves in the root: none of it is this Instance's.
    fs::create_dir(root.path().join("lost+found")).expect("a directory with no identity");
    fs::write(root.path().join("notes.txt"), b"").expect("a file with a dot");
    fs::write(
        root.path()
            .join(format!("{}.{}", "b".repeat(32), "e".repeat(32))),
        b"",
    )
    .expect("another Instance's entry that is not a publication");
    assert_eq!(has_published_in(root.path(), &mine), Ok(true));
    let other = InstanceId::new("d".repeat(32)).expect("instance");
    assert_eq!(has_published_in(root.path(), &other), Ok(false));

    // An entry filed under this Instance that cannot be read is not the absence of one.
    let unread = InstanceId::new("f".repeat(32)).expect("instance");
    fs::create_dir(
        root.path()
            .join(format!("{}.{}", unread.as_str(), "c".repeat(32))),
    )
    .expect("a publication with no receipt");
    assert_eq!(
        has_published_in(root.path(), &unread),
        Err(crate::CheckpointFailure::Storage)
    );
    // Neither is a store that cannot be listed.
    assert_eq!(
        has_published_in(&root.path().join("absent"), &mine),
        Err(crate::CheckpointFailure::Storage)
    );
}
