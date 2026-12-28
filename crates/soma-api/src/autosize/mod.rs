//! Automatic sizing: each sandbox that asks for it is kept between a minimum and a maximum of
//! processors and memory, grown the moment its work needs more and shrunk once it winds down,
//! live, with nothing restarted. Every change is kept in the sandbox's scaling history.
//!
//! The controller reads the process that holds the machine (`guest`), and changes size through
//! the same live resize `PATCH /v1/sandboxes/{id}/resources` uses: a CPU quota on the machine's
//! cgroup and the virtio-mem device. A guest only gives back memory it is not using, so a shrink
//! never takes memory a process holds. A machine's host serves one request at a time, so a sandbox
//! that runs a command is resized when that command has ended.

mod control;
mod decide;
mod guest;
pub(crate) mod owed;
mod route;
mod saved;

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use soma::InstanceId;

use control::Known;
use control::at_work::AtWork;
use guest::Reading;

pub(crate) use control::size_changed;
pub use control::{INTERVAL, Machines, round, spawn, tick};
pub use decide::{Policy, Sample};
pub use owed::give_back;
pub use route::{AutosizeBody, serve};
pub use saved::{FILE as SAVED_FILE, adopt_legacy, remember_in};

/// How many changes a sandbox's history keeps.
const HISTORY: usize = 200;

/// How long after its last change the history of a sizing that was turned off is kept.
const ENDED_HISTORY_SECONDS: u64 = 60 * 60;

/// One change of size.
#[derive(Clone, Debug, Serialize)]
pub struct Change {
    pub at_unix: u64,
    /// `cpu` or `memory`.
    pub dimension: &'static str,
    pub from: u64,
    pub to: u64,
}

/// What the controller holds for one sandbox.
#[derive(Clone, Debug, Default)]
struct Entry {
    /// Nothing once sizing was turned off. The entry stays for its history, so the last changes
    /// can still be read by a caller that never received the answer to the turn-off.
    policy: Option<Policy>,
    calm: decide::Calm,
    /// The size, unless it was never stated or may have been changed since.
    known: Option<Known>,
    /// How often something else may have changed the size, so an answer from before is told apart.
    changes: u64,
    last_reading: Option<Reading>,
    /// Rounds that still leave the sandbox out, because it was found not running.
    rounds_at_rest: u32,
    last: Option<Sample>,
    history: VecDeque<Change>,
    /// Why the last reading or change did not happen, when one did not.
    problem: Option<String>,
}

static SANDBOXES: LazyLock<Mutex<HashMap<String, Entry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn sandboxes() -> std::sync::MutexGuard<'static, HashMap<String, Entry>> {
    SANDBOXES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Turns automatic sizing on for `instance` with `policy`, or off with `None`, and saves it.
pub fn set(instance: &InstanceId, policy: Option<Policy>) {
    set_quiet(instance, policy);
    saved::save();
}

/// Drops what is held for a sandbox that is gone for good: destroyed, or its record released.
pub fn forget(instance: &InstanceId) {
    let held = sandboxes().remove(instance.as_str()).is_some();
    if owed::remove(instance) || held {
        saved::save();
    }
}

/// Drops each sizing that was turned off and has no change its caller may still ask for. A sandbox
/// can end by itself, and then nothing else would drop it.
fn forget_ended() {
    let now = unix_now();
    sandboxes().retain(|instance, entry| {
        let newest = entry.history.back().map(|change| change.at_unix);
        entry.policy.is_some()
            || newest.is_some_and(|at| now.saturating_sub(at) <= ENDED_HISTORY_SECONDS)
            || AtWork::is_held(instance)
    });
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// [`set`] without saving, for restoring what was saved.
fn set_quiet(instance: &InstanceId, policy: Option<Policy>) {
    let mut all = sandboxes();
    match policy {
        Some(policy) => {
            let entry = all.entry(instance.as_str().to_owned()).or_default();
            if entry.policy.is_none() {
                entry.history.clear();
            }
            entry.policy = Some(policy);
            entry.rounds_at_rest = 0;
        }
        None => {
            if let Some(entry) = all.get_mut(instance.as_str()) {
                *entry = Entry {
                    // Another count, so a change decided before is not made after.
                    changes: entry.changes.wrapping_add(1),
                    history: std::mem::take(&mut entry.history),
                    ..Entry::default()
                };
            }
        }
    }
}

/// What a sandbox's sizing is, for the route.
#[derive(Clone, Debug, Serialize)]
pub struct View {
    pub enabled: bool,
    pub policy: Option<Policy>,
    pub usage: Option<Sample>,
    pub history: Vec<Change>,
    pub problem: Option<String>,
}

/// The sizing of `instance` as the controller holds it.
#[must_use]
pub fn view(instance: &InstanceId) -> View {
    sandboxes().get(instance.as_str()).map_or(
        View {
            enabled: false,
            policy: None,
            usage: None,
            history: Vec::new(),
            problem: None,
        },
        |entry| View {
            enabled: entry.policy.is_some(),
            policy: entry.policy,
            usage: entry.last,
            history: entry.history.iter().rev().cloned().collect(),
            problem: entry.policy.and_then(|_| entry.problem.clone()),
        },
    )
}

/// Notes that the sandbox is not running, and drops readings its next machine would not continue.
fn idle(instance: &InstanceId) {
    if let Some(entry) = sandboxes().get_mut(instance.as_str()) {
        entry.known = None;
        entry.last_reading = None;
        entry.rounds_at_rest = control::ROUNDS_AT_REST;
        entry.last = None;
        entry.calm = decide::Calm::default();
        entry.problem = Some("the sandbox is not running".to_owned());
    }
}

fn note(instance: &InstanceId, problem: &str) {
    if let Some(entry) = sandboxes().get_mut(instance.as_str()) {
        entry.problem = Some(problem.to_owned());
    }
}
