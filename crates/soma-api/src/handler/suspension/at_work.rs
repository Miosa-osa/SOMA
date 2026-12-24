//! The suspensions at work in this service, one for each sandbox.
//!
//! Before it suspends, the handler asks the machine's host to give the sandbox its default size
//! back. A second suspension, a repeat or another one, would wait for that host behind the first,
//! holding a facade meanwhile, and the size the first gives back when it is refused would then
//! refuse the second. Only this service's own suspensions are known here: one another process
//! began is refused by the record the engine stages, which is read after the host has been asked.
//!
//! While one is at work the sandbox's automatic sizing rests ([`suspending`]), and what its owner
//! asks of its memory is remembered ([`OwnersSize`]), because that stands over what is given back.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use soma::InstanceId;
use soma_local::{DimensionState, ResizeFailure, ResizeOutcome};

use crate::autosize::size_changed;

/// The sandboxes being suspended, each with the memory sizes its owner has asked for since, in MiB
/// and in order.
static SUSPENDING: Mutex<BTreeMap<String, Vec<u64>>> = Mutex::new(BTreeMap::new());

fn table() -> MutexGuard<'static, BTreeMap<String, Vec<u64>>> {
    SUSPENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether this service is suspending `instance` now.
pub(crate) fn suspending(instance: &InstanceId) -> bool {
    table().contains_key(instance.as_str())
}

/// One suspension at work, until dropped.
///
/// It changes the sandbox's size, so automatic sizing is told once it is at work and again before
/// it ends: what was decided or known before either is then not used ([`size_changed`]).
pub(super) struct Suspending(InstanceId);

impl Suspending {
    /// Nothing while another suspension of the same sandbox is at work.
    pub(super) fn begin(instance: &InstanceId) -> Option<Self> {
        {
            let mut table = table();
            if table.contains_key(instance.as_str()) {
                return None;
            }
            table.insert(instance.as_str().to_owned(), Vec::new());
        }
        size_changed(instance);
        Some(Self(instance.clone()))
    }

    /// The memory size the owner last asked for since this suspension began.
    pub(super) fn owners_size(&self) -> Option<u64> {
        table().get(self.0.as_str())?.last().copied()
    }
}

impl Drop for Suspending {
    fn drop(&mut self) {
        size_changed(&self.0);
        table().remove(self.0.as_str());
    }
}

/// A memory size the owner asks for while its sandbox is being suspended.
///
/// It is remembered before the host is asked: the host answers one caller after the other, so what
/// the suspension asks for could otherwise follow the owner's size and replace it unnoticed.
pub(in crate::handler) struct OwnersSize {
    instance: InstanceId,
    memory_mb: u64,
}

impl OwnersSize {
    /// Nothing when no suspension of `instance` is at work.
    pub(in crate::handler) fn asked(instance: &InstanceId, memory_mb: u64) -> Option<Self> {
        table().get_mut(instance.as_str())?.push(memory_mb);
        Some(Self {
            instance: instance.clone(),
            memory_mb,
        })
    }

    /// Takes the size back when the host said the memory did not change for it. One the host did
    /// not answer may still have been applied, so it stands.
    pub(in crate::handler) fn answered(self, answer: &Result<ResizeOutcome, ResizeFailure>) {
        let refused = match answer {
            Ok(outcome) => matches!(
                outcome.memory.state,
                DimensionState::Unsupported | DimensionState::Failed
            ),
            Err(failure) => matches!(failure, ResizeFailure::NotFound),
        };
        if refused
            && let Some(asked) = table().get_mut(self.instance.as_str())
            && let Some(at) = asked.iter().rposition(|size| *size == self.memory_mb)
        {
            asked.remove(at);
        }
    }
}
