//! An open tunnel on the public runner lives no longer than the right of its key to open it.

use std::{sync::Arc, time::Duration};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::{
    clients::create_when_ready,
    control_plane::start_control_plane,
    facade::{Engine, opener},
    support::{TENANT, TOKEN, document, eventually, hash_of, scratch, snapshot, start_runner},
    tunnel_client::{BANNER, open, read_exactly, status, upgrade_request},
};

/// Longer than the runner takes to ask again whether the key may still hold the tunnel.
const ASKED_AGAIN: Duration = Duration::from_millis(2_500);

/// Nothing was asked after the `101`, so whoever held a revoked key kept its tunnels.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tunnel_ends_when_its_key_is_revoked_and_not_when_the_feed_is_lost() {
    let (control_plane, state) = start_control_plane().await;
    let journal = scratch("tunnel-revoked");
    let document = document(control_plane, &journal, 900);
    let config =
        soma_api::runner::RunnerConfig::parse(&serde_json::to_vec(&document).expect("json"))
            .expect("valid config");
    let runner = start_runner(config, opener(&Arc::new(Engine::default()))).await;
    eventually("the feed connection", || !state.connections().is_empty()).await;
    snapshot(&state, 1);
    let created = create_when_ready(runner.address, "").await;
    let request = upgrade_request(
        created.body["id"].as_str().expect("id"),
        "9223",
        Some(TOKEN),
    );
    let without_exec = format!(
        r#""kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":"*","scopes":["sandboxes:read"],"rate_per_s":null}}"#,
        hash_of(TOKEN)
    );
    let restored = without_exec.replace("sandboxes:read", "*");
    let revoked = format!(r#""kind":"key_revoke","key_hash":"{}"}}"#, hash_of(TOKEN));

    let mut seq = 5;
    let mut send = |change: &str| {
        state.send(&format!(r#"{{"seq":{seq},{change}"#));
        seq += 1;
    };
    for withdrawn in [without_exec, revoked] {
        // A key that was given its scopes back may open a tunnel once the runner has read so.
        let opened = async {
            loop {
                let (stream, head, rest) = open(runner.address, &request).await;
                if status(&head) == "101" {
                    return (stream, rest);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let (mut stream, rest) = tokio::time::timeout(Duration::from_secs(10), opened)
            .await
            .expect("the key opens a tunnel");
        let _banner = read_exactly(&mut stream, rest, BANNER.len()).await;

        let connections = state.connections().len();
        state.drop_feed();
        tokio::time::sleep(ASKED_AGAIN).await;
        stream.write_all(b"x").await.expect("write");
        assert_eq!(read_exactly(&mut stream, Vec::new(), 1).await, b"x");
        eventually("the feed to reconnect", || {
            state.connections().len() > connections
        })
        .await;

        // The client keeps its tunnel busy, so nothing but the key ends it.
        send(&withdrawn);
        let ended = async {
            let mut byte = [0_u8; 1];
            loop {
                let wrote = stream.write_all(b"x").await;
                if wrote.is_err() || !matches!(stream.read(&mut byte).await, Ok(1)) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), ended)
            .await
            .unwrap_or_else(|_| panic!("the tunnel outlived: {withdrawn}"));
        send(&restored);
    }
}
