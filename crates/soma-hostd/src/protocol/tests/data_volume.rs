//! Protocol v7 wire tests for portable extra data-volume request and reply frames.

use super::*;
use crate::{
    DataVolumeDestroyRequest, DataVolumeEntry, DataVolumeSlotRequest, DataVolumeStageRequest,
    InstanceId, OperationId, RequestFingerprint, VolumeId, VolumeState,
};

#[test]
fn data_volume_requests_round_trip_and_reject_bad_padding() {
    let stage = Request::DataVolumeStage(DataVolumeStageRequest {
        operation: OperationId::new([1; 16]).unwrap(),
        instance: InstanceId::new([2; 16]).unwrap(),
        volume: VolumeId::new([3; 16]).unwrap(),
        fingerprint: RequestFingerprint::new([4; 32]).unwrap(),
        slot: 2,
        read_only: true,
        size_bytes: 16 << 20,
        tenant: "tenant-alpha".to_owned(),
    });
    let slot_req = DataVolumeSlotRequest {
        operation: OperationId::new([5; 16]).unwrap(),
        instance: InstanceId::new([2; 16]).unwrap(),
        volume: VolumeId::new([3; 16]).unwrap(),
        fingerprint: RequestFingerprint::new([6; 32]).unwrap(),
        slot: 2,
        tenant: "tenant-alpha".to_owned(),
    };
    let destroy = Request::DataVolumeDestroy(DataVolumeDestroyRequest {
        operation: OperationId::new([7; 16]).unwrap(),
        volume: VolumeId::new([3; 16]).unwrap(),
        fingerprint: RequestFingerprint::new([8; 32]).unwrap(),
        tenant: "tenant-alpha".to_owned(),
    });
    let list = Request::DataVolumeListForInstance {
        instance: InstanceId::new([2; 16]).unwrap(),
    };

    for request in [
        stage.clone(),
        Request::DataVolumeCommit(slot_req.clone()),
        Request::DataVolumeAbort(slot_req.clone()),
        Request::DataVolumeDetach(slot_req),
        destroy,
        list,
    ] {
        let encoded = request.encode();
        assert!(encoded.len() <= MAX_FRAME);
        assert_eq!(Request::decode(&encoded).expect("decodes"), request);
        let mut short = encoded.clone();
        short.pop();
        assert!(Request::decode(&short).is_err());
    }

    let mut bad_pad = stage.encode();
    let tail_index = bad_pad.len() - 1;
    bad_pad[tail_index] = 0x42;
    assert_eq!(Request::decode(&bad_pad), Err(ProtocolError("tenant")));

    let mut bad_bool = stage.encode();
    bad_bool[82] = 2;
    assert_eq!(
        Request::decode(&bad_bool),
        Err(ProtocolError("data volume stage"))
    );
}

#[test]
fn data_volume_replies_round_trip_up_to_four_slots_within_max_frame() {
    let entries: Vec<DataVolumeEntry> = (0..4_u8)
        .map(|slot| DataVolumeEntry {
            volume: VolumeId::new([slot + 1; 16]).unwrap(),
            slot,
            read_only: slot % 2 == 1,
            size_bytes: (16 + u64::from(slot)) << 20,
            state: VolumeState::Attached.code(),
            tenant: "t".repeat(128),
        })
        .collect();
    let replies = [
        Reply::DataVolumeStaged {
            volume: VolumeId::new([1; 16]).unwrap(),
            slot: 0,
            read_only: false,
            size_bytes: 32 << 20,
            repair: 1,
            exit_code: 0,
            path: "/srv/soma/volumes/01/volume.img".to_owned(),
        },
        Reply::DataVolumeAttached {
            volume: VolumeId::new([1; 16]).unwrap(),
            slot: 3,
            read_only: true,
            size_bytes: 64 << 20,
            state: VolumeState::Attached.code(),
        },
        Reply::DataVolumeList { volumes: entries },
        Reply::DataVolumeInspected {
            volume: VolumeId::new([9; 16]).unwrap(),
            state: VolumeState::Detached.code(),
            slot: None,
            read_only: false,
            size_bytes: 16 << 20,
        },
        Reply::DataVolumeInspected {
            volume: VolumeId::new([9; 16]).unwrap(),
            state: VolumeState::Attached.code(),
            slot: Some(1),
            read_only: true,
            size_bytes: 16 << 20,
        },
    ];
    for reply in replies {
        let encoded = reply.encode();
        assert!(encoded.len() <= MAX_FRAME);
        assert_eq!(Reply::decode(&encoded).expect("decodes"), reply);
    }

    let mut bad_slot = Reply::DataVolumeInspected {
        volume: VolumeId::new([9; 16]).unwrap(),
        state: VolumeState::Attached.code(),
        slot: Some(1),
        read_only: false,
        size_bytes: 16 << 20,
    }
    .encode();
    bad_slot[18] = 4;
    assert_eq!(Reply::decode(&bad_slot), Err(ProtocolError("slot")));
}
