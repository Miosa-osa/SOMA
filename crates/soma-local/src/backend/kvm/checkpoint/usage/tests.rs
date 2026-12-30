use std::os::unix::fs::OpenOptionsExt as _;

use super::*;

const MIB: usize = 1 << 20;

pub(in super::super) fn instance(digit: &str) -> InstanceId {
    InstanceId::new(digit.repeat(32)).expect("instance")
}

/// Publishes a checkpoint of `digit` as `checkpoint` with one MiB of memory.
pub(in super::super) fn publish(root: &Path, digit: &str, checkpoint: &str) -> PathBuf {
    let digest = |fill: &str| format!("sha256:{}", fill.repeat(64));
    let receipt = CheckpointReceipt {
        instance_id: instance(digit),
        checkpoint_id: OperationId::new(checkpoint.repeat(32)).expect("checkpoint"),
        generation_id: soma::GenerationId::new(digest("1")).expect("generation"),
        state_digest: digest("2"),
        memory_digest: digest("3"),
        memory_bytes: MIB as u64,
        overlay_bytes: 0,
        overlay_digest: None,
        volume: None,
    };
    let path = root.join(format!("{}.{}", digit.repeat(32), checkpoint.repeat(32)));
    fs::create_dir(&path).expect("published");
    write(&path.join(super::super::MEMORY), &vec![7; MIB]);
    write(
        &path.join(RECEIPT),
        &serde_json::to_vec(&receipt).expect("receipt"),
    );
    path
}

fn write(path: &Path, bytes: &[u8]) {
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .expect("created");
    io::Write::write_all(&mut file, bytes).expect("written");
    file.sync_all().expect("synced");
}

#[test]
fn a_range_counts_only_what_no_earlier_one_covered() {
    let mut counted = Counted::default();
    assert_eq!(counted.add(100..200), 0);
    assert_eq!(counted.add(300..400), 0);
    assert_eq!(counted.add(150..350), 100, "50 of each neighbour");
    assert_eq!(counted.add(0..500), 300);
    assert_eq!(counted.add(0..500), 500);
    assert_eq!(counted.add(500..600), 0, "they only touch");
}

#[test]
fn a_listing_shows_a_tenant_its_own_checkpoints_and_what_each_takes() {
    let root = tempfile::tempdir().expect("root");
    for (digit, tenant) in [("a", Some("one")), ("b", Some("two")), ("c", None)] {
        let path = publish(root.path(), digit, "1");
        tenant::record(&path, || tenant.map(str::to_owned)).expect("tenant");
    }
    fs::create_dir(root.path().join(".staging-1")).expect("a capture under way");
    fs::write(root.path().join("lost+found"), b"").expect("a foreign entry");

    let untold = instance("c");
    let kept = |of| kept_in(root.path(), of).expect("listed");
    let mine = kept(CheckpointsOf::Tenant("one"));
    let [mine] = mine.as_slice() else {
        panic!("one checkpoint is its own: {mine:?}");
    };
    assert_eq!(mine.receipt.instance_id, instance("a"));
    assert_eq!(mine.tenant.as_deref(), Some("one"));
    assert!(mine.disk_bytes >= MIB as u64 && mine.disk_bytes < 2 * MIB as u64);
    assert!(!mine.tenant_requested);
    assert_eq!(kept(CheckpointsOf::Everyone).len(), 3);
    assert_eq!(kept(CheckpointsOf::Instance(&untold)).len(), 1);
    assert_eq!(kept(CheckpointsOf::Tenant("three")), []);
}

/// Each clone was billed at its full size. Needs a filesystem that clones, as the store of a
/// production host is on; elsewhere the copies are real and take their full size.
#[test]
fn blocks_two_checkpoints_share_count_once_at_the_older() {
    let root = tempfile::tempdir().expect("root");
    let (older, newer) = (
        publish(root.path(), "a", "2"),
        publish(root.path(), "a", "1"),
    );
    write(&older.join(OVERLAY), &vec![9; 4 * MIB]);
    write(&newer.join(OVERLAY), b"");
    let from = fs::File::open(older.join(OVERLAY)).expect("source");
    let to = fs::OpenOptions::new()
        .write(true)
        .open(newer.join(OVERLAY))
        .expect("target");
    let cloned = rustix::fs::ioctl_ficlone(&to, &from).is_ok();
    if !cloned {
        fs::write(newer.join(OVERLAY), vec![9; 4 * MIB]).expect("copied");
    }
    let later = SystemTime::now() + std::time::Duration::from_secs(60);
    fs::File::open(newer.join(RECEIPT))
        .and_then(|receipt| receipt.set_modified(later))
        .expect("published later");

    let kept = kept_in(root.path(), CheckpointsOf::Instance(&instance("a"))).expect("listed");
    let sizes: Vec<_> = kept
        .iter()
        .map(|kept| kept.disk_bytes / MIB as u64)
        .collect();
    assert_eq!(sizes, if cloned { [5, 1] } else { [5, 5] });

    fs::remove_dir_all(&older).expect("discarded");
    let kept = kept_in(root.path(), CheckpointsOf::Instance(&instance("a"))).expect("listed");
    assert_eq!(
        kept[0].disk_bytes / MIB as u64,
        5,
        "it now holds them alone"
    );
}
