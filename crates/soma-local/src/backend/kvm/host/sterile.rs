//! Machine-host processes prepared before a launch asks for one.
//!
//! A generic host is an already-created process blocked on its private launch socket.
//! A primed host additionally owns an identity-free stopped VM built from verified artifacts.
//! Claiming either preserves the one-process-per-machine boundary, while a primed host also removes
//! restore and device construction from TTI.
//!
//! What the pool keeps is a desired set (ADR 0052): a list of shapes with a count each, plus a
//! number of unprimed spares. The background refill builds what is missing with bounded
//! parallelism, and a shape that cannot be built backs off without holding up the others.

#[cfg(test)]
mod jailed_tests;
mod pace;
mod parked;
mod refill;
#[cfg(test)]
mod refill_tests;
mod retire;
mod snapshot;
mod spawn;
#[cfg(test)]
mod tests;
mod warm;
#[cfg(test)]
mod warm_tests;

use std::{
    io::BufReader,
    os::unix::net::UnixStream,
    process::{Child, ChildStdout},
    sync::{Arc, Condvar, Mutex, OnceLock, atomic::AtomicBool},
};

use soma::BackendFailureKind;

use soma_kvm::head_reads::HeadReads;

use crate::backend::kvm::prepared::PreparedGeneration;
use pace::Pace;
use parked::parked;
use refill::schedule_refill;
use retire::retire_surplus;
use spawn::{SpawnFailure, spawn, spawn_explained};

pub(crate) use snapshot::snapshot;
pub(super) use spawn::reap_gracefully;
pub(super) use warm::{key_for, note_head_reads, warm_for};

pub(super) struct SterileHost {
    pub(super) child: Child,
    pub(super) handoff: UnixStream,
    pub(super) output: Option<BufReader<ChildStdout>>,
    primed: Option<PrimedKey>,
}

#[derive(Clone)]
pub(crate) struct PrewarmPlan {
    prepared: PreparedGeneration,
    memory_mib: u64,
}

impl PrewarmPlan {
    pub(crate) const fn new(prepared: PreparedGeneration, memory_mib: u64) -> Self {
        Self {
            prepared,
            memory_mib,
        }
    }

    /// The boot memory the machines for this plan are built with, in MiB.
    pub(crate) const fn memory_mib(&self) -> u64 {
        self.memory_mib
    }

