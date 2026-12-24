//! `POST fs/upload`: a `multipart/form-data` file, written into the guest as it arrives.
//!
//! The body is read chunk by chunk from the transport. Its file part's bytes are gathered into
//! transfers and each transfer is written into a temporary sibling of the destination on a
//! facade lease of its own, overlapping one in-flight guest write with reading the next transfer
//! from the network. Once the body has ended at its closing delimiter the sibling is given its
//! mode and renamed over the destination; anything that stops the upload first waits for any
//! in-flight transfer, discards the sibling, and leaves the destination as it was.
//!
//! An upload's task reaches its end whether or not its request is still there
//! ([`detached::finish`]), so its sibling is always cleaned up. Once the request is gone, no
//! further transfer is sent and nothing is published, also when the whole body had arrived: the
//! sibling is discarded as for any other upload that stopped.

mod raw;
mod writing;

use soma::InstanceId;
use tokio::sync::mpsc::Receiver;

use crate::runner::{
    backend::Backend,
    body::{BodyChunk, BodyFault, StreamedBody},
    files::{
        FileCall, OnFacade, Params, Stop,
        answer::{WrittenFields, WrittenFile},
        error::FileError,
        guest::Staged,
        multipart::{Event, Multipart},
        upload::{Step, UploadForm, too_large},
    },
    public_wire::encode,
};

use super::{
    Runner, RunnerRequest, RunnerResponse, Timing, detached,
    files::{Hold, refused, stopped},
};
use writing::Writing;

/// The bytes gathered before one facade call writes them.
pub(super) const TRANSFER: usize = soma::MAX_FILE_BYTES;
/// The mode an uploaded file ends with, as on the platform.
const UPLOADED_MODE: u32 = 0o644;

/// Why an upload stopped before its file was published.
pub(super) enum Failed {
    Refused(FileError),
    Stopped(Stop),
    Busy,
}

impl Runner {
    /// Each transfer is its own facade call, so the answer's `exec` timing is left at zero
    /// rather than reporting one of them as the whole.
    pub(super) async fn upload(
        &self,
        held: Hold,
        request: &RunnerRequest,
        _timing: &mut Timing,
    ) -> RunnerResponse {
        let Ok(params) = Params::read(request.query.as_deref(), b"") else {
            return refused(&FileError::invalid_query());
        };
        // The form is looked at before the body is taken, so a request that is not one is
        // refused without a byte of its body read.
        let Some(reader) = request
            .content_type
            .as_deref()
            .and_then(Multipart::for_content_type)
        else {
            return refused(&FileError::missing_file());
        };
        let Some(chunks) = request.streamed.as_ref().and_then(StreamedBody::take) else {
            return refused(&FileError::missing_file());
        };
        let form = UploadForm::new(&params);
        to_its_end(FileCall::Upload, async move {
            let mut writing = None;
            let outcome = held.receive(reader, form, chunks, &mut writing).await;
            match (outcome, writing) {
                (Ok(()), Some(file)) => held.publish(file).await,
                (Ok(()), None) => Err(Failed::Refused(FileError::missing_file())),
                (Err(failed), Some(file)) => {
                    held.abort(file).await;
                    Err(failed)
                }
                (Err(failed), None) => Err(failed),
            }
        })
        .await
    }
}

/// Runs one upload to its end, also when its request goes away first, and answers it.
async fn to_its_end(
    call: FileCall,
    work: impl Future<Output = Result<Vec<u8>, Failed>> + Send + 'static,
) -> RunnerResponse {
    // The work leaves nothing behind for an answer nobody reads, and `None` is a panic in it.
    match detached::finish(work, |_unread| {}).await {
        Some(Ok(body)) => RunnerResponse::new(201, body),
        Some(Err(Failed::Refused(error))) => refused(&error),
        Some(Err(Failed::Stopped(stop))) => stopped(call, stop),
        Some(Err(Failed::Busy)) | None => RunnerResponse::runtime_busy(),
    }
}

