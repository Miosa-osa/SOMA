use std::io::Cursor;

use soma::{FileAnswer, FileEntry, FileKind, FileOperation, FileRefusal, MAX_FILE_BYTES};

use super::{
    BINARY_MAGIC, FileWireReply, ReplyFrame, YIELD_MAGIC, read_operation, read_reply,
    write_operation, write_reply, write_yield,
};

#[test]
fn large_write_range_and_read_range_round_trip_compactly() {
    let payload: Vec<u8> = (0..MAX_FILE_BYTES)
        .map(|index| u8::try_from((index * 31) % 251).expect("byte"))
        .collect();
    let op = FileOperation::WriteRange {
        path: b"/tmp/large.bin".to_vec(),
        offset: 8 * 1024 * 1024,
        create: false,
        shorten: true,
        bytes: payload.clone(),
    };
    let mut wire = Vec::new();
    write_operation(&mut wire, &op).expect("encode write_range");
    assert_eq!(wire[0], BINARY_MAGIC);
    assert!(
        wire.len() < MAX_FILE_BYTES + 256,
        "binary framing avoids 4x JSON expansion: {} bytes",
        wire.len()
    );
    let decoded = read_operation(&mut Cursor::new(&wire)).expect("decode write_range");
    assert_eq!(decoded, op);

    let reply: FileWireReply<String> = FileWireReply::Answered(FileAnswer::Range {
        bytes: payload,
        end: true,
    });
    let mut reply_wire = Vec::new();
    write_reply(&mut reply_wire, &reply).expect("encode range reply");
    assert!(
        reply_wire.len() < MAX_FILE_BYTES + 128,
        "binary reply avoids 4x JSON expansion: {} bytes",
        reply_wire.len()
    );
    let decoded_reply: ReplyFrame<String> =
        read_reply(&mut Cursor::new(&reply_wire)).expect("decode range reply");
    assert_eq!(decoded_reply, ReplyFrame::Reply(reply));
}

#[test]
fn metadata_operations_refusals_and_yield_round_trip() {
    let operations = [
        FileOperation::Write {
            path: b"/tmp/w".to_vec(),
            bytes: b"hello".to_vec(),
        },
        FileOperation::Replace {
            path: b"/tmp/r".to_vec(),
            bytes: b"world".to_vec(),
        },
        FileOperation::Read {
            path: b"/tmp/a".to_vec(),
        },
        FileOperation::ReadRange {
            path: b"/tmp/a".to_vec(),
            offset: 12,
            length: 4096,
        },
        FileOperation::Stat {
            path: b"/tmp/a".to_vec(),
        },
        FileOperation::Rename {
            path: b"/tmp/a".to_vec(),
            to: b"/tmp/b".to_vec(),
        },
        FileOperation::Remove {
            path: b"/tmp/b".to_vec(),
            recursive: true,
        },
        FileOperation::SetMode {
            path: b"/tmp/a".to_vec(),
            mode: 0o644,
        },
        FileOperation::MakeDirectory {
            path: b"/tmp/d".to_vec(),
        },
        FileOperation::Exists {
            path: b"/tmp/a".to_vec(),
        },
        FileOperation::ReadDirectory {
            path: b"/tmp".to_vec(),
        },
    ];
    for op in operations {
        let mut wire = Vec::new();
        write_operation(&mut wire, &op).expect("encode");
        let decoded = read_operation(&mut Cursor::new(&wire)).expect("decode");
        assert_eq!(decoded, op);
    }

    let replies = [
        FileWireReply::Answered(FileAnswer::Read {
            bytes: b"abc".to_vec(),
        }),
        FileWireReply::Answered(FileAnswer::Written { bytes: 5 }),
        FileWireReply::Answered(FileAnswer::Done),
        FileWireReply::Answered(FileAnswer::Status {
            kind: Some(FileKind::File),
        }),
        FileWireReply::Answered(FileAnswer::Stat {
            kind: FileKind::File,
            size: 99,
            mode: 0o644,
            modified: 1_700_000_000,
        }),
        FileWireReply::Answered(FileAnswer::Listed {
            entries: vec![FileEntry {
                name: b"one".to_vec(),
                kind: FileKind::File,
                metadata: None,
            }],
            more: false,
        }),
        FileWireReply::Answered(FileAnswer::Refused(FileRefusal::NotFound)),
        FileWireReply::Refused("unavailable".to_owned()),
    ];
    for reply in replies {
        let mut wire = Vec::new();
        write_reply(&mut wire, &reply).expect("encode reply");
        let decoded: ReplyFrame<String> =
            read_reply(&mut Cursor::new(&wire)).expect("decode reply");
        assert_eq!(decoded, ReplyFrame::Reply(reply));
    }

    let mut yielded = Vec::new();
    write_yield(&mut yielded).expect("encode yield");
    assert_eq!(yielded, [YIELD_MAGIC]);
    let decoded: ReplyFrame<String> = read_reply(&mut Cursor::new(&yielded)).expect("decode yield");
    assert_eq!(decoded, ReplyFrame::Yielded);
}

