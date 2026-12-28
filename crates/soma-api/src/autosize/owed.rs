//! The memory a sandbox is owed while a suspension holds it at its boot size.
//!
//! A suspension that is refused gives the memory back itself. One whose machine did not answer
//! then, or whose service was killed in between, cannot, and nothing else knows what the owner had
//! set, so the size is kept with the saved sizing until it is settled, and the machine is asked
//! again meanwhile, by the next service too.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use soma::InstanceId;
use soma_local::{ResizeFailure, ResizeRequest};

use super::{INTERVAL, Machines, saved, size_changed};
use crate::handler::suspension::at_work::suspending;

/// What one sandbox that was lowered is owed.
struct Owed {
    /// The total it had.
    memory_mb: u64,
    /// Another number each time this is written, or something else may change the sandbox's size.
    stamp: u64,
}

impl Owed {
    fn new(memory_mb: u64) -> Self {
        Self {
            memory_mb,
            stamp: stamp(),
        }
    }
}

static OWED: Mutex<BTreeMap<String, Owed>> = Mutex::new(BTreeMap::new());
static STAMPS: AtomicU64 = AtomicU64::new(0);

fn stamp() -> u64 {
    STAMPS.fetch_add(1, Ordering::Relaxed)
}

fn table() -> MutexGuard<'static, BTreeMap<String, Owed>> {
    OWED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What is owed now, for saving it.
pub(super) fn all() -> BTreeMap<String, u64> {
    table()
        .iter()
        .map(|(instance, owed)| (instance.clone(), owed.memory_mb))
        .collect()
}

/// Takes in what an earlier service of this host still owed.
pub(super) fn restore(owed: BTreeMap<String, u64>) {
    table().extend(
        owed.into_iter()
            .map(|(instance, memory_mb)| (instance, Owed::new(memory_mb))),
    );
}

/// The size `instance` is owed, if any.
pub(crate) fn size(instance: &InstanceId) -> Option<u64> {
    table().get(instance.as_str()).map(|owed| owed.memory_mb)
}

/// Saves that `instance` is owed `memory_mb`: before it is lowered, and when it could not be asked
/// to take it back.
pub(crate) fn owe(instance: &InstanceId, memory_mb: u64) {
    table().insert(instance.as_str().to_owned(), Owed::new(memory_mb));
    saved::save();
}

/// The owner has set another size, which is then the one that is owed.
pub(crate) fn owner_set(instance: &InstanceId, memory_mb: u64) {
    let changed = table()
        .get_mut(instance.as_str())
        .is_some_and(|owed| std::mem::replace(owed, Owed::new(memory_mb)).memory_mb != memory_mb);
    if changed {
        saved::save();
    }
}

/// Something else changes the size of `instance`, or may have, so an answer its host gave before is
/// not acted on ([`size_changed`]).
pub(super) fn changed(instance: &InstanceId) {
    if let Some(owed) = table().get_mut(instance.as_str()) {
        owed.stamp = stamp();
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
/// to that suspension, and one whose size its owner changes meanwhile is asked again the next time.
pub fn give_back<M: Machines + ?Sized>(machines: &M) -> bool {
    let instances: Vec<(String, u64)> = table()
        .iter()
        .map(|(instance, owed)| (instance.clone(), owed.stamp))
        .collect();
    for (instance, stamp) in instances {
        let Ok(instance) = InstanceId::new(instance) else {
            continue;
        };
        // One that begins after this look changes the stamp.
        if suspending(&instance) {
            continue;
        }
        match machines.resize(&instance, ResizeRequest::default()) {
            Ok(now) => match unchanged(&instance, stamp) {
                Some(owed) if now.memory.total_mb < owed => {
                    grow(machines, &instance, owed, stamp);
                }
                _ => settle_unchanged(&instance, stamp),
            },
            Err(ResizeFailure::NotFound) => settle_unchanged(&instance, stamp),
            Err(ResizeFailure::Unavailable) => {}
        }
    }
    !table().is_empty()
}

/// The size `instance` is owed, while nothing has changed it since `stamp` was read.
fn unchanged(instance: &InstanceId, stamp: u64) -> Option<u64> {
    table()
        .get(instance.as_str())
        .filter(|owed| owed.stamp == stamp)
        .map(|owed| owed.memory_mb)
}

/// [`settle`], unless something has changed the size since `stamp` was read.
fn settle_unchanged(instance: &InstanceId, stamp: u64) {
    let settled = {
        let mut table = table();
        let stands = table
            .get(instance.as_str())
            .is_some_and(|owed| owed.stamp == stamp);
        stands && table.remove(instance.as_str()).is_some()
    };
    if settled {
        saved::save();
    }
}

fn grow<M: Machines + ?Sized>(machines: &M, instance: &InstanceId, owed: u64, stamp: u64) {
    let request = ResizeRequest {
        cpu_count: None,
        memory_mb: Some(owed),
    };
    let grown = machines.resize(instance, request);
    if !matches!(grown, Err(ResizeFailure::Unavailable)) {
        if !grown.is_ok_and(|now| now.memory.total_mb == owed) {
            eprintln!(
                "soma-api: {} was lowered for a suspension that did not happen, and did not get \
                 its {owed} MiB back",
                instance.as_str()
            );
        }
        settle_unchanged(instance, stamp);
    }
    size_changed(instance);
}

#[cfg(test)]
mod tests;
