//! A lookup that cannot confirm an admitted entry must not hide who still holds it from a prune.

use std::fs;

use super::*;
use crate::backend::kvm::prepared::GENERATION_ID;
use crate::backend::kvm::prepared::cache::generations;

/// Publishes one Generation under `root` and returns its reference and its entry's path.
fn published(root: &std::path::Path, seed: &[u8], reference: &str) -> (String, std::path::PathBuf) {
    let bundle = BundleFixture::build(seed, Some(reference));
    let request = PublishPreparedRequest {
        reference: bundle.reference.clone(),
        generation_id: Some(bundle.generation_id.as_str().to_owned()),
        bundle_path: Some(bundle.bundle_dir.display().to_string()),
        ..PublishPreparedRequest::default()
    };
    publish_in(root, &request).expect("publish");
    let entry = fs::read_dir(root)
        .expect("store")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.join(GENERATION_ID).is_file())
        .expect("one published entry");
    (bundle.reference.clone(), entry)
}

/// The identity file cannot be read for a while, as under descriptor pressure or an I/O error.
/// Nothing replaced the entry, so the launch holding it must stay visible to a prune.
#[test]
fn an_entry_whose_identity_cannot_be_read_keeps_its_admitted_value_and_its_holders() {
    let root = tempfile::tempdir().expect("store root");
    let (reference, entry) = published(root.path(), b"unreadable-identity", "custom/unread:v1");
    let key = (root.path().to_path_buf(), reference.clone());
    let held = find(Some(root.path()), &reference).expect("admitted");
    assert!(generations().held_elsewhere(&key));

    // A directory in the file's place can be described and opened, and cannot be read.
    let identity = entry.join(GENERATION_ID);
    let aside = entry.join("generation.id.aside");
    fs::rename(&identity, &aside).expect("move the identity aside");
    fs::create_dir(&identity).expect("an unreadable identity");
    assert_eq!(
        find(Some(root.path()), &reference).err(),
        Some(PreparedError::Damaged),
        "the request is refused while the entry cannot be confirmed"
    );
    assert!(
        generations().held_elsewhere(&key),
        "the admitted value and its holder are still counted"
    );

    fs::remove_dir(&identity).expect("remove the directory");
    fs::rename(&aside, &identity).expect("put the identity back");
    let again = find(Some(root.path()), &reference).expect("readable again");
    assert_eq!(again.id, held.id);
    drop(again);
    assert!(generations().held_elsewhere(&key));
    drop(held);
    assert!(!generations().held_elsewhere(&key));
}

/// An entry moved to another name inside the root is the same Generation read again. The value
/// its holders share is the one that stays cached, so a prune still refuses the entry.
#[test]
fn an_entry_read_again_as_the_same_generation_keeps_its_holders_counted() {
    let root = tempfile::tempdir().expect("store root");
    let (reference, entry) = published(root.path(), b"moved-in-root", "custom/moved:v1");
    let key = (root.path().to_path_buf(), reference.clone());
    let held = find(Some(root.path()), &reference).expect("admitted");

    fs::rename(&entry, root.path().join("moved-by-hand")).expect("move the entry");
    let again = find(Some(root.path()), &reference).expect("found under its new name");
    assert_eq!(again.id, held.id);
    drop(again);
    assert!(
        generations().held_elsewhere(&key),
        "the launch that held the Generation before the move is still counted"
    );
    // The value cached now names the entry where it is, so the next lookup is a cache hit that
    // still shares the held handles.
    drop(find(Some(root.path()), &reference).expect("served from the admitted value"));
    assert!(generations().held_elsewhere(&key));
    drop(held);
    assert!(!generations().held_elsewhere(&key));
}
