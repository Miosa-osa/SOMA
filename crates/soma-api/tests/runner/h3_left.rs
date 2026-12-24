//! An HTTP/3 client that gives up on a save it has sent whole.

use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

use bytes::Bytes;

use crate::{
    clients::{h3_request, quic},
    files::sandbox,
    support::{TOKEN, eventually},
};

/// Its request ran on without it, so a save that waited behind a command landed on the one the
/// client made after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_save_its_http3_client_gave_up_on_does_not_land_on_a_newer_one() {
    let (engine, address, id) = sandbox().await;
    let path = format!("/api/v1/sandboxes/{id}/fs/write");
    let save = |content: &str| format!(r#"{{"path":"/tmp/a","content_base64":"{content}"}}"#);
    for closes_the_connection in [false, true] {
        let (release, gate) = mpsc::channel();
        *engine.file_gate.lock().expect("gate") = Some(gate);
        let (_endpoint, connection) = quic(address).await;
        let (_driver, mut sender) = h3::client::new(h3_quinn::Connection::new(connection.clone()))
            .await
            .expect("h3 handshake");
        let request = http::Request::post(format!("https://localhost{path}"))
            .header(http::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .body(())
            .expect("request");
        let mut stream = sender.send_request(request).await.expect("send");
        stream
            .send_data(Bytes::from(save("b2xk")))
            .await
            .expect("body");
        stream.finish().await.expect("finish");
        let engine = Arc::clone(&engine);
        eventually("the old save to wait", || {
            engine.file_gate.lock().expect("gate").is_none()
        })
        .await;

        if closes_the_connection {
            connection.close(quinn::VarInt::from_u32(0x100), b"");
        } else {
            stream.stop_sending(h3::error::Code::H3_REQUEST_CANCELLED);
        }
        let newer = h3_request(address, "POST", &path, TOKEN, &save("bmV3")).await;
        assert_eq!(newer.status, 201, "{}", newer.text);
        // What the client said is on its way, and then the old save's wait is over.
        tokio::time::sleep(Duration::from_millis(500)).await;
        release.send(()).expect("the old save still waits");
        tokio::time::sleep(Duration::from_secs(1)).await;

        let files = engine.files.lock().expect("files");
        assert_eq!(
            files.get(&b"/tmp/a"[..]).map(Vec::as_slice),
            Some(&b"new"[..]),
            "closes the connection: {closes_the_connection}"
        );
    }
}
