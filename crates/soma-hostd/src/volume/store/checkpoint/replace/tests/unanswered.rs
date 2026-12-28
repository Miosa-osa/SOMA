//! A restore nobody was answered for, met by the operations its Instance is sent afterwards.

use super::*;
use crate::{
    GenerationId, InstanceId,
    volume::{AttachRequest, CheckpointVolumeRequest, CleanRepair, DetachRequest},
};

pub(super) const ORIGINAL: &[u8] = b"post-checkpoint writes";
pub(super) const REPLACED: &[u8] = b"checkpoint bytes";

pub(super) struct Host {
    pub(super) root: tempfile::TempDir,
    pub(super) request: WorkspaceRestoreRequest,
}

pub(super) fn operation(byte: u8) -> OperationId {
    OperationId::new([byte; 16]).unwrap()
}

/// Begins to stage `request`, up to its copy of the checkpoint, which is not there.
pub(super) fn fail_to_stage(store: &DirectoryVolumes, request: &WorkspaceRestoreRequest) {
    let staged = store.stage_workspace_from(request, || Err(VolumeError::Missing("archive")));
    assert_eq!(staged.err(), Some(VolumeError::Missing("archive")));
}

impl Host {
    /// One stopped Instance whose detached volume holds `ORIGINAL`.
    pub(super) fn new() -> Self {
        let instance = InstanceId::new([1; 16]).unwrap();
        let host = Self {
            root: tempfile::tempdir().unwrap(),
            request: WorkspaceRestoreRequest {
                operation: operation(4),
                volume: VolumeId::new([2; 16]).unwrap(),
                checkpoint: CheckpointVolumeRequest {
                    source: instance,
                    destination: instance,
                    generation: GenerationId::new([3; 32]).unwrap(),
                    checkpoint: operation(5),
                    digest: RequestFingerprint::new([6; 32]).unwrap(),
                },
            },
        };
        fs::create_dir_all(host.directory()).unwrap();
        host.open().write_sidecar(&host.sidecar()).unwrap();
        host
    }

    pub(super) fn open(&self) -> DirectoryVolumes {
        let (volumes, records) = (
            self.root.path().join("volumes"),
            self.root.path().join("records"),
        );
        DirectoryVolumes::open_uncertified(&volumes, &records, Box::new(CleanRepair), true).unwrap()
    }

    pub(super) fn directory(&self) -> PathBuf {
        let volume = self.request.volume.hex();
        self.root.path().join("volumes").join(volume)
    }

    pub(super) fn restore(&self) -> PathBuf {
        restore_path(&self.directory(), self.request.operation)
    }

    fn sidecar(&self) -> crate::VolumeSidecar {
        crate::VolumeSidecar {
            volume: self.request.volume,
            instance: self.request.checkpoint.source,
            generation: self.request.checkpoint.generation,
            tenant: String::from("fixture"),
            size_class_gib: 1,
            state: VolumeState::Detached,
            dek_id: [1; 16],
            created_at_nanos: 1,
            last_transition_nanos: TRANSITION,
        }
    }

    /// Stages the restore, and answers its replacement as the worker would hold it.
    pub(super) fn staged(&self) -> File {
        let (_, placeholder, mut intent, worker) = stage(&self.directory());
        fs::set_permissions(&placeholder, fs::Permissions::from_mode(0o700)).unwrap();
        fs::rename(&placeholder, self.restore()).unwrap();
        intent.fingerprint = self.open().restore_fingerprint(&self.request).unwrap();
        fs::write(self.restore().join(INTENT), intent.encode()).unwrap();
        worker
    }

    pub(super) fn detach(&self, store: &DirectoryVolumes, byte: u8) {
        store
            .detach(&DetachRequest {
                operation: operation(byte),
                instance: self.request.checkpoint.source,
                volume: self.request.volume,
                fingerprint: RequestFingerprint::new([byte; 32]).unwrap(),
            })
            .unwrap();
    }

    pub(super) fn attach(&self, byte: u8) -> AttachRequest {
        AttachRequest {
            operation: operation(byte),
            instance: self.request.checkpoint.source,
            volume: self.request.volume,
            fingerprint: RequestFingerprint::new([byte; 32]).unwrap(),
            size_class_gib: 1,
            generation: self.request.checkpoint.generation,
            tenant: String::from("fixture"),
        }
    }

    pub(super) fn disk(&self) -> Vec<u8> {
        fs::read(self.directory().join(VOLUME_FILE)).unwrap()
    }
}

/// A destroy that keeps checkpoints, a stop and a detach by name each detach the volume, and the
/// start that should have put its disk back was then refused for good.
#[test]
fn a_restore_detached_before_it_was_answered_can_still_be_reverted() {
    for attached in [true, false] {
        let host = Host::new();
        let worker = host.staged();
        lock(&worker).unwrap();
        let store = host.open();
        if attached {
            store.activate_workspace_restore(&host.request).unwrap();
        } else {
            interruption::arm(&store, &host.restore()).unwrap();
            store.publish_workspace_restore(&host.request).unwrap();
        }
        drop(worker);
        // The note reached the disk and the sidecar did not: the attached revision still holds.
        let current = store.inspect(host.request.volume).unwrap();
        store.note_restore_detached(&current, 99).unwrap();
        drop(store);

        let store = host.open();
        host.detach(&store, 21);
        host.detach(&store, 22);
        drop(store);

        let store = host.open();
        store.reconcile_workspace_restore(&host.request).unwrap();
        assert_eq!(host.disk(), ORIGINAL);
        assert_eq!(store.inspect(host.request.volume).unwrap(), host.sidecar());
    }
}

