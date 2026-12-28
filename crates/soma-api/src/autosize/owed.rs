//! The memory a sandbox is owed while a suspension holds it at its boot size.
//!
//! A suspension that is refused gives the memory back itself. One whose machine did not answer
//! then, or whose service was killed in between, cannot, and nothing else knows what the owner had
//! set, so the size is kept with the saved sizing until it is settled, and the machine is asked
//! again meanwhile, by the next service too.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use soma::InstanceId;
use soma_local::{ResizeFailure, ResizeRequest};

use super::{INTERVAL, Machines, saved, size_changed};
use crate::handler::suspension::at_work::suspending;

/// Each sandbox that was lowered, with the total it had, in MiB.
static OWED: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

fn table() -> MutexGuard<'static, BTreeMap<String, u64>> {
    OWED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What is owed now, for saving it.
pub(super) fn all() -> BTreeMap<String, u64> {
    table().clone()
}

/// Takes in what an earlier service of this host still owed.
pub(super) fn restore(owed: BTreeMap<String, u64>) {
    table().extend(owed);
}

/// The size `instance` is owed, if any.
pub(crate) fn size(instance: &InstanceId) -> Option<u64> {
    table().get(instance.as_str()).copied()
}

/// Saves that `instance` is owed `memory_mb`: before it is lowered, and when it could not be asked
/// to take it back.
pub(crate) fn owe(instance: &InstanceId, memory_mb: u64) {
    table().insert(instance.as_str().to_owned(), memory_mb);
    saved::save();
}

/// The owner has set another size, which is then the one that is owed.
pub(crate) fn owner_set(instance: &InstanceId, memory_mb: u64) {
    let changed = table()
        .get_mut(instance.as_str())
        .is_some_and(|owed| std::mem::replace(owed, memory_mb) != memory_mb);
    if changed {
        saved::save();
    }
}

/// Nothing is owed to `instance` any more: it has its size back, or it has ended.
pub(crate) fn settle(instance: &InstanceId) {
    if remove(instance) {
        saved::save();
    }
}

/// [`settle`] without saving; answers whether anything was owed.
pub(super) fn remove(instance: &InstanceId) -> bool {
    table().remove(instance.as_str()).is_some()
}

/// Gives back what a suspension or an earlier service still owes, for the life of the process,
/// asking a machine that is busy again until it answers.
pub(super) fn start(machines: Arc<dyn Machines>) {
    let started = thread::Builder::new()
        .name("soma-size-owed".to_owned())
        .spawn(move || {
            loop {
                give_back(machines.as_ref());
                thread::sleep(INTERVAL);
            }
        });
    if let Err(error) = started {
        eprintln!("soma-api: sandboxes lowered for a suspension stay lowered: {error}");
    }
}

/// Asks each sandbox that is owed memory for its size, and answers whether one is still owed.
///
/// One that is gone, or already has as much, is owed nothing. One that is being suspended is left
/// to that suspension.
pub fn give_back<M: Machines + ?Sized>(machines: &M) -> bool {
    let instances: Vec<String> = table().keys().cloned().collect();
    for instance in instances {
        let Ok(instance) = InstanceId::new(instance) else {
            continue;
        };
        if suspending(&instance) {
            continue;
        }
        let now = machines.resize(&instance, ResizeRequest::default());
        // One that began meanwhile lowered it, and owes it what it had.
        if suspending(&instance) {
            continue;
        }
        match now {
            // Read only now: the owner may have set another size while the host was asked.
            Ok(now) => match size(&instance).filter(|owed| now.memory.total_mb < *owed) {
                Some(owed) => grow(machines, &instance, owed),
                None => settle(&instance),
            },
            Err(ResizeFailure::NotFound) => settle(&instance),
            Err(ResizeFailure::Unavailable) => {}
        }
    }
    !table().is_empty()
}

fn grow<M: Machines + ?Sized>(machines: &M, instance: &InstanceId, owed: u64) {
    let request = ResizeRequest {
        cpu_count: None,
        memory_mb: Some(owed),
    };
    let grown = machines.resize(instance, request);
    size_changed(instance);
    if matches!(grown, Err(ResizeFailure::Unavailable)) {
        return;
    }
    if !grown.is_ok_and(|now| now.memory.total_mb == owed) {
        eprintln!(
            "soma-api: {} was lowered for a suspension that did not happen, and did not get its \
             {owed} MiB back",
            instance.as_str()
        );
    }
    settle(instance);
}
