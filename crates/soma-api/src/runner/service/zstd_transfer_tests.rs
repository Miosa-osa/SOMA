//! End-to-end `Content-Encoding: zstd` and `Accept-Encoding: zstd` tests on `/fs/raw`,
//! `/fs/write`, and `/fs/download` through `Runner::handle`.

use std::{sync::Arc, time::Instant};

use bytes::Bytes;

use super::{
    Runner, RunnerRequest, RunnerResponse,
    flow_tests::{Engine, body_of, runner},
    transfer_tests::{created, drained, header},
};
use crate::runner::{
    body::StreamedBody,
    files::compression::{ZstdCompressor, decompress_bounded},
    keys::tests::TOKEN,
};

fn zstd_compress(data: &[u8]) -> Vec<u8> {
    let mut comp = ZstdCompressor::new().expect("zstd encoder");
    let mut out = comp.compress_chunk(data).expect("compress chunk");
    out.extend_from_slice(&comp.finish().expect("finish zstd"));
    out
}

async fn raw_put(
    runner: &Runner,
    id: &str,
    path: &str,
    encoding: Option<&str>,
    body: Vec<u8>,
    chunk: usize,
) -> RunnerResponse {
    let (feeder, streamed) = StreamedBody::channel();
    let feeding = tokio::spawn(async move {
        let Some(sender) = feeder.wait().await else {
            return;
        };
        for piece in body.chunks(chunk) {
            if sender
                .send(Ok(Bytes::copy_from_slice(piece)))
                .await
                .is_err()
            {
                return;
            }
        }
    });
    let response = runner
        .handle(RunnerRequest {
            method: http::Method::PUT,
            path: format!("/api/v1/sandboxes/{id}/fs/raw"),
            query: Some(format!("path={path}")),
            authorization: Some(format!("Bearer {TOKEN}")),
            body: Bytes::new(),
            received: Instant::now(),
            forwarded: false,
            upgrade: false,
            content_type: Some("application/octet-stream".to_owned()),
            content_encoding: encoding.map(str::to_owned),
            accept_encoding: None,
            streamed: Some(streamed),
        })
        .await;
    feeding.await.expect("feeder");
    response
}

pub(super) async fn download_with(
    runner: &Runner,
    id: &str,
    path: &str,
    accept_encoding: Option<&str>,
) -> RunnerResponse {
    runner
        .handle(RunnerRequest {
            method: http::Method::GET,
            path: format!("/api/v1/sandboxes/{id}/fs/download"),
            query: Some(format!("path={path}")),
            authorization: Some(format!("Bearer {TOKEN}")),
            body: Bytes::new(),
            received: Instant::now(),
            forwarded: false,
            upgrade: false,
            content_type: None,
            content_encoding: None,
            accept_encoding: accept_encoding.map(str::to_owned),
            streamed: None,
        })
        .await
}

#[tokio::test]
async fn raw_zstd_upload_and_zstd_download_round_trip_multi_chunk() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let payload: Vec<u8> = (0..9 * 1024 * 1024 + 37_usize)
        .map(|i| u8::try_from((i * 13 + (i >> 9)) % 64 + 48).expect("ascii"))
        .collect();
    let compressed = zstd_compress(&payload);
    assert!(compressed.len() < payload.len());

    let uploaded = raw_put(
        &runner,
        &id,
        "/workspace/blob.bin",
        Some("zstd"),
        compressed,
        64 * 1024,
    )
    .await;
    assert_eq!(uploaded.status, 201);
    assert_eq!(body_of(&uploaded)["file"]["size_bytes"], payload.len());

    let downloaded = download_with(&runner, &id, "/workspace/blob.bin", Some("gzip, zstd")).await;
    assert_eq!(downloaded.status, 200);
    assert_eq!(header(&downloaded, "content-encoding"), Some("zstd"));
    assert_eq!(header(&downloaded, "vary"), Some("accept-encoding"));
    assert_eq!(header(&downloaded, "content-length"), None);
    let (wire, complete) = drained(downloaded).await;
    assert!(complete);
    assert!(wire.len() < payload.len());
    let decoded = decompress_bounded(&wire, payload.len() + 1024).expect("valid zstd stream");
    assert_eq!(decoded, payload);
}

