use std::{
    fs::{self, File},
    io::{Cursor, Read},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::Barrier,
    time::SystemTime,
};

use soma::OperationId;

use super::{CheckpointArtifact, CheckpointFailure, ImportRefusal, ImportStage, limits};

fn private_dir(path: &Path) {
    fs::create_dir(path).expect("stage");
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("private");
}

/// Makes the stage look untouched for years.
fn age(stage: &Path) {
    File::open(stage)
        .and_then(|stage| stage.set_modified(SystemTime::UNIX_EPOCH))
        .expect("aged");
}

fn stage() -> (tempfile::TempDir, ImportStage) {
    let root = tempfile::tempdir().expect("root");
    let path = root.path().join(".staging-import-test");
    private_dir(&path);
    let stage = ImportStage::lock(path).expect("locked");
    (root, stage)
}

#[test]
fn an_artifact_is_received_once_with_its_digest() {
    let (_root, stage) = stage();
    let bytes = vec![7_u8; 3 * 1024 * 1024 + 5];
    let digest = stage
        .receive(
            CheckpointArtifact::Memory,
            bytes.len() as u64,
            &mut Cursor::new(&bytes),
        )
        .expect("received");
    assert_eq!(
        digest,
        format!("sha256:{}", soma_kvm::snapshot::Digest::of(&bytes))
    );
    let written = stage.path().join(CheckpointArtifact::Memory.filename());
    assert_eq!(fs::read(&written).expect("written"), bytes);
    assert_eq!(
        fs::metadata(&written).expect("meta").permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        stage.receive(CheckpointArtifact::Memory, 1, &mut Cursor::new(b"x")),
        Err(ImportRefusal::Checkpoint(CheckpointFailure::CaptureRefused)),
    );
}

#[test]
fn a_short_transfer_leaves_nothing_and_can_be_sent_again() {
    let (_root, stage) = stage();
    assert_eq!(
        stage.receive(CheckpointArtifact::State, 10, &mut Cursor::new(b"short")),
        Err(ImportRefusal::Checkpoint(CheckpointFailure::Storage)),
    );
    let target = stage.path().join(CheckpointArtifact::State.filename());
    assert!(!target.exists());
    assert_eq!(fs::read_dir(stage.path()).expect("stage").count(), 0);
    stage
        .receive(CheckpointArtifact::State, 5, &mut Cursor::new(b"whole"))
        .expect("the retry is received");
    assert_eq!(fs::read(target).expect("state"), b"whole");
}

#[test]
fn a_partial_file_a_crash_left_behind_does_not_block_the_resend() {
    let (_root, stage) = stage();
    let part = stage
        .path()
        .join(format!("{}.part", CheckpointArtifact::Overlay.filename()));
    fs::write(&part, b"half of it").expect("left by a crash");
    stage
        .receive(CheckpointArtifact::Overlay, 4, &mut Cursor::new(b"abcdef"))
        .expect("the resend is received");
    assert!(!part.exists());
    assert_eq!(
        fs::read(stage.path().join(CheckpointArtifact::Overlay.filename())).expect("overlay"),
        b"abcd"
    );
}

#[test]
fn one_import_is_held_by_one_request_at_a_time() {
    let (_root, stage) = stage();
    assert_eq!(
        ImportStage::lock(stage.path().to_path_buf()).map(|_| ()),
        Err(ImportRefusal::Busy)
    );
    let path = stage.path().to_path_buf();
    drop(stage);
    ImportStage::lock(path).expect("free once the holder answered");
}

#[test]
fn an_abort_removes_the_stage_and_what_it_received() {
    let (_root, stage) = stage();
    stage
        .receive(CheckpointArtifact::Workspace, 3, &mut Cursor::new(b"vol"))
        .expect("received");
    let path = stage.path().to_path_buf();
    stage.abort().expect("aborted");
    assert!(!path.exists());
}