    fn key(&self) -> PrimedKey {
        PrimedKey {
            reference: self.prepared.reference.clone(),
            generation_id: self.prepared.id.clone(),
            memory_mib: self.memory_mib,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct PrimedKey {
    reference: String,
    generation_id: soma::GenerationId,
    memory_mib: u64,
}

/// Builds one primed machine for a target. A closure, so the pool never needs the prepared
/// Generation itself and a test can supply a stand-in.
type Builder = Arc<dyn Fn() -> Result<SterileHost, SpawnFailure> + Send + Sync>;

/// One shape the pool is told to keep prepared, and what has happened to it.
struct Target {
    key: PrimedKey,
    build: Builder,
    count: usize,
    /// Workers currently building this shape; `in_flight > 0` is reported as `building`.
    in_flight: usize,
    /// True once at least one build succeeded; while false or backing off, only one probe runs.
    ever_succeeded: bool,
    last_failure: Option<String>,
    /// Keeps a shape that cannot be built, or whose machines die, from being built in a loop.
    pace: Pace,
}

/// Launches that wanted one shape: found a prepared machine, or did not.
#[derive(Clone, Copy, Default)]
struct Demand {
    primed: u64,
    miss: u64,
    /// The memory the Generation boots with, which is the only memory a target can name.
    boot_mib: u64,
}

#[derive(Default)]
struct Desired {
    /// Unprimed spares: processes with no VM, claimable by any launch.
    generic: usize,
    targets: Vec<Target>,
    /// Counted per (reference, memory), so a shape nobody asked to prepare still shows its demand.
    demand: std::collections::BTreeMap<(String, u64), Demand>,
    /// Workers currently spawning unprimed spares.
    spare_in_flight: usize,
    /// Same backoff for the unprimed spares.
    spare_pace: Pace,
}

struct Pool {
    available: Mutex<Vec<SterileHost>>,
    desired: Mutex<Desired>,
    replenishing: AtomicBool,
    wake: Condvar,
    shutdown: AtomicBool,
    /// What each Generation's guest read from its head on prior launches, keyed by the whole
    /// primed key so no Generation's observation can widen another's.
    warm: Mutex<Vec<(PrimedKey, HeadReads)>>,
}

/// A target the pool is asked to keep, already resolved to a prepared Generation.
pub(crate) struct TargetPlan {
    pub(crate) plan: PrewarmPlan,
    pub(crate) count: usize,
}

/// The target as the pool holds it: its key, its builder, how many.
struct Wanted {
    key: PrimedKey,
    build: Builder,
    count: usize,
}

impl From<TargetPlan> for Wanted {
    fn from(target: TargetPlan) -> Self {
        let key = target.plan.key();
        let plan = target.plan;
        Self {
            key,
            build: Arc::new(move || spawn_explained(Some(&plan))),
            count: target.count,
        }
    }
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool {
        available: Mutex::new(Vec::new()),
        desired: Mutex::new(Desired::default()),
        replenishing: AtomicBool::new(false),
        wake: Condvar::new(),
        shutdown: AtomicBool::new(false),
        warm: Mutex::new(Vec::new()),
    })
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Creates `target` sterile hosts synchronously before a service accepts traffic.
///
/// With a plan every host is primed for it, as it always was; without one they are unprimed spares.
pub(crate) fn prewarm(target: usize, plan: Option<&PrewarmPlan>) -> Result<(), BackendFailureKind> {
    let targets = plan
        .cloned()
        .map(|plan| TargetPlan {
            plan,
            count: target,
        })
        .into_iter()
        .collect::<Vec<_>>();
    set_desired(
        targets.into_iter().map(Wanted::from).collect(),
        if plan.is_some() { 0 } else { target },
    );
    retire_surplus();
    refill::prewarm_parallel(target, plan)?;
    schedule_refill();
    Ok(())
}

/// Replaces the desired set: what to keep prepared, per shape, and how many unprimed spares.
///
/// Surplus machines are retired at once; missing ones are built by the bounded parallel background
/// refill, so this returns without waiting for them.
pub(crate) fn install_sets(targets: Vec<TargetPlan>, generic: usize) {
    set_desired(targets.into_iter().map(Wanted::from).collect(), generic);
    retire_surplus();
    schedule_refill();
}

fn set_desired(wanted: Vec<Wanted>, generic: usize) {
    let mut desired = locked(&pool().desired);
    let mut next = Vec::with_capacity(wanted.len());
    for want in wanted {
        // A target that survives keeps its history and in-flight count; a new one starts clean.
        let kept = desired
            .targets
            .iter()
            .position(|existing| existing.key == want.key)
            .map(|index| desired.targets.swap_remove(index));
        next.push(Target {
            key: want.key,
            build: want.build,
            count: want.count,
            in_flight: kept.as_ref().map_or(0, |old| old.in_flight),
            ever_succeeded: kept.as_ref().is_some_and(|old| old.ever_succeeded),
            last_failure: kept.as_ref().and_then(|old| old.last_failure.clone()),
            pace: kept.map_or_else(Pace::default, |old| old.pace),
        });
    }
    desired.targets = next;
    desired.generic = generic;
    pool().wake.notify_all();
}

/// Spawns one host with nothing primed in it, for a launch that restores its own machine.
pub(super) fn spawn_unprimed() -> Result<SterileHost, BackendFailureKind> {
    spawn(None)
}

/// Claims one pre-spawned host, falling back to a synchronous spawn only after depletion.
/// With `primed_only` only a primed match is taken; a miss returns `PreparedPoolShort` (ADR 0090).
pub(super) fn claim(
    prepared: &PreparedGeneration,
    memory_mib: u64,
    primed_only: bool,
) -> Result<SterileHost, BackendFailureKind> {
    let wanted = PrimedKey {
        reference: prepared.reference.clone(),
        generation_id: prepared.id.clone(),
        memory_mib,
    };
    let claimed = take(&wanted, primed_only);
    // The machine the launch found is what the planner reads: a primed one is a hit, anything
    // else (an unprimed spare, or none at all) means nothing was prepared for this shape.
    {
        let mut desired = locked(&pool().desired);
        let demand = desired
            .demand
            .entry((wanted.reference.clone(), wanted.memory_mib))
            .or_default();
        demand.boot_mib = prepared.manifest.shape.memory_bytes / (1024 * 1024);
        if claimed.as_ref().is_some_and(|host| host.primed.is_some()) {
            demand.primed += 1;
        } else {
            demand.miss += 1;
        }
    }
    // Before a refusal too: the machine this launch wanted may just have been found dead.
    schedule_refill();
    Ok(match claimed {
        Some(claimed) => claimed,
        None if primed_only => return Err(BackendFailureKind::PreparedPoolShort),
        None => spawn(None)?,
    })
}

/// Removes a machine for the shape from the pool, primed for it or an unprimed spare.
///
/// Runs under the same locks as `retire_surplus`, so a machine is never terminated while claimed.
fn take(wanted: &PrimedKey, primed_only: bool) -> Option<SterileHost> {
    let mut available = parked(&mut locked(&pool().desired));
    // A machine primed for this shape first, so the hit counter stays honest when primed machines
    // and unprimed spares coexist; a spare only when none is primed for it.
    let index = available
        .iter()
        .rposition(|host| host.primed.as_ref() == Some(wanted))
        .or_else(|| {
            let spare = || available.iter().rposition(|host| host.primed.is_none());
            (!primed_only).then(spare).flatten()
        })?;
    Some(available.swap_remove(index))
}
