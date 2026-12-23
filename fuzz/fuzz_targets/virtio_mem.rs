#![no_main]

//! Drives the virtio-mem device with a sequence of hostile plug, unplug, and
//! state requests, host size changes, and driver resets.

use libfuzzer_sys::fuzz_target;
use soma_kvm::{
    ChainHandler, GuestAddress, GuestMemory, MEM_BLOCK_SIZE, MEM_FEATURES, MemDevice,
    RecordingBacking, VIRTQ_DESC_F_NEXT, VIRTQ_DESC_F_WRITE, VecGuestMemory, VirtioDevice,
    walk_chain,
};

const TABLE: u64 = 0x100;
const REQUEST: u64 = 0x200;
const RESPONSE: u64 = 0x300;
const REQUEST_LEN: usize = 24;
const REGION_BLOCKS: u64 = 130;
const REGION_ADDR: u64 = 1 << 32;
/// One operation byte, one block byte, and one request.
const STEP: usize = REQUEST_LEN + 2;

fuzz_target!(|input: &[u8]| {
    let mut device = MemDevice::new(
        REGION_ADDR,
        REGION_BLOCKS * MEM_BLOCK_SIZE,
        Box::new(RecordingBacking::default()),
    )
    .expect("device");
    device.activate(MEM_FEATURES).expect("activation");
    let mem = VecGuestMemory::flat(0x1000).expect("memory");
    descriptor(&mem, 0, REQUEST, 24, VIRTQ_DESC_F_NEXT);
    descriptor(&mem, 1, RESPONSE, 10, VIRTQ_DESC_F_WRITE);

    for step in input.chunks_exact(STEP) {
        let (operation, block) = (step[0], u64::from(step[1]));
        if operation == 0 {
            device.reset();
            device.activate(MEM_FEATURES).expect("reactivation");
        }
        if operation & 1 == 1 {
            let _ = device.set_requested_size(block * MEM_BLOCK_SIZE);
        }
        let mut request: [u8; REQUEST_LEN] = step[2..].try_into().expect("request");
        if operation & 2 == 2 {
            // Most addresses are nowhere near the region, so half the requests name a block of it.
            request[..2].copy_from_slice(&u16::from(operation >> 6).to_le_bytes());
            request[8..16].copy_from_slice(&(REGION_ADDR + block * MEM_BLOCK_SIZE).to_le_bytes());
        }
        mem.write_bytes(GuestAddress(REQUEST), &request)
            .expect("request");
        let chain = walk_chain(&mem, GuestAddress(TABLE), 2, 0, device.chain_limits(0))
            .expect("a fixed chain");
        let before = device.plugged_size();
        device
            .handle_chain(0, &chain, &mem)
            .expect("a request never faults the device");
        let after = device.plugged_size();
        assert!(after <= device.region_size());
        // A guest may keep what it held above a lowered request, but may never take more.
        assert!(after <= before || after <= device.requested_size());
    }
    let _ = device.restore_state(input);
});

fn descriptor(mem: &VecGuestMemory, index: u64, addr: u64, len: u32, flags: u16) {
    let mut raw = [0_u8; 16];
    raw[..8].copy_from_slice(&addr.to_le_bytes());
    raw[8..12].copy_from_slice(&len.to_le_bytes());
    raw[12..14].copy_from_slice(&flags.to_le_bytes());
    raw[14..].copy_from_slice(&1_u16.to_le_bytes());
    mem.write_bytes(GuestAddress(TABLE + index * 16), &raw)
        .expect("descriptor");
}