#[test]
fn an_abandoned_stage_expires_and_a_held_one_does_not() {
    let root = tempfile::tempdir().expect("root");
    let old = root.path().join(".staging-import-old");
    let held = root.path().join(".staging-import-held");
    private_dir(&old);
    private_dir(&held);
    fs::write(old.join("memory.raw"), b"x").expect("received");
    for stage in [&old, &held] {
        age(stage);
    }
    let holder = ImportStage::lock(held.clone()).expect("held");
    assert_eq!(limits::open_imports(root.path()), 2);
    limits::sweep_expired(root.path());
    assert!(!old.exists(), "an abandoned stage is removed");
    assert!(held.exists(), "a stage a request holds is kept");
    drop(holder);
}

#[test]
fn an_artifact_that_does_not_fit_is_refused_before_a_byte_is_read() {
    let (root, stage) = stage();
    let mut source = Cursor::new(vec![0_u8; 8]);
    assert_eq!(
        stage.receive(
            CheckpointArtifact::Memory,
            limits::MAX_STAGED_BYTES + 1,
            &mut source
        ),
        Err(ImportRefusal::NoSpace)
    );
    assert_eq!(source.position(), 0);
    assert!(limits::require_room(root.path(), 1).is_ok());
}

#[test]
fn an_import_that_was_resumed_is_not_removed_as_abandoned() {
    let root = tempfile::tempdir().expect("root");
    let begin = |name: &str| {
        let import = OperationId::new(name.repeat(32)).expect("operation");
        ImportStage::begin_in(root.path(), &import).expect("begun")
    };
    let first = begin("a");
    first
        .receive(CheckpointArtifact::State, 5, &mut Cursor::new(b"state"))
        .expect("received");
    let path = first.path().to_path_buf();
    drop(first);
    age(&path);

    drop(begin("a"));
    drop(begin("b"));

    let state = path.join(CheckpointArtifact::State.filename());
    assert_eq!(fs::read(state).expect("kept"), b"state");
}

#[test]
fn a_stage_that_is_held_is_never_taken_from_its_holder() {
    let root = tempfile::tempdir().expect("root");
    let path = root.path().join(".staging-import-old");
    for _ in 0..2000 {
        private_dir(&path);
        fs::write(path.join("memory.raw"), b"x").expect("received");
        age(&path);
        let start = Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                limits::sweep_expired(root.path());
            });
            start.wait();
            match ImportStage::lock(path.clone()) {
                Ok(held) => {
                    std::thread::yield_now();
                    assert!(path.join("memory.raw").exists(), "removed under its holder");
                    drop(held);
                }
                Err(refused) => assert_eq!(refused, ImportRefusal::Busy),
            }
        });
        limits::remove_stage(&path).expect("cleared");
    }
}

/// Runs `then` when the first byte is asked for, and ends there.
struct Interrupted<F: FnMut()>(F);

impl<F: FnMut()> Read for Interrupted<F> {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        (self.0)();
        Ok(0)
    }
}

/// Each found room for itself, and together they filled the root.
#[test]
fn imports_received_together_share_the_room_there_is() {
    const LENGTH: u64 = 1 << 30;
    let (root, first) = stage();
    let path = root.path().join(".staging-import-second");
    private_dir(&path);
    let second = ImportStage::lock(path).expect("locked");
    let free = super::super::free_bytes(root.path()).expect("free");
    // It fits beside half of the first.
    let length = (free - limits::FREE_MARGIN_BYTES - LENGTH / 2).min(limits::MAX_STAGED_BYTES);

    let mut asked = None;
    let cut_short = first.receive(
        CheckpointArtifact::Memory,
        LENGTH,
        &mut Interrupted(|| {
            let mut source = Cursor::new(b"");
            asked = Some(second.receive(CheckpointArtifact::Memory, length, &mut source));
        }),
    );

    assert_eq!(asked, Some(Err(ImportRefusal::NoSpace)));
    assert_eq!(cut_short, Err(CheckpointFailure::Storage.into()));
    assert!(limits::require_room(root.path(), LENGTH).is_ok());
}
