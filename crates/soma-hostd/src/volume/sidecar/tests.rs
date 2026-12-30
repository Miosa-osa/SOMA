use super::*;

fn sidecar() -> VolumeSidecar {
    VolumeSidecar::workspace(
        VolumeId::new([7; 16]).expect("nonzero"),
        InstanceId::new([9; 16]).expect("nonzero"),
        GenerationId::new([3; 32]).expect("nonzero"),
        "tenant-alpha".to_owned(),
        10,
        VolumeState::Attached,
        [5; 16],
        1_700_000_000_000_000_000,
        1_700_000_001_000_000_000,
    )
}

fn data_sidecar(state: VolumeState, slot: Option<u8>, read_only: bool) -> VolumeSidecar {
    let instance = matches!(state, VolumeState::Attached | VolumeState::Staging)
        .then(|| InstanceId::new([9; 16]).expect("nonzero"));
    VolumeSidecar {
        kind: VolumeKind::Data,
        volume: VolumeId::new([7; 16]).expect("nonzero"),
        instance,
        generation: None,
        tenant: "tenant-alpha".to_owned(),
        size_class_gib: 1,
        size_bytes: 512 * 1024 * 1024,
        slot,
        read_only,
        state,
        dek_id: [5; 16],
        created_at_nanos: 1_700_000_000_000_000_000,
        last_transition_nanos: 1_700_000_001_000_000_000,
    }
}

#[test]
fn a_sidecar_round_trips_through_its_exact_length() {
    let encoded = sidecar().encode().expect("encodes");
    assert_eq!(encoded.len(), SIDECAR_LEN);
    let decoded = VolumeSidecar::decode(&encoded).expect("decodes");
    assert_eq!(decoded, sidecar());
    assert_eq!(decoded.kind, VolumeKind::Workspace);
    assert_eq!(decoded.size_bytes, 10_u64 << 30);
    assert_eq!(decoded.slot, None);
    assert!(!decoded.read_only);
}

#[test]
fn a_v1_sidecar_written_by_an_older_host_decodes_as_workspace() {
    // Construct exact legacy v1 byte layout manually (259 bytes).
    let mut raw = vec![0_u8; SIDECAR_LEN];
    raw[0..8].copy_from_slice(SIDECAR_MAGIC);
    raw[8..10].copy_from_slice(&1_u16.to_be_bytes());
    raw[10] = 2; // Detached
    raw[11..27].copy_from_slice(&[0x11; 16]); // volume
    raw[27..43].copy_from_slice(&[0x22; 16]); // instance
    raw[43..75].copy_from_slice(&[0x33; 32]); // generation
    raw[75..77].copy_from_slice(&5_u16.to_be_bytes());
    raw[77..82].copy_from_slice(b"org-1");
    raw[205..209].copy_from_slice(&20_u32.to_be_bytes());
    raw[209..225].copy_from_slice(&[0x44; 16]);
    raw[225..233].copy_from_slice(&100_u64.to_be_bytes());
    raw[233..241].copy_from_slice(&200_u64.to_be_bytes());
    let body_len = SIDECAR_LEN - 32;
    let checksum: [u8; 32] = Sha256::digest(&raw[..body_len]).into();
    raw[body_len..].copy_from_slice(&checksum);

    let decoded = VolumeSidecar::decode(&raw).expect("v1 decodes seamlessly");
    assert_eq!(decoded.kind, VolumeKind::Workspace);
    assert_eq!(decoded.state, VolumeState::Detached);
    assert_eq!(decoded.tenant, "org-1");
    assert_eq!(decoded.size_class_gib, 20);
    assert_eq!(decoded.size_bytes, 20_u64 << 30);
    assert_eq!(decoded.slot, None);
    assert!(!decoded.read_only);
    assert_eq!(decoded.encode().expect("re-encodes as v1"), raw);
}

#[test]
fn a_v2_data_sidecar_round_trips_attached_staging_and_detached() {
    for (state, slot, ro) in [
        (VolumeState::Attached, Some(0), false),
        (VolumeState::Attached, Some(3), true),
        (VolumeState::Staging, Some(2), true),
        (VolumeState::Detached, None, false),
        (VolumeState::Deleting, None, false),
    ] {
        let value = data_sidecar(state, slot, ro);
        let encoded = value.encode().expect("v2 encodes");
        assert_eq!(encoded.len(), SIDECAR_V2_LEN);
        assert_eq!(VolumeSidecar::decode(&encoded).expect("v2 decodes"), value);
    }
}

