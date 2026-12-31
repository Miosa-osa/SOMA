//! `PUT fs/raw?path=...`: raw binary streaming upload (`application/octet-stream`), zero
//! multipart boundary scanning, with optional streaming `Content-Encoding: zstd` decompression.

use tokio::sync::mpsc::Receiver;

use crate::runner::{
    body::{BodyChunk, StreamedBody},
    files::{
        FileCall, MAX_UPLOAD_FILE_BYTES, Params,
        compression::{ZstdDecompressor, is_zstd_request},
        error::FileError,
        plan::required,
        upload::{Destination, too_large},
    },
};

use super::super::files::{Hold, refused};
use super::{
    Failed, Runner, RunnerRequest, RunnerResponse, TRANSFER, Timing, fault_error, to_its_end,
    writing::Writing,
};

impl Runner {
    /// Streams raw binary request bytes directly into a staged temporary sibling of `path`,
    /// flushing in 4 MiB chunks and publishing atomically on EOF.
    pub(in crate::runner::service) async fn raw_upload(
        &self,
        held: Hold,
        request: &RunnerRequest,
        _timing: &mut Timing,
    ) -> RunnerResponse {
        let Ok(params) = Params::read(request.query.as_deref(), b"") else {
            return refused(&FileError::invalid_query());
        };
        let (echo, target) = match required(&params) {
            Ok(pair) => pair,
            Err(error) => return refused(&error),
        };
        let compressed = match is_zstd_request(request.content_encoding.as_deref()) {
            Ok(compressed) => compressed,
            Err(error) => return refused(&error),
        };
        let filename = target
            .as_str()
            .rsplit('/')
            .find(|segment| !segment.is_empty())
            .unwrap_or("file")
            .to_owned();
        let destination = Destination {
            target: target.clone(),
            echo,
            filename,
        };
        let (streamed, whole) = (request.streamed.clone(), request.body.clone());
        to_its_end(FileCall::RawUpload, async move {
            // Take the streamed body before starting `Staged::begin` so HTTP/2 chunk intake
            // overlaps with staging the sibling in the guest.
            let chunks = streamed.as_ref().and_then(StreamedBody::take);
            let mut writing = held.begin_pipelined(destination, target);
            let outcome = match chunks {
                Some(chunks) => {
                    held.receive_raw_stream(chunks, compressed, &mut writing)
                        .await
                }
                None => {
                    held.receive_raw_slice(&whole, compressed, &mut writing)
                        .await
                }
            };
            held.end(outcome, writing).await
        })
        .await
    }
}

impl Hold {
    async fn receive_raw_stream(
        &self,
        mut chunks: Receiver<BodyChunk>,
        compressed: bool,
        writing: &mut Writing,
    ) -> Result<(), Failed> {
        if compressed {
            return receive_zstd_stream(chunks, writing).await;
        }
        let mut total = 0_u64;
        while let Some(chunk) = chunks.recv().await {
            let chunk = chunk.map_err(|fault| Failed::Refused(fault_error(fault)))?;
            total = total.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            if total > MAX_UPLOAD_FILE_BYTES {
                return Err(Failed::Refused(too_large()));
            }
            writing.append(&chunk).await?;
        }
        Ok(())
    }

    async fn receive_raw_slice(
        &self,
        bytes: &[u8],
        compressed: bool,
        writing: &mut Writing,
    ) -> Result<(), Failed> {
        if compressed {
            return receive_zstd_slice(bytes, writing).await;
        }
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_UPLOAD_FILE_BYTES {
            return Err(Failed::Refused(too_large()));
        }
        for slice in bytes.chunks(TRANSFER) {
            writing.append(slice).await?;
        }
        Ok(())
    }
}

async fn receive_zstd_stream(
    mut chunks: Receiver<BodyChunk>,
    writing: &mut Writing,
) -> Result<(), Failed> {
    let mut decoder = ZstdDecompressor::new(MAX_UPLOAD_FILE_BYTES).map_err(Failed::Refused)?;
    let mut out = Vec::new();
    while let Some(chunk) = chunks.recv().await {
        let chunk = chunk.map_err(|fault| Failed::Refused(fault_error(fault)))?;
        decoder.push(
            &chunk,
            |decoded| {
                out.extend_from_slice(decoded);
                Ok(())
            },
            Failed::Refused,
        )?;
        flush_decoded(&mut out, writing).await?;
    }
    decoder.finish(
        |decoded| {
            out.extend_from_slice(decoded);
            Ok(())
        },
        Failed::Refused,
    )?;
    flush_decoded(&mut out, writing).await
}

async fn receive_zstd_slice(bytes: &[u8], writing: &mut Writing) -> Result<(), Failed> {
    let mut decoder = ZstdDecompressor::new(MAX_UPLOAD_FILE_BYTES).map_err(Failed::Refused)?;
    let mut out = Vec::new();
    for piece in bytes.chunks(256 * 1024) {
        decoder.push(
            piece,
            |decoded| {
                out.extend_from_slice(decoded);
                Ok(())
            },
            Failed::Refused,
        )?;
        flush_decoded(&mut out, writing).await?;
    }
    decoder.finish(
        |decoded| {
            out.extend_from_slice(decoded);
            Ok(())
        },
        Failed::Refused,
    )?;
    flush_decoded(&mut out, writing).await
}

async fn flush_decoded(out: &mut Vec<u8>, writing: &mut Writing) -> Result<(), Failed> {
    if out.is_empty() {
        return Ok(());
    }
    for slice in out.chunks(TRANSFER) {
        writing.append(slice).await?;
    }
    out.clear();
    Ok(())
}
