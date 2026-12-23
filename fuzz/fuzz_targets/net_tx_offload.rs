#![no_main]

//! Drives the transmit path of the offload network device with a hostile
//! `virtio_net_hdr_v1` and every feature set a driver can negotiate.
//!
//! The device is driven through its public seams, activation and the chain
//! handler, so the header parser sees the negotiated features production gives it.

use libfuzzer_sys::fuzz_target;
use soma_kvm::{
    ChainHandler, GuestAddress, GuestMemory, LoopbackBackend, NET_OFFLOAD_FEATURES, NET_TX_QUEUE,
    NetDevice, NetOffloads, VIRTIO_NET_F_CSUM, VIRTIO_NET_F_HOST_TSO4, VIRTIO_NET_F_HOST_TSO6,
    VIRTIO_NET_HDR_GSO_TCPV4, VIRTIO_NET_HDR_GSO_TCPV6, VIRTIO_NET_HDR_LEN, VecGuestMemory,
    VirtioDevice, VirtioNetHdr, walk_chain,
};

const MEMORY_LEN: usize = 1 << 17;
const TABLE: u64 = 0x100;
const PACKET: u64 = 0x1000;
/// Selector bytes before the packet: the feature mask, the chain length, and the split point.
const SELECTORS: usize = 8;

fuzz_target!(|input: &[u8]| {
    let Some((selectors, packet)) = input.split_at_checked(SELECTORS) else {
        return;
    };
    let word = |at: usize| u16::from_le_bytes([selectors[at], selectors[at + 1]]);
    // The mask covers feature bits 0 to 15, every offload the device offers.
    let negotiated = NET_OFFLOAD_FEATURES & !u64::from(word(0));
    let total = u32::from(word(2)) + u32::from(selectors[4] & 0x3f);
    let split = u32::from(word(6)).min(total);

    let mem = VecGuestMemory::flat(MEMORY_LEN).expect("memory");
    let copied = packet.len().min(MEMORY_LEN - 0x1000);
    mem.write_bytes(GuestAddress(PACKET), &packet[..copied])
        .expect("packet");
    // Two descriptors, so the header can straddle a segment boundary.
    descriptor(&mem, 0, PACKET, split, Some(1));
    descriptor(&mem, 1, PACKET + u64::from(split), total - split, None);

    let backend = LoopbackBackend::default().with_vnet_hdr(selectors[5] & 1 == 0);
    let handle = backend.handle();
    let mut device =
        NetDevice::with_offloads(Box::new(backend), [2, 0, 0, 0, 0, 1], NetOffloads::Enabled);
    if device.activate(negotiated).is_err() {
        return;
    }
    device.set_link(true);
    let limits = device.chain_limits(NET_TX_QUEUE);
    let Ok(chain) = walk_chain(&mem, GuestAddress(TABLE), 2, 0, limits) else {
        return;
    };
    let _ = device.handle_chain(NET_TX_QUEUE, &chain, &mem);

    if selectors[5] & 1 == 0 {
        for sent in handle.take_sent() {
            check(&sent, negotiated);
        }
    }
});

/// A frame the host kernel is handed never carries an offload the guest did not
/// negotiate, and never points the kernel outside the frame.
fn check(sent: &[u8], negotiated: u64) {
    let (raw, frame) = sent.split_at(VIRTIO_NET_HDR_LEN);
    let header = VirtioNetHdr::from_bytes(raw.try_into().expect("header"));
    if header.flags != 0 {
        assert_ne!(negotiated & VIRTIO_NET_F_CSUM, 0);
        let end = usize::from(header.csum_start) + usize::from(header.csum_offset) + 2;
        assert!(end <= frame.len());
    }
    if header.gso_type == VIRTIO_NET_HDR_GSO_TCPV4 {
        assert_ne!(negotiated & VIRTIO_NET_F_HOST_TSO4, 0);
    }
    if header.gso_type == VIRTIO_NET_HDR_GSO_TCPV6 {
        assert_ne!(negotiated & VIRTIO_NET_F_HOST_TSO6, 0);
    }
}

fn descriptor(mem: &VecGuestMemory, index: u16, addr: u64, len: u32, next: Option<u16>) {
    let mut raw = [0_u8; 16];
    raw[..8].copy_from_slice(&addr.to_le_bytes());
    raw[8..12].copy_from_slice(&len.to_le_bytes());
    raw[12..14].copy_from_slice(&u16::from(next.is_some()).to_le_bytes());
    raw[14..].copy_from_slice(&next.unwrap_or(0).to_le_bytes());
    mem.write_bytes(GuestAddress(TABLE + u64::from(index) * 16), &raw)
        .expect("descriptor");
}
