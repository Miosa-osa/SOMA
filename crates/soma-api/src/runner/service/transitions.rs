//! What a pause, a resume or a resize leaves in the journal: the reader tells running time from
//! paused time by these lines, and one size from the next.
//!
//! The line is written in the call that asks the machine's host and not by the request, which may
//! be gone before its answer comes.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use soma::InstanceId;
use soma_local::ResizeRequest;

use crate::{
    facade::SandboxFacade,
    runner::{
        ids::SandboxId,
        journal::{Entry, EntryKind, Journal, Size},
        keys::Principal,
    },
};

use super::{Runner, entry, millis};

/// The runner protocol whose control plane knows these lines.
const JOURNALED_SINCE: u16 = 3;

/// One line to write if the change it is for happens.
pub(super) struct Note {
    journal: Journal,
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
    let started = Instant::now();
    let answer = change(facade);
    note.entry.ms = millis(started.elapsed());
    if happened(facade, &answer) {
        note.measure(facade);
        note.journal.record(note.entry);
    }
    answer
}

impl Note {
    /// Reads what the sandbox has now. A size that cannot be read is left out: the one it was
    /// launched with may no longer be true.
    fn measure(&mut self, facade: &mut dyn SandboxFacade) {
        let Ok(now) = facade.resize(&self.instance, ResizeRequest::default()) else {
            return;
        };
        if let Ok(Some(shape)) = facade.recorded_shape(&self.instance) {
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
