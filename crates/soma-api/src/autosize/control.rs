//! The controller: each sandbox read apart from the others, and the
//! change it calls for.

mod known;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use soma::InstanceId;
use soma_local::{ResizeFailure, ResizeOutcome, ResizeRequest};

use super::guest::{Reading, measure};
use super::{Change, HISTORY, Sample, decide, forget, idle, note, sandboxes};
use crate::handler::suspension::at_work::suspending;

pub(super) use known::Known;

/// How often each sandbox is read.
pub const INTERVAL: Duration = Duration::from_secs(2);

/// What the controller asks of the machines of this host.
pub trait Machines: Send + Sync {
    /// Changes the size of one machine, or reads it when `request` asks for nothing. Neither
    /// counts as use of the sandbox, and one whose host is busy is given up after seconds.
    ///
    /// # Errors
    ///
    /// Returns why the machine could not be asked.
    fn resize(
        &self,
        instance: &InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure>;

    /// Whether this host still holds the sandbox, or `None` when it could not be asked.
    fn holds(&self, instance: &InstanceId) -> Option<bool>;
}

/// The sandboxes whose reading is not finished.
static AT_WORK: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// One sandbox's reading, until dropped.
struct AtWork(String);

impl AtWork {
    /// Nothing while the last reading of the same sandbox is not finished.
    fn begin(instance: &str) -> Option<Self> {
        at_work()
            .insert(instance.to_owned())
            .then(|| Self(instance.to_owned()))
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        at_work().remove(&self.0);
    }
}

fn at_work() -> std::sync::MutexGuard<'static, BTreeSet<String>> {
    AT_WORK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts the controller, one reading of every sandbox per interval.
///
/// # Errors
///
/// Returns the failure to start the thread.
pub fn spawn(machines: Arc<dyn Machines>) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("soma-autosize".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(INTERVAL);
                round(&machines);
            }
        })
}

/// Begins one reading of every sandbox and waits for none of them.
///
/// Each has a thread of its own, because a machine's host may keep whoever asks it waiting for
/// minutes. A sandbox whose last reading is not finished is left out, so it costs one thread.
pub fn round(machines: &Arc<dyn Machines>) {
    let instances: Vec<String> = sandboxes().keys().cloned().collect();
    for instance in instances {
        let Some(at_work) = AtWork::begin(&instance) else {
            continue;
        };
        let machines = Arc::clone(machines);
        // One that could not start is read in the next round.
        let _ignored = thread::Builder::new()
            .name("soma-autosize-one".to_owned())
            .spawn(move || {
                if let Ok(instance) = InstanceId::new(at_work.0.clone()) {
                    tick(machines.as_ref(), &instance);
                }
            });
    }
}

