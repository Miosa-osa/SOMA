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
    service::BodyRoom,
};

use super::{Failed, TRANSFER, TURN_WAIT, on_guest_with};

type Settled = Result<Staged, Failed>;

/// The file part being written, with at most one step in the guest in parallel with reading the
/// next transfer from the transport: its beginning, or a transfer.
pub(super) struct Writing {
    pub(super) destination: Destination,
    pending: Vec<u8>,
    /// The room `pending` takes among its tenant's uploads.
    room: BodyRoom,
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
        room: BodyRoom,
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
            pending: Vec::new(),
            room,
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

    /// Adds arrived bytes of the file, flushing each full `TRANSFER` of them.
    ///
    /// When uploads have no room for more, what is there is flushed as it is. The caller reads no
    /// further until the step before it has ended, so an upload then holds a few pieces of its body
    /// and still moves on.
    pub(super) async fn append(
        &mut self,
        bytes: &[u8],
        backend: &Backend,
        instance_id: &InstanceId,
    ) -> Result<(), Failed> {
        let crowded = !self.room.grow(bytes.len());
        self.pending.extend_from_slice(bytes);
        while self.pending.len() >= TRANSFER || (crowded && !self.pending.is_empty()) {
            self.start_flush(backend, instance_id).await?;
        }
        Ok(())
    }

    /// Awaits any previous step, then starts flushing up to one `TRANSFER` while the receive loop
    /// continues reading from the network.
    async fn start_flush(
        &mut self,
        backend: &Backend,
        instance_id: &InstanceId,
    ) -> Result<(), Failed> {
        let mut staged = self.finish_in_flight().await?;
        let remainder = self.pending.split_off(TRANSFER.min(self.pending.len()));
        let chunk = std::mem::replace(&mut self.pending, remainder);
        let another = self.room.another();
        let room = std::mem::replace(&mut self.room, another);
        // Less than one piece of the body, which an upload may hold whether or not there is room.
        let _charged = self.room.grow(self.pending.len());
        let backend = backend.giving_up_after(TURN_WAIT, &self.arrived);
        let instance_id = instance_id.clone();
        self.in_flight = Some(tokio::spawn(async move {
            on_guest_with(&backend, &instance_id, move |guest| {
                let _room = room;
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
        let another = self.room.another();
        let room = std::mem::replace(&mut self.room, another);
        let staged = on_guest_with(backend, instance_id, move |guest| {
            let _room = room;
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
