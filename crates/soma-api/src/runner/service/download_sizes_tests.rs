//! `GET /fs/download` size-sweep tests across `256 KiB`, `1 MiB`, `4 MiB`, and `16 MiB` for both
//! plain and `Accept-Encoding: zstd` responses.

use std::sync::Arc;

use super::{
    flow_tests::{Engine, runner},
    transfer_tests::{created, drained, header},
    zstd_transfer_tests::download_with,
};
use crate::runner::files::compression::decompress_bounded;

const SIZES: [usize; 4] = [256 * 1024, 1024 * 1024, 4 * 1024 * 1024, 16 * 1024 * 1024];

fn deterministic_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i.wrapping_mul(13).wrapping_add(i >> 9)) % 64 + 48).expect("ascii"))
        .collect()
}

#[tokio::test]
async fn download_plain_and_zstd_covers_256k_1m_4m_and_16m() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;

    for size in SIZES {
        let path = format!("/workspace/dl-{size}.bin");
        let payload = deterministic_payload(size);
        engine
            .guest
            .lock()
            .expect("guest")
            .seed_file(&path, &payload);

        let plain = download_with(&runner, &id, &path, None).await;
        assert_eq!(plain.status, 200, "plain download status for {size} bytes");
        assert_eq!(header(&plain, "content-encoding"), None);
        assert_eq!(
            header(&plain, "content-length"),
            Some(size.to_string().as_str())
        );
        let (plain_bytes, plain_complete) = drained(plain).await;
        assert!(plain_complete, "plain download incomplete for {size} bytes");
        assert_eq!(
            plain_bytes, payload,
            "plain payload mismatch for {size} bytes"
        );

        let zstd = download_with(&runner, &id, &path, Some("zstd")).await;
        assert_eq!(zstd.status, 200, "zstd download status for {size} bytes");
        assert_eq!(header(&zstd, "content-encoding"), Some("zstd"));
        assert_eq!(header(&zstd, "vary"), Some("accept-encoding"));
        assert_eq!(header(&zstd, "content-length"), None);
        let (wire, zstd_complete) = drained(zstd).await;
        assert!(zstd_complete, "zstd download incomplete for {size} bytes");
        let decoded = decompress_bounded(&wire, size + 1024).expect("valid zstd payload");
        assert_eq!(decoded, payload, "zstd payload mismatch for {size} bytes");
    }
}
