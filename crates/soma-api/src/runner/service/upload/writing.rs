//! Single-transfer pipelining state for streaming uploads.

use soma::InstanceId;
use tokio::task::JoinHandle;

use crate::runner::{
    backend::Backend,
    files::{guest::Staged, upload::Destination},
};

use super::{Failed, TRANSFER, on_guest_with};

/// The file part being written, with at most one transfer flushing to the guest in parallel
/// with reading the next transfer from the transport.
pub(super) struct Writing {
    pub(super) destination: Destination,
    pub(super) staged: Staged,
    pub(super) pending: Vec<u8>,
    in_flight: Option<JoinHandle<Result<Staged, Failed>>>,
    flush_started: bool,
}

impl Writing {
    pub(super) fn new(destination: Destination, staged: Staged) -> Self {
        Self {
            destination,
            staged,
            pending: Vec::with_capacity(TRANSFER),
            in_flight: None,
            flush_started: false,
        }
    }

    /// Awaits any previous in-flight transfer, then starts flushing one full `TRANSFER` chunk
    /// while the receive loop continues reading from the network.
    pub(super) async fn start_flush(
        &mut self,
        backend: &Backend,
        instance_id: &InstanceId,
    ) -> Result<(), Failed> {
        self.finish_in_flight().await?;
        let remainder = self.pending.split_off(TRANSFER);
        let chunk = std::mem::replace(&mut self.pending, remainder);
        if self.pending.capacity() < TRANSFER {
            self.pending.reserve(TRANSFER - self.pending.len());
        }
        let backend = backend.clone();
        let instance_id = instance_id.clone();
        let mut staged = self.staged.clone();
        self.flush_started = true;
        self.in_flight = Some(tokio::spawn(async move {
            on_guest_with(&backend, &instance_id, move |guest| {
                staged.append(guest, &chunk).map(|()| staged)
            })
            .await
        }));
        Ok(())
    }

    /// Waits for the in-flight transfer to finish and advances `self.staged`.
    pub(super) async fn finish_in_flight(&mut self) -> Result<(), Failed> {
        let Some(handle) = self.in_flight.take() else {
            return Ok(());
        };
        let staged = match handle.await {
            Ok(outcome) => outcome?,
            Err(_cancelled) => return Err(Failed::Busy),
        };
        self.staged = staged;
        Ok(())
    }

    /// Waits for any in-flight flush, then writes the final partial tail synchronously.
    pub(super) async fn flush_tail(
        &mut self,
        backend: &Backend,
        instance_id: &InstanceId,
    ) -> Result<(), Failed> {
        self.finish_in_flight().await?;
        if self.pending.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending);
        let mut staged = self.staged.clone();
        self.flush_started = true;
        self.staged = on_guest_with(backend, instance_id, move |guest| {
            staged.append(guest, &pending).map(|()| staged)
        })
        .await?;
        Ok(())
    }

    /// Waits for any in-flight write to settle and returns a `Staged` ready for discard.
    pub(super) async fn settle_for_discard(mut self) -> Staged {
        if let Some(handle) = self.in_flight.take()
            && let Ok(Ok(staged)) = handle.await
        {
            self.staged = staged;
        }
        if self.flush_started {
            self.staged.mark_attempted();
        }
        self.staged
    }
}
