//! Asking what a path is, and removing it.

use std::fs;
use std::path::Path;

use soma_guest::{EntryKind, FileOutcome, FileRequest};
use tempfile::TempDir;

use super::{at, perform};

/// Asks what one path is.
fn status(path: &Path) -> FileOutcome {
    perform(&FileRequest::Exists { path: at(path) })
}

/// Removes one path.
fn remove(path: &Path, recursive: bool) -> FileOutcome {
    perform(&FileRequest::Remove {
        path: at(path),
        recursive,
    })
}

#[test]
fn reports_a_file_as_a_file() {
    let root = TempDir::new().expect("temporary directory");
    let path = root.path().join("note");
    fs::write(&path, b"x").expect("seed file");

    assert_eq!(
        status(&path),
        FileOutcome::Status {
            kind: Some(EntryKind::File)
        }
    );
}

#[test]
fn reports_a_directory_as_a_directory() {
    let root = TempDir::new().expect("temporary directory");

    assert_eq!(
        status(root.path()),
        FileOutcome::Status {
            kind: Some(EntryKind::Directory)
        }
    );
}

#[test]
fn reports_an_absent_path_as_absent() {
    let root = TempDir::new().expect("temporary directory");

    assert_eq!(
        status(&root.path().join("nothing")),
        FileOutcome::Status { kind: None }
    );
}

#[test]
fn reports_a_symbolic_link_as_neither_a_file_nor_a_directory() {
    let root = TempDir::new().expect("temporary directory");
    let path = root.path().join("link");
    std::os::unix::fs::symlink("gone", &path).expect("seed link");

    // The link is reported rather than followed, so a link to nothing is still something.
    assert_eq!(
        status(&path),
        FileOutcome::Status {
            kind: Some(EntryKind::Other)
        }
    );
}

#[test]
fn removes_a_file() {
    let root = TempDir::new().expect("temporary directory");
    let path = root.path().join("note");
    fs::write(&path, b"x").expect("seed file");

    assert_eq!(remove(&path, false), FileOutcome::Done);
    assert!(!path.exists());
}

#[test]
fn removes_an_empty_directory_without_being_asked_to_recurse() {
    let root = TempDir::new().expect("temporary directory");
    let path = root.path().join("empty");
    fs::create_dir(&path).expect("seed directory");

    assert_eq!(remove(&path, false), FileOutcome::Done);
    assert!(!path.exists());
}

#[test]
fn removes_a_populated_directory_when_asked_to_recurse() {
    let root = TempDir::new().expect("temporary directory");
    let path = root.path().join("tree");
    fs::create_dir_all(path.join("inner")).expect("seed tree");
    fs::write(path.join("inner/note"), b"x").expect("seed file");

    assert_eq!(remove(&path, true), FileOutcome::Done);
    assert!(!path.exists());
}

#[test]
fn removes_the_link_and_never_what_it_points_at() {
    let root = TempDir::new().expect("temporary directory");
    let target = root.path().join("note");
    let link = root.path().join("link");
    fs::write(&target, b"x").expect("seed file");
    std::os::unix::fs::symlink(&target, &link).expect("seed link");

    assert_eq!(remove(&link, true), FileOutcome::Done);
    assert!(!link.exists());
    assert!(target.is_file(), "the target outlives the link");
}

/// The kernel follows a link whose name ends in a separator, so the target was emptied.
#[test]
fn removes_the_link_also_when_its_name_ends_in_a_separator() {
    for ending in ["/", "/."] {
        let root = TempDir::new().expect("temporary directory");
        let target = root.path().join("target");
        let link = root.path().join("link");
        fs::create_dir(&target).expect("seed directory");
        fs::write(target.join("note"), b"x").expect("seed file");
        std::os::unix::fs::symlink(&target, &link).expect("seed link");

        let named = format!("{}{ending}", link.display());
        assert_eq!(remove(Path::new(&named), true), FileOutcome::Done);
        assert!(fs::symlink_metadata(&link).is_err(), "the link is gone");
        assert!(target.join("note").is_file(), "the target keeps its files");
    }
}

/// Gives this process the soft limit a kernel starts its first process with, which the agent has
/// until it raises it. The seeding below holds no descriptor.
#[allow(unsafe_code)]
fn start_with_the_descriptors_of_an_init() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `RLIMIT_NOFILE` is a valid resource and `limit` is a valid writable `rlimit`.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) },
        0
    );
    limit.rlim_cur = limit.rlim_max.min(1024);
    // SAFETY: `RLIMIT_NOFILE` is a valid resource and `limit` holds initialized limits, of which
    // the soft one is within the hard one that is left as it was.
    assert_eq!(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) },
        0
    );
}

/// The tree is removed one call deeper for each of its levels, which overran the stack of the
/// process that is PID 1 in a guest. This test's own thread has a quarter of that stack.
#[test]
fn removes_a_tree_deeper_than_the_callers_stack() {
    // It holds a descriptor and memory for every level, which other tests here measure.
    if !crate::alone::alone(
        "filesystem::tests::presence::removes_a_tree_deeper_than_the_callers_stack",
    ) {
        return;
    }
    start_with_the_descriptors_of_an_init();
    let root = TempDir::new().expect("temporary directory");
    let (tree, above) = (root.path().join("tree"), root.path().join("above"));
    fs::create_dir(&tree).expect("seed tree");
    // Grown from the bottom, because a path this deep is longer than the kernel takes.
    for _ in 0..15_000 {
        fs::create_dir(&above).expect("one more level");
        fs::rename(&tree, above.join("d")).expect("the tree goes under it");
        fs::rename(&above, &tree).expect("and is the tree");
    }

    assert_eq!(remove(&tree, true), FileOutcome::Done);
    assert!(!tree.exists());
}
