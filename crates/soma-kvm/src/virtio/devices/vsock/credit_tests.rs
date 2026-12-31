//! Regression tests for dynamic vsock credit update coalescing across `v12` (256 KiB guest
//! buffer) and `v13` (4 MiB guest buffer) peers, plus pre-block credit flushing.

use super::connection::CREDIT_UPDATE_THRESHOLD;
use super::credit::HOST_BUF_ALLOC;
use super::guest_driver::{GuestVsock, hdr};
use super::packet::*;

const V12_GUEST_BUF: u32 = 256 * 1024;
const V13_GUEST_BUF: u32 = 4 * 1024 * 1024;

fn connect_with_buf_alloc(guest: &mut GuestVsock, buf_alloc: u32) -> VsockHeader {
    guest.post_rx(4096);
    let mut request = hdr(VSOCK_OP_REQUEST, 0, 0, 0);
    request.buf_alloc = buf_alloc;
    guest.send(request, &[]);
    let packets = guest.recv();
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].0.op, VSOCK_OP_RESPONSE);
    packets[0].0
}

/// Simulates a Linux `virtio_vsock` guest obeying CVE-2026-23086 `virtio_transport_tx_buf_size()`
/// (`min(peer_buf_alloc, local_buf_alloc)`) with `local_buf_alloc = 256 KiB` (`v12` guest) and
/// zero host->guest `RW` traffic. Before dynamic credit thresholding, transfers >= 256 KiB
/// deadlocked because `CREDIT_UPDATE_THRESHOLD` (512 KiB) exceeded the guest's 256 KiB TX cap.
#[test]
fn v12_guest_256k_effective_tx_window_never_deadlocks_across_256k_1m_and_4m() {
    for total in [
        256 * 1024_usize,
        256 * 1024 + 4096,
        1024 * 1024,
        4 * 1024 * 1024,
    ] {
        let mut guest = GuestVsock::boot();
        let response = connect_with_buf_alloc(&mut guest, V12_GUEST_BUF);
        assert_eq!(response.buf_alloc, HOST_BUF_ALLOC);
        assert_eq!(
            guest
                .device()
                .endpoint()
                .expect("ep")
                .credit_update_threshold(),
            V12_GUEST_BUF / 4,
            "v12 guest must coalesce at 64 KiB, not 512 KiB"
        );

        let effective_tx_window = usize::try_from(response.buf_alloc.min(V12_GUEST_BUF)).unwrap();
        let mut guest_tx_cnt = 0_u32;
        let mut peer_fwd_cnt = response.fwd_cnt;
        let mut sent_total = 0_usize;
        let mut read_total = 0_usize;
        let mut credit_updates = 0_usize;
        let mut read_buf = vec![0_u8; 61_353];
        let payload = vec![0xab_u8; 61_353];

        while read_total < total {
            let mut progressed = false;

            // Guest transmits as many Noise-sized chunks as its 256 KiB effective window allows.
            while sent_total < total {
                let in_flight = usize::try_from(guest_tx_cnt.wrapping_sub(peer_fwd_cnt)).unwrap();
                let free = effective_tx_window.saturating_sub(in_flight);
                if free == 0 {
                    break;
                }
                let want = (total - sent_total)
                    .min(payload.len())
                    .min(usize::try_from(MAX_PAYLOAD_LEN).unwrap())
                    .min(free);
                let mut h = hdr(VSOCK_OP_RW, u32::try_from(want).unwrap(), 0, 0);
                h.buf_alloc = V12_GUEST_BUF;
                guest.send(h, &payload[..want]);
                guest_tx_cnt = guest_tx_cnt.wrapping_add(u32::try_from(want).unwrap());
                sent_total += want;
                progressed = true;
            }

            // Host reads buffered bytes and delivers any credit update triggered by coalescing.
            let n = guest.device().endpoint().expect("ep").read(&mut read_buf);
            if n > 0 {
                read_total += n;
                progressed = true;
            }
            if guest.device().endpoint().expect("ep").credit_update_due() {
                guest.post_rx(4096);
                for (pkt, _) in guest.recv() {
                    if pkt.op == VSOCK_OP_CREDIT_UPDATE {
                        peer_fwd_cnt = pkt.fwd_cnt;
                        credit_updates += 1;
                        progressed = true;
                    }
                }
            }
            assert!(
                progressed,
                "v12 guest deadlocked at sent={sent_total}/{total} read={read_total}/{total} \
                 in_flight={}",
                guest_tx_cnt.wrapping_sub(peer_fwd_cnt)
            );
        }

        assert_eq!(sent_total, total);
        assert_eq!(read_total, total);
        // Each 61,353 B Noise-sized read crosses the 64 KiB threshold every ~122 KiB.
        assert!(
            credit_updates >= total / (2 * usize::try_from(V12_GUEST_BUF / 4).expect("u32")),
            "expected periodic 64 KiB credit updates for {total} B transfer, got {credit_updates}"
        );
    }
}

#[test]
fn v13_guest_4m_window_retains_512k_credit_coalescing() {
    let mut guest = GuestVsock::boot();
    connect_with_buf_alloc(&mut guest, V13_GUEST_BUF);
    assert_eq!(
        guest
            .device()
            .endpoint()
            .expect("ep")
            .credit_update_threshold(),
        CREDIT_UPDATE_THRESHOLD,
        "v13 guest with 4 MiB buffer must keep full 512 KiB coalescing"
    );
}

#[test]
fn flush_credit_if_unadvertised_wakes_once_for_sub_threshold_bytes() {
    let mut guest = GuestVsock::boot();
    connect_with_buf_alloc(&mut guest, V12_GUEST_BUF);

    assert!(
        !guest
            .device()
            .endpoint()
            .expect("ep")
            .flush_credit_if_unadvertised(),
        "nothing consumed yet"
    );

    let mut h = hdr(VSOCK_OP_RW, 4096, 0, 0);
    h.buf_alloc = V12_GUEST_BUF;
    guest.send(h, &[0x55_u8; 4096]);
    let mut buf = [0_u8; 4096];
    assert_eq!(guest.device().endpoint().expect("ep").read(&mut buf), 4096);
    assert!(
        !guest.device().endpoint().expect("ep").credit_update_due(),
        "4 KiB is below the 64 KiB v12 threshold"
    );
    assert!(
        guest
            .device()
            .endpoint()
            .expect("ep")
            .flush_credit_if_unadvertised(),
        "flushing before sleep must queue a credit update once"
    );
    assert!(
        !guest
            .device()
            .endpoint()
            .expect("ep")
            .flush_credit_if_unadvertised(),
        "already queued: must not re-kick redundantly"
    );

    guest.post_rx(4096);
    let packets = guest.recv();
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].0.op, VSOCK_OP_CREDIT_UPDATE);
    assert_eq!(packets[0].0.fwd_cnt, 4096);
    assert!(
        !guest
            .device()
            .endpoint()
            .expect("ep")
            .flush_credit_if_unadvertised(),
        "fwd_cnt is now advertised"
    );
}

#[test]
fn tiny_or_zero_peer_buf_alloc_clamps_threshold_safely_to_one() {
    for tiny in [0_u32, 1, 3, 7] {
        let mut guest = GuestVsock::boot();
        connect_with_buf_alloc(&mut guest, tiny);
        let threshold = guest
            .device()
            .endpoint()
            .expect("ep")
            .credit_update_threshold();
        assert_eq!(threshold, (tiny / 4).max(1));
    }
}
