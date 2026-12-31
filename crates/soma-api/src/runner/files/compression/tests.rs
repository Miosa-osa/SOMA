use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::{ZstdCompressor, ZstdDecompressor, accepts_zstd, decompress_bounded, is_zstd_request};

#[test]
fn accept_encoding_negotiation_handles_quality_and_case() {
    assert!(!accepts_zstd(None));
    assert!(!accepts_zstd(Some("")));
    assert!(!accepts_zstd(Some("gzip, deflate, br")));
    assert!(accepts_zstd(Some("zstd")));
    assert!(accepts_zstd(Some("gzip, ZSTD, br")));
    assert!(accepts_zstd(Some("gzip;q=0.8, zstd;q=1.0")));
    assert!(!accepts_zstd(Some("gzip, zstd;q=0")));
    assert!(!accepts_zstd(Some("zstd;q=0.000, gzip")));
    assert!(!accepts_zstd(Some("zstd;Q=0.0")));
    assert!(accepts_zstd(Some("zstd;q=0.5")));
}

#[test]
fn content_encoding_accepts_identity_or_zstd_and_rejects_others() {
    assert_eq!(is_zstd_request(None), Ok(false));
    assert_eq!(is_zstd_request(Some("")), Ok(false));
    assert_eq!(is_zstd_request(Some("identity")), Ok(false));
    assert_eq!(is_zstd_request(Some("IDENTITY")), Ok(false));
    assert_eq!(is_zstd_request(Some("zstd")), Ok(true));
    assert_eq!(is_zstd_request(Some("  ZSTD  ")), Ok(true));
    let err = is_zstd_request(Some("gzip")).expect_err("gzip refused");
    assert_eq!((err.status, err.code), (400, "INVALID_BODY"));
}

#[test]
fn zstd_level_1_shrinks_base64_random_payload_and_round_trips_streaming() {
    // Deterministic pseudo-random bytes base64-encoded (matching ComputeSDK FS benchmark shape).
    let mut state = 0x1234_5678_9abc_def0_u64;
    let raw: Vec<u8> = (0..1024 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            u8::try_from(state & 0xff).expect("byte")
        })
        .collect();
    let payload = STANDARD.encode(&raw).into_bytes();

    let mut encoder = ZstdCompressor::new().expect("encoder");
    let mut compressed = Vec::new();
    for piece in payload.chunks(256 * 1024) {
        compressed.extend_from_slice(&encoder.compress_chunk(piece).expect("compress"));
    }
    compressed.extend_from_slice(&encoder.finish().expect("finish"));

    assert!(
        compressed.len() < payload.len() * 82 / 100,
        "zstd level-1 should shrink base64 random data by ~25% ({} -> {})",
        payload.len(),
        compressed.len()
    );

    let mut decoder =
        ZstdDecompressor::new(u64::try_from(payload.len()).expect("len")).expect("decoder");
    let mut restored = Vec::new();
    for piece in compressed.chunks(17 * 1024) {
        decoder
            .push(
                piece,
                |out| {
                    restored.extend_from_slice(out);
                    Ok(())
                },
                |err| err,
            )
            .expect("decode chunk");
    }
    decoder
        .finish(
            |out| {
                restored.extend_from_slice(out);
                Ok(())
            },
            |err| err,
        )
        .expect("finish decode");
    assert_eq!(restored, payload);
}

#[test]
fn zstd_decompressor_rejects_oversized_and_truncated_streams() {
    let mut encoder = ZstdCompressor::new().expect("encoder");
    let mut bomb = encoder.compress_chunk(&vec![b'A'; 512 * 1024]).expect("c");
    bomb.extend_from_slice(&encoder.finish().expect("f"));
    assert!(bomb.len() < 1024, "compressible bomb is tiny on the wire");

    let err = decompress_bounded(&bomb, 64 * 1024).expect_err("must reject bomb");
    assert_eq!((err.status, err.code), (413, "FILE_TOO_LARGE"));

    let truncated = &bomb[..bomb.len() / 2];
    let err = decompress_bounded(truncated, 1024 * 1024).expect_err("must reject truncated");
    assert_eq!((err.status, err.code), (400, "INVALID_BODY"));

    let err = decompress_bounded(b"not zstd at all", 1024).expect_err("must reject garbage");
    assert_eq!((err.status, err.code), (400, "INVALID_BODY"));
}
