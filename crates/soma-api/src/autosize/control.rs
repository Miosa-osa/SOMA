//! The controller: each sandbox read apart from the others, and the
//! change it calls for.

pub(super) mod at_work;
mod known;

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use soma::InstanceId;
use soma_local::{DimensionState, ResizeFailure, ResizeOutcome, ResizeRequest};

use super::guest::{Reading, measure};
use super::{Change, HISTORY, Sample, decide, forget, idle, note, sandboxes};
use super::{forget_ended, unix_now};
use crate::handler::suspension::at_work::suspending;

use at_work::AtWork;
pub(super) use known::Known;

/// How often each sandbox is read.
pub const INTERVAL: Duration = Duration::from_secs(2);

/// How many rounds leave out a sandbox that was found not running, which are 30 seconds.
pub(super) const ROUNDS_AT_REST: u32 = 15;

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

/// Starts the controller, one reading of every sandbox per interval.
///
/// # Errors
///
/// Returns the failure to start the thread.
pub fn spawn(machines: Arc<dyn Machines>) -> std::io::Result<thread::JoinHandle<()>> {
    super::owed::start(Arc::clone(&machines));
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
/// minutes. A sandbox whose last reading is not finished is left out, so it costs one thread, and
/// one that was found not running is left out for a while, because nothing about it changes.
pub fn round(machines: &Arc<dyn Machines>) {
    forget_ended();
    let instances: Vec<String> = sandboxes()
        .iter_mut()
        .filter_map(|(instance, entry)| {
            let rested = entry.policy.is_some() && entry.rounds_at_rest == 0;
            entry.rounds_at_rest = entry.rounds_at_rest.saturating_sub(1);
            rested.then(|| instance.clone())
        })
        .collect();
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
    let Some((known, changes)) = sandboxes()
        .get(instance.as_str())
        .filter(|entry| entry.policy.is_some())
        .map(|entry| (entry.known, entry.changes))
    else {
        return;
    };
    // After `changes` was read: a suspension notes a change once it is at work and once more before
    // it ends, so one that is not seen here is told by `changes` later.
    if suspending(instance) {
        return;
    }
    let read = known
        .filter(Known::is_recent)
        .and_then(|known| Some((known.read_once(), known.read()?)));
    let Some((known, reading)) = read.or_else(|| ask(machines, instance, known)) else {
        return;
    };
    if let Some(due) = due(instance, known, reading, changes) {
        apply(machines, instance, &due);
    }
}

/// A change one reading calls for.
struct Due {
    request: ResizeRequest,
    /// What it was decided from.
    sample: Sample,
    changes: u64,
    /// What is remembered once it is made.
    calm: decide::Calm,
}

/// Takes in one reading, made while the entry counted `changes`, and decides what it calls for.
fn due(instance: &InstanceId, known: Known, reading: Reading, changes: u64) -> Option<Due> {
    let size = known.size;
    let mut all = sandboxes();
    // Another count means that the host may have stated the size before it was changed.
    let entry = all
        .get_mut(instance.as_str())
        .filter(|entry| entry.changes == changes)?;
    let policy = entry.policy?;
    entry.known = Some(known);
    let previous = entry.last_reading.replace(reading);
    let Some(previous) = previous.filter(|previous| previous.process == reading.process) else {
        // Another machine than before, if there was one.
        entry.calm = decide::Calm::default();
        return None;
    };
    let sample = Sample {
        cpu_used: reading.cores_since(&previous),
        cpu_limit: size.cpu_limit,
        memory_used_mb: reading.memory_used_mb,
        memory_total_mb: size.memory_mb,
    };
    entry.last = Some(sample);
    entry.problem = None;
    // Kept whatever becomes of the change, or a rise during one long command would be measured
    // from the latest reading each time and never be seen.
    entry.calm.baseline_mb.get_or_insert(sample.memory_used_mb);
    let mut calm = entry.calm;
    let (cpu_count, memory_mb) = decide::next(&policy, &size, &sample, &mut calm);
    if cpu_count.is_none() && memory_mb.is_none() {
        entry.calm = calm;
        return None;
    }
    Some(Due {
        request: ResizeRequest {
            cpu_count,
            memory_mb,
        },
        sample,
        changes,
        calm,
    })
}

/// Asks the host for `due`, unless something changed the size since it was decided, a suspension
/// began, or the range was turned off.
///
/// The host serves callers in the order they reach it, so an owner's change that begins after this
/// look and still reaches the host first is replaced by `due`. Nothing here can tell that.
fn apply<M: Machines + ?Sized>(machines: &M, instance: &InstanceId, due: &Due) {
    let stands = sandboxes()
        .get(instance.as_str())
        .is_some_and(|entry| entry.changes == due.changes);
    if !stands {
        return;
    }
    match machines.resize(instance, due.request) {
        Ok(outcome) => record(instance, due, &outcome),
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
/// size is then not known, nor what is used of it, and nothing is decided, until the host has been asked again.
pub(crate) fn size_changed(instance: &InstanceId) {
    super::owed::changed(instance);
    if let Some(entry) = sandboxes().get_mut(instance.as_str()) {
        entry.known = None;
        entry.last = None;
        entry.changes = entry.changes.wrapping_add(1);
    }
}

fn record(instance: &InstanceId, due: &Due, outcome: &ResizeOutcome) {
    let at_unix = unix_now();
    let mut all = sandboxes();
    let Some(entry) = all.get_mut(instance.as_str()) else {
        return;
    };
    entry.calm = due.calm;
    // Still nothing when the size was changed beside this.
    entry.known = entry
        .known
        .and_then(|known| Known::new(known.process, outcome));
    // A failed dimension reports what could still be said, not a size it changed to.
    let cpu = (outcome.cpu.state != DimensionState::Failed).then_some(outcome.cpu.applied);
    let memory_mb =
        (outcome.memory.state != DimensionState::Failed).then_some(outcome.memory.total_mb);
    // What was sampled before the change would name the size it replaced beside the history.
    if let Some(last) = &mut entry.last {
        last.cpu_limit = cpu.unwrap_or(last.cpu_limit);
        last.memory_total_mb = memory_mb.unwrap_or(last.memory_total_mb);
    }
    let mut push = |dimension, from: u64, to: Option<u64>| {
        if let Some(to) = to.filter(|to| *to != from) {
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
    push("cpu", u64::from(due.sample.cpu_limit), cpu.map(u64::from));
    push("memory", due.sample.memory_total_mb, memory_mb);
    entry.problem = outcome
        .memory
        .reason
        .clone()
        .or_else(|| outcome.cpu.reason.clone());
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
