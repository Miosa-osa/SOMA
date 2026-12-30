//! Where the host key lies, and what a host may require of the disk its Suspensions are on.

use super::super::host_key::Stated;
use super::*;

fn opens(suspensions: &Suspensions, id: SuspensionId) -> Result<(), SuspensionFailure> {
    let request = resume(id, 'a');
    let claim = suspensions.claim_for(&request).expect("the resume");
    suspensions.open(&claim, &request).map(drop)
}

/// The key lay in the store, so a copy of the store held all that opens it.
#[test]
fn the_host_key_lies_outside_the_store_and_one_that_lay_inside_still_opens_its_own() {
    let root = tempfile::tempdir().expect("root");
    let before = sealed(root.path(), 1, now_unix() + 600);
    let inside = root.path().join("suspensions").join("master.key");
    let outside = root.path().join("suspensions.key");
    assert!(outside.exists() && !inside.exists());
    // What a host has that sealed this one with an earlier build.
    fs::rename(&outside, &inside).expect("moved");
    let after = sealed(root.path(), 2, now_unix() + 600);
    assert!(outside.exists() && inside.exists());

    // The operator then names another file, which the next suspension makes.
    let named = root.path().join("elsewhere").join("host.key");
    let stated = Stated {
        key_file: Some(named.clone()),
        ..Stated::default()
    };
    let suspensions = Suspensions::stated(root.path(), stated);
    suspensions.ready().expect("ready");
    assert!(named.exists());
    opens(&suspensions, before).expect("sealed under the key in the store");
    opens(&suspensions, after).expect("sealed under the key beside it");
}

/// Any user of the host could read the key that opens every tenant's Suspensions.
#[test]
fn a_key_others_may_read_seals_nothing_and_still_opens_what_it_sealed() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempfile::tempdir().expect("root");
    let named = root.path().join("host.key");
    for key_file in [None, Some(named.clone())] {
        let key = key_file
            .clone()
            .unwrap_or_else(|| root.path().join("suspensions.key"));
        let stated = Stated {
            key_file,
            ..Stated::default()
        };
        let suspensions = Suspensions::stated(root.path(), stated);
        suspensions.ready().expect("a key made here is private");
        for mode in [0o640, 0o604, 0o620] {
            fs::set_permissions(&key, fs::Permissions::from_mode(mode)).expect("mode");
            let refused = suspensions.ready();
            assert!(
                matches!(refused, Err(SuspensionFailure::Store(_))),
                "{mode:o}"
            );
        }
    }

    // The default key is still open to others.
    let id = sealed(root.path(), 1, now_unix() + 600);
    opens(&Suspensions::stated(root.path(), Stated::default()), id).expect("a resume");
}

#[test]
fn a_key_file_inside_the_store_is_refused_before_a_machine_is_ended() {
    let root = tempfile::tempdir().expect("root");
    let state = root.path().join("state");
    let store = state.join("suspensions");
    fs::create_dir_all(&store).expect("store");
    let linked = root.path().join("linked");
    std::os::unix::fs::symlink(&state, &linked).expect("linked");
    let into = root.path().join("into.key");
    std::os::unix::fs::symlink(store.join("plaintext.lock"), &into).expect("linked");
    fs::write(store.join("plaintext.lock"), b"").expect("there");

    // Those with a directory that is missing were not resolved, and the key was made in the store.
    for (state_root, key_file) in [
        (&state, store.join("host.key")),
        (&state, "host.key".into()),
        (&state, into),
        (&linked, linked.join("suspensions/keys/host.key")),
        (&state, linked.join("suspensions/keys/deep/host.key")),
        (&state, state.join("missing/../suspensions/keys/host.key")),
    ] {
        let stated = Stated {
            key_file: Some(key_file.clone()),
            ..Stated::default()
        };
        let refused = Suspensions::stated(state_root, stated).ready();
        assert!(
            matches!(refused, Err(SuspensionFailure::Store(_))),
            "{}",
            key_file.display()
        );
    }
    assert!(!store.join("host.key").exists() && !store.join("keys").exists());
    assert!(!state.join("missing").exists());
}

#[test]
fn only_a_host_that_requires_an_encrypted_disk_refuses_another() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, now_unix() + 600);
    let requiring = Stated {
        encrypted_mount: Some("no-such-mapping".to_owned()),
        ..Stated::default()
    };
    let requiring = Suspensions::stated(root.path(), requiring);
    let refused = |result| matches!(result, Err(SuspensionFailure::Store(_)));
    assert!(refused(requiring.ready().map(drop)));
    assert!(refused(opens(&requiring, id)));

    let asking_nothing = Suspensions::stated(root.path(), Stated::default());
    asking_nothing.ready().expect("ready");
    opens(&asking_nothing, id).expect("the refusal kept it");
}

#[test]
fn a_store_that_a_reboot_would_empty_is_named_to_the_operator() {
    let root = tempfile::tempdir().expect("root");
    sealed(root.path(), 1, now_unix() + 600);
    let suspensions = Suspensions::at(root.path());
    let state_root = root.path().canonicalize().expect("state root");
    let mounted = |filesystem: &str| {
        let mounts = format!(
            "/dev/sda1 / ext4 rw 0 0\nstate {} {filesystem} rw 0 0\n",
            state_root.display()
        );
        suspensions.lost_at_a_reboot(&mounts)
    };
    assert!(mounted("tmpfs").is_some_and(|warning| warning.contains("reboot")));
    assert!(mounted("ramfs").is_some());
    assert_eq!(mounted("ext4"), None);
}