#[test]
fn v2_sidecar_rejects_invalid_slot_generation_flags_or_unaligned_size() {
    let mut bad_slot = data_sidecar(VolumeState::Attached, Some(4), false);
    assert_eq!(bad_slot.encode(), Err(SidecarError::Slot));
    bad_slot.slot = Some(0);
    bad_slot.generation = Some(GenerationId::new([1; 32]).expect("nonzero"));
    assert_eq!(bad_slot.encode(), Err(SidecarError::Identity));

    let mut bad_size = data_sidecar(VolumeState::Detached, None, false);
    bad_size.size_bytes = 4097;
    assert_eq!(bad_size.encode(), Err(SidecarError::Size));
    bad_size.size_bytes = MIN_DATA_VOLUME_BYTES - 4096;
    assert_eq!(bad_size.encode(), Err(SidecarError::Size));

    // Reject v2 with unknown flag bits on wire.
    let mut encoded = data_sidecar(VolumeState::Attached, Some(1), true)
        .encode()
        .expect("encodes");
    encoded[13] = 0b10;
    let body_len = SIDECAR_V2_LEN - 32;
    let checksum: [u8; 32] = Sha256::digest(&encoded[..body_len]).into();
    encoded[body_len..].copy_from_slice(&checksum);
    assert_eq!(VolumeSidecar::decode(&encoded), Err(SidecarError::Flags));
}

#[test]
fn the_persistent_path_set_is_the_four_adr_paths_in_order() {
    assert_eq!(
        PERSISTENCE_PATHS,
        [
            "/home/sandbox",
            "/workspace",
            "/var/lib/docker",
            "/opt/user"
        ]
    );
}

#[test]
fn a_short_frame_is_refused() {
    let encoded = sidecar().encode().expect("encodes");
    assert_eq!(
        VolumeSidecar::decode(&encoded[..SIDECAR_LEN - 1]),
        Err(SidecarError::Length)
    );
}

#[test]
fn a_bad_magic_is_refused_before_the_checksum() {
    let mut encoded = sidecar().encode().expect("encodes");
    encoded[0] = b'X';
    assert_eq!(VolumeSidecar::decode(&encoded), Err(SidecarError::Magic));
}

#[test]
fn a_flipped_body_byte_fails_the_checksum() {
    let mut encoded = sidecar().encode().expect("encodes");
    encoded[40] ^= 0x01;
    assert_eq!(VolumeSidecar::decode(&encoded), Err(SidecarError::Checksum));
}

#[test]
fn an_unknown_version_is_refused() {
    let mut encoded = sidecar().encode().expect("encodes");
    encoded[8] = 0xff;
    let body_len = SIDECAR_LEN - 32;
    let checksum: [u8; 32] = Sha256::digest(&encoded[..body_len]).into();
    encoded[body_len..].copy_from_slice(&checksum);
    assert_eq!(VolumeSidecar::decode(&encoded), Err(SidecarError::Version));
}

#[test]
fn an_unknown_state_or_v1_staging_state_is_refused() {
    for bad in [0x7f, VolumeState::Staging.code()] {
        let mut encoded = sidecar().encode().expect("encodes");
        encoded[10] = bad;
        let body_len = SIDECAR_LEN - 32;
        let checksum: [u8; 32] = Sha256::digest(&encoded[..body_len]).into();
        encoded[body_len..].copy_from_slice(&checksum);
        assert_eq!(VolumeSidecar::decode(&encoded), Err(SidecarError::State));
    }
}

#[test]
fn an_empty_tenant_is_refused_at_encode() {
    let mut refused = sidecar();
    refused.tenant = String::new();
    assert_eq!(refused.encode(), Err(SidecarError::Tenant));
}

#[test]
fn an_over_long_tenant_is_refused_at_encode() {
    let mut refused = sidecar();
    refused.tenant = "t".repeat(MAX_TENANT_BYTES + 1);
    assert_eq!(refused.encode(), Err(SidecarError::Tenant));
}

#[test]
fn a_zero_identity_is_refused() {
    let mut encoded = sidecar().encode().expect("encodes");
    encoded[11..27].copy_from_slice(&[0; 16]);
    let body_len = SIDECAR_LEN - 32;
    let checksum: [u8; 32] = Sha256::digest(&encoded[..body_len]).into();
    encoded[body_len..].copy_from_slice(&checksum);
    assert_eq!(VolumeSidecar::decode(&encoded), Err(SidecarError::Identity));
}

#[test]
fn every_state_and_kind_has_a_distinct_stable_code() {
    assert_eq!(VolumeState::Attached.code(), 1);
    assert_eq!(VolumeState::Detached.code(), 2);
    assert_eq!(VolumeState::Deleting.code(), 3);
    assert_eq!(VolumeState::Staging.code(), 4);
    assert_eq!(VolumeState::from_code(5), None);
    assert_eq!(VolumeKind::Workspace.code(), 0);
    assert_eq!(VolumeKind::Data.code(), 1);
    assert_eq!(VolumeKind::from_code(2), None);
    assert_eq!(data_volume_device(0), Some("vdd"));
    assert_eq!(data_volume_device(3), Some("vdg"));
    assert_eq!(data_volume_device(4), None);
}
