//! Replacing a file in one step, and making a directory with a stated mode (ADR 0087).
//!
//! [`RepairedHostControl::write_whole_file`] writes its records straight into the target, so a
//! transfer that stops part way leaves a new head on an old tail. A replacement instead fills a
//! sibling no caller chose and renames it over the target, which the guest kernel does as one
//! step: a reader sees the old file or the new one. Both operations here are sequences of the
//! single requests the session already carries, and both need a guest that speaks level 2.

use crate::{EntryKind, FileFailure, FileOutcome, FileRequest, MAX_FILE_MODE, MAX_PATH_BYTES};

use super::super::super::{
    deadline,
    error::{ControlError, ControlFailureClass, ControlStage},
};
use super::super::{HostControlIo, RepairedHostControl};
use super::WholeFileWrite;

/// What the sibling's name starts with, hidden as a staging file should be.
const STAGING_PREFIX: &[u8] = b".soma-write-";
/// The mode a file this replacement brings into being gets.
const NEW_FILE_MODE: u32 = 0o644;

/// Names the sibling of `path` that a replacement fills, or `None` when there is none to name.
///
/// `token` is the caller's fresh random text. A path that ends in a separator names a directory,
/// and a sibling longer than the protocol carries could not be sent, so neither has one.
fn staging_sibling(path: &[u8], token: &[u8]) -> Option<Vec<u8>> {
    let usable = !token.is_empty() && token.iter().all(u8::is_ascii_alphanumeric);
    let split = path.iter().rposition(|byte| *byte == b'/')? + 1;
    if !usable || split == path.len() {
        return None;
    }
    let mut sibling = path[..split].to_vec();
    sibling.extend_from_slice(STAGING_PREFIX);
    sibling.extend_from_slice(token);
    (sibling.len() <= MAX_PATH_BYTES).then_some(sibling)
}

/// Names the directory that holds `path`, or `None` when there is none this call could make:
/// a path of one name, or one directly under the root.
fn parent_of(path: &[u8]) -> Option<&[u8]> {
    let end = path.iter().rposition(|byte| *byte != b'/')? + 1;
    let split = path[..end].iter().rposition(|byte| *byte == b'/')?;
    let parent = &path[..split];
    let named = parent.iter().rposition(|byte| *byte != b'/')? + 1;
    Some(&parent[..named])
}

/// `path` without the trailing `.` names, each of which is the directory before it.
///
/// Making the parents of `/x/.` makes `/x` itself, so the name whose mode counts is `x`.
fn without_trailing_dots(mut path: &[u8]) -> &[u8] {
    while let Some(directory) = without_trailing_slashes(path).strip_suffix(b"/.") {
        path = directory;
    }
    if path.is_empty() { b"/" } else { path }
}