/// One way a machine is given the disk, and whether the store agreed to it.
type HandOut = fn(&Host, &DirectoryVolumes) -> bool;

/// Whatever was handed the disk after the detach may have written to it.
#[test]
fn a_disk_handed_out_after_the_detach_is_never_reverted_and_its_previous_one_is_kept() {
    let hand_out: [HandOut; 3] = [
        |host, store| store.attach(&host.attach(31)).is_ok(),
        |host, store| store.binding(host.request.checkpoint.source).is_ok(),
        // A live attach whose host died before it was committed.
        |host, store| store.stage_live_attach(&host.attach(32)).is_ok(),
    ];
    for hand_out in hand_out {
        let host = Host::new();
        let worker = host.staged();
        lock(&worker).unwrap();
        let store = host.open();
        store.activate_workspace_restore(&host.request).unwrap();
        drop(worker);
        host.detach(&store, 21);
        assert!(hand_out(&host, &store));
        host.detach(&store, 22);

        let settled =
            store.settle_workspace_restore(host.request.checkpoint.source, host.request.operation);
        assert_eq!(settled, Err(VolumeError::ChangedIntent));
        assert_eq!(host.disk(), REPLACED);

        let mut next = host.request;
        next.operation = operation(9);
        fail_to_stage(&store, &next);
        assert_eq!(
            fs::read(host.restore().join(RETAINED)).unwrap(),
            ORIGINAL,
            "nobody was answered for the disk that replaced it"
        );
    }
}

/// A checkpoint discarded after its restore was cut off left the volume busy for good.
#[test]
fn a_staged_restore_is_settled_without_its_checkpoint() {
    let host = Host::new();
    let worker = host.staged();
    lock(&worker).unwrap();
    let store = host.open();
    let instance = host.request.checkpoint.source;
    let settle = |operation| store.settle_workspace_restore(instance, operation);
    assert!(matches!(
        settle(host.request.operation),
        Err(VolumeError::Busy(_))
    ));
    drop(worker);
    settle(operation(9)).unwrap();
    assert!(matches!(store.binding(instance), Err(VolumeError::Busy(_))));

    settle(host.request.operation).unwrap();
    settle(host.request.operation).unwrap();
    assert_eq!(host.disk(), ORIGINAL);
    store.binding(instance).unwrap();
    store.destroy(host.request.volume, instance).unwrap();
}

/// The way out ADR 0063 gives an operator: a note that cannot be read is refused as often as it is
/// asked about, and the destroy of the sandbox with it, until the restore is moved aside.
#[test]
fn a_damaged_restore_is_settled_once_it_is_moved_out_of_its_volume() {
    let host = Host::new();
    let worker = host.staged();
    lock(&worker).unwrap();
    let store = host.open();
    store.activate_workspace_restore(&host.request).unwrap();
    drop(worker);
    fs::write(host.restore().join("attached-revision"), b"damaged").unwrap();
    let instance = host.request.checkpoint.source;
    let settle = || store.settle_workspace_restore(instance, host.request.operation);
    for _ in 0..2 {
        assert!(matches!(settle(), Err(VolumeError::Ledger(_))));
    }

    let aside = host.root.path().join("aside");
    fs::rename(host.restore(), &aside).unwrap();
    settle().unwrap();
    assert_eq!(host.disk(), REPLACED);
    assert_eq!(fs::read(aside.join(RETAINED)).unwrap(), ORIGINAL);
    store.binding(instance).unwrap();
}

/// A reboot that cleared the state root took the only record that names the restore.
#[test]
fn a_stage_of_an_earlier_boot_is_discarded_and_one_of_this_boot_is_kept() {
    let host = Host::new();
    drop(host.staged());
    let busy = |store: &DirectoryVolumes| {
        matches!(
            store.require_unstaged_workspace(host.request.volume),
            Err(VolumeError::Busy(_))
        )
    };
    // One an older build made says no boot, so it is marked and kept, however often it is seen.
    assert!(busy(&host.open()));
    assert!(busy(&host.open()));

    let marker = host.restore().join("staged-boot");
    assert!(marker.is_file());
    fs::write(&marker, b"another boot").unwrap();
    // Not while the volume is another file than the one it was staged over.
    let (disk, aside) = (
        host.directory().join(VOLUME_FILE),
        host.root.path().join("aside"),
    );
    fs::rename(&disk, &aside).unwrap();
    private(&disk, b"other");
    assert!(busy(&host.open()));
    fs::rename(&aside, &disk).unwrap();

    let store = host.open();
    assert!(!busy(&store));
    assert_eq!(host.disk(), ORIGINAL);
    assert_eq!(store.inspect(host.request.volume).unwrap(), host.sidecar());
}
