//! A replacement never writes into its target, and a stated directory mode is applied once.

use std::thread;

use crate::{
    EntryKind, FileFailure, FileOutcome, FileRequest, GuestMessage, HostMessage, MAX_CHUNK_BYTES,
};

use super::super::WholeFileWrite;
use super::host_file::{Repaired, repaired_host};

const TARGET: &[u8] = b"/etc/app/config.toml";

/// Answers `count` requests with `answer` and returns what the host asked, in order.
fn serve<T: Send + 'static>(
    run: impl FnOnce(Repaired) -> T + Send + 'static,
    count: usize,
    mut answer: impl FnMut(&FileRequest) -> FileOutcome,
) -> (Vec<String>, T) {
    let (host, mut raw, observed) = repaired_host();
    let host_thread = thread::spawn(move || run(host));
    let mut seen = Vec::new();
    for _ in 0..count {
        let HostMessage::File { operation, request } = raw.receive() else {
            panic!("the host sends file requests only");
        };
        seen.push(describe(&request));
        raw.send(GuestMessage::file_outcome(operation, answer(&request)));
    }
    let result = host_thread.join().expect("host thread");
    assert_eq!(observed.poison(), 0);
    (seen, result)
}

fn describe(request: &FileRequest) -> String {
    let path = String::from_utf8_lossy(request.path()).into_owned();
    match request {
        FileRequest::Stat { .. } => format!("stat {path}"),
        FileRequest::Exists { .. } => format!("exists {path}"),
        FileRequest::Create { mode, .. } => format!("create {path} {mode:o}"),
        FileRequest::Write { .. } => format!("write {path}"),
        FileRequest::Rename { to, .. } => format!("rename {path} {}", String::from_utf8_lossy(to)),
        FileRequest::Remove { .. } => format!("remove {path}"),
        FileRequest::MakeDirectory { parents, .. } => format!("mkdir {path} {parents}"),
        FileRequest::SetMode { mode, .. } => format!("chmod {path} {mode:o}"),
        other => panic!("unexpected request {other:?}"),
    }
}

fn written(request: &FileRequest) -> FileOutcome {
    match request {
        FileRequest::Write { bytes, .. } => FileOutcome::Written {
            bytes: u64::try_from(bytes.len()).expect("a count"),
        },
        _ => FileOutcome::Done,
    }
}

#[test]
fn a_replacement_fills_a_sibling_at_the_old_mode_and_renames_it_over_the_target() {
    let contents = vec![7_u8; MAX_CHUNK_BYTES + 5];
    let (seen, outcome) = serve(
        move |host| {
            host.replace_whole_file(TARGET, b"feedbeef", &contents, MAX_CHUNK_BYTES * 4)
                .map(|(_, outcome)| outcome)
        },
        5,
        |request| match request {
            FileRequest::Stat { .. } => FileOutcome::Stat {
                kind: EntryKind::File,
                size: 3,
                mode: 0o600,
                modified: 0,
            },
            other => written(other),
        },
    );
    assert_eq!(outcome.expect("a session"), WholeFileWrite::Written);
    assert_eq!(
        seen,
        vec![
            "stat /etc/app/config.toml",
            "create /etc/app/.soma-write-feedbeef 600",
            "write /etc/app/.soma-write-feedbeef",
            "write /etc/app/.soma-write-feedbeef",
            "rename /etc/app/.soma-write-feedbeef /etc/app/config.toml",
        ]
    );
}

#[test]
fn a_replacement_that_fails_part_way_never_touched_the_target_and_removes_its_sibling() {
    let contents = vec![7_u8; MAX_CHUNK_BYTES + 5];
    let mut writes = 0;
    let (seen, outcome) = serve(
        move |host| {
            host.replace_whole_file(TARGET, b"feedbeef", &contents, MAX_CHUNK_BYTES * 4)
                .map(|(_, outcome)| outcome)
        },
        5,
        |request| match request {
            FileRequest::Stat { .. } => FileOutcome::Failed(FileFailure::NotFound),
            FileRequest::Write { .. } => {
                writes += 1;
                if writes == 2 {
                    FileOutcome::Failed(FileFailure::Failed)
                } else {
                    written(request)
                }
            }
            other => written(other),
        },
    );
    assert_eq!(
        outcome.expect("a session"),
        WholeFileWrite::Failed(FileFailure::Failed)
    );
    assert_eq!(seen[1], "create /etc/app/.soma-write-feedbeef 644");
    assert_eq!(seen[4], "remove /etc/app/.soma-write-feedbeef");
    assert!(
        seen.iter()
            .all(|line| line == "stat /etc/app/config.toml" || !line.contains("config.toml")),
        "the target is only ever inspected: {seen:?}"
    );
}

#[test]
fn a_replacement_refuses_a_target_that_is_not_a_regular_file() {
    let (seen, outcome) = serve(
        |host| {
            host.replace_whole_file(TARGET, b"feedbeef", b"x", 16)
                .map(|(_, outcome)| outcome)
        },
        1,
        |_| FileOutcome::Stat {
            kind: EntryKind::Other,
            size: 0,
            mode: 0o777,
            modified: 0,
        },
    );
    assert_eq!(
        outcome.expect("a session"),
        WholeFileWrite::Failed(FileFailure::WrongKind)
    );
    assert_eq!(seen.len(), 1);
}

