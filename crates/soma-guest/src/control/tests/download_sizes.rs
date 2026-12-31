//! End-to-end `read_range` regression tests across 256 KiB, 1 MiB, 4 MiB, and 16 MiB against
//! both a Level-8 (`v12`, bounded 256 KiB guest TX window) guest and a Level-9 (`v13`) bulk guest.

use std::thread;

use crate::{
    FileOutcome, FileRequest, GUEST_API_LEVEL, GuestApi, GuestControl, GuestRequest, HostControl,
    MAX_BULK_CHUNK_BYTES, MAX_CHUNK_BYTES, OperationId, RangeRead,
};

use super::{
    bounded_io::bounded_pair,
    support::{deadline, launch},
};

const V12_WINDOW_BYTES: usize = 256 * 1024;
const DOWNLOAD_SIZES: [usize; 4] = [256 * 1024, 1024 * 1024, 4 * 1024 * 1024, 16 * 1024 * 1024];

fn pattern_bytes(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i.wrapping_mul(31) ^ (i >> 7)) & 0xff).expect("byte"))
        .collect()
}

fn handle_file_read(
    request: FileRequest,
    advertised_level: u8,
    is_bulk: bool,
    max_file: &[u8],
) -> FileOutcome {
    let FileRequest::Read {
        path,
        offset,
        length,
    } = request
    else {
        return FileOutcome::Done;
    };
    if let Some(nonce) = path.strip_prefix(crate::GUEST_API_PROBE_PREFIX) {
        let mut out = format!("{advertised_level} ").into_bytes();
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
    let total: usize = std::str::from_utf8(&path)
        .expect("utf8")
        .strip_prefix("/tmp/sz-")
        .expect("prefix")
        .parse()
        .expect("size");
    let start = usize::try_from(offset).expect("offset");
    let stop = start
        .saturating_add(usize::try_from(length).expect("len").min(cap))
        .min(total);
    FileOutcome::Read {
        bytes: max_file.get(start..stop).unwrap_or(&[]).into(),
        end: stop >= total,
    }
}

fn verify_downloads_for_guest_level(advertised_level: u8, enable_bulk: bool, g2h_cap: usize) {
    let (host_material, guest_material) = launch();
    let (host_io, guest_io) = bounded_pair(g2h_cap);
    let max_file = pattern_bytes(*DOWNLOAD_SIZES.last().expect("sizes"));
    let expected = max_file.clone();

    let guest_thread = thread::spawn(move || {
        let guest = GuestControl::connect(guest_material, guest_io, deadline()).expect("connect");
        let (guest, req) = guest.next_request(deadline()).expect("prepare");
        assert!(matches!(req, GuestRequest::Prepare { .. }));
        let mut guest = guest.repair_complete(deadline()).expect("repair");

        loop {
            let (next, req) = guest.next_request(deadline()).expect("request");
            match req {
                GuestRequest::File { request, .. } => {
                    let outcome = handle_file_read(
                        request,
                        advertised_level,
                        next.is_bulk_cipher(),
                        &max_file,
                    );
                    guest = next.file_outcome(&outcome, deadline()).expect("outcome");
                }
                GuestRequest::Shutdown { .. } => {
                    next.shutdown_ack(deadline()).expect("shutdown");
                    return;
                }
                other => panic!("unexpected request: {other:?}"),
            }
        }
    });

    let mut host = HostControl::connect(host_material, host_io)
        .expect("connect")
        .prepare()
        .expect("prepare");
    let (h, api) = host.probe_guest_api(b"dlcheck").expect("probe");
    assert_eq!(api, GuestApi::Level(advertised_level));
    host = if enable_bulk {
        h.enable_bulk_cipher().expect("enable bulk")
    } else {
        h
    };
    assert_eq!(host.is_bulk_cipher(), enable_bulk);

    for size in DOWNLOAD_SIZES {
        let path = format!("/tmp/sz-{size}");
        let mut collected = Vec::with_capacity(size);
        let mut offset = 0_u64;
        loop {
            let chunk_req = 4 * 1024 * 1024;
            let (next, read) = host
                .read_range(path.as_bytes(), offset, chunk_req, chunk_req)
                .expect("read_range");
            host = next;
            let RangeRead::Bytes { bytes, end } = read else {
                panic!("unexpected outcome for size={size}: {read:?}");
            };
            offset += u64::try_from(bytes.len()).expect("len");
            collected.extend_from_slice(&bytes);
            if end {
                break;
            }
        }
        assert_eq!(collected.len(), size, "level={advertised_level}");
        assert_eq!(collected, expected[..size], "mismatch at size={size}");
    }

    host.shutdown(OperationId::new([0x77; 16]).expect("op"))
        .expect("shutdown");
    guest_thread.join().expect("guest");
}

#[test]
fn level_eight_v12_guest_downloads_256k_1m_4m_and_16m_under_256k_window() {
    verify_downloads_for_guest_level(8, false, V12_WINDOW_BYTES);
}

#[test]
fn level_nine_v13_guest_downloads_256k_1m_4m_and_16m_over_bulk_channel() {
    verify_downloads_for_guest_level(GUEST_API_LEVEL, true, 2 * 1024 * 1024);
}