fn without_trailing_slashes(path: &[u8]) -> &[u8] {
    let end = path.iter().rposition(|byte| *byte != b'/');
    &path[..end.map_or(0, |last| last + 1)]
}

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Replaces the file at `path` with exactly `bytes`, for at most `maximum` of them.
    ///
    /// The target must be a regular file or absent: a directory, a link, or a device is refused
    /// as the wrong kind, because renaming over one would replace the thing itself. A file that
    /// existed keeps its permission bits and a new one gets `0o644`; the replacement is a new
    /// file, so it belongs to the guest agent's user and other names of the old file keep the old
    /// contents. A failed transfer removes its sibling, and a session that ends part way leaves
    /// the sibling behind and the target untouched.
    ///
    /// The caller must have learned that the guest speaks level 2.
    ///
    /// # Errors
    ///
    /// Returns a redacted File error after poisoning the transport exactly once.
    pub fn replace_whole_file(
        self,
        path: &[u8],
        token: &[u8],
        bytes: &[u8],
        maximum: usize,
    ) -> Result<(Self, WholeFileWrite), ControlError> {
        if bytes.len() > maximum {
            return Ok((self, WholeFileWrite::TooLarge));
        }
        let Some(staging) = staging_sibling(path, token) else {
            return Ok((self, WholeFileWrite::Failed(FileFailure::WrongKind)));
        };
        let (session, outcome) = self.file(FileRequest::Stat { path: path.into() })?;
        let mode = match outcome {
            FileOutcome::Stat {
                kind: EntryKind::File,
                mode,
                ..
            } => mode & MAX_FILE_MODE,
            FileOutcome::Stat { .. } => {
                return Ok((session, WholeFileWrite::Failed(FileFailure::WrongKind)));
            }
            FileOutcome::Failed(FileFailure::NotFound) => NEW_FILE_MODE,
            FileOutcome::Failed(failure) => return Ok((session, WholeFileWrite::Failed(failure))),
            _ => return Err(session.unexpected()),
        };
        // Creating the sibling refuses a path that already exists, so nothing planted under the
        // name is ever written through, and gives it its final mode before it holds a byte.
        let create = FileRequest::Create {
            path: staging.as_slice().into(),
            mode,
        };
        let (session, created) = session.file(create)?;
        match created {
            FileOutcome::Done => {}
            // The name was taken, so what is there is not this call's to remove.
            FileOutcome::Failed(FileFailure::Exists) => {
                return Ok((session, WholeFileWrite::Failed(FileFailure::Exists)));
            }
            // The guest creates and then sets the mode, so a refusal can leave the empty
            // sibling behind. The name is fresh, so nothing else can be under it.
            FileOutcome::Failed(failure) => {
                return Ok((session.discard(&staging)?, WholeFileWrite::Failed(failure)));
            }
            _ => return Err(session.unexpected()),
        }
        // One time for the transfer and the rename, so that whoever waits for both outwaits them.
        let deadline = deadline::file_work();
        let (session, written) =
            session.write_whole_file_until(&staging, bytes, maximum, deadline)?;
        if written != WholeFileWrite::Written {
            return Ok((session.discard(&staging)?, written));
        }
        let rename = FileRequest::Rename {
            path: staging.as_slice().into(),
            to: path.into(),
        };
        match session.file_until(rename, deadline)? {
            (session, FileOutcome::Done) => Ok((session, WholeFileWrite::Written)),
            (session, FileOutcome::Failed(failure)) => {
                Ok((session.discard(&staging)?, WholeFileWrite::Failed(failure)))
            }
            (session, _) => Err(session.unexpected()),
        }
    }

    /// Makes the directory at `path`, with `mode` when one is stated.
    ///
    /// With `parents` the missing parents are made too and an existing directory is success.
    /// The mode is applied to a directory this call created and never to anything that was
    /// already at the path, a link to a directory included; parents made on the way keep the
    /// guest's default. A directory whose mode could not be set is removed again, so a repeat
    /// does not find it and report success.
    ///
    /// With `parents` and a mode, `/x/.` is `/x`, and an absent path that ends in `..` is refused
    /// as the wrong kind: its last name is a directory this call would make only on the way.
    ///
    /// The caller must have learned that the guest speaks level 2 before it states a mode.
    ///
    /// # Errors
    ///
    /// Returns a redacted File error after poisoning the transport exactly once.
    pub fn make_directory(
        self,
        path: &[u8],
        parents: bool,
        mode: Option<u32>,
    ) -> Result<(Self, FileOutcome), ControlError> {
        let plain = FileRequest::MakeDirectory {
            path: path.into(),
            parents,
        };
        let Some(mode) = mode else {
            return self.file(plain);
        };
        let path = if parents {
            without_trailing_dots(path)
        } else {
            path
        };
        let (session, present) = self.file(FileRequest::Exists { path: path.into() })?;
        match present {
            FileOutcome::Status { kind: None }
                if parents && without_trailing_slashes(path).ends_with(b"/..") =>
            {
                return Ok((session, FileOutcome::Failed(FileFailure::WrongKind)));
            }
            FileOutcome::Status { kind: None } => {}
            FileOutcome::Status {
                kind: Some(EntryKind::Directory),
            } if parents => return Ok((session, FileOutcome::Done)),
            // The guest answers for the path itself, so a link to a directory is not a
            // directory here, and the request that follows a link would succeed through it.
            // Whatever is there was not made by this call: the guest says what making it again
            // comes to, and its mode and the entry itself are left alone.
            FileOutcome::Status { .. } => return session.file(plain),
            other => return Ok((session, other)),
        }
        let mut session = session;
        if let Some(parent) = parent_of(path).filter(|_| parents) {
            let above = FileRequest::MakeDirectory {
                path: parent.into(),
                parents: true,
            };
            let (next, outcome) = session.file(above)?;
            if outcome != FileOutcome::Done {
                return Ok((next, outcome));
            }
            session = next;
        }
        // The last name is made alone and never through what is already there, so success
        // proves this call made the directory whose mode it goes on to set.
        let leaf = FileRequest::MakeDirectory {
            path: path.into(),
            parents: false,
        };
        let (session, outcome) = session.file(leaf)?;
        match outcome {
            FileOutcome::Done => {}
            // Something appeared at the path since it was looked at, and it is not this call's.
            FileOutcome::Failed(FileFailure::Exists) if parents => return session.file(plain),
            other => return Ok((session, other)),
        }
        let set = FileRequest::SetMode {
            path: path.into(),
            mode,
        };
        // The directory was just made, so there is nothing to copy.
        match session.file_until(set, deadline::file())? {
            (session, FileOutcome::Done) => Ok((session, FileOutcome::Done)),
            (session, refused) => Ok((session.discard(path)?, refused)),
        }
    }

    /// Removes what a failed sequence left behind; its removal failing changes nothing about why
    /// the sequence it belonged to did.
    fn discard(self, path: &[u8]) -> Result<Self, ControlError> {
        let remove = FileRequest::Remove {
            path: path.into(),
            recursive: false,
        };
        self.file(remove).map(|(session, _)| session)
    }

    /// Ends the session over an answer that is not one the request admits.
    fn unexpected(mut self) -> ControlError {
        self.channel
            .fail(ControlStage::File, ControlFailureClass::Protocol)
    }
}
