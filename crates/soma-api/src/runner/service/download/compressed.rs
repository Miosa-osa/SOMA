//! Overlapped level-1 `zstd` streaming compression for `GET /fs/download`.
//!
//! Compresses chunk `N` on a blocking thread pool worker while the next 4 MiB chunk `N + 1` is
//! being read from the guest, emitting flushable zstd blocks and only finishing the zstd frame
//! once every byte of the file has been verified and read.

use std::io;

use bytes::Bytes;
use tokio::task::JoinHandle;

use crate::runner::{
    files::compression::ZstdCompressor,
    unread::{Room, Stream},
};

use super::Reader;

type CompressTask = (JoinHandle<io::Result<(ZstdCompressor, Vec<u8>)>>, Room);

impl Reader {
    /// Streams the file's bytes compressed with fast level-1 `zstd`.
    pub(super) async fn send_zstd(&self, sender: &tokio::sync::mpsc::Sender<Bytes>) -> bool {
        let Ok(_held) = self.sandboxes.hold(&self.id, self.tenant_id.as_str()) else {
            return false;
        };
        let Ok(compressor) = ZstdCompressor::new() else {
            return false;
        };
        if self.size == 0 {
            return send_empty_frame(&self.unread, compressor, sender).await;
        }
        let mut compressor = Some(compressor);
        let mut in_flight: Option<CompressTask> = None;
        let mut offset = 0_u64;
        let mut first = Vec::new();
        while offset < self.size {
            let Some((bytes, room)) = self.read_chunk(offset, &mut first).await else {
                return false;
            };
            offset = offset.saturating_add(bytes.len() as u64);
            if let Some(task) = in_flight.take() {
                let Some(next) = finish_step(&self.unread, task, sender).await else {
                    return false;
                };
                compressor = Some(next);
            }
            let Some(mut comp) = compressor.take() else {
                return false;
            };
            let handle = tokio::task::spawn_blocking(move || {
                let out = comp.compress_chunk(&bytes)?;
                Ok((comp, out))
            });
            in_flight = Some((handle, room));
        }
        let Some(task) = in_flight.take() else {
            return false;
        };
        let Some(comp) = finish_step(&self.unread, task, sender).await else {
            return false;
        };
        let Ok(Ok(trailer)) = tokio::task::spawn_blocking(move || comp.finish()).await else {
            return false;
        };
        if !trailer.is_empty() {
            let sent = self.unread.waiting(sender.send(Bytes::from(trailer)));
            if !matches!(sent.await, Some(Ok(()))) {
                return false;
            }
        }
        true
    }
}

async fn finish_step(
    unread: &Stream,
    (handle, room): CompressTask,
    sender: &tokio::sync::mpsc::Sender<Bytes>,
) -> Option<ZstdCompressor> {
    let (comp, compressed) = handle.await.ok()?.ok()?;
    if !compressed.is_empty() {
        let sent = unread.waiting(sender.send(room.keep(compressed)));
        if !matches!(sent.await, Some(Ok(()))) {
            return None;
        }
    }
    Some(comp)
}

async fn send_empty_frame(
    unread: &Stream,
    compressor: ZstdCompressor,
    sender: &tokio::sync::mpsc::Sender<Bytes>,
) -> bool {
    let Ok(Ok(frame)) = tokio::task::spawn_blocking(move || compressor.finish()).await else {
        return false;
    };
    if frame.is_empty() {
        return true;
    }
    matches!(
        unread.waiting(sender.send(Bytes::from(frame))).await,
        Some(Ok(()))
    )
}
