//! Double-buffered pipelining state for streaming uploads.
//!
//! A dedicated writer task owns the guest [`Staged`] handle and runs `begin`, each `TRANSFER`
//! append, and the combined final tail-append + `make` + `publish` sequentially. A bounded
//! single-slot queue overlaps HTTP intake with guest writes while respecting upload budgets.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use soma::InstanceId;
use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinError, JoinHandle},
};

use crate::runner::{
    backend::Backend,
    files::{guest::Staged, path::GuestPath, upload::Destination},
    service::BodyRoom,
};

use super::{Failed, TRANSFER, TURN_WAIT, on_guest_with};

const QUEUE_DEPTH: usize = 1;

enum Command {
    Append {
        chunk: Vec<u8>,
        room: BodyRoom,
        done: Option<oneshot::Sender<()>>,
    },
    Publish {
        tail: Vec<u8>,
        room: BodyRoom,
        reply: oneshot::Sender<Result<u64, Failed>>,
    },
}

struct WorkerOutcome {
    staged: Option<Staged>,
    error: Option<Failed>,
}

/// The file part being written, overlapping HTTP intake with sequential guest writes.
pub(super) struct Writing {
    pub(super) destination: Destination,
    pending: Vec<u8>,
    room: BodyRoom,
    commands: Option<mpsc::Sender<Command>>,
    begun: Option<oneshot::Receiver<bool>>,
    worker: Option<JoinHandle<WorkerOutcome>>,
    staged: Option<Staged>,
    arrived: Arc<AtomicBool>,
}

impl Writing {
    pub(super) fn new(
        destination: Destination,
        backend: &Backend,
        instance_id: &InstanceId,
        target: GuestPath,
        room: BodyRoom,
    ) -> Self {
        let arrived = Arc::new(AtomicBool::new(false));
        let turn_backend = backend.giving_up_after(TURN_WAIT, &arrived);
        let full_backend = backend.clone();
        let instance_id = instance_id.clone();
        let (tx, rx) = mpsc::channel(QUEUE_DEPTH);
        let (begun_tx, begun_rx) = oneshot::channel();
        let worker = tokio::spawn(run_worker(
            turn_backend,
            full_backend,
            instance_id,
            target,
            begun_tx,
            rx,
        ));
        Self {
            destination,
            pending: Vec::with_capacity(TRANSFER),
            room,
            commands: Some(tx),
            begun: Some(begun_rx),
            worker: Some(worker),
            staged: None,
            arrived,
        }
    }

    pub(super) fn body_arrived(&self) {
        self.arrived.store(true, Ordering::Release);
    }

    pub(super) async fn settle_within(&mut self, wait: Duration) -> Result<(), Failed> {
        let Some(begun) = &mut self.begun else {
            return Ok(());
        };
        if let Ok(result) = tokio::time::timeout(wait, begun).await {
            self.begun = None;
            if !matches!(result, Ok(true)) {
                return Err(self.take_worker_error().await);
            }
        }
        Ok(())
    }

    pub(super) async fn append(&mut self, bytes: &[u8]) -> Result<(), Failed> {
        let crowded = !self.room.grow(bytes.len());
        self.pending.extend_from_slice(bytes);
        while self.pending.len() >= TRANSFER || (crowded && !self.pending.is_empty()) {
            self.enqueue_flush(crowded).await?;
        }
        Ok(())
    }

