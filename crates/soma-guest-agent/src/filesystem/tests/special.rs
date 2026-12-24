//! Paths that are not ordinary files on a disk: kernel-generated files, whose reported size
//! says nothing about their contents, and FIFOs, whose open waits for a peer.

use std::fs;
use std::path::Path;
use std::process::Command;

use soma_guest::{FileFailure, FileOutcome};
use tempfile::TempDir;

use super::{read, read_parts, write};

/// Reads a whole file the way a host does: chunk after chunk until one reports the end.
///
/// An empty chunk that does not report the end is what the host treats as a broken guest and
/// loses the session for, so meeting one here is the failure.
fn read_in_chunks(path: &Path, chunk: u32) -> Vec<u8> {
    let mut whole = Vec::new();
    loop {
        let offset = u64::try_from(whole.len()).expect("offset");
        let (bytes, end) = read_parts(&read(path, offset, chunk));
        assert!(end || !bytes.is_empty(), "an empty chunk must be the end");
        whole.extend_from_slice(&bytes);
        if end {
            return whole;
        }
    }
}

#[test]
fn a_kernel_file_that_reports_no_size_is_read_to_its_real_end() {
    // `/proc` files report a size of zero, which once ended every such read after one chunk.
    let path = Path::new("/proc/sys/kernel/ostype");

    assert_eq!(read_in_chunks(path, 2), b"Linux\n");
}

#[test]
fn a_kernel_file_shorter_than_its_reported_size_ends_where_its_bytes_do() {
    // `/sys` attributes report a whole page and hold one line, so a size-derived flag said
    // "more to come" and the next chunk was empty.
    let path = Path::new("/sys/devices/system/cpu/online");
    // Every Linux the agent's tests run on has this attribute, and without it the case would
    // pass having read nothing.
    let expected = fs::read(path).expect("the sysfs attribute this case reads");

    let (bytes, end) = read_parts(&read(path, 0, 4096));

    assert_eq!(bytes, expected);
    assert!(end, "the read met the end of the attribute");
}

#[test]
fn a_fifo_is_refused_at_once_instead_of_waiting_for_a_peer() {
    let root = TempDir::new().expect("temporary directory");
    let path = root.path().join("pipe");
    let made = Command::new("mkfifo").arg(&path).status().expect("mkfifo");
    assert!(made.success());

    // Either open blocked forever before it carried `O_NONBLOCK`, so returning is the proof.
    assert_eq!(
        read(&path, 0, 8),
        FileOutcome::Failed(FileFailure::WrongKind)
    );
    assert_eq!(
        write(&path, 0, false, false, b"x"),
        FileOutcome::Failed(FileFailure::WrongKind)
    );
}
