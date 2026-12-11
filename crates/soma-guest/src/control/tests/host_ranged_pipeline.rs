use std::thread;

use crate::{FileFailure, FileOutcome, FileRequest, GuestMessage, HostMessage, MAX_CHUNK_BYTES};

use super::super::{RangeRead, RangeWrite, WholeFileWrite};
use super::host_file::repaired_host;

#[test]
fn pipelined_range_read_drains_extra_replies_on_early_eof_without_poisoning() {
    let requested = MAX_CHUNK_BYTES * 10;
    let file_bytes: Vec<u8> = (0..(MAX_CHUNK_BYTES * 2 + 17))
        .map(|index| u8::try_from(index % 251).expect("byte"))
        .collect();
    let expected = file_bytes.clone();
    let (host, mut raw, observed) = repaired_host();
    let host_thread = thread::spawn(move || {
        let (host, outcome) = host
            .read_range(b"/tmp/short", 0, requested, requested)
            .expect("first read");
        let (host, follow_up) = host
            .file(FileRequest::Exists {
                path: b"/tmp/short".as_slice().into(),
            })
            .expect("session stays reusable after EOF drain");
        (host, outcome, follow_up)
    });

    loop {
        let HostMessage::File { operation, request } = raw.receive() else {
            panic!("expected file request");
        };
        match request {
            FileRequest::Read { offset, length, .. } => {
                let start = usize::try_from(offset).expect("offset");
                let wanted = usize::try_from(length).expect("length");
                let slice = if start >= file_bytes.len() {
                    &[][..]
                } else {
                    let stop = start.saturating_add(wanted).min(file_bytes.len());
                    &file_bytes[start..stop]
                };
                let end = start.saturating_add(slice.len()) >= file_bytes.len();
                raw.send(GuestMessage::file_outcome(
                    operation,
                    FileOutcome::Read {
                        bytes: slice.into(),
                        end,
                    },
                ));
            }
            FileRequest::Exists { .. } => {
                raw.send(GuestMessage::file_outcome(
                    operation,
                    FileOutcome::Status { kind: None },
                ));
                break;
            }
            _ => panic!("unexpected request"),
        }
    }

    let (_host, outcome, follow_up) = host_thread.join().expect("host thread");
    assert_eq!(
        outcome,
        RangeRead::Bytes {
            bytes: expected,
            end: true,
        }
    );
    assert_eq!(follow_up, FileOutcome::Status { kind: None });
    assert_eq!(observed.poison(), 0);
}

#[test]
fn pipelined_range_read_recovers_from_mid_stream_short_non_eof_read() {
    let total = MAX_CHUNK_BYTES * 3 + 19;
    let file_bytes: Vec<u8> = (0..total)
        .map(|index| u8::try_from((index * 7) % 253).expect("byte"))
        .collect();
    let expected = file_bytes.clone();
    let (host, mut raw, observed) = repaired_host();
    let host_thread = thread::spawn(move || {
        let (host, outcome) = host
            .read_range(b"/tmp/short-read", 0, total, total)
            .expect("read");
        let (host, follow_up) = host
            .file(FileRequest::Exists {
                path: b"/tmp/short-read".as_slice().into(),
            })
            .expect("session stays reusable");
        (host, outcome, follow_up)
    });

    let mut shortened_once = false;
    loop {
        let HostMessage::File { operation, request } = raw.receive() else {
            panic!("expected file request");
        };
        match request {
            FileRequest::Read { offset, length, .. } => {
                let start = usize::try_from(offset).expect("offset");
                let mut wanted = usize::try_from(length).expect("length");
                if start == MAX_CHUNK_BYTES && !shortened_once {
                    wanted = 1234;
                    shortened_once = true;
                }
                let stop = start.saturating_add(wanted).min(file_bytes.len());
                let slice = if start >= file_bytes.len() {
                    &[][..]
                } else {
                    &file_bytes[start..stop]
                };
                let end = stop >= file_bytes.len();
                raw.send(GuestMessage::file_outcome(
                    operation,
                    FileOutcome::Read {
                        bytes: slice.into(),
                        end,
                    },
                ));
            }
            FileRequest::Exists { .. } => {
                raw.send(GuestMessage::file_outcome(
                    operation,
                    FileOutcome::Status { kind: None },
                ));
                break;
            }
            _ => panic!("unexpected request"),
        }
    }

    let (_host, outcome, follow_up) = host_thread.join().expect("host thread");
    assert_eq!(
        outcome,
        RangeRead::Bytes {
            bytes: expected,
            end: true,
        }
    );
    assert_eq!(follow_up, FileOutcome::Status { kind: None });
    assert_eq!(observed.poison(), 0);
}

#[test]
fn pipelined_range_write_drains_in_flight_replies_on_mid_stream_failure() {
    let payload = vec![9_u8; MAX_CHUNK_BYTES * 6 + 11];
    let (host, mut raw, observed) = repaired_host();
    let host_thread = thread::spawn(move || {
        let (host, outcome) = host
            .write_range(
                RangeWrite {
                    path: b"/tmp/fail",
                    offset: 0,
                    create: false,
                    shorten: true,
                    bytes: &payload,
                },
                payload.len(),
            )
            .expect("write");
        let (host, follow_up) = host
            .file(FileRequest::Exists {
                path: b"/tmp/fail".as_slice().into(),
            })
            .expect("session stays reusable after write failure drain");
        (host, outcome, follow_up)
    });

    let mut writes = 0_usize;
    loop {
        let HostMessage::File { operation, request } = raw.receive() else {
            panic!("expected file request");
        };
        match request {
            FileRequest::Write { bytes, .. } => {
                writes += 1;
                let answer = if writes == 2 {
                    FileOutcome::Failed(FileFailure::Failed)
                } else {
                    FileOutcome::Written {
                        bytes: u64::try_from(bytes.len()).expect("len"),
                    }
                };
                raw.send(GuestMessage::file_outcome(operation, answer));
            }
            FileRequest::Exists { .. } => {
                raw.send(GuestMessage::file_outcome(
                    operation,
                    FileOutcome::Status { kind: None },
                ));
                break;
            }
            _ => panic!("unexpected request"),
        }
    }

    let (_host, outcome, follow_up) = host_thread.join().expect("host thread");
    assert_eq!(outcome, WholeFileWrite::Failed(FileFailure::Failed));
    assert_eq!(follow_up, FileOutcome::Status { kind: None });
    assert_eq!(observed.poison(), 0);
}