impl Hold {
    /// Reads the body to its closing delimiter, writing the file part as it arrives.
    async fn receive(
        &self,
        mut reader: Multipart,
        mut form: UploadForm,
        mut chunks: Receiver<BodyChunk>,
        writing: &mut Option<Writing>,
    ) -> Result<(), Failed> {
        let mut events = Vec::new();
        while let Some(chunk) = chunks.recv().await {
            let chunk = chunk.map_err(|fault| Failed::Refused(fault_error(fault)))?;
            reader
                .feed(&chunk, &mut events)
                .map_err(|_| Failed::Refused(malformed()))?;
            for event in events.drain(..) {
                self.take(&mut form, event, writing).await?;
            }
        }
        if !reader.finished() {
            return Err(Failed::Refused(FileError::invalid_body(
                "the body ended before its closing multipart delimiter",
            )));
        }
        Ok(())
    }

    /// Applies one multipart event to the upload.
    async fn take(
        &self,
        form: &mut UploadForm,
        event: Event,
        writing: &mut Option<Writing>,
    ) -> Result<(), Failed> {
        match form.on(event).map_err(Failed::Refused)? {
            Step::Nothing => Ok(()),
            Step::Begin(destination) => {
                let target = destination.target.clone();
                let staged = self
                    .on_guest(move |guest| Staged::begin(guest, target))
                    .await?;
                *writing = Some(Writing::new(destination, staged));
                Ok(())
            }
            Step::Bytes(bytes) => {
                let Some(file) = writing.as_mut() else {
                    return Ok(());
                };
                file.pending.extend_from_slice(&bytes);
                while file.pending.len() >= TRANSFER {
                    file.start_flush(&self.backend, &self.instance_id).await?;
                }
                Ok(())
            }
        }
    }

    async fn abort(&self, file: Writing) {
        let staged = file.settle_for_discard().await;
        self.discard(staged).await;
    }

    /// Writes what is left, publishes the sibling, and builds the `201` body.
    async fn publish(&self, mut file: Writing) -> Result<Vec<u8>, Failed> {
        let written = match file.flush_tail(&self.backend, &self.instance_id).await {
            Ok(()) => {
                let mut staged = file.staged.clone();
                self.on_guest(move |guest| {
                    staged.settle(guest, UPLOADED_MODE)?;
                    staged.publish(guest)
                })
                .await
            }
            Err(failed) => Err(failed),
        };
        let size_bytes = match written {
            Ok(size) => size,
            Err(failed) => {
                self.abort(file).await;
                return Err(failed);
            }
        };
        let destination = &file.destination;
        Ok(encode(&WrittenFile {
            file: WrittenFields {
                filename: &destination.filename,
                path: &destination.echo,
                size_bytes,
            },
            success: true,
        }))
    }

    async fn discard(&self, staged: Staged) {
        let _discarded = self
            .on_guest(move |guest| {
                staged.discard(guest);
                Ok(())
            })
            .await;
    }

    /// Runs one guest sequence on a facade lease of its own, on the held call's backend.
    async fn on_guest<R: Send + 'static>(
        &self,
        work: impl FnOnce(&mut OnFacade<'_>) -> Result<R, Stop> + Send + 'static,
    ) -> Result<R, Failed> {
        on_guest_with(&self.backend, &self.instance_id, work).await
    }
}

pub(super) async fn on_guest_with<R: Send + 'static>(
    backend: &Backend,
    instance_id: &InstanceId,
    work: impl FnOnce(&mut OnFacade<'_>) -> Result<R, Stop> + Send + 'static,
) -> Result<R, Failed> {
    let instance_id = instance_id.clone();
    let caller = backend.caller().cloned();
    match backend
        .call(move |facade| {
            work(&mut OnFacade {
                facade,
                instance_id: &instance_id,
                caller,
                room: None,
            })
        })
        .await
    {
        Ok((Ok(value), _)) => Ok(value),
        Ok((Err(stop), _)) => Err(Failed::Stopped(stop)),
        Err(_busy) => Err(Failed::Busy),
    }
}

fn fault_error(fault: BodyFault) -> FileError {
    match fault {
        BodyFault::TooLarge => too_large(),
        BodyFault::Stalled => FileError::upload_stalled(),
        BodyFault::Broken => FileError::invalid_body("the upload was interrupted"),
    }
}

fn malformed() -> FileError {
    FileError::invalid_body("the body is not a well-formed multipart/form-data body")
}
