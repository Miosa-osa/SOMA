//! The suspension store end to end on real files: seal, open, expiry, damage and destroy.

use std::fs;
use std::path::Path;

use super::store::{Store, StoreError};
use super::{Header, MemberRecord, Shape};
use crate::ids::SuspensionId;
use crate::{GenerationId, HostProfileDigest};

fn header(id: u8) -> Header {
    Header {
        id: SuspensionId::new([id; 16]).expect("id"),
        generation: GenerationId::new([2; 32]).expect("generation"),
        host_profile: HostProfileDigest::new([3; 32]).expect("profile"),
        tenant: "tenant-a".to_owned(),
        shape: Shape {
            vcpus: 2,
            memory_mib: 4096,
            storage_mib: 20480,
        },
        created_unix: 1_000,
        expires_unix: 2_000,
        members: [MemberRecord {
            bytes: 0,
            sha256: [0; 32],
        }; 3],
    }
}

fn stage(directory: &Path, overlay: bool) {
    fs::create_dir_all(directory).expect("staging");
    fs::write(directory.join("memory.raw"), vec![7_u8; 3 << 20]).expect("memory");
    if overlay {
        fs::write(directory.join("overlay.raw"), b"overlay bytes").expect("overlay");
    }
    fs::write(directory.join("state.somasnap"), b"state bytes").expect("state");
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    staged: std::path::PathBuf,
    resumed: std::path::PathBuf,
    root: std::path::PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("dir");
    let root = dir.path().join("store");
    let store = Store::new(&root, dir.path().join("master.key"));
    Fixture {
        staged: dir.path().join("staged"),
        resumed: dir.path().join("resumed"),
        root,
        store,
        _dir: dir,
    }
}

#[test]
fn a_sealed_suspension_opens_to_exactly_what_was_staged_and_the_plaintext_is_gone() {
    let f = fixture();
    stage(&f.staged, true);
    let sealed = f.store.seal(&f.staged, header(1)).expect("seal");
    assert_eq!(sealed.members[0].bytes, 3 << 20);
    for name in ["memory.raw", "overlay.raw", "state.somasnap"] {
        assert!(
            !f.staged.join(name).exists(),
            "{name} plaintext left behind"
        );
    }
    // Nothing in the store is plaintext.
    let memory = fs::read(f.root.join(sealed.id.hex()).join("memory.sealed")).expect("sealed");
    assert!(!memory.windows(64).any(|w| w.iter().all(|b| *b == 7)));

    let opened = f.store.open(sealed.id, 1_500, &f.resumed).expect("open");
    assert_eq!(opened, sealed);
    assert_eq!(
        fs::read(f.resumed.join("memory.raw")).expect("m"),
        vec![7_u8; 3 << 20]
    );
    assert_eq!(
        fs::read(f.resumed.join("overlay.raw")).expect("o"),
        b"overlay bytes"
    );
    assert_eq!(
        fs::read(f.resumed.join("state.somasnap")).expect("s"),
        b"state bytes"
    );
}

#[test]
fn a_generation_without_writable_storage_has_an_empty_overlay_and_none_is_staged_back() {
    let f = fixture();
    stage(&f.staged, false);
    let sealed = f.store.seal(&f.staged, header(2)).expect("seal");
    assert_eq!(sealed.members[1].bytes, 0);
    f.store.open(sealed.id, 1_500, &f.resumed).expect("open");
    assert!(!f.resumed.join("overlay.raw").exists());
}

#[test]
fn an_expired_suspension_is_destroyed_instead_of_opened() {
    let f = fixture();
    stage(&f.staged, true);
    let sealed = f.store.seal(&f.staged, header(3)).expect("seal");
    assert!(matches!(
        f.store.open(sealed.id, 2_000, &f.resumed),
        Err(StoreError::Expired)
    ));
    assert!(matches!(
        f.store.header(sealed.id),
        Err(StoreError::Missing)
    ));
}

#[test]
fn a_damaged_suspension_is_destroyed_rather_than_resumed() {
    let f = fixture();
    stage(&f.staged, true);
    let sealed = f.store.seal(&f.staged, header(4)).expect("seal");
    let path = f.root.join(sealed.id.hex()).join("state.sealed");
    let mut bytes = fs::read(&path).expect("read");
    bytes[0] ^= 1;
    fs::write(&path, bytes).expect("write");
    assert!(matches!(
        f.store.open(sealed.id, 1_500, &f.resumed),
        Err(StoreError::Seal(_))
    ));
    assert!(matches!(
        f.store.header(sealed.id),
        Err(StoreError::Missing)
    ));
}

#[test]
fn destroy_removes_members_and_key_and_may_be_repeated() {
    let f = fixture();
    stage(&f.staged, true);
    let sealed = f.store.seal(&f.staged, header(5)).expect("seal");
    f.store.destroy(sealed.id).expect("destroy");
    f.store.destroy(sealed.id).expect("destroy again");
    assert!(!f.root.join(sealed.id.hex()).exists());
    assert!(matches!(
        f.store.open(sealed.id, 1_500, &f.resumed),
        Err(StoreError::Missing)
    ));
}

/// Read as a Suspension that is not here, a lost member had it kept, with its key, to its expiry.
#[test]
fn a_suspension_that_lost_a_member_is_destroyed_rather_than_called_missing() {
    let f = fixture();
    stage(&f.staged, true);
    let sealed = f.store.seal(&f.staged, header(8)).expect("seal");
    fs::remove_file(f.root.join(sealed.id.hex()).join("memory.sealed")).expect("lost");
    assert!(matches!(
        f.store.open(sealed.id, 1_500, &f.resumed),
        Err(StoreError::Seal(_))
    ));
    assert!(!f.root.join(sealed.id.hex()).exists());
}

