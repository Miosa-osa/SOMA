//! The durable volume's place in the compatibility profile, split out to hold its parent
//! inside the source budget.

use super::*;
use crate::snapshot::device_state::MAX_QUEUES;
use crate::snapshot::manifest::tests::sample_manifest_with_mem;

#[test]
fn a_machine_without_a_volume_carries_the_six_slot_profile_it_always_had() {
    // The compatibility profile is what a machine has, not what the format allows: a Generation
    // that declared no durable volume carries six slot entries and no seventh entry, so its
    // profile is exactly the profile it carried before the volume slot existed.
    let host = matching_host();
    assert_eq!(host.devices.len(), 6);
    assert!(
        host.devices.get(6).is_none(),
        "an undeclared durable volume must add no entry"
    );
    // The six slots the format always had, positional: slot 5 is the optional memory device and
    // is absent on a machine that did not declare it, exactly as before the volume existed.
    assert_eq!(host.devices[5], None);
    assert!(host.devices[..5].iter().all(Option::is_some));
    let manifest = sample_manifest();
    assert_eq!(check(&host, &manifest), Ok(()));
    // Slot 6 exists in the device vocabulary, so an undeclared machine must never be asked for
    // an expectation it cannot have.
    assert_ne!(
        check(&host, &manifest),
        Err(Incompatibility::MissingSection(SectionRole::Device6))
    );
    assert_ne!(
        check(&host, &manifest),
        Err(Incompatibility::UnexpectedSection(SectionRole::Device6))
    );
}

#[test]
fn the_memory_slot_is_required_exactly_when_the_host_declares_it() {
    let with = sample_manifest_with_mem();
    let without = sample_manifest();
    let mut host = matching_host();
    // The common case: neither side has a memory device.
    assert_eq!(check(&host, &without), Ok(()));
    // The machine was captured resizable and this host builds a fixed-size one: refused, because
    // the captured driver negotiated a device this machine would not have.
    assert_eq!(
        check(&host, &with),
        Err(Incompatibility::UnexpectedSection(SectionRole::Device5))
    );
    // The host declares the device and the snapshot has none: refused the other way.
    host.devices[5] = Some(DeviceExpectation {
        kind: DeviceKind::Mem,
        negotiated_features: device_fixtures::features_for(DeviceKind::Mem),
        queue_limits: device_fixtures::queue_limits_for(DeviceKind::Mem),
    });
    assert_eq!(
        check(&host, &without),
        Err(Incompatibility::MissingSection(SectionRole::Device5))
    );
    assert_eq!(check(&host, &with), Ok(()));
}

/// One pinned expectation: the kind, the negotiated features, and the queue limits.
type PinnedExpectation = (DeviceKind, u64, [u16; MAX_QUEUES]);

/// The expectation list of a machine that declares no durable volume, captured by running this
/// fixture at the trunk commit `cf471022ec`, the last one before the volume slot existed.
///
/// Six entries, positional, with the optional memory device absent at slot 5.
const PRE_VOLUME_PROFILE: [Option<PinnedExpectation>; 6] = [
    Some((DeviceKind::RootBlock, 4_294_967_392, [256, 0, 0])),
    Some((DeviceKind::OverlayBlock, 4_294_967_872, [256, 0, 0])),
    Some((DeviceKind::Net, 4_294_967_328, [256, 256, 0])),
    Some((DeviceKind::Vsock, 4_294_967_296, [256, 256, 64])),
    Some((DeviceKind::Rng, 4_294_967_296, [64, 0, 0])),
    None,
];

#[test]
fn the_six_slot_profile_is_the_one_captured_before_the_volume_slot_existed() {
    let host = matching_host();
    assert_eq!(host.devices.len(), PRE_VOLUME_PROFILE.len());
    for (index, (actual, expected)) in host.devices.iter().zip(PRE_VOLUME_PROFILE).enumerate() {
        match expected {
            Some((kind, negotiated_features, queue_limits)) => {
                let actual = actual.unwrap_or_else(|| panic!("slot {index} is absent"));
                assert_eq!(actual.kind, kind, "slot {index} kind");
                assert_eq!(
                    actual.negotiated_features, negotiated_features,
                    "slot {index} features"
                );
                assert_eq!(actual.queue_limits, queue_limits, "slot {index} queues");
            }
            None => assert!(actual.is_none(), "slot {index} must stay absent"),
        }
    }
}

fn manifest_with_extra_devices(kinds: &[DeviceKind]) -> Manifest {
    let base = sample_manifest();
    let mut sections = base.sections().to_vec();
    for kind in kinds {
        let role = SectionRole::device(kind.slot()).expect("device role");
        sections.push(Section::new(role, device_fixtures::sample(*kind).encode()).unwrap());
    }
    sections.sort_by_key(|section| section.role().code());
    Manifest::new(base.header().clone(), sections).unwrap()
}

fn host_with_extra_devices(kinds: &[DeviceKind]) -> HostProfile {
    let mut host = matching_host();
    for kind in kinds {
        host.devices.push(Some(DeviceExpectation {
            kind: *kind,
            negotiated_features: device_fixtures::features_for(*kind),
            queue_limits: device_fixtures::queue_limits_for(*kind),
        }));
    }
    host
}

#[test]
fn extra_volume_sections_are_required_when_declared_and_rejected_when_undeclared() {
    let seven = [DeviceKind::VolumeBlock];
    let eleven = [
        DeviceKind::VolumeBlock,
        DeviceKind::ExtraVolume0,
        DeviceKind::ExtraVolume1,
        DeviceKind::ExtraVolume2,
        DeviceKind::ExtraVolume3,
    ];
    let seven_manifest = manifest_with_extra_devices(&seven);
    let eleven_manifest = manifest_with_extra_devices(&eleven);
    let six_host = matching_host();
    let seven_host = host_with_extra_devices(&seven);
    let eleven_host = host_with_extra_devices(&eleven);

    // 6-slot host refuses unexpected Device6 and Device7 sections.
    assert_eq!(
        check(&six_host, &seven_manifest),
        Err(Incompatibility::UnexpectedSection(SectionRole::Device6))
    );
    let only_extra0 = manifest_with_extra_devices(&[DeviceKind::ExtraVolume0]);
    assert_eq!(
        check(&six_host, &only_extra0),
        Err(Incompatibility::UnexpectedSection(SectionRole::Device7))
    );

    // 7-slot host accepts 7-slot manifest and rejects unexpected Device7.
    assert_eq!(check(&seven_host, &seven_manifest), Ok(()));
    assert_eq!(
        check(&seven_host, &eleven_manifest),
        Err(Incompatibility::UnexpectedSection(SectionRole::Device7))
    );

    // 11-slot host accepts matching 11-slot manifest and rejects missing Device7.
    assert_eq!(check(&eleven_host, &eleven_manifest), Ok(()));
    let decoded = Manifest::decode(&eleven_manifest.encode()).expect("decode 11-slot");
    assert_eq!(check(&eleven_host, &decoded), Ok(()));
    assert_eq!(
        check(&eleven_host, &seven_manifest),
        Err(Incompatibility::MissingSection(SectionRole::Device7))
    );
}
