//! Wire encoding and decoding tests for two-stage `Request::Prepare` and `Request::Claim`.

use std::num::NonZeroU64;

use super::*;
use crate::HotplugBytes;

fn generation(
    overlay: bool,
    network: bool,
    volume: Option<u64>,
    hotplug: Option<u64>,
) -> Generation {
    let mut machine = MachineSpec::new(
        VcpuCount::new(2).expect("vcpus"),
        MemoryBytes::new(2 << 30).expect("memory"),
        DiskBytes::new(4 << 30).expect("disk"),
    )
    .with_contract(crate::ContractVersion::new(7).expect("contract"));
    if let Some(bytes) = hotplug {
        machine = machine.with_hotplug(HotplugBytes::new(bytes).expect("hotplug"));
    }
    let mut devices = DeclaredDevices::new(overlay, network);
    if let Some(bytes) = volume {
        devices = devices.with_volume_capacity(NonZeroU64::new(bytes).expect("volume"));
    }
    Generation::new(
        GenerationId::new([0x33; 32]).expect("generation"),
        machine,
        devices,
    )
}

#[test]
fn prepare_round_trips_without_any_tenant_identity() {
    let cases = [
        generation(true, true, None, None),
        generation(true, true, None, Some(2 << 30)),
        generation(true, false, Some(10 << 30), None),
        generation(false, true, Some(10 << 30), Some(1 << 30)),
    ];
    for spec in cases {
        let request = Request::Prepare(spec.clone());
        let encoded = request.encode();
        assert!(encoded.is_ascii() && !encoded.contains('\n'));
        // Prepare must never contain tenant operation/instance hex fields or tuning flags.
        assert!(!encoded.contains("tuning="));
        if spec.devices().volume_capacity().is_some() {
            assert!(encoded.starts_with("prepare_volume "), "{encoded}");
        } else {
            assert!(encoded.starts_with("prepare "), "{encoded}");
        }
        assert_eq!(Request::decode(&encoded), Ok(request));
    }
}

#[test]
fn a_capture_names_its_generation_and_no_instance() {
    let cases = [
        (generation(true, true, None, Some(1 << 30)), "capture "),
        (
            generation(true, false, Some(10 << 30), None),
            "capture_volume ",
        ),
    ];
    for (spec, verb) in cases {
        let request = Request::Capture(spec.clone());
        let encoded = request.encode();
        assert!(encoded.starts_with(verb), "{encoded}");
        let fields = |text: &str| text.split_once(' ').map(|(_, rest)| rest.to_owned());
        assert_eq!(fields(&encoded), fields(&Request::Prepare(spec).encode()));
        assert_eq!(Request::decode(&encoded), Ok(request));
        assert!(Request::decode(&format!("{encoded} 1 2")).is_err());
    }
}

#[test]
fn prepare_rejects_malformed_volume_hotplug_or_trailing_tokens() {
    let plain = Request::Prepare(generation(true, true, None, None)).encode();
    for bad in [
        format!("{plain} 0"),
        format!("{plain} tuning=1"),
        format!("{plain} 1024 extra"),
    ] {
        assert!(Request::decode(&bad).is_err(), "{bad}");
    }
    let with_vol = Request::Prepare(generation(true, true, Some(10 << 30), None)).encode();
    let zero_vol = with_vol.replacen(&(10_u64 << 30).to_string(), "0", 1);
    assert!(Request::decode(&zero_vol).is_err());
}

#[test]
fn claim_round_trips_across_volume_network_hotplug_and_tuning_combinations() {
    let capacity = 10_u64 << 30;
    for (volume, has_network, prefix) in [
        (None, false, "claim "),
        (None, true, "claim_net "),
        (Some(capacity), false, "claim_volume 10737418240 "),
        (Some(capacity), true, "claim_volume_net 10737418240 "),
    ] {
        let spec = generation(true, true, volume, Some(1 << 30));
        let launch = Launch::new(operation(), instance(), spec).with_ephemeral_writeback(true);
        let request = Request::Claim {
            launch,
            has_network,
        };
        let encoded = request.encode();
        assert!(encoded.starts_with(prefix), "{encoded}");
        assert_eq!(Request::decode(&encoded), Ok(request));
    }
}

#[test]
fn claim_with_network_fds_refuses_undeclared_network() {
    let spec = generation(true, false, None, None);
    let launch = Launch::new(operation(), instance(), spec);
    let encoded = Request::Claim {
        launch,
        has_network: true,
    }
    .encode();
    assert_eq!(
        Request::decode(&encoded),
        Err(ControlError::InvalidValue("declared network"))
    );
}
