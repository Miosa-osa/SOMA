use std::{
    io::BufReader,
    os::unix::net::UnixListener,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

use soma::{FileAnswer, FileOperation, InstanceId, MAX_FILE_BYTES};

use crate::file_wire::{self, FileWireReply};

use super::super::{
    Answer, Call, channel, file_stream,
    wire::{MAX_LINE_BYTES, Refusal},
};

fn instance(hex: char) -> InstanceId {
    InstanceId::new(hex.to_string().repeat(InstanceId::LENGTH)).expect("instance")
}

#[test]
fn persistent_file_stream_reuses_one_connection_across_multiple_4mib_chunks() {
    let directory = tempfile::tempdir().expect("dir");
    let id = instance('a');
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let accepts = AtomicUsize::new(0);
    let payload = vec![0x5a_u8; MAX_FILE_BYTES];

    thread::scope(|scope| {
        let accepts_ref = &accepts;
        let server = scope.spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            accepts_ref.fetch_add(1, Ordering::SeqCst);
            let call = channel::hear::<Call>(&stream, Duration::from_secs(5), MAX_LINE_BYTES);
            assert!(matches!(call, Some(Call::FileStream { .. })));
            channel::answer(&stream, &Answer::FileStreamed).expect("upgrade");
            for _ in 0..3 {
                let op = file_wire::read_operation(&mut stream).expect("op");
                let FileOperation::WriteRange { bytes, .. } = op else {
                    panic!("expected write_range");
                };
                assert_eq!(bytes.len(), MAX_FILE_BYTES);
                let reply = FileWireReply::<Refusal>::Answered(FileAnswer::Written {
                    bytes: bytes.len() as u64,
                });
                file_wire::write_reply(&mut stream, &reply).expect("reply");
            }
            let _ignored = file_wire::write_yield(&mut stream);
        });

        for offset in 0..3_u64 {
            let op = FileOperation::WriteRange {
                path: b"/tmp/chunk.bin".to_vec(),
                offset: offset * MAX_FILE_BYTES as u64,
                create: offset == 0,
                shorten: offset == 2,
                bytes: payload.clone(),
            };
            let answer =
                file_stream::call(directory.path(), &id, &op, None, Duration::from_secs(10))
                    .expect("binary call");
            assert_eq!(
                answer,
                FileAnswer::Written {
                    bytes: MAX_FILE_BYTES as u64
                }
            );
        }
        server.join().expect("server");
    });

    assert_eq!(
        accepts.load(Ordering::SeqCst),
        1,
        "all three 4 MiB chunks reused one persistent connection"
    );
    file_stream::evict(directory.path(), &id);
}

#[test]
fn yielded_stream_reconnects_cleanly_without_losing_the_request() {
    let directory = tempfile::tempdir().expect("dir");
    let id = instance('b');
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");

    thread::scope(|scope| {
        let server = scope.spawn(move || {
            // First connection serves one op, then yields before reading the next.
            let (mut first, _) = listener.accept().expect("first");
            assert!(matches!(
                channel::hear::<Call>(&first, Duration::from_secs(5), MAX_LINE_BYTES),
                Some(Call::FileStream { .. })
            ));
            channel::answer(&first, &Answer::FileStreamed).expect("upgrade");
            let op = file_wire::read_operation(&mut first).expect("first op");
            assert!(matches!(op, FileOperation::Exists { .. }));
            file_wire::write_reply(
                &mut first,
                &FileWireReply::<Refusal>::Answered(FileAnswer::Status { kind: None }),
            )
            .expect("first reply");
            file_wire::write_yield(&mut first).expect("yield");
            drop(first);

            // Second connection receives the retried op.
            let (mut second, _) = listener.accept().expect("second");
            assert!(matches!(
                channel::hear::<Call>(&second, Duration::from_secs(5), MAX_LINE_BYTES),
                Some(Call::FileStream { .. })
            ));
            channel::answer(&second, &Answer::FileStreamed).expect("upgrade");
            let op = file_wire::read_operation(&mut second).expect("second op");
            assert!(matches!(op, FileOperation::Exists { .. }));
            file_wire::write_reply(
                &mut second,
                &FileWireReply::<Refusal>::Answered(FileAnswer::Done),
            )
            .expect("second reply");
        });

        let exists = FileOperation::Exists {
            path: b"/tmp/x".to_vec(),
        };
        let first = file_stream::call(
            directory.path(),
            &id,
            &exists,
            None,
            Duration::from_secs(10),
        )
        .expect("first");
        assert_eq!(first, FileAnswer::Status { kind: None });
        let second = file_stream::call(
            directory.path(),
            &id,
            &exists,
            None,
            Duration::from_secs(10),
        )
        .expect("second after yield");
        assert_eq!(second, FileAnswer::Done);
        server.join().expect("server");
    });
    file_stream::evict(directory.path(), &id);
}