/// One reading and, when it calls for one, one change for one sandbox.
///
/// The machine's host is asked for the size only when it is not known or was read a while ago, so
/// a change is the first thing it hears when it is free again after a command. A change it did not
/// make is decided again at the next reading. Nothing is decided from a size that may have been
/// changed since the host stated it (`size_changed`).
///
/// A sandbox this service is suspending is left alone, because grown again it could not be
/// suspended. Its range stays, so a suspension that is refused leaves it as its owner has it.
pub fn tick<M: Machines + ?Sized>(machines: &M, instance: &InstanceId) {
    if suspending(instance) {
        size_changed(instance);
        return;
    }
    let Some((known, changes)) = sandboxes()
        .get(instance.as_str())
        .map(|entry| (entry.known, entry.changes))
    else {
        return;
    };
    let read = known
        .filter(Known::is_recent)
        .and_then(|known| Some((known.read_once(), known.read()?)));
    let Some((known, reading)) = read.or_else(|| ask(machines, instance, known)) else {
        return;
    };
    let size = known.size;
    let (sample, calm, request) = {
        let mut all = sandboxes();
        let Some(entry) = all.get_mut(instance.as_str()) else {
            return;
        };
        if entry.changes != changes {
            // The host may have stated the size before it was changed.
            return;
        }
        entry.known = Some(known);
        let previous = entry.last_reading.replace(reading);
        let Some(previous) = previous.filter(|previous| previous.process == reading.process) else {
            // Another machine than before, if there was one.
            entry.calm = decide::Calm::default();
            return;
        };
        let sample = Sample {
            cpu_used: reading.cores_since(&previous),
            cpu_limit: size.cpu_limit,
            memory_used_mb: reading.memory_used_mb,
            memory_total_mb: size.memory_mb,
        };
        entry.last = Some(sample);
        entry.problem = None;
        // Kept whatever becomes of the change below, or a rise during one long command would be
        // measured from the latest reading each time and never be seen.
        entry.calm.baseline_mb.get_or_insert(sample.memory_used_mb);
        let mut calm = entry.calm;
        let (cpu_count, memory_mb) = decide::next(&entry.policy, &size, &sample, &mut calm);
        if cpu_count.is_none() && memory_mb.is_none() {
            entry.calm = calm;
            return;
        }
        let request = ResizeRequest {
            cpu_count,
            memory_mb,
        };
        (sample, calm, request)
    };
    // Looked at again: a suspension may have begun since the reading.
    if suspending(instance) {
        return;
    }
    match machines.resize(instance, request) {
        Ok(outcome) => record(instance, &sample, calm, &outcome),
        // What was remembered stays as it was before the decision, which is then made again.
        Err(_) => note(
            instance,
            "the sandbox is busy or could not be reached, so its size was not changed yet",
        ),
    }
}

/// Asks the host of `instance` for its size and reads the process that holds it.
fn ask<M: Machines + ?Sized>(
    machines: &M,
    instance: &InstanceId,
    known: Option<Known>,
) -> Option<(Known, Reading)> {
    match machines.resize(instance, ResizeRequest::default()) {
        Ok(outcome) => {
            let Some(reading) = measure(outcome.host_pid) else {
                note(instance, "the sandbox's usage could not be read");
                return None;
            };
            let known = Known::new(reading.process, &outcome);
            if known.is_none() {
                note(instance, "the sandbox's size could not be read");
            }
            Some((known?, reading))
        }
        // A stopped sandbox keeps the range its owner set, so its next start is sized as before.
        // Only one whose record is gone too is forgotten.
        Err(ResizeFailure::NotFound) => {
            if machines.holds(instance) == Some(false) {
                forget(instance);
            } else {
                idle(instance);
            }
            None
        }
        // A host that runs a command does not answer. A size that is only old still holds, and one
        // that may have been changed is not known here.
        Err(ResizeFailure::Unavailable) => {
            let read = known.and_then(|known| Some((known.kept(), known.read()?)));
            if read.is_none() {
                note(instance, "the sandbox is busy or could not be reached");
            }
            read
        }
    }
}

/// Notes that something other than the controller changes the size of `instance`, or may have. The
/// size is then not known, and nothing is decided, until the host has been asked again.
pub(crate) fn size_changed(instance: &InstanceId) {
    if let Some(entry) = sandboxes().get_mut(instance.as_str()) {
        entry.known = None;
        entry.changes = entry.changes.wrapping_add(1);
    }
}

fn record(instance: &InstanceId, sample: &Sample, calm: decide::Calm, outcome: &ResizeOutcome) {
    let at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let mut all = sandboxes();
    let Some(entry) = all.get_mut(instance.as_str()) else {
        return;
    };
    entry.calm = calm;
    // Still nothing when the size was changed beside this.
    entry.known = entry
        .known
        .and_then(|known| Known::new(known.process, outcome));
    let mut push = |dimension, from: u64, to: u64| {
        if from != to {
            entry.history.push_back(Change {
                at_unix,
                dimension,
                from,
                to,
            });
            while entry.history.len() > HISTORY {
                entry.history.pop_front();
            }
        }
    };
    push(
        "cpu",
        u64::from(sample.cpu_limit),
        u64::from(outcome.cpu.applied),
    );
    push("memory", sample.memory_total_mb, outcome.memory.total_mb);
    entry.problem = outcome
        .memory
        .reason
        .clone()
        .or_else(|| outcome.cpu.reason.clone());
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