#[test]
fn a_stated_mode_is_set_on_a_new_directory_and_never_on_one_already_there() {
    let make = |host: Repaired| {
        host.make_directory(b"/srv/secrets", true, Some(0o700))
            .map(|(_, outcome)| outcome)
    };
    let (seen, outcome) = serve(make, 4, |request| match request {
        FileRequest::Exists { .. } => FileOutcome::Status { kind: None },
        _ => FileOutcome::Done,
    });
    assert_eq!(outcome.expect("a session"), FileOutcome::Done);
    assert_eq!(
        seen,
        vec![
            "exists /srv/secrets",
            "mkdir /srv true",
            "mkdir /srv/secrets false",
            "chmod /srv/secrets 700"
        ]
    );

    let (seen, outcome) = serve(make, 1, |_| FileOutcome::Status {
        kind: Some(EntryKind::Directory),
    });
    assert_eq!(outcome.expect("a session"), FileOutcome::Done);
    assert_eq!(seen, vec!["exists /srv/secrets"]);
}

#[test]
fn a_stated_mode_reaches_the_directory_a_trailing_dot_names_or_the_call_is_refused() {
    let absent = |request: &FileRequest| match request {
        FileRequest::Exists { .. } => FileOutcome::Status { kind: None },
        _ => FileOutcome::Done,
    };
    for path in [&b"/srv/secrets/."[..], b"/srv/secrets//././"] {
        let (seen, outcome) = serve(
            move |host| {
                host.make_directory(path, true, Some(0o700))
                    .map(|(_, it)| it)
            },
            4,
            absent,
        );
        assert_eq!(outcome.expect("a session"), FileOutcome::Done);
        assert_eq!(seen[1], "mkdir /srv true");
        assert!(seen[3].starts_with("chmod /srv/secrets"), "{seen:?}");
    }

    let (seen, outcome) = serve(
        |host| {
            host.make_directory(b"/srv/a/..", true, Some(0o700))
                .map(|(_, outcome)| outcome)
        },
        1,
        absent,
    );
    assert_eq!(
        outcome.expect("a session"),
        FileOutcome::Failed(FileFailure::WrongKind)
    );
    assert_eq!(seen, vec!["exists /srv/a/.."]);
}

#[test]
fn a_stated_mode_never_reaches_through_a_link_or_a_directory_another_made() {
    let make = |host: Repaired| {
        host.make_directory(b"/var/run", true, Some(0o700))
            .map(|(_, outcome)| outcome)
    };
    // A link to a directory is not a directory to the guest's answer, and making the path
    // again succeeds through it.
    let (seen, outcome) = serve(make, 2, |request| match request {
        FileRequest::Exists { .. } => FileOutcome::Status {
            kind: Some(EntryKind::Other),
        },
        _ => FileOutcome::Done,
    });
    assert_eq!(outcome.expect("a session"), FileOutcome::Done);
    assert_eq!(seen, vec!["exists /var/run", "mkdir /var/run true"]);

    // The path was absent when looked at and taken before this call made it.
    let (seen, outcome) = serve(make, 4, |request| match request {
        FileRequest::Exists { .. } => FileOutcome::Status { kind: None },
        FileRequest::MakeDirectory { parents: false, .. } => {
            FileOutcome::Failed(FileFailure::Exists)
        }
        _ => FileOutcome::Done,
    });
    assert_eq!(outcome.expect("a session"), FileOutcome::Done);
    assert_eq!(
        seen,
        vec![
            "exists /var/run",
            "mkdir /var true",
            "mkdir /var/run false",
            "mkdir /var/run true"
        ]
    );
}

#[test]
fn a_sibling_whose_creation_failed_is_removed_unless_the_name_was_taken() {
    let replace = |host: Repaired| {
        host.replace_whole_file(TARGET, b"feedbeef", b"x", 16)
            .map(|(_, outcome)| outcome)
    };
    let refuse = |failure: FileFailure| {
        move |request: &FileRequest| match request {
            FileRequest::Stat { .. } => FileOutcome::Failed(FileFailure::NotFound),
            FileRequest::Create { .. } => FileOutcome::Failed(failure),
            _ => FileOutcome::Done,
        }
    };
    let (seen, outcome) = serve(replace, 3, refuse(FileFailure::Failed));
    assert_eq!(
        outcome.expect("a session"),
        WholeFileWrite::Failed(FileFailure::Failed)
    );
    assert_eq!(seen[2], "remove /etc/app/.soma-write-feedbeef");

    let (seen, outcome) = serve(replace, 2, refuse(FileFailure::Exists));
    assert_eq!(
        outcome.expect("a session"),
        WholeFileWrite::Failed(FileFailure::Exists)
    );
    assert_eq!(seen.len(), 2);
}

#[test]
fn a_directory_made_without_parents_reports_what_the_guest_refused() {
    let (seen, outcome) = serve(
        |host| {
            host.make_directory(b"/srv/a/b", false, None)
                .map(|(_, outcome)| outcome)
        },
        1,
        |_| FileOutcome::Failed(FileFailure::NotFound),
    );
    assert_eq!(
        outcome.expect("a session"),
        FileOutcome::Failed(FileFailure::NotFound)
    );
    assert_eq!(seen, vec!["mkdir /srv/a/b false"]);
}
