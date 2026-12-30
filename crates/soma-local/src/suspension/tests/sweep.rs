//! A sweep finishes what was interrupted, and one entry it cannot remove keeps no other here.

use std::time::Duration;

use super::{
    super::{grace::Moment, host_key::Stated, spent::MAX_KEPT},
    *,
};

/// This host, `minutes` after it started.
pub(super) fn up(minutes: u64) -> Moment {
    Moment {
        boot: "this boot".to_owned(),
        uptime: Duration::from_mins(minutes),
    }
}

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

    suspensions.sweep(Some(&up(20)));
    suspensions.sweep(Some(&up(80)));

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

    suspensions.sweep(Some(&up(20)));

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

    suspensions.sweep_on_open(Some(&up(1)));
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
    suspensions.sweep_on_open(Some(&up(10)));
    suspensions.sweep_on_open(Some(&up(70)));
    assert!(!suspensions.holds(id).expect("looked up"));
}

/// Seals `byte`'s Suspension again under another expiry, which is what it is to set the clock.
fn sealed_anew(root: &Path, byte: u8, expires_unix: u64) {
    let suspensions = Suspensions::at(root);
    let id = SuspensionId::new([byte; 16]).expect("identity");
    fs::remove_dir_all(suspensions.root.join(id.hex())).expect("the earlier one");
    sealed(root, byte, expires_unix);
}

/// A clock that ran ahead destroyed at once what had not expired. It is kept for an hour, in
/// which no resume gets it, and goes only when the clock still says so after that.
#[test]
fn an_expired_suspension_is_kept_for_one_hour_and_goes_only_if_it_is_expired_then() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let (stays_expired, set_right) = (sealed(root.path(), 1, 2), sealed(root.path(), 2, 2));
    let holds = |id| suspensions.holds(id).expect("looked up");
    let request = resume(stays_expired, 'a');
    let refused = || {
        let claim = suspensions.claim_for(&request).expect("the resume");
        matches!(
            suspensions.open(&claim, &request),
            Err(SuspensionFailure::Expired)
        )
    };

    suspensions.sweep(Some(&up(20)));
    suspensions.sweep(Some(&up(79)));
    assert!(holds(stays_expired) && holds(set_right) && refused());

    sealed_anew(root.path(), 2, now_unix() + 600);
    suspensions.sweep(Some(&up(80)));
    assert!(!holds(stays_expired));
    assert!(!suspensions.expired_path(stays_expired).exists());
    let request = resume(set_right, 'b');
    let claim = suspensions.claim_for(&request).expect("the resume");
    suspensions.open(&claim, &request).expect("opened");
    drop(claim);

    // Its hour begins anew when it does expire.
    sealed_anew(root.path(), 2, 2);
    suspensions.sweep(Some(&up(90)));
    assert!(holds(set_right));
}

/// How long the host was down is known only to the clock that may be wrong, and a host that does
/// not say how long it is up cannot tell that the hour is over.
#[test]
fn the_hour_begins_again_after_a_reboot_and_not_after_a_restart_of_the_service() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, 2);
    let holds = || Suspensions::at(root.path()).holds(id).expect("looked up");
    let rebooted = |minutes| Moment {
        boot: "the next boot".to_owned(),
        ..up(minutes)
    };

    Suspensions::at(root.path()).sweep(Some(&up(20)));
    for now in [None, Some(rebooted(90)), Some(rebooted(149))] {
        Suspensions::at(root.path()).sweep(now.as_ref());
        assert!(holds(), "{now:?}");
    }
    Suspensions::at(root.path()).sweep(Some(&rebooted(150)));
    assert!(!holds());
}

#[test]
fn a_host_that_keeps_nothing_expired_destroys_it_at_the_first_sweep() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, 2);
    let suspensions = Suspensions::stated(root.path(), Stated::default());

    suspensions.sweep(Some(&up(20)));

    assert!(!suspensions.holds(id).expect("looked up"));
}

/// What is remembered for the repeat of a resume stays small however many there were, and goes
/// after a day.
#[test]
fn what_is_remembered_of_spent_suspensions_is_bounded_and_ages_out() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let spent = suspensions.root.join("spent");
    fs::create_dir_all(&spent).expect("directory");
    let hours_ago = |name: String, hours| {
        let file = fs::File::create(spent.join(name)).expect("record");
        let written = std::time::SystemTime::now() - Duration::from_hours(hours);
        file.set_modified(written).expect("its age");
    };
    for n in 0..MAX_KEPT {
        hours_ago(format!("{n:032x}"), 1);
    }
    hours_ago("oldest".to_owned(), 2);

    // Taken by a resume, one more Suspension is remembered in place of the oldest two.
    let id = sealed(root.path(), 1, now_unix() + 600);
    let request = resume(id, 'c');
    let mut claim = suspensions.claim_for(&request).expect("claim");
    claim.write(&Mark::of(&request)).expect("marked");
    suspensions
        .destroy_resumed(claim, &Mark::of(&request))
        .expect("destroyed");
    let count = || fs::read_dir(&spent).expect("listed").count();
    assert_eq!(count(), MAX_KEPT);
    assert!(!spent.join("oldest").exists());
    assert!(spent.join(id.hex()).exists());

    hours_ago(format!("{:032x}", MAX_KEPT - 1), 25);
    suspensions.sweep(None);
    assert_eq!(count(), MAX_KEPT - 1);
}