#[test]
fn falls_back_to_legacy_json_call_against_older_machine_host() {
    let directory = tempfile::tempdir().expect("dir");
    let id = instance('c');
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");

    thread::scope(|scope| {
        let server = scope.spawn(move || {
            // Simulate older machine-host: drops socket on unknown `FileStream` variant.
            let (first, _) = listener.accept().expect("first");
            let _unknown = channel::hear::<Call>(&first, Duration::from_secs(5), MAX_LINE_BYTES);
            drop(first);

            // Accepts legacy JSON `Call::File`.
            let (mut second, _) = listener.accept().expect("second");
            let mut reader = BufReader::new(second.try_clone().expect("clone"));
            let call = channel::read_line::<Call>(&mut reader).expect("legacy call");
            assert!(matches!(call, Call::File { .. }));
            channel::write_line(
                &mut second,
                &Answer::FileAnswered {
                    answer: FileAnswer::Done,
                },
            )
            .expect("legacy reply");
        });

        let op = FileOperation::MakeDirectory {
            path: b"/tmp/legacy".to_vec(),
        };
        let answer = file_stream::call(directory.path(), &id, &op, None, Duration::from_secs(10))
            .expect("legacy fallback");
        assert_eq!(answer, FileAnswer::Done);
        server.join().expect("server");
    });
    file_stream::evict(directory.path(), &id);
}

#[test]
fn persistent_file_stream_reads_256k_1m_4m_and_16m_over_one_connection() {
    const SIZES: [usize; 4] = [256 * 1024, 1024 * 1024, 4 * 1024 * 1024, 16 * 1024 * 1024];

    let directory = tempfile::tempdir().expect("dir");
    let id = instance('d');
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");
    let accepts = AtomicUsize::new(0);
    let expected_chunks: usize = SIZES.iter().map(|size| size.div_ceil(MAX_FILE_BYTES)).sum();

    let byte_at = |offset: u64, index: usize| -> u8 {
        let pos = offset.wrapping_add(u64::try_from(index).expect("index"));
        u8::try_from(pos.wrapping_mul(31).wrapping_add(17) & 0xff).expect("u8")
    };

    thread::scope(|scope| {
        let accepts_ref = &accepts;
        let server = scope.spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            accepts_ref.fetch_add(1, Ordering::SeqCst);
            let call = channel::hear::<Call>(&stream, Duration::from_secs(5), MAX_LINE_BYTES);
            assert!(matches!(call, Some(Call::FileStream { .. })));
            channel::answer(&stream, &Answer::FileStreamed).expect("upgrade");
            for _ in 0..expected_chunks {
                let op = file_wire::read_operation(&mut stream).expect("read op");
                let FileOperation::ReadRange { offset, length, .. } = op else {
                    panic!("expected read_range");
                };
                let len = usize::try_from(length).expect("chunk len");
                let bytes: Vec<u8> = (0..len).map(|i| byte_at(offset, i)).collect();
                let reply =
                    FileWireReply::<Refusal>::Answered(FileAnswer::Range { bytes, end: false });
                file_wire::write_reply(&mut stream, &reply).expect("reply");
            }
            let _ignored = file_wire::write_yield(&mut stream);
        });

        for total in SIZES {
            let mut offset = 0_usize;
            while offset < total {
                let want = (total - offset).min(MAX_FILE_BYTES);
                let op = FileOperation::ReadRange {
                    path: b"/tmp/download.bin".to_vec(),
                    offset: u64::try_from(offset).expect("offset"),
                    length: u32::try_from(want).expect("want"),
                };
                let answer =
                    file_stream::call(directory.path(), &id, &op, None, Duration::from_secs(10))
                        .expect("binary read");
                let FileAnswer::Range { bytes, .. } = answer else {
                    panic!("expected Range answer");
                };
                assert_eq!(bytes.len(), want);
                let expected: Vec<u8> = (0..want)
                    .map(|i| byte_at(u64::try_from(offset).expect("offset"), i))
                    .collect();
                assert_eq!(bytes, expected, "mismatch at total={total} offset={offset}");
                offset += want;
            }
        }
        server.join().expect("server");
    });

    assert_eq!(
        accepts.load(Ordering::SeqCst),
        1,
        "all download sizes (256 KiB..16 MiB) reused one persistent stream"
    );
    file_stream::evict(directory.path(), &id);
}

#[test]
fn initial_yield_on_fresh_stream_retries_open_stream_once() {
    let directory = tempfile::tempdir().expect("dir");
    let id = instance('e');
    let listener = UnixListener::bind(channel::socket_path(directory.path(), &id)).expect("bind");

    thread::scope(|scope| {
        let server = scope.spawn(move || {
            let (mut first, _) = listener.accept().expect("first");
            assert!(matches!(
                channel::hear::<Call>(&first, Duration::from_secs(5), MAX_LINE_BYTES),
                Some(Call::FileStream { .. })
            ));
            channel::answer(&first, &Answer::FileStreamed).expect("upgrade");
            file_wire::write_yield(&mut first).expect("immediate yield");
            drop(first);

            let (mut second, _) = listener.accept().expect("second");
            assert!(matches!(
                channel::hear::<Call>(&second, Duration::from_secs(5), MAX_LINE_BYTES),
                Some(Call::FileStream { .. })
            ));
            channel::answer(&second, &Answer::FileStreamed).expect("upgrade");
            assert!(matches!(
                file_wire::read_operation(&mut second).expect("op"),
                FileOperation::Exists { .. }
            ));
            let reply = FileWireReply::<Refusal>::Answered(FileAnswer::Done);
            file_wire::write_reply(&mut second, &reply).expect("reply");
        });

        let op = FileOperation::Exists {
            path: b"/tmp/retry".to_vec(),
        };
        let answer = file_stream::call(directory.path(), &id, &op, None, Duration::from_secs(10))
            .expect("retry succeeded");
        assert_eq!(answer, FileAnswer::Done);
        server.join().expect("server");
    });
    file_stream::evict(directory.path(), &id);
}
