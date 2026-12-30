//! Wire encoding and strict validation for extra data-volume control requests and slot counts.

use std::num::NonZeroU64;

use super::{ControlError, DeclaredDevices, Generation, Launch, Request, instance, launch};

fn persistent_launch(extra_volumes: u8, hotplug: Option<u64>, writeback: bool) -> Launch {
    let base = launch();
    let generation = base.generation();
    let mut machine = generation.machine();
    if let Some(bytes) = hotplug {
        machine = machine.with_hotplug(crate::HotplugBytes::new(bytes).expect("hotplug"));
    }
    let capacity = NonZeroU64::new(10 * 1024 * 1024 * 1024).expect("capacity");
    let devices = generation
        .devices()
        .with_volume_capacity(capacity)
        .with_extra_volumes(extra_volumes);
    Launch::new(
        base.operation_id(),
        base.instance_id(),
        Generation::new(generation.id(), machine, devices),
    )
    .with_ephemeral_writeback(writeback)
}

#[test]
fn extra_volume_attach_and_detach_round_trip_and_reject_invalid_fields() {
    for slot in 0..crate::MAX_EXTRA_VOLUMES {
        for read_only in [false, true] {
            let attach = Request::AttachExtraVolume {
                instance: instance(),
                slot,
                read_only,
            };
            let encoded = attach.encode();
            assert!(encoded.starts_with("extra_volume_attach "), "{encoded}");
            assert_eq!(Request::decode(&encoded), Ok(attach));
        }
        let detach = Request::DetachExtraVolume {
            instance: instance(),
            slot,
        };
        let encoded = detach.encode();
        assert!(encoded.starts_with("extra_volume_detach "), "{encoded}");
        assert_eq!(Request::decode(&encoded), Ok(detach));
    }

    let id = "02".repeat(16);
    for bad in [
        format!("extra_volume_attach {id} 4 0"),
        format!("extra_volume_attach {id} 0 2"),
        format!("extra_volume_attach {id} 0"),
        format!("extra_volume_attach {id} 0 0 extra"),
        format!("extra_volume_detach {id} 4"),
        format!("extra_volume_detach {id}"),
        format!("extra_volume_detach {id} 0 extra"),
    ] {
        assert!(Request::decode(&bad).is_err(), "{bad}");
    }
}

#[test]
fn declared_extra_volumes_omit_suffix_when_zero_and_round_trip_for_prepare_claim_and_launch() {
    let without = persistent_launch(0, None, false);
    assert!(
        !Request::Launch(without.clone())
            .encode()
            .contains("extra_volumes=")
    );
    assert!(
        !Request::Prepare(without.generation().clone())
            .encode()
            .contains("extra_volumes=")
    );

    for (extra, hotplug, writeback) in [
        (1, None, false),
        (4, None, true),
        (2, Some(1 << 30), false),
        (4, Some(2 << 30), true),
    ] {
        let spec = persistent_launch(extra, hotplug, writeback);
        let suffix = format!(" extra_volumes={extra}");
        for request in [
            Request::Prepare(spec.generation().clone()),
            Request::Capture(spec.generation().clone()),
            Request::Launch(spec.clone()),
            Request::Claim {
                launch: spec.clone(),
                has_network: true,
            },
            Request::Recover(spec.clone(), [7; 32]),
            Request::Fork(
                spec.clone(),
                [7; 32],
                crate::InstanceId::new([9; 16]).expect("source"),
            ),
        ] {
            let encoded = request.encode();
            assert!(encoded.ends_with(&suffix), "{encoded}");
            assert_eq!(Request::decode(&encoded), Ok(request));
        }
    }
}

#[test]
fn extra_volumes_reject_missing_slot_six_volume_and_bad_counts() {
    let plain = Request::Launch(launch()).encode();
    let plain_prepare = Request::Prepare(launch().generation().clone()).encode();
    for bad in [
        format!("{plain} extra_volumes=4"),
        format!("{plain_prepare} extra_volumes=4"),
        format!("{plain} extra_volumes=0"),
        format!("{plain} extra_volumes=5"),
        format!("{plain} tuning=1 extra_volumes=0"),
        format!("{plain} extra_volumes=1 extra_volumes=2"),
    ] {
        let err = Request::decode(&bad).expect_err(&bad);
        assert!(
            matches!(
                err,
                ControlError::InvalidValue("extra volumes") | ControlError::TrailingField
            ),
            "unexpected error for {bad}: {err:?}"
        );
    }

    assert!(
        DeclaredDevices::new(true, true)
            .try_with_extra_volumes(4)
            .is_some()
    );
    assert!(
        DeclaredDevices::new(true, true)
            .try_with_extra_volumes(5)
            .is_none()
    );
}
