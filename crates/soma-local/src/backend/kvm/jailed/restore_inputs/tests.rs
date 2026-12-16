use std::{
    fs::{self, File},
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
};

use soma_kvm::snapshot::{ArtifactAttestation, Digest, FileStamp};

use super::super::build::Recovery;
use crate::backend::kvm::{checkpoint::RestoreArtifacts, jailed_volume::VolumeOrigin};

fn file_with(bytes: &[u8]) -> File {
    let mut file = tempfile::tempfile().expect("scratch file");
    file.write_all(bytes).expect("write");
    file
}

fn stamp(file: &File) -> FileStamp {
    FileStamp::of(&file.metadata().expect("stat"))
}

/// A published checkpoint with a saved overlay and volume, as `restore_artifacts` opens one.
fn checkpoint(overlay_recorded: bool, volume_recorded: bool) -> RestoreArtifacts {
    let overlay = file_with(&[5_u8; 8192]);
    let volume_file = file_with(&[7_u8; 8192]);
    let overlay_attestation =
        overlay_recorded.then(|| ArtifactAttestation::new(Digest::of(b"overlay"), stamp(&overlay)));
    let volume_attestation = volume_recorded
        .then(|| ArtifactAttestation::new(Digest::of(b"volume"), stamp(&volume_file)));
    RestoreArtifacts {
        state: file_with(b"state"),
        memory: file_with(&[3_u8; 8192]),
        overlay: Some(overlay),
        volume_file: Some(volume_file),
        digest: Digest::of(b"state"),
        cpu_template: Digest::of(b"cpu"),
        volume: None,
        memory_attestation: Some(ArtifactAttestation::new(
            Digest::of(b"memory"),
            FileStamp::new(1, 2, 8192, (3, 4), (5, 6)),
        )),
        overlay_attestation,
        volume_attestation,
    }
}

#[test]
fn each_attestation_goes_to_its_own_input() {
    let checkpoint = checkpoint(true, true);
    let head = file_with(&[5_u8; 8192]);
    let scratch_vol = file_with(&[7_u8; 8192]);
    let root =
        ArtifactAttestation::new(Digest::of(b"root"), FileStamp::new(7, 8, 9, (1, 1), (2, 2)));
    let origin = VolumeOrigin::Scratch;
    let wired = Recovery::attestations(
        &checkpoint,
        Some(&head),
        Some((&scratch_vol, &origin)),
        Some(root),
        (true, true),
    );
    assert_eq!(wired.memory, checkpoint.memory_attestation);
    assert_eq!(wired.root, Some(root));
    let head_record = wired.head.expect("vouched head");
    // The head carries the saved overlay's digest at the head's own stamp, never the overlay's.
    assert_eq!(head_record.digest(), Digest::of(b"overlay"));
    assert_eq!(head_record.stamp(), stamp(&head));
    assert_ne!(Some(head_record), checkpoint.overlay_attestation);
    let vol_record = wired.volume.expect("vouched scratch volume");
    assert_eq!(vol_record.digest(), Digest::of(b"volume"));
    assert_eq!(vol_record.stamp(), stamp(&scratch_vol));
    assert_ne!(Some(vol_record), checkpoint.volume_attestation);
}

#[test]
fn a_head_gets_no_attestation_without_a_record_a_private_root_or_a_head() {
    let head = file_with(&[5_u8; 8192]);
    let unrecorded = checkpoint(false, false);
    assert_eq!(
        Recovery::attestations(&unrecorded, Some(&head), None, None, (true, true)).head,
        None
    );
    let recorded = checkpoint(true, true);
    assert_eq!(
        Recovery::attestations(&recorded, Some(&head), None, None, (false, true)).head,
        None
    );
    assert_eq!(
        Recovery::attestations(&recorded, None, None, None, (true, true)).head,
        None
    );
    // A checkpoint without a saved overlay, like a Generation without writable storage, has no
    // head to vouch for whatever file is offered.
    let mut no_overlay = checkpoint(true, true);
    no_overlay.overlay = None;
    assert_eq!(
        Recovery::attestations(&no_overlay, Some(&head), None, None, (true, true)).head,
        None
    );
}

#[test]
fn a_staged_volume_gets_no_attestation_when_unrecorded_or_modified() {
    let recorded = checkpoint(true, true);
    let unrecorded = checkpoint(true, false);
    let staged_dir = tempfile::tempdir().expect("stage dir");
    fs::set_permissions(staged_dir.path(), fs::Permissions::from_mode(0o700)).expect("0700");
    let vol_path = staged_dir.path().join("volume.img");
    let mut vol = fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&vol_path)
        .expect("volume");
    vol.write_all(&[7_u8; 8192]).expect("write");
    let stage_att = ArtifactAttestation::new(Digest::of(b"volume"), stamp(&vol));
    let mut att = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(staged_dir.path().join("volume.attest"))
        .expect("attest");
    att.write_all(format!("{}\n", stage_att.encode()).as_bytes())
        .expect("write attest");
    let origin = VolumeOrigin::Staged(staged_dir.path().to_path_buf());

    // Local attested checkpoint + matching staged attestation is vouched.
    assert_eq!(
        Recovery::attestations(&recorded, None, Some((&vol, &origin)), None, (true, true)).volume,
        Some(stage_att)
    );
    // Cross-host / unattested checkpoint gets no volume attestation.
    assert_eq!(
        Recovery::attestations(&unrecorded, None, Some((&vol, &origin)), None, (true, true)).volume,
        None
    );
    // Scratch volume without a private scratch root gets no volume attestation.
    assert_eq!(
        Recovery::attestations(
            &recorded,
            None,
            Some((&vol, &VolumeOrigin::Scratch)),
            None,
            (true, false),
        )
        .volume,
        None
    );
}
