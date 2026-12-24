#![no_main]

//! Reads hostile ledger state: the records of the two host daemons, one at a time and as the
//! directory a daemon opens when it starts.
//!
//! A host daemon's record is covered by a checksum and a network broker's by the digest of the
//! intent it carries, so mutated bytes rarely reach the field decoders behind them. Each record is
//! therefore also decoded with that seal made right, and the same sealed records are written to a
//! directory and opened, which is what folds them into workers and assignments.

use std::{fs, path::Path};

use libfuzzer_sys::fuzz_target;
use sha2::{Digest, Sha256};
use soma_hostd::{RECORD_LEN, Record};
use soma_netd::{AssignmentRecord, MAX_ENCODED_INTENT, MAX_RECORD, NetworkIntent};

/// The most record files one input becomes.
const FILES: usize = 12;
const NETD_HEADER: usize = MAX_RECORD - MAX_ENCODED_INTENT;
/// Where the profile digest and then the intent digest sit in a broker record.
const NETD_PROFILE: usize = 8 + 2 + 16 + 4 + 16 + 16 + 4;

/// `bytes` as one daemon record whose checksum is right, whatever its fields say.
fn sealed_host_record(bytes: &[u8]) -> [u8; RECORD_LEN] {
    let mut record = [0; RECORD_LEN];
    let body = RECORD_LEN - 32;
    let given = bytes.len().min(body);
    record[..given].copy_from_slice(&bytes[..given]);
    let checksum: [u8; 32] = Sha256::digest(&record[..body]).into();
    record[body..].copy_from_slice(&checksum);
    record
}

/// `bytes` as one broker record whose digests are those of the intent it carries, when it
/// carries one.
fn sealed_broker_record(bytes: &[u8]) -> Vec<u8> {
    let mut record = bytes.to_vec();
    if let Some(Ok(intent)) = record.get(NETD_HEADER..).map(NetworkIntent::decode) {
        record[NETD_PROFILE..NETD_PROFILE + 32].copy_from_slice(&intent.profile().0);
        record[NETD_PROFILE + 32..NETD_PROFILE + 64].copy_from_slice(&intent.digest().0);
    }
    record
}

fn decode_host(bytes: &[u8]) {
    if let Some(record) = Record::decode(bytes) {
        assert_eq!(Record::decode(&record.encode()), Some(record));
    }
}

fn decode_broker(bytes: &[u8]) {
    if let Ok(record) = AssignmentRecord::decode(bytes) {
        assert_eq!(AssignmentRecord::decode(&record.encode()), Ok(record));
    }
}

/// An empty directory of this process, under the system temporary directory.
fn scratch(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("soma-fuzz-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("a scratch directory");
    root
}

fn put(root: &Path, name: &str, bytes: &[u8]) {
    fs::write(root.join(name), bytes).expect("a scratch file");
}

/// Opens a daemon ledger made of `chunks`: each is a record, sealed or as given, or one of the
/// two files a retirement leaves.
fn open_host_ledger(chunks: &[&[u8]]) {
    let root = scratch("hostd-ledger");
    for (index, chunk) in chunks.iter().enumerate() {
        let Some((kind, body)) = chunk.split_first() else {
            continue;
        };
        let name = format!("{:016x}.rec", index + 1);
        match kind % 8 {
            0 => put(&root, "retired.workers", body),
            1 => put(&root, "operations.retired", body),
            2 => put(&root, &name, body),
            _ => put(&root, &name, &sealed_host_record(body)),
        }
    }
    if let Ok(ledger) = soma_hostd::Ledger::open(&root) {
        let _ = ledger.records();
        let _ = ledger.entries();
        let _ = ledger.claims();
    }
}

/// Opens a broker ledger made of `chunks`: each is an assignment under its own name, sealed or
/// as given, with or without the marker that it was released.
fn open_broker_ledger(chunks: &[&[u8]]) {
    let root = scratch("netd-ledger");
    for (index, chunk) in chunks.iter().enumerate() {
        let Some((kind, body)) = chunk.split_first() else {
            continue;
        };
        let stem = format!("{:032x}-{:08x}", index + 1, 1);
        if kind & 1 == 0 {
            put(
                &root,
                &format!("{stem}.assigned"),
                &sealed_broker_record(body),
            );
        } else {
            put(&root, &format!("{stem}.assigned"), body);
        }
        if kind & 2 != 0 {
            put(&root, &format!("{stem}.released"), b"released\n");
        }
    }
    if let Ok(ledger) = soma_netd::Ledger::open(&root) {
        let _ = ledger.entries();
    }
}

fuzz_target!(|input: &[u8]| {
    decode_host(input);
    decode_host(&sealed_host_record(input));
    decode_broker(input);
    decode_broker(&sealed_broker_record(input));

    let Some((selector, rest)) = input.split_first() else {
        return;
    };
    if selector & 1 == 0 {
        let chunks: Vec<&[u8]> = rest.chunks(RECORD_LEN - 31).take(FILES).collect();
        open_host_ledger(&chunks);
    } else {
        // The first byte of the rest says how long each record is, so one input can hold
        // several short assignments or one that carries a long intent.
        let Some((length, rest)) = rest.split_first() else {
            return;
        };
        let length = NETD_HEADER + 1 + usize::from(*length) * 4;
        let chunks: Vec<&[u8]> = rest.chunks(length).take(FILES).collect();
        open_broker_ledger(&chunks);
    }
});
