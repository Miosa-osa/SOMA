//! `GET fs/download`: a file's raw bytes, streamed out of the guest as the client reads them.
//!
//! The size of the file is asked first, so a missing path or a directory is refused before any byte is
//! sent and the answer can state its length. The bytes then move one transfer at a time, each on
//! a facade lease of its own, so a slow reader holds no lease while it reads: what it holds is
//! the sandbox, which is not reaped for being idle while the download runs. A reader slower than
//! the pace of `Stream::waiting` ends the download. The bytes themselves are counted among the
//! tenant's unread answers until they have left this process (see `runner::unread`), and a
//! download that finds no room to read ahead there goes on in shorter transfers. A file that
//! shrinks while it is read ends the body short, and the transport aborts it instead of ending it, so a client never
//! takes part of a file for the whole of it; a file that grows is sent at the length it had.
//! A file that is replaced meanwhile, or rewritten from its start, ends the body short as well,
//! as far as a second look at its first bytes shows it (see `files::guest::unchanged`): the look
//! comes before the last bytes are sent, because a client that has them all takes them for whole.
//!
//! When the client sends `Accept-Encoding: zstd`, the body is streamed through a fast level-1 zstd
//! encoder overlapped with guest reads, carrying `Content-Encoding: zstd` and `Vary: accept-encoding`.

mod compressed;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use bytes::Bytes;
use soma::InstanceId;

use crate::{
    filesystem::FILE_TURN_WAIT,
    runner::{
        backend::Backend,
        files::{
            FileCall, OnFacade, Params, Stop,
            answer::attachment,
            compression::accepts_zstd,
            error::FileError,
            guest::{beginning, file_size, read_range, still_begins_with},
            path::GuestPath,
            plan::required,
        },
        ids::SandboxId,
        sandboxes::Sandboxes,
        unread::{OWN_STREAM_BYTES, Room, Stream},
    },
};

use super::{
    Runner, RunnerRequest, RunnerResponse, Timing,
    files::{Hold, refused, stopped},
};

/// The most one facade call reads for a download.
const TRANSFER: usize = soma::MAX_FILE_BYTES;
/// Transfers queued for a slow client, while its tenant has room for them.
const READ_AHEAD: usize = 4;

impl Runner {
    pub(super) async fn download(
        &self,
        held: Hold,
        request: &RunnerRequest,
        timing: &mut Timing,
    ) -> RunnerResponse {
        let path = match Params::read(request.query.as_deref(), b"")
            .map_err(|_| FileError::invalid_query())
            .and_then(|params| required(&params))
        {
            Ok((_, path)) => path,
            Err(error) => return refused(&error),
        };
        let (instance_id, checked) = (held.instance_id.clone(), path.clone());
        let size = match held
            .backend
            .call(move |facade| {
                file_size(
                    &mut OnFacade {
                        facade,
                        instance_id: &instance_id,
                        caller: None,
                        patience: Some(FILE_TURN_WAIT),
                        room: None,
                    },
                    &checked,
                )
            })
            .await
        {
            Ok((Ok(size), call)) => {
                timing.call = call;
                size
            }
            Ok((Err(stop), _)) => return stopped(FileCall::Download, stop),
            Err(_busy) => return RunnerResponse::runtime_busy(),
        };
        let use_zstd = accepts_zstd(request.accept_encoding.as_deref());
        let (sender, stream) = tokio::sync::mpsc::channel(READ_AHEAD);
        let complete = Arc::new(AtomicBool::new(false));
        let reader = Reader {
            unread: self
                .unread
                .account(&held.tenant_id)
                .stream(OWN_STREAM_BYTES),
            backend: held.backend,
            sandboxes: Arc::clone(&self.sandboxes),
            id: held.id,
            tenant_id: held.tenant_id,
            instance_id: held.instance_id,
            path: path.clone(),
            size,
        };
        let done = Arc::clone(&complete);
        tokio::spawn(async move {
            let ok = if use_zstd {
                reader.send_zstd(&sender).await
            } else {
                reader.send(&sender).await
            };
            if ok {
                done.store(true, Ordering::Release);
            }
        });
        let mut response = RunnerResponse::new(200, Vec::new())
            .header("content-type", "application/octet-stream".to_owned())
            .header("content-disposition", attachment(path.file_name()))
            .header("vary", "accept-encoding".to_owned());
        if use_zstd {
            response = response.header("content-encoding", "zstd".to_owned());
        } else {
            response = response.header("content-length", size.to_string());
        }
        response.stream = Some(stream);
        response.complete = Some(complete);
        response
    }
}

/// What the task sending one download's bytes owns.
struct Reader {
    unread: Stream,
    backend: Backend,
    sandboxes: Arc<Sandboxes>,
    id: SandboxId,
    tenant_id: String,
    instance_id: InstanceId,
    path: GuestPath,
    size: u64,
}

impl Reader {
    /// Reads one transfer starting at `offset` and verifies file identity at the end.
    async fn read_chunk(&self, offset: u64, first: &mut Vec<u8>) -> Option<(Vec<u8>, Room)> {
        let wanted =
            usize::try_from(self.size - offset).map_or(TRANSFER, |left| left.min(TRANSFER));
        // A reader that takes nothing gives back nothing, so this wait is one for the reader.
        let (length, room) = self.unread.waiting(self.unread.next(wanted)).await?;
        let (instance_id, path) = (self.instance_id.clone(), self.path.clone());
        let size = self.size;
        let mut head = std::mem::take(first);
        let read = self
            .backend
            .call(move |facade| {
                let guest = &mut OnFacade {
                    facade,
                    instance_id: &instance_id,
                    caller: None,
                    patience: None,
                    room: None,
                };
                let (bytes, _end) = read_range(guest, &path, offset, length)?;
                if offset == 0 {
                    head = beginning(&bytes).to_vec();
                }
                if offset.saturating_add(bytes.len() as u64) >= size && size > head.len() as u64 {
                    still_begins_with(guest, &path, 0, &head)?;
                }
                Ok::<_, Stop>((bytes, head))
            })
            .await;
        let Ok((Ok((bytes, kept)), _)) = read else {
            return None;
        };
        *first = kept;
        // A read that returned nothing before the stated length means the file shrank.
        if bytes.is_empty() {
            return None;
        }
        Some((bytes, room))
    }

    /// Sends the file's bytes; `true` only when every one of them was sent.
    async fn send(&self, sender: &tokio::sync::mpsc::Sender<Bytes>) -> bool {
        // Held for the whole body, so the sandbox is not reaped for being idle under a reader
        // that is still reading.
        let Ok(_held) = self.sandboxes.hold(&self.id, self.tenant_id.as_str()) else {
            return false;
        };
        let mut offset = 0_u64;
        let mut first = Vec::new();
        while offset < self.size {
            let Some((bytes, room)) = self.read_chunk(offset, &mut first).await else {
                return false;
            };
            offset = offset.saturating_add(bytes.len() as u64);
            // A reader that stopped taking bytes is gone as far as the sandbox is concerned:
            // waiting on it for ever would hold the sandbox for ever.
            let sent = self.unread.waiting(sender.send(room.keep(bytes)));
            if !matches!(sent.await, Some(Ok(()))) {
                return false;
            }
        }
        true
    }
}
