//! Which calls a tenant keeps while its answers are unread, and that every answer is counted.

use std::sync::{Arc, OnceLock};

use super::Length;
use crate::runner::{
    keys::tests::TENANT,
    service::{
        flow_tests::{Engine, body_of, call, runner, runner_opening},
        transfer_tests::{FORM, created, form, upload},
    },
    unread::{Account, MAX_TENANT_ANSWER_BYTES, PIECE_COST},
};

/// One client that left a few files unread took every save, upload and delete from its tenant's
/// others, and a sandbox whose time ran out meanwhile ended with that work unsaved.
#[tokio::test]
async fn a_tenant_saves_its_files_whatever_it_leaves_unread_of_them() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let sandbox = format!("/api/v1/sandboxes/{id}");
    let ask = async |method: http::Method, path: &str, body: &str| {
        call(&runner, method, &format!("{sandbox}/{path}"), body).await
    };
    let post = http::Method::POST;
    let write = r#"{"path":"/tmp/a","content":"x"}"#;
    // As long as an answer that repeats its request can be: each of these is six bytes of JSON.
    let longest = "\u{1}".repeat(15_000);

    let files = runner.unread.account(TENANT).owe(MAX_TENANT_ANSWER_BYTES);
    for (method, path, body) in [
        (&post, "fs/write", write),
        (&post, "fs/stat", r#"{"path":"/tmp/a"}"#),
        (&post, "fs/chmod", r#"{"path":"/tmp/a","mode":"0600"}"#),
        (&post, "fs/mkdir", r#"{"path":"/tmp/d"}"#),
        (&post, "fs/rename", r#"{"from":"/tmp/a","to":"/tmp/b"}"#),
        (&http::Method::DELETE, "fs", r#"{"path":"/tmp/b"}"#),
    ] {
        let served = ask(method.clone(), path, body).await;
        assert!(served.status < 300, "{path}: {:?}", body_of(&served));
    }
    let named = form(Some("/tmp/c"), &longest, b"x");
    let uploaded = upload(&runner, &id, FORM, named, 4096).await;
    assert_eq!(uploaded.status, 201);
    assert!(uploaded.body.len() > 6 * longest.len());
    let read = ask(http::Method::GET, "fs/read?path=/tmp/c", "").await;
    assert_eq!(read.status, 429, "what is as long as a file waits");
    drop(files);

    // They have a share of their own, which their answers fill.
    let short = runner.unread_short.account(TENANT);
    assert!(short.held() > uploaded.body.len());
    let _full = short.owe(MAX_TENANT_ANSWER_BYTES);
    let refused = ask(post, "fs/write", write).await;
    assert_eq!(body_of(&refused)["error"]["code"], "TENANT_BUSY");
    let read = ask(http::Method::GET, "fs/read?path=/tmp/c", "").await;
    assert_eq!(read.status, 200);
}

/// Reads that began together each found the share with room, and none was counted until it ended.
#[tokio::test]
async fn a_file_read_takes_its_room_while_it_reads() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let file = vec![b'a'; 4 * soma::MAX_FILE_BYTES];
    (engine.guest.lock().expect("guest")).seed_file("/tmp/a", &file);
    let path = format!("/api/v1/sandboxes/{id}/fs/read?path=/tmp/a");
    let read = async || call(&runner, http::Method::GET, &path, "").await;
    assert_eq!(read().await.status, 200);

    // Room to begin, and not for all of it.
    let left = soma::MAX_FILE_BYTES;
    let _others = (runner.unread.account(TENANT)).owe(MAX_TENANT_ANSWER_BYTES - left);
    let refused = read().await;
    assert_eq!(refused.status, 429);
    assert_eq!(body_of(&refused)["error"]["code"], "TENANT_BUSY");
}

/// Listings take no place, so any number that waited for a facade together were all answered.
#[tokio::test]
async fn a_listing_that_waited_for_its_facade_is_looked_at_again() {
    let engine = Arc::new(Engine::default());
    // The tenant's other answers are made while the listing waits.
    let filled: Arc<OnceLock<Account>> = Arc::default();
    let meanwhile = Arc::clone(&filled);
    let runner = runner_opening(&engine, "null", move || {
        if let Some(account) = meanwhile.get() {
            std::mem::forget(account.owe(MAX_TENANT_ANSWER_BYTES));
        }
    });
    let list = async || call(&runner, http::Method::GET, "/api/v1/sandboxes", "").await;
    assert_eq!(list().await.status, 200);
    assert!(filled.set(runner.unread.account(TENANT)).is_ok());
    let refused = list().await;
    assert_eq!(refused.status, 429);
    assert_eq!(body_of(&refused)["error"]["code"], "TENANT_BUSY");
}

/// The refusals given before a route was asked returned past the place that counts and checks.
#[tokio::test]
async fn a_refusal_is_counted_wherever_it_is_given() {
    let engine = Arc::new(Engine::default());
    let mut runner = runner(&engine, r#""*""#, "null");
    let mut config = (*runner.config).clone();
    config.rate_per_second = 1;
    runner.config = Arc::new(config);
    let _files = runner.unread.account(TENANT).owe(MAX_TENANT_ANSWER_BYTES);
    let before = runner.unread.account(TENANT).held();

    let list = "/api/v1/sandboxes";
    let unread = call(&runner, http::Method::GET, list, "").await;
    let limited = call(&runner, http::Method::GET, list, "").await;
    assert_eq!(body_of(&unread)["error"]["code"], "TENANT_BUSY");
    assert_eq!(body_of(&limited)["error"], "rate_limited");
    assert!(
        [&unread, &limited]
            .iter()
            .all(|answer| { answer.body.len() <= Length::Fields.most() && answer.room.is_some() })
    );
    let counted = unread.body.len() + limited.body.len() + 2 * PIECE_COST;
    assert_eq!(runner.unread.account(TENANT).held(), before + counted);
}
