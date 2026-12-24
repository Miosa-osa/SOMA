//! A forward the owner was sent and never answered.
//!
//! The forwarding runner cannot know whether the owner started what was asked. It used to answer
//! `421`, which tells the client to send the same request to the owner itself, and a command sent
//! twice runs twice: the runner mints a command's operation id, so the owner cannot tell the
//! second from a new one.

use std::{
    io,
    net::{SocketAddr, TcpListener},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};

use crate::{
    clients::h2,
    control_plane::start_control_plane,
    facade::{Engine, opener},
    forwarding::{ReservedPorts, hold_unreachable, runner_config},
    support::{TOKEN, chain, eventually, key, provider, snapshot, start_runner},
};

/// An owner that takes the link and each request on it, counts the request, and resets its
/// stream without an answer, as a runner that died after reading it would.
fn silent_owner(listener: TcpListener) -> Arc<AtomicUsize> {
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(chain("peer.pem"), key("peer-key.pem"))
        .expect("the peer certificate");
    tls.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    listener.set_nonblocking(true).expect("nonblocking");
    let listener = tokio::net::TcpListener::from_std(listener).expect("an async listener");
    let taken = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&taken);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, counted) = (acceptor.clone(), Arc::clone(&counted));
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let service = hyper::service::service_fn(move |_: http::Request<Incoming>| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    async { Err::<http::Response<Full<Bytes>>, _>(io::Error::other("gone")) }
                });
                let _ended = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    taken
}

async fn ask(address: SocketAddr, method: &str, path: &str) -> crate::clients::Answer {
    h2(address, method, path, Some(TOKEN), r#"{"command":"true"}"#).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_the_owner_took_and_never_answered_is_not_sent_to_the_owner_again() {
    let (control_plane, state) = start_control_plane().await;
    let mut reserved = ReservedPorts::take();
    let [private_three, nobody, owner_port] = reserved.ports;
    let owner = reserved.listeners.pop().expect("the owner's port");
    let config = runner_config(control_plane, '3', private_three, &[('b', owner_port)]);
    let taken = silent_owner(owner);
    let unreachable = reserved.listeners.pop().expect("the spare port");
    assert_eq!(unreachable.local_addr().expect("address").port(), nobody);
    drop(reserved);
    hold_unreachable(unreachable);
    let three = start_runner(config, opener(&Arc::new(Engine::default()))).await;
    eventually("the feed", || state.connections().len() == 1).await;
    snapshot(&state, 1);
    let foreign = soma_api::runner::ids::SandboxId::mint('b');
    let exec = format!("/api/v1/sandboxes/{foreign}/exec");

    // Host `3` forwards only once its own snapshot is applied; until then it answers itself.
    let mut answered = ask(three.address, "POST", &exec).await;
    for _ in 0..100 {
        if taken.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        answered = ask(three.address, "POST", &exec).await;
    }

    assert_eq!(
        taken.load(Ordering::SeqCst),
        1,
        "the owner was sent it once"
    );
    assert_eq!(answered.status, 502, "{}", answered.body);
    assert_eq!(answered.body["error"]["code"], "FORWARD_OUTCOME_UNKNOWN");
    assert_eq!(answered.body["error"]["retryable"], false);
    assert_eq!(
        answered.headers["soma-runner-url"],
        "https://b.run-us.miosa.ai"
    );

    // A read changes nothing by being sent again, so the client is still told where to send it.
    let read = ask(
        three.address,
        "GET",
        &format!("/api/v1/sandboxes/{foreign}"),
    )
    .await;
    assert_eq!(read.status, 421);
    assert_eq!(read.body["runner_url"], "https://b.run-us.miosa.ai");

    // So is the delete of a checkpoint under that sandbox. It used to be looked up in this
    // runner's own index and answered `404`, as if the checkpoint its owner holds were gone.
    let checkpoint =
        format!("/api/v1/sandboxes/{foreign}/checkpoints/0123456789abcdef0123456789abcdef");
    let delete = h2(three.address, "DELETE", &checkpoint, Some(TOKEN), "").await;
    assert_eq!(delete.status, 421, "{}", delete.text);
    assert_eq!(delete.body["runner_url"], "https://b.run-us.miosa.ai");
}
