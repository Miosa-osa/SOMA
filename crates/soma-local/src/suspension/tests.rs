//! What a Suspension's holders may do at the same time, and what is left once they are gone.

mod host_key;
mod sweep;

use std::{fs, path::Path};

use soma::{BackendFailureKind, InstanceId, MachineShape, ManagedFailure, OciImage, OperationId};
use soma_hostd::{
    GenerationId, SuspensionId,
    suspension::{Header, MemberRecord, Shape},
};

use super::{
    ResumeRequest, SuspensionFailure,
    custody::{Mark, Plaintext, write_durably},
    profile::host_profile,
    store::{Kept, Suspensions, create_private, now_unix},
};
use sweep::up;

/// Seals three small members as `byte`'s Suspension, the way a suspended Instance's are.
fn sealed(root: &Path, byte: u8, expires_unix: u64) -> SuspensionId {
    let suspensions = Suspensions::at(root);
    let id = SuspensionId::new([byte; 16]).expect("identity");
    let staging = suspensions.root.join("staging").join(id.hex());
    let staged = Plaintext::create(&suspensions.gate(), staging).expect("staging");
    for name in ["memory.raw", "overlay.raw", "state.somasnap"] {
        fs::write(staged.path().join(name), b"member").expect("member");
    }
    let kept = Kept {
        image: Some("alpine:latest".to_owned()),
        shape: MachineShape::new(1, 128, 512).expect("shape"),
        writes_lost: false,
    };
    let kept_path = suspensions.kept_path(id);
    create_private(kept_path.parent().expect("parent")).expect("kept directory");
    write_durably(&kept_path, &serde_json::to_vec(&kept).expect("kept")).expect("kept record");
    let header = Header {
        id,
        generation: GenerationId::new([7; 32]).expect("generation"),
        host_profile: host_profile().expect("processor"),
        tenant: "tenant".to_owned(),
        shape: Shape {
            vcpus: 1,
            memory_mib: 128,
            storage_mib: 512,
        },
        created_unix: expires_unix.saturating_sub(600),
        expires_unix,
        members: [MemberRecord {
            bytes: 0,
            sha256: [0; 32],
        }; 3],
    };
    suspensions
        .store()
        .seal(staged.path(), header)
        .expect("sealed");
    id
}

fn resume(id: SuspensionId, attempt: char) -> ResumeRequest {
    let identity = attempt.to_string().repeat(32);
    ResumeRequest {
        operation_id: OperationId::new(identity.clone()).expect("operation"),
        instance_id: InstanceId::new(identity).expect("instance"),
        suspension_id: id.hex(),
        image: Some(OciImage::parse("alpine:latest").expect("image")),
        keep_alive: false,
    }
}

fn is_conflict<T>(result: &Result<T, SuspensionFailure>) -> bool {
    matches!(
        result,
        Err(SuspensionFailure::Managed(ManagedFailure::Backend(
            BackendFailureKind::ResourceConflict
        )))
    )
}

#[test]
fn one_resume_at_a_time_holds_a_suspension_and_an_interrupted_one_is_remembered() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, now_unix() + 600);
    // Two facades of one state root, as two sessions or two processes have.
    let (first, second) = (Suspensions::at(root.path()), Suspensions::at(root.path()));
    let request = resume(id, 'a');

    let mut claim = first.claim_for(&request).expect("the first resume");
    let _opened = first.open(&claim, &request).expect("opened");
    claim.write(&Mark::of(&request)).expect("marked");

    assert!(is_conflict(&second.claim_for(&resume(id, 'b'))));
    assert!(is_conflict(&second.destroy(&id.hex())));
    assert!(second.interrupted().is_empty());

    // The first resume dies here without saying whether its Instance runs.
    drop(claim);
    let mut left = second.interrupted();
    let (claim, mark) = left.pop().expect("the interrupted resume");
    assert!(mark.is_for(&request) && !mark.ran);
    second.destroy_claimed(claim).expect("destroyed");
    assert!(matches!(
        second.claim_for(&request),
        Err(SuspensionFailure::Unknown)
    ));
}

