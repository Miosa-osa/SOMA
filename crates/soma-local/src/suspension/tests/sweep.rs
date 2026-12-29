//! A sweep finishes what was interrupted, and one entry it cannot remove keeps no other here.

use std::time::Duration;

use super::*;

/// The first failure ended its step, on every pass, so whatever was listed after it stayed.
#[test]
fn an_entry_that_cannot_be_removed_keeps_no_other_from_going() {
    let root = tempfile::tempdir().expect("root");
    let ids = [1, 2, 3, 4].map(|byte| sealed(root.path(), byte, 2));
    let suspensions = Suspensions::at(root.path());
    let partial = |byte: u8| {
        let name = format!("{}.partial", format!("{byte:02x}").repeat(16));
        suspensions.root.join(name)
    };
    let staging = suspensions.root.join("staging");
    fs::create_dir_all(&staging).expect("staging");

    // Expired and interrupted ones go in the order of their names, so these come first.
    let keys = suspensions.root.join("records").join("keys");
    let key = keys.join(ids[0].hex()).join("dek");
    fs::remove_file(&key).expect("its key");
    fs::create_dir_all(key.join("in the way")).expect("a key that stays");
    fs::write(partial(5), b"not a directory").expect("a seal that stays");
    fs::create_dir(partial(6)).expect("an interrupted seal");
    // Plaintext goes as the directory lists it, so many of each kind make one stand first.
    let plaintext = |kind: &str| {
        (0..12)
            .map(|n| staging.join(format!("{kind}{n}")))
            .collect()
    };
    let (stays, goes): (Vec<_>, Vec<_>) = (plaintext("stays"), plaintext("goes"));
    for path in &stays {
        fs::write(path, b"not a directory").expect("in the way");
    }
    for path in &goes {
        fs::create_dir(path).expect("abandoned");
        fs::write(path.join("memory.raw"), b"guest memory").expect("memory");
    }

    suspensions.sweep();

    assert!(key.exists() && partial(5).exists());
    for id in &ids[1..] {
        assert!(!suspensions.holds(*id).expect("looked up"));
        assert!(!keys.join(id.hex()).exists());
    }
    assert!(!partial(6).exists());
    assert!(goes.iter().all(|path| !path.exists()));
}

/// The key goes first. What a crash leaves after that opens for nobody, and its header would have
/// kept it, with the Generation it holds, until it expired.
#[test]
fn a_sweep_finishes_a_destruction_that_got_as_far_as_the_key() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, now_unix() + 600);
    let suspensions = Suspensions::at(root.path());
    let keys = suspensions.root.join("records").join("keys");
    fs::remove_dir_all(keys.join(id.hex())).expect("interrupted");
    suspensions.header(&id.hex()).expect("still named");

    suspensions.sweep();

    assert!(!suspensions.root.join(id.hex()).exists());
    assert!(!suspensions.kept_path(id).exists());
}

/// The first sweep after a boot believed a clock that was not set yet, and a resume asked for
/// then destroyed the Suspension as well.
#[test]
fn a_host_that_just_started_destroys_nothing_by_its_clock() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, 2);
    let interrupted = sealed(root.path(), 2, 2);
    let suspensions = Suspensions::at(root.path());
    let keys = suspensions.root.join("records").join("keys");
    fs::remove_dir_all(keys.join(interrupted.hex())).expect("interrupted");

    suspensions.sweep_on_open(Duration::from_mins(1));
    let request = resume(id, 'a');
    let claim = suspensions.claim_for(&request).expect("the resume");
    assert!(matches!(
        suspensions.open(&claim, &request),
        Err(SuspensionFailure::Expired)
    ));
    drop(claim);

    assert!(suspensions.holds(id).expect("looked up") && keys.join(id.hex()).exists());
    assert!(suspensions.kept_path(id).exists());
    assert!(!suspensions.holds(interrupted).expect("looked up"));

    // A clock that is never set is believed in the end.
    suspensions.sweep_on_open(Duration::from_mins(10));
    assert!(!suspensions.holds(id).expect("looked up"));
}
