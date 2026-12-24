//! What a sweep does with the lock files beside the owner records.

use super::*;

const ANOTHER_SERVICE: &str = "SOMA_TEST_OWNERS_OF_ANOTHER_SERVICE";

/// The hold of a launch was the memory of one process, so the sweep of a second service on the same
/// state root found an owner with no record and no volume and forgot it, and the tenant was then
/// shut out of its own running sandbox. The kernel ends the hold of a service that is killed.
#[test]
fn a_sweep_leaves_the_owner_of_an_attach_in_flight_in_another_service_until_that_one_dies() {
    use std::{io::Read as _, process, thread};

    let id = identity('6');
    if let Some(root) = std::env::var_os(ANOTHER_SERVICE) {
        // The other service, which stays in the middle of its attach until it is killed.
        let mut facade = FakeFacade::new(Mode::Succeed);
        facade.owners = Owners::in_directory(root.into());
        facade.volume_meanwhile = Some(Box::new(|| {
            eprintln!("attaching");
            thread::sleep(Duration::from_mins(5));
            None
        }));
        panic!("answered {}", attach(&mut facade, &id));
    }

    let root = std::env::temp_dir().join(format!("soma-two-services-{}", process::id()));
    let mut other = process::Command::new(std::env::current_exe().expect("this test"))
        .args([
            "lock_files::a_sweep_leaves_the_owner_of_an_attach_in_flight_in_another_service_until_that_one_dies",
            "--exact",
            "--nocapture",
        ])
        .env(ANOTHER_SERVICE, &root)
        .stdout(process::Stdio::null())
        .stderr(process::Stdio::piped())
        .spawn()
        .expect("another service");
    let mut said = [0; 9];
    let attaching = other
        .stderr
        .take()
        .map(|mut from| from.read_exact(&mut said));

    let pool = ended(&[]);
    with(&pool, |facade| {
        facade.owned = None;
        facade.owners = Owners::in_directory(root.clone());
    });
    let before = owner(&pool, &id);
    swept(&pool);
    let meanwhile = owner(&pool, &id);
    other.kill().expect("kill");
    other.wait().expect("the other service ended");
    swept(&pool);
    let after = owner(&pool, &id);
    let _ignored = std::fs::remove_dir_all(&root);

    assert!(matches!(attaching, Some(Ok(()))) && &said == b"attaching");
    assert_eq!(before.as_deref(), Some(OWNER));
    assert_eq!(meanwhile.as_deref(), Some(OWNER), "still attaching");
    assert_eq!(after, None, "nobody holds it any more");
}

/// Each lock of a sweep was a new file, which a state root with no inode left cannot make, so the
/// sweep could no longer free the records that held the inodes. A directory whose time stands still
/// had no name made or removed in it.
#[cfg(unix)]
#[test]
fn a_sweep_makes_no_file_and_takes_no_lock_for_a_sandbox_that_keeps_its_record() {
    let id = identity('5');
    let root = std::env::temp_dir().join(format!("soma-no-inode-{}", std::process::id()));
    let _ignored = std::fs::remove_dir_all(&root);
    let pool = ended(std::slice::from_ref(&id));
    with(&pool, |facade| {
        facade.owned = None;
        facade.owners = Owners::in_directory(root.clone());
        let claimed = facade.owners.claim(Resource::Sandbox, id.as_str(), OWNER);
        claimed.expect("claim");
    });
    let open = || pool.acquire_timeout(Duration::ZERO).map(Box::new);
    let mut long = Retention::new(Duration::from_hours(1));
    sweep(&mut long, &open, Instant::now()).expect("a sweep");
    assert!(!root.join("locks").exists(), "a kept record took a lock");

    with(&pool, |facade| facade.owners.prepare_locks()).expect("the locks");
    let locks = std::fs::File::open(root.join("locks/sandboxes")).expect("their directory");
    let then = std::time::SystemTime::UNIX_EPOCH;
    locks.set_modified(then).expect("a time");
    let released = swept(&pool).released;
    swept(&pool);
    let changed = locks.metadata().and_then(|now| now.modified());
    let after = owner(&pool, &id);
    let _ignored = std::fs::remove_dir_all(&root);
    assert_eq!((released, after), (1, None));
    assert_eq!(changed.expect("a time"), then, "a file was made");
}
