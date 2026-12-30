//! Canonical messages of every kind whose body has a form of its own.

use soma_guest::{
    CommandContext, DetailedEntry, DirectoryEntry, EntryKind, FileFailure, FileOutcome,
    FileRequest, FlushOutcome, GuestCommand, GuestMessage, HoldOutcome, HoldRequest, HostMessage,
    OperationId, ProgramHold, PtyFailure, PtyOutcome, PtyRequest, PtySize, WorkspaceAction,
    WorkspaceOutcome,
};

/// The messages with a body of their own form, one for each form, because a mutation starts after
/// the header and so never turns one message into another.
pub fn host_seeds(operation: OperationId) -> Vec<HostMessage> {
    let path = || b"/workspace/file".to_vec().into_boxed_slice();
    let size = PtySize::new(80, 24).expect("terminal size");
    let command = GuestCommand::new(b"/bin/cat".to_vec(), Vec::new(), 1_000, 4_096)
        .and_then(|command| {
            command.with_context(CommandContext {
                environment: vec![
                    (b"NAME".to_vec(), b"value".to_vec()),
                    (b"EMPTY".to_vec(), Vec::new()),
                ],
                working_directory: Some(b"/workspace".to_vec()),
                user: Some(b"user".to_vec()),
                stdin: b"input\0".to_vec(),
            })
        })
        .expect("command with a context");
    let files = [
        FileRequest::Read {
            path: path(),
            offset: 7,
            length: 64,
        },
        FileRequest::Write {
            path: path(),
            offset: 0,
            create: true,
            shorten: false,
            bytes: b"bytes".to_vec().into(),
        },
        FileRequest::MakeDirectory {
            path: path(),
            parents: true,
        },
        FileRequest::ReadDirectory {
            path: path(),
            offset: 1,
        },
        FileRequest::ReadDirectoryDetailed {
            path: path(),
            offset: 1,
        },
        FileRequest::Exists { path: path() },
        FileRequest::Create {
            path: path(),
            mode: 0o600,
        },
        FileRequest::SetMode {
            path: path(),
            mode: 0o644,
        },
        FileRequest::Remove {
            path: path(),
            recursive: true,
        },
        FileRequest::Stat { path: path() },
        FileRequest::Rename {
            path: path(),
            to: b"/workspace/other".to_vec().into(),
        },
    ];
    let terminals = [
        PtyRequest::Open(size),
        PtyRequest::Write {
            bytes: b"ls\n".to_vec().into(),
        },
        PtyRequest::Read { wait_millis: 100 },
        PtyRequest::Resize(size),
        PtyRequest::Close,
    ];
    let mut seeds = vec![
        HostMessage::execute(operation, command),
        HostMessage::suspend(operation),
        HostMessage::Workspace {
            operation,
            action: WorkspaceAction::Mount,
        },
        HostMessage::Hold {
            operation,
            request: HoldRequest::Hold {
                flush_millis: Some(1_000),
            },
        },
    ];
    seeds.extend(files.map(|request| HostMessage::file(operation, request)));
    seeds.extend(terminals.map(|request| HostMessage::pty(operation, request)));
    seeds
}

/// As [`host_seeds`], for the answers a host decodes from a guest it does not trust.
pub fn guest_seeds(operation: OperationId) -> Vec<GuestMessage> {
    let size = PtySize::new(80, 24).expect("terminal size");
    let names = || [b"one".to_vec(), b"two".to_vec()];
    let files = [
        FileOutcome::Read {
            bytes: b"bytes".to_vec().into(),
            end: true,
        },
        FileOutcome::Written { bytes: 5 },
        FileOutcome::Listed {
            entries: names()
                .map(|name| DirectoryEntry {
                    name: name.into(),
                    kind: EntryKind::File,
                })
                .into(),
            more: false,
        },
        FileOutcome::ListedDetailed {
            entries: names()
                .map(|name| DetailedEntry {
                    name: name.into(),
                    kind: EntryKind::Directory,
                    size: 5,
                    mode: 0o755,
                    modified: 1,
                })
                .into(),
            more: true,
        },
        FileOutcome::Status {
            kind: Some(EntryKind::File),
        },
        FileOutcome::Stat {
            kind: EntryKind::File,
            size: 5,
            mode: 0o644,
            modified: 1,
        },
        FileOutcome::Done,
        FileOutcome::Failed(FileFailure::NotFound),
    ];
    let terminals = [
        PtyOutcome::Opened(size),
        PtyOutcome::Wrote { bytes: 3 },
        PtyOutcome::Output {
            bytes: b"$ ".to_vec().into(),
            end: false,
        },
        PtyOutcome::Resized(size),
        PtyOutcome::Closed,
        PtyOutcome::Failed(PtyFailure::NoSession),
    ];
    let mut seeds = vec![
        GuestMessage::suspend_ack(operation),
        GuestMessage::WorkspaceOutcome {
            operation,
            outcome: WorkspaceOutcome::Ready,
        },
        GuestMessage::HoldOutcome {
            operation,
            outcome: HoldOutcome::Hold {
                programs: ProgramHold::Held,
                flush: FlushOutcome::Written,
            },
        },
        GuestMessage::HoldOutcome {
            operation,
            outcome: HoldOutcome::Released { held_millis: 40 },
        },
    ];
    seeds.extend(files.map(|outcome| GuestMessage::file_outcome(operation, outcome)));
    seeds.extend(terminals.map(|outcome| GuestMessage::pty_outcome(operation, outcome)));
    seeds
}
