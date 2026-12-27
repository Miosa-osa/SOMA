//! Writing to a symbolic link: the file it names gets the content and the link stays.

use serde_json::json;

use super::{MemoryGuest, Node, code, leftover_temporaries, perform};
use crate::runner::files::FileCall;

fn link(guest: &mut MemoryGuest, path: &str, to: &str) {
    let to = to.to_owned();
    guest.nodes.insert(path.to_owned(), Node::Link { to });
}

#[test]
fn a_write_to_a_link_changes_the_file_it_names_and_keeps_the_link() {
    // Longer than the new content, of one transfer and of two, and of none at all.
    for length in [0, 3, soma::MAX_FILE_BYTES + 3] {
        let mut guest = MemoryGuest::default();
        guest.seed_file("/workspace/real", &vec![b'o'; length + 7]);
        guest.set_mode("/workspace/real", 0o755);
        link(&mut guest, "/workspace/link", "/workspace/real");
        let before = guest.nodes["/workspace/link"].clone();

        let content = "n".repeat(length);
        let body = json!({"path": "/workspace/link", "content": content}).to_string();
        let (status, answer) = perform(&mut guest, FileCall::Write, None, &body);

        assert_eq!(status, 201, "{answer}");
        assert_eq!(answer["file"]["size_bytes"], length);
        assert_eq!(guest.nodes["/workspace/link"], before);
        assert_eq!(guest.file("/workspace/real"), Some(content.as_bytes()));
        assert_eq!(guest.mode("/workspace/real"), Some(0o755));
        assert!(leftover_temporaries(&guest).is_empty());
    }
}

#[test]
fn a_mode_asked_for_through_a_link_is_the_files() {
    let mut guest = MemoryGuest::default();
    guest.seed_file("/workspace/real", b"old");
    link(&mut guest, "/workspace/link", "/workspace/real");
    let body = r#"{"path":"/workspace/link","content":"new","mode":"0600"}"#;
    assert_eq!(perform(&mut guest, FileCall::Write, None, body).0, 201);
    assert_eq!(guest.file("/workspace/real"), Some(&b"new"[..]));
    assert_eq!(guest.mode("/workspace/real"), Some(0o600));
}

#[test]
fn a_link_that_names_no_file_is_refused_and_nothing_is_changed() {
    let mut guest = MemoryGuest::default();
    guest.seed_directory("/workspace/dir");
    link(&mut guest, "/workspace/to-dir", "/workspace/dir");
    link(&mut guest, "/workspace/dangling", "/workspace/none");
    link(&mut guest, "/workspace/loop", "/workspace/loop");
    let before = guest.nodes.clone();
    for (path, refusal) in [
        ("/workspace/to-dir", (422, "FS_OPERATION_FAILED")),
        ("/workspace/dangling", (404, "NOT_FOUND")),
        ("/workspace/loop", (422, "FS_OPERATION_FAILED")),
    ] {
        let body = json!({"path": path, "content": "x"}).to_string();
        let (status, answer) = perform(&mut guest, FileCall::Write, None, &body);
        assert_eq!((status, code(&answer)), refusal, "{path}");
        assert_eq!(guest.nodes, before, "{path}");
    }
}
