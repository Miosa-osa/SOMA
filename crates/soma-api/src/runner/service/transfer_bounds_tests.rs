//! What a transfer costs whoever sends it, and whether what it returns was one file.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use super::{
    flow_tests::{Engine, body_of, call, runner},
    transfer_tests::{FORM, created, drained, form, upload},
};

/// The guest opens the path again for each record, so a file replaced between two of them gives
/// the old beginning and the new rest. One that only grew is still one file.
#[tokio::test]
async fn a_file_replaced_while_it_is_read_is_not_returned_as_a_whole_one() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let old = vec![b'o'; soma::MAX_FILE_BYTES + 3];
    let grown = [&old[..], b"more"].concat();
    let shorter = vec![b'n'; soma::MAX_FILE_BYTES + 1];
    let longer = vec![b'n'; soma::MAX_FILE_BYTES + 9];
    for (now, one_file) in [(shorter, false), (longer, false), (grown, true)] {
        let again = || {
            let mut guest = engine.guest.lock().expect("guest");
            guest.seed_file("/tmp/a", &old);
            guest.rewritten = Some(("/tmp/a".to_owned(), now.clone()));
        };
        again();
        let path = format!("/api/v1/sandboxes/{id}/fs/download?path=/tmp/a");
        let (bytes, complete) = drained(call(&runner, http::Method::GET, &path, "").await).await;
        assert_eq!(complete, one_file, "now {} bytes", now.len());
        // A client that has as many bytes as were announced takes them for the file.
        assert_eq!(bytes.len() == old.len(), one_file);

        for (part, length) in [
            ("", now.len()),
            ("&offset=9&length=200000", 200_000),
            ("&tail_bytes=200000", 200_000),
        ] {
            again();
            let path = format!("/api/v1/sandboxes/{id}/fs/read?path=/tmp/a{part}");
            let read = call(&runner, http::Method::GET, &path, "").await;
            let content = body_of(&read)["content"].as_str().map(str::len);
            if one_file {
                assert_eq!((read.status, content), (200, Some(length)), "{part}");
            } else {
                assert_eq!(
                    (read.status, body_of(&read)["code"].as_str()),
                    (422, Some("FS_OPERATION_FAILED")),
                    "{part}"
                );
            }
        }
    }

    // A guest without ranged reads reads the whole file in one operation of as many records.
    for (now, status) in [(b'n', 422), (b'o', 200)] {
        {
            let mut guest = engine.guest.lock().expect("guest");
            guest.level_one = true;
            guest.seed_file("/tmp/a", &vec![b'o'; 200_000]);
            guest.rewritten = Some(("/tmp/a".to_owned(), vec![now; 200_001]));
        }
        let path = format!("/api/v1/sandboxes/{id}/fs/read?path=/tmp/a");
        let read = call(&runner, http::Method::GET, &path, "").await;
        assert_eq!(read.status, status);
    }
}

/// The sender chooses how its body is cut, so what a byte costs may not depend on it: with every
/// chunk searching all the padding before it again, this body took minutes.
#[tokio::test]
async fn an_upload_costs_what_its_length_does_however_it_is_cut() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let padding = " \t".repeat(4 * 1024 * 1024);
    let body = String::from_utf8(form(Some("/tmp/a"), "a", b"contents"))
        .expect("text")
        .replacen("--Bnd\r\n", &format!("--Bnd{padding}\r\n"), 1);

    let started = Instant::now();
    let answer = upload(&runner, &id, FORM, body.into_bytes(), 256).await;

    assert_eq!(answer.status, 201);
    assert!(started.elapsed() < Duration::from_secs(30));
    let guest = engine.guest.lock().expect("guest");
    assert_eq!(guest.file("/tmp/a"), Some(&b"contents"[..]));
}
