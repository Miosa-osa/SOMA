//! An upload whose destination is a symbolic link, on both upload routes.

use std::sync::Arc;

use super::{
    flow_tests::{Engine, call, runner},
    transfer_tests::{FORM, created, form, header, upload},
};
use crate::runner::files::tests::Node;

#[tokio::test]
async fn an_upload_to_a_link_changes_the_file_it_names_and_keeps_the_link() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let link = Node::Link {
        to: "/tmp/real".to_owned(),
    };
    for multipart in [true, false] {
        {
            let mut guest = engine.guest.lock().expect("guest");
            guest.seed_file("/tmp/real", b"the older content");
            guest.nodes.insert("/tmp/link".to_owned(), link.clone());
        }
        let answer = if multipart {
            let body = form(Some("/tmp/link"), "a", b"newer");
            upload(&runner, &id, FORM, body, 64).await
        } else {
            let path = format!("/api/v1/sandboxes/{id}/fs/raw?path=/tmp/link");
            call(&runner, http::Method::PUT, &path, "newer").await
        };
        assert_eq!(answer.status, 201);
        let path = format!("/api/v1/sandboxes/{id}/fs/download?path=/tmp/link");
        let back = call(&runner, http::Method::GET, &path, "").await;
        assert_eq!(
            (back.status, header(&back, "content-length")),
            (200, Some("5"))
        );
        let guest = engine.guest.lock().expect("guest");
        assert_eq!(guest.nodes["/tmp/link"], link);
        assert_eq!(guest.file("/tmp/real"), Some(&b"newer"[..]));
        assert_eq!(guest.nodes.len(), 3, "no sibling is left: {guest:?}");
    }
}
