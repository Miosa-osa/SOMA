//! Starting an assigned worker's Instance, and the Running record a restart retains it by.

use std::sync::Arc;

use crate::{
    Assigned, DestroyReason, LifecycleError, Phase, Pool, Record, RecordKind, ResourceBroker,
    Worker, WorkerHandle, WorkerId, WorkerLauncher, pool::OwnedWorker,
};

impl<L: WorkerLauncher, R: ResourceBroker> Pool<L, R> {
    /// Starts an assigned worker's Instance.
    ///
    /// The worker never leaves `owned`: the launcher handle is taken out so the blocking
    /// start round trip runs outside the pool-wide lock, and the entry stays marked starting
    /// until the Running record is durable, so a concurrent release or start is refused by phase
    /// and no release can put its records ahead of that one.
    ///
    /// # Errors
    ///
    /// Returns the typed refusal; a start fault destroys the worker.
    pub fn start(&self, worker: WorkerId) -> Result<(), LifecycleError> {
        let busy = LifecycleError::Phase {
            worker,
            phase: Phase::Assigned,
        };
        let mut handle = {
            let mut owned = self
                .owned
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = owned.get_mut(&worker) else {
                return Err(LifecycleError::Unknown(worker));
            };
            if entry.starting {
                return Err(busy);
            }
            let OwnedWorker::Assigned(_) = &entry.worker else {
                return Err(LifecycleError::Phase {
                    worker,
                    phase: Phase::Running,
                });
            };
            entry.starting = true;
            entry.handle.take()
        };
        let started = handle.as_mut().map_or(Ok(()), WorkerHandle::start);
        let mut owned = self
            .owned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = owned.get_mut(&worker) else {
            return Err(LifecycleError::Unknown(worker));
        };
        entry.handle = handle;
        if let Err(fault) = started {
            let taken = owned.remove(&worker);
            drop(owned);
            if let Some(taken) = taken {
                let _ = self.destroy_owned(taken, DestroyReason::StartFault);
            }
            return Err(LifecycleError::Start(fault));
        }
        let running = Worker::<Assigned>::attach(Arc::clone(entry.worker.slot()))
            .ok_or(busy)
            .and_then(|assigned| assigned.run().map_err(LifecycleError::State));
        let running = match running {
            Ok(running) => running,
            Err(error) => {
                entry.starting = false;
                return Err(error);
            }
        };
        let record = Record::new(
            RecordKind::Running,
            worker,
            running.generation(),
            self.digest(),
        )
        .operation(entry.operation)
        .instance(entry.instance)
        .resources(entry.refs)
        .identity(entry.identity)
        .boot(self.launcher().boot());
        entry.worker = OwnedWorker::Running(running);
        drop(owned);
        let recorded = self.record(&record);
        if let Some(entry) = self
            .owned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&worker)
        {
            entry.starting = false;
        }
        recorded.map(|_| ()).map_err(LifecycleError::Ledger)
    }
}
