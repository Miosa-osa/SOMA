//! Tests and throughput comparison for Guest API level 9 AES-256-GCM 512 KiB bulk framing
//! and strict backwards compatibility with level 8 (`v12`) guests.

use std::{thread, time::Instant};

use crate::{
    ControlFailureClass, ControlStage, FileOutcome, FileRequest, GUEST_API_LEVEL, GuestApi,
    GuestControl, GuestMessage, GuestRequest, HostControl, HostMessage, MAX_BULK_CHUNK_BYTES,
    MAX_CHUNK_BYTES, RangeRead, RangeWrite, WholeFileWrite, record::bulk::BulkSession,
};

use super::{
    host_file::repaired_host,
    support::{deadline, launch, pair},
};

#[test]
fn level_eight_guest_never_receives_bulk_cipher_and_fails_lifecycle_locally() {
    let (host, mut raw, observed) = repaired_host();
    let host_thread = thread::spawn(move || {
        let (host, api) = host.probe_guest_api(b"v12nonce").expect("probe");
        assert_eq!(api, GuestApi::Level(8));
        assert!(!api.has_bulk_files());
        assert!(!host.is_bulk_cipher());
        let err = host
            .enable_bulk_cipher()
            .err()
            .expect("level 8 must refuse bulk cipher locally");
        assert_eq!(err.stage(), ControlStage::File);
        assert_eq!(err.class(), ControlFailureClass::Lifecycle);
    });

    let HostMessage::File { operation, request } = raw.receive() else {
        panic!("expected probe read");
    };
    assert!(matches!(request, FileRequest::Read { .. }));
    raw.send(GuestMessage::file_outcome(
        operation,
        FileOutcome::Read {
            bytes: b"8 v12nonce\n".as_slice().into(),
            end: true,
        },
    ));
    host_thread.join().expect("host thread");
    assert_eq!(observed.poison(), 1);
}

fn serve_file(
    request: FileRequest,
    is_bulk: bool,
    store: &mut Vec<u8>,
    saw_bulk_chunk: &mut bool,
) -> FileOutcome {
    match request {
        FileRequest::Read {
            path,
            offset,
            length,
        } => {
            if let Some(nonce) = path.strip_prefix(crate::GUEST_API_PROBE_PREFIX) {
                let mut out = format!("{GUEST_API_LEVEL} ").into_bytes();
                out.extend_from_slice(nonce);
                out.push(b'\n');
                return FileOutcome::Read {
                    bytes: out.into(),
                    end: true,
                };
            }
            let cap = if is_bulk {
                MAX_BULK_CHUNK_BYTES
            } else {
                MAX_CHUNK_BYTES
            };
            let start = usize::try_from(offset).expect("offset");
            let wanted = usize::try_from(length).expect("len").min(cap);
            if wanted > MAX_CHUNK_BYTES {
                *saw_bulk_chunk = true;
            }
            let stop = start.saturating_add(wanted).min(store.len());
            let slice = if start >= store.len() {
                &[][..]
            } else {
                &store[start..stop]
            };
            FileOutcome::Read {
                bytes: slice.into(),
                end: stop >= store.len(),
            }
        }
        FileRequest::Write {
            offset,
            shorten,
            bytes,
            ..
        } => {
            if bytes.len() > MAX_CHUNK_BYTES {
                *saw_bulk_chunk = true;
            }
            let start = usize::try_from(offset).expect("offset");
            let end = start + bytes.len();
            if store.len() < end {
                store.resize(end, 0);
            }
            store[start..end].copy_from_slice(&bytes);
            if shorten {
                store.truncate(end);
            }
            FileOutcome::Written {
                bytes: u64::try_from(bytes.len()).expect("len"),
            }
        }
        _ => FileOutcome::Done,
    }
}

#[test]
fn level_nine_guest_upgrades_to_bulk_and_transfers_multi_megabyte_files() {
    let (host_material, guest_material) = launch();
    let (host_io, guest_io, host_obs, guest_obs) = pair();

    let guest_thread = thread::spawn(move || {
        let guest = GuestControl::connect(guest_material, guest_io, deadline()).expect("connect");
        let (guest, req) = guest.next_request(deadline()).expect("prepare");
        assert!(matches!(req, GuestRequest::Prepare { .. }));
        let mut guest = guest.repair_complete(deadline()).expect("repair");
        let mut store = Vec::new();
        let mut saw_bulk_chunk = false;

        loop {
            let (next, req) = guest.next_request(deadline()).expect("request");
            match req {
                GuestRequest::File { request, .. } => {
                    let outcome = serve_file(
                        request,
                        next.is_bulk_cipher(),
                        &mut store,
                        &mut saw_bulk_chunk,
                    );
                    guest = next.file_outcome(&outcome, deadline()).expect("outcome");
                }
                GuestRequest::Shutdown { .. } => {
                    next.shutdown_ack(deadline()).expect("shutdown ack");
                    return (store, saw_bulk_chunk);
                }
                other => panic!("unexpected request: {other:?}"),
            }
        }
    });

    let host = HostControl::connect(host_material, host_io)
        .expect("host connect")
        .prepare()
        .expect("host prepare");
    let (host, api) = host.probe_guest_api(b"v13nonce").expect("probe");
    assert_eq!(api, GuestApi::Level(9));
    assert!(api.has_bulk_files());
    let host = host.enable_bulk_cipher().expect("enable bulk");
    assert!(host.is_bulk_cipher());
    let host = host.enable_bulk_cipher().expect("idempotent");

    let payload: Vec<u8> = (0..4 * 1024 * 1024 + 137)
        .map(|i| u8::try_from((i * 31) % 251).expect("byte"))
        .collect();
    let (host, written) = host
        .write_range(
            RangeWrite {
                path: b"/workspace/bulk.bin",
                offset: 0,
                create: true,
                shorten: true,
                bytes: &payload,
            },
            payload.len(),
        )
        .expect("bulk write");
    assert_eq!(written, WholeFileWrite::Written);

    let (host, read_back) = host
        .read_range(b"/workspace/bulk.bin", 0, payload.len(), payload.len())
        .expect("bulk read");
    assert_eq!(
        read_back,
        RangeRead::Bytes {
            bytes: payload.clone(),
            end: true,
        }
    );

    let op = crate::OperationId::new([0x42; 16]).expect("op");
    host.shutdown(op).expect("shutdown");
    let (stored, saw_bulk_chunk) = guest_thread.join().expect("guest");
    assert!(saw_bulk_chunk, "must use >60 KiB bulk chunks");
    assert_eq!(stored, payload);
    assert_eq!((host_obs.poison(), guest_obs.poison()), (0, 0));
}

