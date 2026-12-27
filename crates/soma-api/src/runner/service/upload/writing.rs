//! Single-transfer pipelining state for streaming uploads.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use soma::InstanceId;
use tokio::task::{JoinError, JoinHandle};

use crate::runner::{
    backend::Backend,
    files::{guest::Staged, path::GuestPath, upload::Destination},
};

use super::{Failed, TRANSFER, TURN_WAIT, on_guest_with};

type Settled = Result<Staged, Failed>;

/// The file part being written, with at most one step in the guest in parallel with reading the
/// next transfer from the transport: its beginning, or a transfer.
pub(super) struct Writing {
    pub(super) destination: Destination,
    pub(super) pending: Vec<u8>,
    /// The sibling as the last step that succeeded left it; none before the first.
    staged: Option<Staged>,
    in_flight: Option<JoinHandle<Settled>>,
    /// Whether the whole body has been read, so that a wait keeps nothing of the connection.
    arrived: Arc<AtomicBool>,
}

impl Writing {
    /// Begins a file at `target` while the caller reads on.
    pub(super) fn new(
        destination: Destination,
        backend: &Backend,
        instance_id: &InstanceId,
        target: GuestPath,
    ) -> Self {
        let arrived = Arc::new(AtomicBool::new(false));
        let backend = backend.giving_up_after(TURN_WAIT, &arrived);
        let instance_id = instance_id.clone();
        let begun = tokio::spawn(async move {
            on_guest_with(&backend, &instance_id, move |guest| {
                Staged::begin(guest, target, None)
            })
            .await
        });
        Self {
            destination,
            pending: Vec::with_capacity(TRANSFER),
            staged: None,
            in_flight: Some(begun),
            arrived,
        }
    }

    /// Lets the step in flight wait for the sandbox's turn as long as any other file call.
    pub(super) fn body_arrived(&self) {
        self.arrived.store(true, Ordering::Release);
    }

    /// Awaits the step in flight for at most `wait`, and leaves it running after that.
    pub(super) async fn settle_within(&mut self, wait: Duration) -> Result<(), Failed> {
        if let Some(step) = &mut self.in_flight
            && let Ok(ended) = tokio::time::timeout(wait, step).await
        {
            self.in_flight = None;
            self.settled(ended)?;
        }
        Ok(())
    }

    /// Awaits any previous step, then starts flushing one full `TRANSFER` chunk while the receive
    /// loop continues reading from the network.
    pub(super) async fn start_flush(
        &mut self,
        backend: &Backend,
        instance_id: &InstanceId,
    ) -> Result<(), Failed> {
        let mut staged = self.finish_in_flight().await?;
        let remainder = self.pending.split_off(TRANSFER);
        let chunk = std::mem::replace(&mut self.pending, remainder);
        if self.pending.capacity() < TRANSFER {
            self.pending.reserve(TRANSFER - self.pending.len());
        }
        let backend = backend.giving_up_after(TURN_WAIT, &self.arrived);
        let instance_id = instance_id.clone();
        self.in_flight = Some(tokio::spawn(async move {
            on_guest_with(&backend, &instance_id, move |guest| {
                staged.append(guest, &chunk).map(|()| staged)
            })
            .await
        }));
        Ok(())
    }

    /// Waits for the step in flight and returns the sibling as it is then.
    async fn finish_in_flight(&mut self) -> Settled {
        if let Some(step) = self.in_flight.take() {
            let ended = step.await;
            self.settled(ended)?;
        }
        self.staged.clone().ok_or(Failed::Busy)
    }

    fn settled(&mut self, ended: Result<Settled, JoinError>) -> Result<(), Failed> {
        self.staged = Some(ended.map_err(|_panicked| Failed::Busy)??);
        Ok(())
    }

    /// Waits for any step in flight, then writes the final partial tail, and returns the sibling.
    pub(super) async fn flush_tail(
        &mut self,
        backend: &Backend,
        instance_id: &InstanceId,
    ) -> Settled {
        let mut staged = self.finish_in_flight().await?;
        if self.pending.is_empty() {
            return Ok(staged);
        }
        let pending = std::mem::take(&mut self.pending);
        let staged = on_guest_with(backend, instance_id, move |guest| {
            staged.append(guest, &pending).map(|()| staged)
        })
        .await?;
        self.staged = Some(staged.clone());
        Ok(staged)
    }

    /// Waits for any step in flight and returns what there is to discard.
    pub(super) async fn settle_for_discard(mut self) -> Option<Staged> {
        if let Some(step) = self.in_flight.take() {
            let ended = step.await;
            let _failed = self.settled(ended);
        }
        self.staged
    }
}
