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
mod route;
mod saved;

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::Serialize;
use soma::InstanceId;

use control::Known;
use guest::Reading;

pub(crate) use control::size_changed;
pub use control::{INTERVAL, Machines, round, spawn, tick};
pub use decide::{Policy, Sample};
pub use route::{AutosizeBody, serve};
pub use saved::{FILE as SAVED_FILE, adopt_legacy, remember_in};

/// How many changes a sandbox's history keeps.
const HISTORY: usize = 200;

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
#[derive(Clone, Debug)]
struct Entry {
    policy: Policy,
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
    if held {
        saved::save();
    }
}

/// [`set`] without saving, for restoring what was saved.
fn set_quiet(instance: &InstanceId, policy: Option<Policy>) {
    let mut all = sandboxes();
    match policy {
        Some(policy) => {
            let entry = all.entry(instance.as_str().to_owned()).or_insert(Entry {
                policy,
                calm: decide::Calm::default(),
                known: None,
                changes: 0,
                last_reading: None,
                rounds_at_rest: 0,
                last: None,
                history: VecDeque::new(),
                problem: None,
            });
            entry.policy = policy;
            entry.rounds_at_rest = 0;
        }
        None => {
            all.remove(instance.as_str());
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
            enabled: true,
            policy: Some(entry.policy),
            usage: entry.last,
            history: entry.history.iter().rev().cloned().collect(),
            problem: entry.problem.clone(),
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