    async fn enqueue_flush(&mut self, sync: bool) -> Result<(), Failed> {
        let cut = TRANSFER.min(self.pending.len());
        let chunk = if cut == self.pending.len() {
            std::mem::replace(&mut self.pending, Vec::with_capacity(TRANSFER))
        } else {
            let mut next = Vec::with_capacity(TRANSFER);
            next.extend_from_slice(&self.pending[cut..]);
            self.pending.truncate(cut);
            std::mem::replace(&mut self.pending, next)
        };
        let another = self.room.another();
        let room = std::mem::replace(&mut self.room, another);
        let _charged = self.room.grow(self.pending.len());
        let (done_tx, done_rx) = if sync {
            let (tx, rx) = oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let Some(commands) = &self.commands else {
            return Err(Failed::Busy);
        };
        let cmd = Command::Append {
            chunk,
            room,
            done: done_tx,
        };
        if commands.send(cmd).await.is_err() {
            return Err(self.take_worker_error().await);
        }
        if let Some(done_rx) = done_rx
            && done_rx.await.is_err()
        {
            return Err(self.take_worker_error().await);
        }
        Ok(())
    }

    pub(super) async fn publish(&mut self) -> Result<u64, Failed> {
        let tail = std::mem::take(&mut self.pending);
        let another = self.room.another();
        let room = std::mem::replace(&mut self.room, another);
        let Some(commands) = self.commands.take() else {
            return Err(Failed::Busy);
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        let cmd = Command::Publish {
            tail,
            room,
            reply: reply_tx,
        };
        if commands.send(cmd).await.is_err() {
            return Err(self.take_worker_error().await);
        }
        drop(commands);
        match reply_rx.await {
            Ok(outcome) => {
                let _ = self.join_worker().await;
                outcome
            }
            Err(_) => Err(self.take_worker_error().await),
        }
    }

    pub(super) async fn settle_for_discard(mut self) -> Option<Staged> {
        self.commands = None;
        let _ = self.join_worker().await;
        self.staged
    }

    async fn take_worker_error(&mut self) -> Failed {
        self.commands = None;
        match self.join_worker().await {
            Ok(Some(error)) => error,
            Ok(None) | Err(_) => Failed::Busy,
        }
    }

    async fn join_worker(&mut self) -> Result<Option<Failed>, JoinError> {
        let Some(worker) = self.worker.take() else {
            return Ok(None);
        };
        let outcome = worker.await?;
        self.staged = outcome.staged;
        Ok(outcome.error)
    }
}

async fn run_worker(
    turn_backend: Backend,
    full_backend: Backend,
    instance_id: InstanceId,
    target: GuestPath,
    begun_tx: oneshot::Sender<bool>,
    mut rx: mpsc::Receiver<Command>,
) -> WorkerOutcome {
    let mut staged = match on_guest_with(&turn_backend, &instance_id, move |guest| {
        Staged::begin(guest, target, None)
    })
    .await
    {
        Ok(staged) => {
            let _ = begun_tx.send(true);
            staged
        }
        Err(error) => {
            let _ = begun_tx.send(false);
            return WorkerOutcome {
                staged: None,
                error: Some(error),
            };
        }
    };
    while let Some(command) = rx.recv().await {
        match command {
            Command::Append { chunk, room, done } => {
                let next = staged.clone();
                let res = on_guest_with(&turn_backend, &instance_id, move |guest| {
                    let _room = room;
                    let mut next = next;
                    next.append(guest, &chunk).map(|()| next)
                })
                .await;
                match res {
                    Ok(updated) => {
                        staged = updated;
                        if let Some(done) = done {
                            let _ = done.send(());
                        }
                    }
                    Err(error) => {
                        return WorkerOutcome {
                            staged: Some(staged),
                            error: Some(error),
                        };
                    }
                }
            }
            Command::Publish { tail, room, reply } => {
                let next = staged.clone();
                let published = on_guest_with(&full_backend, &instance_id, move |guest| {
                    let _room = room;
                    let mut next = next;
                    if !tail.is_empty() {
                        next.append(guest, &tail)?;
                    }
                    next.make(guest)?;
                    next.publish(guest)
                })
                .await;
                let leftover = published.is_err().then_some(staged);
                let _ = reply.send(published);
                return WorkerOutcome {
                    staged: leftover,
                    error: None,
                };
            }
        }
    }
    WorkerOutcome {
        staged: Some(staged),
        error: None,
    }
}
