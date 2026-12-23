#![no_main]

//! Decodes hostile snapshot bytes: both manifests and every section payload.
//!
//! A section is covered by its digest, so mutated manifest bytes rarely reach
//! the payload decoders. They are therefore also driven directly.

use libfuzzer_sys::fuzz_target;
use soma_kvm::snapshot::{
    device_state::DeviceState,
    hotplug,
    kvm_state::{ClockState, IrqRoutingState, IrqchipState, PitState, VcpuState, VmState},
    manifest::{CheckpointManifest, MAGIC, Manifest, SCHEMA_VERSION},
};

macro_rules! round_trip {
    ($type:ty, $bytes:expr) => {
        if let Ok(value) = <$type>::decode($bytes) {
            assert_eq!(<$type>::decode(&value.encode()).as_ref(), Ok(&value));
        }
    };
}

fuzz_target!(|input: &[u8]| {
    round_trip!(CheckpointManifest, input);
    let mut manifest = MAGIC.to_vec();
    manifest.extend_from_slice(&SCHEMA_VERSION.to_be_bytes());
    manifest.extend_from_slice(input);
    round_trip!(Manifest, &manifest);

    let Some((selector, payload)) = input.split_first() else {
        return;
    };
    match selector % 8 {
        0 => round_trip!(VcpuState, payload),
        1 => round_trip!(VmState, payload),
        2 => round_trip!(IrqchipState, payload),
        3 => round_trip!(IrqRoutingState, payload),
        4 => round_trip!(ClockState, payload),
        5 => round_trip!(PitState, payload),
        6 => {
            if let Ok(region) = hotplug::decode(payload) {
                assert_eq!(hotplug::decode(&hotplug::encode(region)), Ok(region));
            }
        }
        _ => {
            let slot = payload.first().copied().unwrap_or(0);
            if let Ok(device) = DeviceState::decode_for_slot(slot, payload) {
                assert_eq!(
                    DeviceState::decode_for_slot(slot, &device.encode()).as_ref(),
                    Ok(&device)
                );
            }
        }
    }
});