/// What a resume notes about its mark has to outlive the process that noted it: the next one
/// reads a repeat's own failure as saying nothing of the attempt before it only if it can see
/// that there was one.
#[test]
fn a_mark_remembers_that_its_resume_was_sent_again_over_an_unsettled_attempt() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 5, now_unix() + 600);
    let suspensions = Suspensions::at(root.path());
    let request = resume(id, 'a');

    let mut claim = suspensions.claim_for(&request).expect("the resume");
    claim.write(&Mark::of(&request)).expect("marked");
    let fresh = claim.mark().expect("read").expect("a mark");
    assert!(!fresh.unsure && !fresh.ran);
    claim.mark_unsure().expect("noted");
    drop(claim);

    let mut left = suspensions.interrupted();
    let (mut claim, mark) = left.pop().expect("the interrupted resume");
    assert!(mark.is_for(&request) && mark.unsure && !mark.ran);
    claim.mark_ran().expect("ran");
    let both = claim.mark().expect("read").expect("a mark");
    assert!(both.unsure && both.ran);
}

/// The suspended Instance's record names nothing, so a prune removed the Generation its resume
/// launches again.
#[test]
fn a_suspension_holds_its_generation_until_its_hour_after_the_expiry_is_over() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    assert_eq!(
        suspensions.generation_holds().expect("no store yet"),
        crate::InstanceHolds::default()
    );
    let live = sealed(root.path(), 1, now_unix() + 600);
    let expired = sealed(root.path(), 2, 2);
    let named = |id: SuspensionId| InstanceId::new(id.hex()).expect("identity");
    let generation = soma::GenerationId::new(format!("sha256:{}", "07".repeat(32)));
    let generation = generation.expect("generation");
    let mut held = suspensions.generation_holds().expect("read").held;
    held.sort();
    let both = [live, expired].map(|id| (named(id), generation.clone()));
    assert_eq!(held, both, "a clock that is set right resumes both");
    suspensions.sweep(Some(&up(20)));
    let holds = suspensions.generation_holds_at(Some(&up(80)));
    let holds = holds.expect("read");
    assert_eq!(holds.held, [(named(live), generation)]);
    assert!(holds.unattributed.is_empty());

    // One being sealed, and one whose header is damaged or gone, may need any of them.
    let sealing = SuspensionId::new([3; 16]).expect("identity");
    let _staged = suspensions.stage(sealing).expect("staged");
    let damaged = sealed(root.path(), 4, now_unix() + 600);
    fs::write(suspensions.root.join(damaged.hex()).join("header"), b"x").expect("damaged");
    let headless = SuspensionId::new([5; 16]).expect("identity");
    fs::create_dir_all(suspensions.root.join(headless.hex())).expect("directory");
    let holds = suspensions.generation_holds_at(Some(&up(80)));
    let holds = holds.expect("read");
    assert_eq!(holds.held.len(), 1);
    assert_eq!(holds.unattributed, [sealing, damaged, headless].map(named));

    // A store that cannot be listed says nothing of what it holds.
    fs::remove_dir_all(&suspensions.root).expect("removed");
    fs::write(&suspensions.root, b"not a directory").expect("written");
    suspensions.generation_holds().expect_err("unreadable");
}

#[test]
fn a_resume_asked_to_stay_launches_a_machine_that_is_kept() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 2, now_unix() + 600);
    let suspensions = Suspensions::at(root.path());
    let mut request = resume(id, 'a');
    let claim = suspensions.claim_for(&request).expect("the resume");
    let opened = suspensions.open(&claim, &request).expect("opened");

    assert!(!opened.launch(&request).keep_alive());
    request.keep_alive = true;
    assert!(opened.launch(&request).keep_alive());
}