#[test]
fn bulk_session_rejects_tampered_and_reordered_frames_and_poisons() {
    let key = [0x11_u8; 32];
    let transcript = [0x22_u8; 32];
    let mut host = BulkSession::new(&key, &transcript, true).expect("host");
    let mut guest = BulkSession::new(&key, &transcript, false).expect("guest");

    let f0 = host.seal(b"first").expect("seal 0");
    let f1 = host.seal(b"second").expect("seal 1");
    assert_eq!(
        guest.open_in_place(f0[4..].to_vec()).expect("open 0"),
        b"first"
    );
    assert_eq!(
        guest.open_in_place(f1[4..].to_vec()).expect("open 1"),
        b"second"
    );

    assert!(guest.open_in_place(f0[4..].to_vec()).is_err());
    let f2 = host.seal(b"third").expect("seal 2");
    assert_eq!(
        guest.open_in_place(f2[4..].to_vec()),
        Err(crate::Error::SessionPoisoned)
    );

    let mut host2 = BulkSession::new(&key, &transcript, true).expect("host2");
    let mut guest2 = BulkSession::new(&key, &transcript, false).expect("guest2");
    let mut bad = host2.seal(b"payload").expect("seal")[4..].to_vec();
    bad[0] ^= 0x01;
    assert_eq!(
        guest2.open_in_place(bad),
        Err(crate::Error::PeerRecordRejected)
    );
}

fn noise_pair() -> (crate::AuthenticatedSession, crate::AuthenticatedSession) {
    let binding = crate::SessionBinding::new([1; 32], [2; 16], [3; 16], [4; 32]).expect("binding");
    let keypair = crate::ResponderKeypair::generate().expect("keypair");
    let host_psk = crate::InstancePsk::provision_for([2; 16], [5; 32]).expect("host psk");
    let guest_psk = crate::InstancePsk::provision_for([2; 16], [5; 32]).expect("guest psk");
    let (waiting, first) =
        crate::InitiatorHandshake::start(&binding, keypair.public_key(), host_psk).expect("init");
    let pending =
        crate::ResponderHandshake::accept(&binding, keypair.private_key(), guest_psk, &first)
            .expect("accept");
    let second = pending.response().to_vec();
    (
        waiting.finish(&second).expect("host"),
        pending.finish().expect("guest"),
    )
}

#[test]
fn bulk_aes_256_gcm_512k_throughput_benchmark() {
    let (mut noise_a, mut noise_b) = noise_pair();
    let total_bytes = 32 * 1024 * 1024_usize;
    let noise_chunk = vec![0x3c_u8; MAX_CHUNK_BYTES];
    let noise_rounds = total_bytes / noise_chunk.len();
    let t0 = Instant::now();
    for _ in 0..noise_rounds {
        let framed = noise_a.seal(&noise_chunk).expect("noise seal");
        let plain = noise_b.open(&framed).expect("noise open");
        assert_eq!(plain.len(), noise_chunk.len());
    }
    let noise_elapsed = t0.elapsed();

    let key = [0x5a_u8; 32];
    let transcript = [0xa5_u8; 32];
    let mut sender = BulkSession::new(&key, &transcript, true).expect("sender");
    let mut receiver = BulkSession::new(&key, &transcript, false).expect("receiver");
    let chunk = vec![0x3c_u8; MAX_BULK_CHUNK_BYTES];
    let rounds = 64_u32;
    let started = Instant::now();
    for _ in 0..rounds {
        let framed = sender.seal(&chunk).expect("seal");
        let plain = receiver.open_in_place(framed[4..].to_vec()).expect("open");
        assert_eq!(plain.len(), chunk.len());
    }
    let bulk_elapsed = started.elapsed();
    let noise_mib = f64::from(u32::try_from(noise_rounds * noise_chunk.len()).expect("u32"))
        / (1024.0 * 1024.0);
    let bulk_mib = f64::from(rounds) * 0.5;
    let noise_mib_s = noise_mib / noise_elapsed.as_secs_f64().max(1e-9);
    let bulk_mib_s = bulk_mib / bulk_elapsed.as_secs_f64().max(1e-9);
    eprintln!(
        "soma-guest crypto bench (32 MiB seal+open): noise_60k={:.1} ms ({noise_mib_s:.1} MiB/s) vs bulk_aes256gcm_512k={:.1} ms ({bulk_mib_s:.1} MiB/s) -> {:.2}x",
        noise_elapsed.as_secs_f64() * 1000.0,
        bulk_elapsed.as_secs_f64() * 1000.0,
        bulk_mib_s / noise_mib_s.max(1e-9),
    );
}
