//! The temporary files of writes that were cut off with the service that made them.

use serde_json::json;

use super::{MemoryGuest, memory::MODIFIED, perform};
use crate::runner::files::FileCall;

/// The service that made them was killed, so nothing else has their names.
#[test]
fn a_write_removes_what_writes_that_were_cut_off_long_ago_left_in_the_directory() {
    let mut guest = MemoryGuest::default();
    let old = MODIFIED - 2 * 60 * 60;
    let files = [
        ("/workspace/.soma-write-0123456789abcdef", old),
        // One that is being filled now.
        ("/workspace/.soma-write-fedcba9876543210", MODIFIED - 5),
        // Names no write makes, and another directory.
        ("/workspace/.soma-write-notes", old),
        ("/workspace/old.txt", old),
        ("/tmp/.soma-write-0123456789abcdef", old),
    ];
    for (path, modified) in files {
        guest.seed_file(path, b"part");
        guest.modified.insert(path.to_owned(), modified);
    }

    let body = json!({"path": "/workspace/a.txt", "content": "new"});
    assert_eq!(
        perform(&mut guest, FileCall::Write, None, &body.to_string()).0,
        201
    );

    assert_eq!(guest.file("/workspace/a.txt"), Some(&b"new"[..]));
    let (cut_off, others) = files.split_first().expect("files");
    assert_eq!(guest.file(cut_off.0), None);
    for (path, _) in others {
        assert_eq!(guest.file(path), Some(&b"part"[..]), "{path}");
    }

    // Because a young temporary sibling remained, a later write re-sweeps once it ages out.
    let younger = others[0].0;
    guest.modified.insert(younger.to_owned(), old);
    let body = json!({"path": "/workspace/b.txt", "content": "next"});
    assert_eq!(
        perform(&mut guest, FileCall::Write, None, &body.to_string()).0,
        201
    );
    assert_eq!(guest.file(younger), None);

    // Now that the directory is clean, subsequent writes skip listing it.
    guest.log.clear();
    let body = json!({"path": "/workspace/c.txt", "content": "fast"});
    assert_eq!(
        perform(&mut guest, FileCall::Write, None, &body.to_string()).0,
        201
    );
    assert!(!guest.log.contains(&"list"), "{:?}", guest.log);
}