#[test]
fn a_sweep_removes_what_nobody_holds_and_leaves_what_is_in_use() {
    let root = tempfile::tempdir().expect("root");
    let live = sealed(root.path(), 1, now_unix() + 600);
    let expired = sealed(root.path(), 2, 2);
    let held = sealed(root.path(), 3, 2);
    let spent = sealed(root.path(), 4, now_unix() + 600);
    let suspensions = Suspensions::at(root.path());

    let _claim = suspensions.claim(held).expect("held");
    let mut ran = suspensions.claim(spent).expect("claim");
    ran.write(&Mark::of(&resume(spent, 'c'))).expect("marked");
    ran.mark_ran().expect("ran");
    drop(ran);
    let request = resume(live, 'd');
    let claim = suspensions.claim_for(&request).expect("claim");
    let _opened = suspensions.open(&claim, &request).expect("opened");
    // A suspend and a resume that a crash cut short: plaintext nobody holds, and a partial seal.
    let cut = "05".repeat(16);
    let staging = suspensions.root.join("staging").join(&cut);
    let abandoned = suspensions.root.join("open").join("abandoned");
    let partial = suspensions.root.join(format!("{cut}.partial"));
    for directory in [&staging, &abandoned, &partial] {
        fs::create_dir_all(directory).expect("directory");
        fs::write(directory.join("memory.raw"), b"guest memory").expect("member");
    }

    suspensions.sweep(Some(&up(20)));
    suspensions.sweep(Some(&up(80)));

    for gone in [&staging, &abandoned, &partial] {
        assert!(!gone.exists(), "{}", gone.display());
    }
    let holds = |id| suspensions.holds(id).expect("looked up");
    assert!(!holds(expired) && !suspensions.kept_path(expired).exists());
    assert!(!holds(spent));
    assert!(holds(live) && holds(held));
    let open = fs::read_dir(suspensions.root.join("open")).expect("open");
    assert_eq!(open.count(), 1, "the plaintext a resume is using stays");
}

/// Read as an absence, a failed lookup had the sweep destroy the key of a Suspension still there.
#[test]
fn a_sweep_destroys_nothing_it_could_not_look_up() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, now_unix() + 600);
    let suspensions = Suspensions::at(root.path());
    let (sealed, away) = (suspensions.root.join(id.hex()), root.path().join("away"));
    fs::rename(&sealed, &away).expect("moved");
    // A link to itself is a path every lookup fails on.
    std::os::unix::fs::symlink(&sealed, &sealed).expect("unreadable");

    suspensions.sweep(Some(&up(20)));

    fs::remove_file(&sealed).expect("the link is still there");
    fs::rename(&away, &sealed).expect("back");
    let request = resume(id, 'a');
    let claim = suspensions.claim_for(&request).expect("the resume");
    suspensions.open(&claim, &request).expect("opened");
}

/// The header went first and the rest stayed. Its owner was answered that it was gone, every
/// sweep passed it by, and it held every Generation of the host from being pruned.
#[test]
fn a_sweep_finishes_a_destruction_that_was_interrupted() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, now_unix() + 600);
    let suspensions = Suspensions::at(root.path());
    let directory = suspensions.root.join(id.hex());
    fs::remove_file(directory.join("header")).expect("interrupted");

    suspensions.sweep(Some(&up(20)));

    assert!(!directory.exists());
    let keys = suspensions.root.join("records").join("keys");
    assert!(!keys.join(id.hex()).exists(), "its key goes with it");
    let holds = suspensions.generation_holds().expect("read");
    assert_eq!(holds, crate::InstanceHolds::default());
}

/// No launch follows a mark that could not be made durable, so what had been written of it kept
/// every other resume out for nothing.
#[test]
fn a_mark_that_could_not_be_synced_is_taken_back() {
    let root = tempfile::tempdir().expect("root");
    let id = sealed(root.path(), 1, now_unix() + 600);
    let suspensions = Suspensions::at(root.path());
    let request = resume(id, 'a');
    let mut claim = suspensions.claim_for(&request).expect("the resume");
    let (claims, away) = (suspensions.root.join("claims"), root.path().join("away"));
    fs::rename(&claims, &away).expect("moved");
    claim.write(&Mark::of(&request)).expect_err("not synced");
    fs::rename(&away, &claims).expect("back");
    assert_eq!(claim.mark().expect("read"), None);
}

/// Nothing is held under the identity until the seal is done, and its key was taken for a rest.
#[test]
fn a_discard_leaves_a_suspension_that_is_being_sealed() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let id = SuspensionId::new([1; 16]).expect("identity");
    let staged = suspensions.stage(id).expect("staged");
    assert!(is_conflict(&suspensions.destroy(&id.hex())));
    drop(staged);
    suspensions.destroy(&id.hex()).expect("nothing is left");
}
