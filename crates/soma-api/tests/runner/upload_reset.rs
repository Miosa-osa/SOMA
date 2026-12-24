//! An HTTP/2 upload of undeclared length, in raw frames: one its client ended, and one reset with
//! `NO_ERROR`, which `hyper` ends like a complete body.

use std::sync::Arc;

use rustls_pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    clients::client_tls,
    files::sandbox,
    support::{TOKEN, eventually},
};

const END_STREAM: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const ACK: u8 = 0x1;
const WINDOW_UPDATE: u8 = 0x8;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len()).expect("length").to_be_bytes();
    let mut frame = length[1..].to_vec();
    frame.extend([kind, flags]);
    frame.extend(stream.to_be_bytes());
    frame.extend(payload);
    frame
}

/// A header block of literals without indexing, which needs no compression state.
fn headers(path: &str) -> Vec<u8> {
    let authorization = format!("Bearer {TOKEN}");
    let mut block = Vec::new();
    for (name, value) in [
        (":method", "PUT"),
        (":scheme", "https"),
        (":authority", "localhost"),
        (":path", path),
        ("authorization", &authorization),
        ("content-type", "application/octet-stream"),
    ] {
        block.push(0);
        for text in [name, value] {
            let length = u8::try_from(text.len()).expect("length");
            assert!(
                length < 127,
                "a longer text needs more than one length byte"
            );
            block.push(length);
            block.extend(text.as_bytes());
        }
    }
    block
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_undeclared_upload_reset_without_an_error_does_not_replace_the_file() {
    let (engine, address, id) = sandbox().await;
    for reset in [true, false] {
        let old = b"the earlier file".to_vec();
        engine
            .files
            .lock()
            .expect("files")
            .insert(b"/tmp/a".to_vec(), old.clone());
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client_tls(&[b"h2"])));
        let tcp = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        let tls = connector
            .connect(ServerName::try_from("localhost").expect("name"), tcp)
            .await
            .expect("TLS");
        let (mut reader, mut writer) = tokio::io::split(tls);
        // The server's windows are open once it has sent its settings and the connection's window,
        // and read the acknowledgement of the first.
        writer
            .write_all(&[b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n", &*frame(4, 0, 0, &[])].concat())
            .await
            .expect("preface");
        loop {
            let mut head = [0_u8; 9];
            reader.read_exact(&mut head).await.expect("a frame");
            let length = u32::from_be_bytes([0, head[0], head[1], head[2]]);
            let mut payload = vec![0; length as usize];
            reader.read_exact(&mut payload).await.expect("its payload");
            if head[3] == WINDOW_UPDATE {
                break;
            }
        }
        let draining = tokio::spawn(async move {
            let _ended = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
        });
        let path = format!("/api/v1/sandboxes/{id}/fs/raw?path=/tmp/a");
        let mut sent = frame(4, ACK, 0, &[]);
        sent.extend(frame(1, END_HEADERS, 1, &headers(&path)));
        writer.write_all(&sent).await.expect("headers");
        // One transfer to the guest, so the upload is under way when it ends. It fills the window
        // the server gives a stream, and a byte more could end the connection.
        let piece = vec![b'x'; 16 * 1024];
        for _piece in 0..soma::MAX_FILE_BYTES / piece.len() {
            writer
                .write_all(&frame(0, 0, 1, &piece))
                .await
                .expect("data");
        }
        writer.flush().await.expect("flush");
        let sibling = || {
            let files = engine.files.lock().expect("files");
            files
                .keys()
                .any(|path| path.windows(12).any(|part| part == b".soma-write-"))
        };
        eventually("the first transfer", sibling).await;

        let last = if reset {
            frame(3, 0, 1, &0_u32.to_be_bytes())
        } else {
            frame(0, END_STREAM, 1, &[])
        };
        writer.write_all(&last).await.expect("the end");
        writer.flush().await.expect("flush");
        eventually("the end of the upload", || !sibling()).await;
        let files = engine.files.lock().expect("files");
        assert_eq!(
            files.get(b"/tmp/a".as_slice()) == Some(&old),
            reset,
            "only a whole upload replaces the file"
        );
        drop(files);
        draining.abort();
    }
}