#[tokio::test]
async fn zstd_download_handles_empty_file_and_passthrough_when_absent_or_q0() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    {
        let mut guest = engine.guest.lock().expect("guest");
        guest.seed_file("/workspace/empty.bin", b"");
        guest.seed_file("/workspace/plain.bin", b"hello plain world");
    }

    let empty_resp = download_with(&runner, &id, "/workspace/empty.bin", Some("zstd")).await;
    assert_eq!(empty_resp.status, 200);
    assert_eq!(header(&empty_resp, "content-encoding"), Some("zstd"));
    assert_eq!(header(&empty_resp, "vary"), Some("accept-encoding"));
    let (wire, complete) = drained(empty_resp).await;
    assert!(complete);
    assert!(
        !wire.is_empty(),
        "empty zstd stream still has a valid frame"
    );
    assert_eq!(decompress_bounded(&wire, 1024).expect("decode empty"), b"");

    for accept in [None, Some("gzip"), Some("zstd;q=0")] {
        let plain = download_with(&runner, &id, "/workspace/plain.bin", accept).await;
        assert_eq!(plain.status, 200);
        assert_eq!(header(&plain, "content-encoding"), None);
        assert_eq!(header(&plain, "vary"), Some("accept-encoding"));
        assert_eq!(header(&plain, "content-length"), Some("17"));
        let (bytes, complete) = drained(plain).await;
        assert!(complete);
        assert_eq!(bytes, b"hello plain world");
    }
}

#[tokio::test]
async fn zstd_raw_rejects_corrupt_and_unsupported_encoding() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;

    let bad_enc = raw_put(
        &runner,
        &id,
        "/workspace/x.bin",
        Some("br"),
        b"abc".to_vec(),
        16,
    )
    .await;
    assert_eq!(bad_enc.status, 400);

    let corrupt = raw_put(
        &runner,
        &id,
        "/workspace/x.bin",
        Some("zstd"),
        b"not valid zstd bytes".to_vec(),
        16,
    )
    .await;
    assert_eq!(corrupt.status, 400);
    assert!(
        engine
            .guest
            .lock()
            .expect("guest")
            .file("/workspace/x.bin")
            .is_none()
    );
}

#[tokio::test]
async fn zstd_json_write_round_trips() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let json_body = br#"{"path":"/workspace/note.txt","content":"compressed json write"}"#;
    let compressed = zstd_compress(json_body);

    let response = runner
        .handle(RunnerRequest {
            method: http::Method::POST,
            path: format!("/api/v1/sandboxes/{id}/fs/write"),
            query: None,
            authorization: Some(format!("Bearer {TOKEN}")),
            body: Bytes::from(compressed),
            received: Instant::now(),
            forwarded: false,
            upgrade: false,
            content_type: Some("application/json".to_owned()),
            content_encoding: Some("zstd".to_owned()),
            accept_encoding: None,
            streamed: None,
        })
        .await;
    assert_eq!(response.status, 201);
    assert_eq!(
        engine
            .guest
            .lock()
            .expect("guest")
            .file("/workspace/note.txt"),
        Some(&b"compressed json write"[..])
    );
}

#[tokio::test]
async fn zstd_download_cut_short_is_never_marked_complete() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    {
        let mut guest = engine.guest.lock().expect("guest");
        guest.seed_file("/tmp/big", &vec![b'z'; 9 * 1024 * 1024]);
        guest.answers_left = Some(2);
    }
    let response = download_with(&runner, &id, "/tmp/big", Some("zstd")).await;
    assert_eq!(response.status, 200);
    let (_bytes, complete) = drained(response).await;
    assert!(!complete, "cut-short zstd stream must not be complete");
}
