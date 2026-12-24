use super::*;

#[test]
fn large_binary_answer_round_trips_compactly() {
    let bytes = [0, 127, 128, 255].repeat(1024 * 1024);
    assert_eq!(bytes.len(), MAX_FILE_BYTES);
    let mut wire = Vec::new();
    write_file_answer(
        &mut wire,
        &FileAnswer::Range {
            bytes: bytes.clone(),
            end: true,
        },
    )
    .expect("encoded answer");
    assert!(
        wire.len() < bytes.len() + 256,
        "binary frame must not inflate 4 MiB payload into JSON integer arrays (got {} bytes)",
        wire.len()
    );
    assert_eq!(
        read_file_answer(&mut wire.as_slice()).expect("decoded answer"),
        FileAnswer::Range { bytes, end: true }
    );
}

#[test]
fn large_write_range_request_round_trips_compactly() {
    let bytes = [1, 42, 200, 254].repeat(1024 * 1024);
    let operation = FileOperation::WriteRange {
        path: b"/tmp/large.bin".to_vec(),
        offset: 8 * 1024 * 1024,
        create: false,
        shorten: true,
        bytes: bytes.clone(),
    };
    let mut wire = Vec::new();
    write_file_request(&mut wire, &operation).expect("encoded request");
    assert!(
        wire.len() < bytes.len() + 512,
        "binary request frame must carry raw bytes (got {} bytes)",
        wire.len()
    );
    assert_eq!(
        read_file_request(&mut wire.as_slice()).expect("decoded request"),
        operation
    );
}

#[test]
fn a_whole_file_replacement_carries_its_bytes_raw() {
    let bytes = [9, 0, 255, 17].repeat(1024 * 1024);
    let operation = FileOperation::Replace {
        path: b"/etc/app.toml".to_vec(),
        bytes: bytes.clone(),
    };
    let mut wire = Vec::new();
    write_file_request(&mut wire, &operation).expect("encoded request");
    assert!(wire.len() < bytes.len() + 512, "got {} bytes", wire.len());
    assert_eq!(
        read_file_request(&mut wire.as_slice()).expect("decoded request"),
        operation
    );
}

#[test]
fn reads_legacy_pure_json_frames() {
    let expected = FileAnswer::Read {
        bytes: vec![0, 127, 255],
    };
    let json = serde_json::to_vec(&expected).expect("legacy json");
    let mut wire = u32::try_from(json.len())
        .expect("fits")
        .to_be_bytes()
        .to_vec();
    wire.extend_from_slice(&json);
    assert_eq!(
        read_file_answer(&mut wire.as_slice()).expect("decoded legacy"),
        expected
    );
}

#[test]
fn rejects_overlong_and_truncated_frames() {
    let prefix = u32::MAX.to_be_bytes();
    assert_eq!(
        read_file_request(&mut prefix.as_slice())
            .expect_err("length")
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        read_file_request(&mut [0, 0, 0, 3, b'{'].as_slice())
            .expect_err("short")
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
}
