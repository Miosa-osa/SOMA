//! The owner records, on disk and in memory alike.

use super::*;

const ID: &str = "0123456789abcdef0123456789abcdef";

/// A directory of its own for one test, removed when the test ends.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("soma-owners-{}", unique()));
        fs::create_dir_all(&path).expect("scratch directory");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ignored = fs::remove_dir_all(&self.0);
    }
}

fn both() -> (Scratch, [Owners; 2]) {
    let directory = Scratch::new();
    let stores = [
        Owners::in_directory(directory.path().join("owners")),
        Owners::in_memory(),
    ];
    (directory, stores)
}

#[test]
fn the_first_tenant_owns_an_identity_and_another_reads_it_as_taken() {
    let (_directory, stores) = both();
    for owners in &stores {
        assert_eq!(
            owners.access(Resource::Sandbox, ID, "a").unwrap(),
            Access::Unclaimed
        );
        assert_eq!(
            owners.claim(Resource::Sandbox, ID, "a").unwrap(),
            Claim::New
        );
        assert_eq!(
            owners.claim(Resource::Sandbox, ID, "a").unwrap(),
            Claim::Kept
        );
        assert_eq!(
            owners.claim(Resource::Sandbox, ID, "b").unwrap(),
            Claim::Refused
        );
        assert_eq!(
            owners.access(Resource::Sandbox, ID, "a").unwrap(),
            Access::Owner
        );
        assert_eq!(
            owners.access(Resource::Sandbox, ID, "b").unwrap(),
            Access::Other
        );
        assert_eq!(
            owners.access(Resource::Volume, ID, "b").unwrap(),
            Access::Unclaimed,
            "a sandbox and a volume with the same id are separate records"
        );
        owners.forget(Resource::Sandbox, ID).unwrap();
        assert_eq!(
            owners.claim(Resource::Sandbox, ID, "b").unwrap(),
            Claim::New
        );
    }
}

#[test]
fn a_record_outlives_the_store_that_wrote_it() {
    let directory = Scratch::new();
    let upper = ID.to_ascii_uppercase();
    Owners::in_directory(directory.path().to_path_buf())
        .claim(Resource::Volume, &upper, "a")
        .unwrap();
    let reopened = Owners::in_directory(directory.path().to_path_buf());
    assert_eq!(
        reopened.access(Resource::Volume, ID, "b").unwrap(),
        Access::Other
    );
    assert_eq!(
        reopened.access(Resource::Volume, ID, "a").unwrap(),
        Access::Owner
    );
}

#[test]
fn an_identity_that_is_not_hexadecimal_never_becomes_a_path() {
    let directory = Scratch::new();
    let owners = Owners::in_directory(directory.path().to_path_buf());
    for identity in ["", "../escape", "a/b", &"a".repeat(65)] {
        assert_eq!(
            owners.claim(Resource::Sandbox, identity, "a").unwrap(),
            Claim::Kept
        );
        assert_eq!(owners.owner(Resource::Sandbox, identity).unwrap(), None);
    }
    assert!(
        fs::read_dir(directory.path()).unwrap().next().is_none(),
        "nothing was written"
    );
}

const LONG: std::time::Duration = std::time::Duration::from_secs(30);

/// Each lock here has its own open file, as the locks of two services do.
#[test]
fn a_volumes_lock_file_goes_with_its_holder_and_the_wait_for_it_has_an_end() {
    use super::lock::Lock;
    let directory = Scratch::new();
    let path = directory.path().join("locks").join(ID);
    let first = Lock::alone(&path, LONG).unwrap().expect("nobody holds it");
    let short = std::time::Duration::from_millis(50);
    assert!(Lock::alone(&path, short).unwrap().is_none(), "it is held");
    let waiting = std::thread::spawn({
        let path = path.clone();
        move || Lock::alone(&path, LONG).unwrap().is_some()
    });
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(!waiting.is_finished(), "it overtook the first");
    drop(first);
    assert!(waiting.join().unwrap());
    if cfg!(unix) {
        assert!(!path.exists());
    }
}

/// The other service is a lock of its own here, as it is in another process.
#[test]
fn a_volume_another_service_keeps_is_given_up_on_and_left_free_here() {
    let directory = Scratch::new();
    let owners = Owners::in_directory(directory.path().to_path_buf());
    let path = owners.lock(Resource::Volume, ID).unwrap();
    let theirs = lock::Lock::alone(&path, LONG).unwrap().expect("free");
    let short = std::time::Duration::from_millis(50);
    assert!(volume(Some(&owners), ID, short).unwrap().is_none());
    drop(theirs);
    assert!(volume(Some(&owners), ID, short).unwrap().is_some());
}

/// A lock that could not be taken read as one that somebody holds, so nobody was told.
#[test]
fn a_release_tells_a_lock_it_cannot_take_from_one_that_a_launch_holds() {
    let directory = Scratch::new();
    let owners = Owners::in_directory(directory.path().to_path_buf());
    let identity = soma::InstanceId::new(ID).unwrap();
    let path = owners.lock(Resource::Sandbox, ID).unwrap();
    let [first, second] = [(); 2].map(|()| lock::Lock::shared(&path).unwrap());
    drop(first);
    assert!(releasing(Some(&owners), &identity).unwrap().is_none());
    drop(second);
    assert!(releasing(Some(&owners), &identity).unwrap().is_some());

    fs::remove_dir_all(directory.path().join(lock::LOCKS)).unwrap();
    fs::write(directory.path().join(lock::LOCKS), "in the way").unwrap();
    assert!(releasing(Some(&owners), &identity).is_err());
    fs::remove_file(directory.path().join(lock::LOCKS)).unwrap();
    assert!(releasing(Some(&owners), &identity).unwrap().is_some());
}
