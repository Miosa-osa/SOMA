use super::*;

const INSTANCE: [u8; 16] = [
    0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
];

#[test]
fn hostname_is_a_short_instance_derived_label() {
    let name = hostname(&INSTANCE);
    assert_eq!(name, "soma-deadbeef0102");
    assert!(name.len() <= 63);
    assert!(
        name.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    );
}

#[test]
fn machine_id_is_thirty_two_lowercase_hex_digits() {
    let id = machine_id(&INSTANCE);
    assert_eq!(id, "deadbeef0102030405060708090a0b0c\n");
    assert_eq!(id.trim_end().len(), 32);
    assert_ne!(machine_id(&[1; 16]), machine_id(&[2; 16]));
}

#[test]
fn time_samples_split_into_seconds_and_nanoseconds() {
    assert_eq!(
        timespec(1_700_000_000_123_456_789),
        (1_700_000_000, 123_456_789)
    );
    assert_eq!(timespec(0), (0, 0));
    assert!(timespec(u64::MAX).1 < 1_000_000_000);
}

#[test]
fn writable_overlay_machines_keep_scratch_on_disk_at_every_memory_size() {
    // Base snapshots boot at small memory (e.g. 1 GiB) and grow via virtio-mem after identity
    // repair, so any writable overlay puts `/tmp` on disk regardless of reported boot RAM.
    assert!(scratch_on_disk(true, Some(256 * 1024 * 1024)));
    assert!(scratch_on_disk(true, Some(1024 * 1024 * 1024)));
    assert!(scratch_on_disk(true, Some(3 * 1024 * 1024 * 1024)));
    assert!(scratch_on_disk(true, Some(3 * 1024 * 1024 * 1024 + 1)));
    assert!(scratch_on_disk(
        true,
        Some(16 * 1024 * 1024 * 1024 - 4096 * 1024)
    ));
    assert!(scratch_on_disk(true, None));
    // A read-only root has no writable disk for `/tmp`, so it still receives a writable tmpfs.
    assert!(!scratch_on_disk(false, Some(256 * 1024 * 1024)));
    assert!(!scratch_on_disk(false, Some(1024 * 1024 * 1024)));
    assert!(!scratch_on_disk(false, Some(16 * 1024 * 1024 * 1024)));
    assert!(!scratch_on_disk(false, None));
}

#[test]
fn mountinfo_detects_exact_mount_targets() {
    let table = "\
22 1 0:21 / / rw,noatime - overlay overlay rw,lowerdir=/mnt/lower
29 22 0:24 / /run rw,nosuid,nodev - tmpfs tmpfs rw,size=16384k
31 22 0:25 / /tmp rw,nosuid,nodev - tmpfs tmpfs rw,size=512000k
32 22 0:26 / /var/tmp rw - ext4 /dev/vdb rw
";
    assert!(is_mountpoint_in(table, "/tmp"));
    assert!(is_mountpoint_in(table, "/tmp/"));
    assert!(is_mountpoint_in(table, "/"));
    assert!(!is_mountpoint_in(table, "/tmp/nested"));
    assert!(!is_mountpoint_in(table, "/dev/shm"));
    assert!(!is_mountpoint_in("", "/tmp"));
}

#[test]
fn unmount_existing_clears_stale_mounts_and_fails_closed_when_busy() {
    let mut unmounts = 0usize;
    let res = unmount_existing_with(
        "/tmp",
        || Ok(false),
        |_| {
            unmounts += 1;
            Ok(())
        },
    );
    assert_eq!(res, Ok(()));
    assert_eq!(unmounts, 0);

    let remaining = std::cell::Cell::new(2usize);
    let mut unmounts = 0usize;
    let res = unmount_existing_with(
        "/tmp",
        || Ok(remaining.get() > 0),
        |target| {
            assert_eq!(target, "/tmp");
            unmounts += 1;
            remaining.set(remaining.get() - 1);
            Ok(())
        },
    );
    assert_eq!(res, Ok(()));
    assert_eq!(unmounts, 2);

    let busy = unmount_existing_with("/tmp", || Ok(true), |_| Err(mounts::Errno(libc::EBUSY)));
    assert_eq!(busy, Err(IdentityError::SessionState(libc::EBUSY)));

    let fallback = unmount_existing_with(
        "/tmp",
        || Err(io::Error::new(io::ErrorKind::NotFound, "no mountinfo")),
        |_| Err(mounts::Errno(libc::EINVAL)),
    );
    assert_eq!(fallback, Ok(()));

    let runaway = unmount_existing_with("/tmp", || Ok(true), |_| Ok(()));
    assert_eq!(runaway, Err(IdentityError::SessionState(libc::EBUSY)));
}

#[test]
fn reset_scratch_directory_clears_prior_contents_and_sets_sticky_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let scratch = dir.path().join("tmp");
    fs::create_dir_all(scratch.join("stale")).expect("seed stale dir");
    fs::write(scratch.join("stale/file"), b"captured").expect("seed stale file");

    let target = scratch.to_str().expect("utf8 path");
    reset_scratch_directory(target).expect("reset scratch directory");

    let meta = fs::symlink_metadata(&scratch).expect("scratch exists");
    assert!(meta.is_dir());
    assert_eq!(meta.permissions().mode() & 0o7777, SCRATCH_MODE);
    assert!(fs::read_dir(&scratch).expect("read dir").next().is_none());

    // A non-directory entry at the target path is replaced cleanly as well.
    fs::remove_dir(&scratch).expect("remove dir");
    fs::write(&scratch, b"not a dir").expect("seed file");
    reset_scratch_directory(target).expect("replace file with scratch directory");
    let meta = fs::symlink_metadata(&scratch).expect("scratch recreated");
    assert!(meta.is_dir());
    assert_eq!(meta.permissions().mode() & 0o7777, SCRATCH_MODE);
}

#[test]
fn setting_the_clock_without_privilege_fails_closed() {
    // As root the call would succeed and step the host's real-time clock, so the test only
    // runs where it is what it claims to be: unprivileged.
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    assert!(matches!(
        set_clock(1_700_000_000_000_000_000),
        Err(IdentityError::Clock(libc::EPERM))
    ));
}

#[test]
fn a_fifo_where_an_identity_file_goes_is_replaced_and_never_opened() {
    let etc = tempfile::tempdir().expect("tempdir");
    let paths = ["hostname", "machine-id", ".machine-id.soma"].map(|name| etc.path().join(name));
    for path in &paths {
        contained_read::fifo(path);
    }

    write_identity_files(etc.path(), &INSTANCE).expect("written");

    let read = |index: usize| fs::read_to_string(&paths[index]).expect("a file");
    assert_eq!(read(0), "soma-deadbeef0102\n");
    assert_eq!(read(1), machine_id(&INSTANCE));
}