/// A full disk under the plaintext is the host's trouble and says nothing of the sealed members.
#[cfg(target_os = "linux")]
#[test]
fn a_full_disk_during_a_resume_keeps_the_suspension() {
    let f = fixture();
    stage(&f.staged, true);
    let sealed = f.store.seal(&f.staged, header(6)).expect("seal");
    fs::create_dir_all(&f.resumed).expect("target");
    let memory = f.resumed.join("memory.raw");
    std::os::unix::fs::symlink("/dev/full", &memory).expect("a full disk");
    assert!(matches!(
        f.store.open(sealed.id, 1_500, &f.resumed),
        Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::StorageFull
    ));
    fs::remove_file(&memory).expect("room again");
    f.store.open(sealed.id, 1_500, &f.resumed).expect("open");
}

#[test]
fn sealing_an_identity_again_leaves_the_first_suspension_and_its_key() {
    let f = fixture();
    stage(&f.staged, true);
    let sealed = f.store.seal(&f.staged, header(7)).expect("seal");
    stage(&f.staged, true);
    f.store.seal(&f.staged, header(7)).expect_err("taken");
    assert!(f.staged.join("memory.raw").exists());
    f.store.open(sealed.id, 1_500, &f.resumed).expect("open");
}

/// A failed seal that could not remove what it had made stood in the way of every later one.
#[test]
fn a_seal_begins_again_over_what_an_unfinished_one_left() {
    let f = fixture();
    stage(&f.staged, true);
    let partial = f.root.join(format!("{}.partial", header(1).id.hex()));
    fs::create_dir_all(&partial).expect("left");
    fs::write(partial.join("memory.sealed"), b"cut short").expect("left");
    let sealed = f.store.seal(&f.staged, header(1)).expect("seal");
    f.store.open(sealed.id, 1_500, &f.resumed).expect("open");
}

/// A host that keeps its key elsewhere now still opens what it sealed before.
#[test]
fn a_suspension_opens_under_the_key_it_was_sealed_with() {
    let f = fixture();
    stage(&f.staged, true);
    let before = f.store.seal(&f.staged, header(1)).expect("seal");
    let old = f.root.with_file_name("master.key");
    let new = f.root.with_file_name("moved.key");
    let moved = Store::new(&f.root, &new);
    assert!(matches!(
        moved.open(before.id, 1_500, &f.resumed),
        Err(StoreError::Key(_))
    ));
    assert!(!new.exists(), "opening makes no key");

    let moved = moved.reading_also(vec![old.clone()]);
    stage(&f.staged, true);
    let after = moved.seal(&f.staged, header(2)).expect("seal");
    moved.open(before.id, 1_500, &f.resumed).expect("before");
    fs::remove_file(old).expect("gone");
    moved.open(after.id, 1_500, &f.resumed).expect("after");
}

/// The key's name is taken away while the first member is read, which a named pipe holds up, so
/// the sync that follows the last member finds nothing to sync.
#[cfg(unix)]
#[test]
fn a_seal_whose_names_were_not_synced_is_not_answered_and_can_be_settled() {
    let f = fixture();
    stage(&f.staged, true);
    let memory = f.staged.join("memory.raw");
    fs::remove_file(&memory).expect("removed");
    let made = std::process::Command::new("mkfifo").arg(&memory).status();
    assert!(made.expect("mkfifo").success());
    let id = header(1).id;
    let (keys, away) = (f.root.join("records").join("keys"), f.root.join("away"));

    let sealed = std::thread::scope(|scope| {
        let sealing = scope.spawn(|| f.store.seal(&f.staged, header(1)));
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .open(&memory)
            .expect("the seal reads it");
        fs::rename(&keys, &away).expect("moved");
        std::io::Write::write_all(&mut writer, b"memory").expect("written");
        drop(writer);
        sealing.join().expect("sealed")
    });

    assert!(matches!(sealed, Err(StoreError::Io(_))));
    assert!(f.staged.join("state.somasnap").exists());
    assert!(f.store.sync_names(id).is_err());
    fs::rename(&away, &keys).expect("back");
    f.store.sync_names(id).expect("settled");
    f.store.open(id, 1_500, &f.resumed).expect("open");
}

/// Answered before its unlinks were durable, a destroyed Suspension came back with its key after a
/// crash of the host. Its header stays until they are, because the tenant's repeat is admitted by
/// it.
#[cfg(target_os = "linux")]
#[test]
fn a_destruction_that_could_not_be_synced_is_not_answered() {
    let f = fixture();
    stage(&f.staged, true);
    let sealed = f.store.seal(&f.staged, header(9)).expect("seal");
    let key = f.root.join("records").join("keys").join(sealed.id.hex());
    fs::remove_dir_all(&key).expect("removed");
    // A directory of a file system that cannot sync one stands where the key's was.
    std::os::unix::fs::symlink("/proc/self", &key).expect("linked");
    assert!(matches!(f.store.destroy(sealed.id), Err(StoreError::Io(_))));
    assert_eq!(f.store.header(sealed.id).expect("still named"), sealed);
    fs::remove_file(&key).expect("unlinked");
    f.store.destroy(sealed.id).expect("settled");
    assert!(!f.root.join(sealed.id.hex()).exists());
}