#[test]
fn rejects_oversized_or_mismatched_binary_frames() {
    let oversized_op = FileOperation::Write {
        path: b"/tmp/big".to_vec(),
        bytes: vec![0_u8; MAX_FILE_BYTES + 1],
    };
    assert!(write_operation(&mut Vec::new(), &oversized_op).is_err());

    let bad_magic = [0x99_u8, 0, 0, 0, 1, b'{', 0, 0, 0, 0];
    assert!(read_operation(&mut Cursor::new(&bad_magic)).is_err());
    assert!(read_reply::<String>(&mut Cursor::new(&bad_magic)).is_err());

    let header = serde_json::to_vec(&FileOperation::Stat {
        path: b"/tmp/a".to_vec(),
    })
    .expect("header");
    let mut bad = Vec::new();
    bad.push(BINARY_MAGIC);
    bad.extend_from_slice(&u32::try_from(header.len()).expect("len").to_be_bytes());
    bad.extend_from_slice(&header);
    bad.extend_from_slice(&3_u32.to_be_bytes());
    bad.extend_from_slice(b"abc");
    assert!(read_operation(&mut Cursor::new(&bad)).is_err());
}

#[cfg(unix)]
#[test]
fn unix_socket_binary_wire_beats_json_array_wire_handily() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::UnixStream;
    use std::thread;
    use std::time::Instant;

    const CHUNKS: usize = 6;
    let payload: Vec<u8> = (0..MAX_FILE_BYTES)
        .map(|index| u8::try_from((index * 17) % 251).expect("byte"))
        .collect();

    // Legacy JSON integer array round trip over UnixStream.
    let (mut client_json, server_json) = UnixStream::pair().expect("pair");
    let server = thread::spawn(move || {
        let mut reader = BufReader::with_capacity(64 * 1024, server_json.try_clone().expect("c"));
        let mut writer = server_json;
        for _ in 0..CHUNKS {
            let mut line = Vec::new();
            reader.read_until(b'\n', &mut line).expect("read");
            let op: FileOperation = serde_json::from_slice(&line).expect("json decode");
            let FileOperation::WriteRange { bytes, .. } = op else {
                panic!("expected write_range");
            };
            let mut out = serde_json::to_vec(&FileAnswer::Range { bytes, end: false }).expect("e");
            out.push(b'\n');
            writer.write_all(&out).expect("write");
        }
    });
    let json_start = Instant::now();
    let mut json_reader = BufReader::with_capacity(64 * 1024, client_json.try_clone().expect("c"));
    for _ in 0..CHUNKS {
        let op = FileOperation::WriteRange {
            path: b"/tmp/bench.bin".to_vec(),
            offset: 0,
            create: false,
            shorten: false,
            bytes: payload.clone(),
        };
        let mut line = serde_json::to_vec(&op).expect("json encode");
        line.push(b'\n');
        client_json.write_all(&line).expect("write");
        let mut reply = Vec::new();
        json_reader.read_until(b'\n', &mut reply).expect("read");
        let answer: FileAnswer = serde_json::from_slice(&reply).expect("json reply");
        assert!(matches!(answer, FileAnswer::Range { bytes, .. } if bytes.len() == MAX_FILE_BYTES));
    }
    let json_elapsed = json_start.elapsed();
    server.join().expect("json server");

    // New binary-trailer persistent stream round trip over UnixStream.
    let (mut client_bin, mut server_bin) = UnixStream::pair().expect("pair");
    let server = thread::spawn(move || {
        for _ in 0..CHUNKS {
            let op = read_operation(&mut server_bin).expect("bin decode");
            let FileOperation::WriteRange { bytes, .. } = op else {
                panic!("expected write_range");
            };
            let reply = FileWireReply::<String>::Answered(FileAnswer::Range { bytes, end: false });
            write_reply(&mut server_bin, &reply).expect("bin encode");
        }
    });
    let bin_start = Instant::now();
    for _ in 0..CHUNKS {
        let op = FileOperation::WriteRange {
            path: b"/tmp/bench.bin".to_vec(),
            offset: 0,
            create: false,
            shorten: false,
            bytes: payload.clone(),
        };
        write_operation(&mut client_bin, &op).expect("bin write");
        let reply: ReplyFrame<String> = read_reply(&mut client_bin).expect("bin read");
        assert!(matches!(
            reply,
            ReplyFrame::Reply(FileWireReply::Answered(FileAnswer::Range { bytes, .. }))
                if bytes.len() == MAX_FILE_BYTES
        ));
    }
    let bin_elapsed = bin_start.elapsed();
    server.join().expect("bin server");

    let total_mib =
        f64::from(u32::try_from(CHUNKS * MAX_FILE_BYTES * 2).expect("total")) / (1024.0 * 1024.0);
    let json_mibs = total_mib / json_elapsed.as_secs_f64();
    let bin_mibs = total_mib / bin_elapsed.as_secs_f64();
    eprintln!(
        "file_wire microbench ({total_mib:.0} MiB W+R): json={:.1} ms ({json_mibs:.1} MiB/s), binary={:.1} ms ({bin_mibs:.1} MiB/s), speedup={:.1}x",
        json_elapsed.as_secs_f64() * 1000.0,
        bin_elapsed.as_secs_f64() * 1000.0,
        json_elapsed.as_secs_f64() / bin_elapsed.as_secs_f64()
    );
    assert!(
        bin_elapsed < json_elapsed,
        "binary framing ({bin_elapsed:?}) must beat JSON ({json_elapsed:?})"
    );
}
