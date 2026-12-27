//! `PUT fs/raw?path=...`: raw binary streaming upload (`application/octet-stream`), zero
//! multipart boundary scanning.

use tokio::sync::mpsc::Receiver;

use crate::runner::{
    body::{BodyChunk, StreamedBody},
    files::{
        FileCall, MAX_UPLOAD_FILE_BYTES, Params,
        error::FileError,
        guest::Staged,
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
            let staged = held
                .on_guest(move |guest| Staged::begin(guest, target, None))
                .await?;
            let mut writing = Writing::new(destination, staged);
            let chunks = streamed.as_ref().and_then(StreamedBody::take);
            let outcome = match chunks {
                Some(chunks) => held.receive_raw_stream(chunks, &mut writing).await,
                None => held.receive_raw_slice(&whole, &mut writing).await,
            };
            match outcome {
                Ok(()) => held.publish(writing).await,
                Err(failed) => {
                    held.abort(writing).await;
                    Err(failed)
                }
            }
        })
        .await
    }
}

impl Hold {
    async fn receive_raw_stream(
        &self,
        mut chunks: Receiver<BodyChunk>,
        writing: &mut Writing,
    ) -> Result<(), Failed> {
        let mut total = 0_u64;
        while let Some(chunk) = chunks.recv().await {
            let chunk = chunk.map_err(|fault| Failed::Refused(fault_error(fault)))?;
            total = total.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            if total > MAX_UPLOAD_FILE_BYTES {
                return Err(Failed::Refused(too_large()));
            }
            writing.pending.extend_from_slice(&chunk);
            while writing.pending.len() >= TRANSFER {
                writing
                    .start_flush(&self.backend, &self.instance_id)
                    .await?;
            }
        }
        Ok(())
    }

    async fn receive_raw_slice(&self, bytes: &[u8], writing: &mut Writing) -> Result<(), Failed> {
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_UPLOAD_FILE_BYTES {
            return Err(Failed::Refused(too_large()));
        }
        for slice in bytes.chunks(TRANSFER) {
            writing.pending.extend_from_slice(slice);
            while writing.pending.len() >= TRANSFER {
                writing
                    .start_flush(&self.backend, &self.instance_id)
                    .await?;
            }
        }
        Ok(())
    }
}
