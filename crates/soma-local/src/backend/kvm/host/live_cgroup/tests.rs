use super::*;

#[test]
fn the_leaf_is_the_one_a_live_resize_creates() {
    let instance = InstanceId::new("22222222222222222222222222222222").expect("instance");
    assert_eq!(
        leaf_name(&instance),
        "soma-22222222222222222222222222222222-live"
    );
}

#[test]
fn a_root_that_is_not_cgroup2_fails_without_moving_anything() {
    let root = tempfile::tempdir().expect("plain directory");
    let instance = InstanceId::new("22222222222222222222222222222222").expect("instance");
    assert_eq!(join_under(root.path(), &instance, 1), Joined::Failed);
}

#[test]
fn a_failure_is_reported_to_the_parent_and_an_unconfigured_host_says_nothing() {
    assert_eq!(Joined::NotConfigured.report(), None);
    let failed = Joined::Failed.report().expect("reported");
    assert!(!failed.joined);
    let counted = Joined::Moved(Accounting::Accounted)
        .report()
        .expect("reported");
    assert!(counted.joined && counted.accounted);
    let bare = Joined::Moved(Accounting::Unaccounted)
        .report()
        .expect("reported");
    assert!(bare.joined && !bare.accounted);
}

#[test]
fn remove_leaf_under_removes_empty_target_and_other_finished_leaves() {
    let root = tempfile::tempdir().expect("temp root");
    let target = InstanceId::new("33333333333333333333333333333333").expect("target");
    let other = InstanceId::new("44444444444444444444444444444444").expect("other");
    let busy = InstanceId::new("55555555555555555555555555555555").expect("busy");

    let target_dir = root.path().join(leaf_name(&target));
    let other_dir = root.path().join(leaf_name(&other));
    let busy_dir = root.path().join(leaf_name(&busy));
    std::fs::create_dir_all(&target_dir).expect("target leaf");
    std::fs::create_dir_all(&other_dir).expect("other leaf");
    std::fs::create_dir_all(&busy_dir).expect("busy leaf");
    std::fs::write(busy_dir.join("cgroup.procs"), "1\n").expect("busy proc");

    let deadline = Instant::now() + Duration::from_millis(50);
    assert!(remove_leaf_under(root.path(), &target, deadline));

    assert!(
        !target_dir.exists(),
        "destroyed sandbox leaf must be removed"
    );
    assert!(
        !other_dir.exists(),
        "other empty finished leaves must be swept"
    );
    assert!(
        busy_dir.exists(),
        "a busy leaf with a member must stay untouched"
    );
    assert!(
        !remove_leaf_under(root.path(), &busy, Instant::now()),
        "a leaf a process still runs in must not be reported vacated"
    );
}

#[test]
fn remove_leaf_under_retries_until_leaf_drains() {
    let root = tempfile::tempdir().expect("temp root");
    let target = InstanceId::new("66666666666666666666666666666666").expect("target");
    let target_dir = root.path().join(leaf_name(&target));
    let marker = target_dir.join("cgroup.procs");
    std::fs::create_dir_all(&target_dir).expect("target leaf");
    std::fs::write(&marker, "42\n").expect("temporarily busy");

    let drainer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        let _ = std::fs::remove_file(marker);
    });

    let deadline = Instant::now() + Duration::from_millis(250);
    assert!(remove_leaf_under(root.path(), &target, deadline));
    drainer.join().expect("drainer");

    assert!(!target_dir.exists(), "leaf must be removed once it drains");
}

/// A leaf nobody could look into may still hold a machine host. Calling it vacated would report
/// a cleanup complete, and let a second machine take the identity of one that still runs.
#[test]
fn a_root_that_cannot_be_opened_does_not_vouch_for_its_leaves() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("subtree");
    std::os::unix::fs::symlink(&root, &root).expect("a root no open can follow");
    let target = InstanceId::new("dddddddddddddddddddddddddddddddd").unwrap();

    assert!(!remove_leaf_under(&root, &target, Instant::now()));
}

#[test]
fn remove_leaf_under_is_a_clean_noop_when_absent() {
    let root = tempfile::tempdir().expect("temp root");
    let target = InstanceId::new("77777777777777777777777777777777").expect("target");
    let deadline = Instant::now() + Duration::from_millis(20);
    assert!(remove_leaf_under(root.path(), &target, deadline));
}

/// The race the lock exists for, on a real cgroup2 root: many hosts creating and joining while
/// others sweep. Every join must succeed. Run it in the privileged container with
/// `SOMA_TEST_CGROUP_ROOT` naming a delegated cgroup2 directory that has `cpu` enabled.
#[test]
#[ignore = "requires a delegated cgroup2 subtree: set SOMA_TEST_CGROUP_ROOT"]
fn concurrent_sweeps_and_joins_on_a_real_cgroup_never_lose_a_join() {
    let root =
        PathBuf::from(std::env::var_os("SOMA_TEST_CGROUP_ROOT").expect("SOMA_TEST_CGROUP_ROOT"));
    let joiners: Vec<_> = (0..64_u32)
        .map(|index| {
            let root = root.clone();
            thread::spawn(move || {
                // Each joiner is a real child process so that moving it is real; the sweep
                // that races it runs on the other threads.
                let mut child = std::process::Command::new("sleep")
                    .arg("30")
                    .spawn()
                    .expect("a process to move");
                let id = format!("2222222222222222222222222{index:07x}");
                let instance = InstanceId::new(&id).expect("instance");
                let outcome = join_under(&root, &instance, child.id());
                let moved = matches!(outcome, Joined::Moved(_));
                child.kill().expect("stop the child");
                child.wait().expect("reap the child");
                (moved, outcome)
            })
        })
        .collect();
    let sweepers: Vec<_> = (0..8)
        .map(|_| {
            let root = root.clone();
            thread::spawn(move || {
                for _ in 0..200 {
                    under_root_lock(&root, || sweep_finished_leaves(&root));
                }
            })
        })
        .collect();
    for sweeper in sweepers {
        sweeper.join().expect("sweeper");
    }
    for joiner in joiners {
        let (moved, outcome) = joiner.join().expect("joiner");
        assert!(moved, "a join was lost to a concurrent sweep: {outcome:?}");
    }
    sweep_finished_leaves(&root);
}
