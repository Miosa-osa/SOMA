//! What a pause, a resume or a resize leaves in the journal: the reader tells running time from
//! paused time by these lines, and one size from the next.
//!
//! The line is written in the call that asks the machine's host and not by the request, which may
//! be gone before its answer comes.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use soma::{InstanceId, MachineState};
use soma_local::{DimensionState, ResizeOutcome, ResizeRequest};

use crate::{
    facade::SandboxFacade,
    runner::{
        ids::SandboxId,
        journal::{Entry, EntryKind, Journal, Size},
        keys::Principal,
        sandboxes::Sandboxes,
    },
};

use super::{Runner, entry, millis, pause::is_in};

/// The runner protocol whose control plane knows these lines.
const JOURNALED_SINCE: u16 = 3;

/// One line to write if the change it is for happens.
pub(super) struct Note {
    journal: Journal,
    sandboxes: Arc<Sandboxes>,
    id: SandboxId,
    entry: Entry,
    instance: InstanceId,
    turn: Arc<Mutex<()>>,
}

impl Runner {
    /// The line a change of `id` would leave; `None` while the control plane does not know such
    /// lines.
    pub(super) fn note(
        &self,
        kind: EntryKind,
        principal: &Principal,
        id: &SandboxId,
    ) -> Option<Note> {
        if !self.keys.speaks(JOURNALED_SINCE) {
            return None;
        }
        let owner = self.sandboxes.owner_of(id)?;
        Some(Note {
            journal: self.journal.clone(),
            sandboxes: Arc::clone(&self.sandboxes),
            id: id.clone(),
            entry: entry(kind, principal, owner.project_id, Some(id), 200),
            instance: id.instance_id()?,
            turn: self.sandboxes.transitions(id),
        })
    }
}

/// Does `change`, and writes the line of `note` when `happened` says that it did.
pub(super) fn watched<R>(
    note: Option<Note>,
    facade: &mut dyn SandboxFacade,
    change: impl FnOnce(&mut dyn SandboxFacade) -> R,
    happened: impl FnOnce(&mut dyn SandboxFacade, &R) -> bool,
) -> R {
    let Some(mut note) = note else {
        return change(facade);
    };
    let turn = Arc::clone(&note.turn);
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    // A machine host from an earlier release gives up on a paused machine it is asked the size of,
    // so what a pause is to state is read while the machine still runs, and not at all after.
    let pausing = note.entry.kind == EntryKind::Pause;
    let before = (pausing && is_in(facade, &note.instance, MachineState::Ready))
        .then(|| note.size_now(facade))
        .flatten();
    let started = Instant::now();
    let answer = change(facade);
    note.entry.ms = millis(started.elapsed());
    if happened(facade, &answer) {
        let now = if pausing {
            before
        } else {
            note.size_now(facade)
        };
        if let Some(now) = now {
            note.measure(facade, &now);
        }
        // A destroy can end the sandbox while this reads. Its line is the last one.
        let (journal, entry) = (note.journal, note.entry);
        note.sandboxes.if_stands(&note.id, || journal.record(entry));
    }
    answer
}

impl Note {
    fn size_now(&self, facade: &mut dyn SandboxFacade) -> Option<ResizeOutcome> {
        facade.resize(&self.instance, ResizeRequest::default()).ok()
    }

    /// States what the sandbox has. A size that could not be read is left out: the one it was
    /// launched with may no longer be true, and a failed read of the memory answers with that.
    fn measure(&mut self, facade: &mut dyn SandboxFacade, now: &ResizeOutcome) {
        if now.memory.state != DimensionState::Failed
            && let Ok(Some(shape)) = facade.recorded_shape(&self.instance)
        {
            self.entry.size = Some(Size {
                cpu_count: now.cpu.applied,
                memory_mb: now.memory.total_mb,
                ..Size::of(&shape)
            });
        }
        if self.entry.kind == EntryKind::Pause {
            self.entry.held_disk_bytes = facade
                .tenant_storage()
                .and_then(|storage| storage.held_disk(&self.instance, now.host_pid));
        }
    }
}
