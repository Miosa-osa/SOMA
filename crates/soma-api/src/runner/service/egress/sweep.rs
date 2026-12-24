//! The windows this runner closes on its own: the ones that ran out, and after a restart all of
//! them, because the timers that would have closed them died with the previous process.
//!
//! Each close of a window that ran out runs as a task of its own, on a facade of its own, and
//! the tasks are bounded by the pool the facades come from: [`WindowClosers`] gives a sixteenth
//! of it, at most eight, to the runner, and a quarter of those to one tenant's sandboxes. In the
//! service's default pool that is eight at once and two for one tenant. A deny waits for the
//! machine's host, and a host that is slow to answer holds its close for as long as the control
//! call waits. So where the tenant has a second closer, one such sandbox delays no other
//! sandbox's close, and other tenants wait only while every closer is held, which takes slow
//! hosts of several tenants at the same time.
//!
//! A pool of fewer than thirty-two facades has one closer. There a host that does not answer
//! holds every other window's close until its control call gives up. The windows found due by
//! then, and for a sweep interval after, are closed before that host is asked again. The ones
//! that run out later wait behind it, so a steady stream of them holds back no retry.
//!
//! The sweep is not part of the reaper. A reaper pass can wait on a destroy, and a window that
//! has run out does not wait behind it.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use crate::{
    admission::WindowClosers,
    runner::{
        REAP_INTERVAL, backend::Backend, ids::SandboxId, sandboxes::Sandboxes, windows::Windows,
    },
};

use super::{EgressTurns, Runner, change::Change};

/// Which closes are under way, and since when each due window has waited for one.
#[derive(Debug, Default)]
pub(in crate::runner::service) struct Closing {
    state: Mutex<State>,
    /// The close tasks alive, each counted from before it is spawned until it has started
    /// whatever follows it.
    tasks: AtomicUsize,
}

#[derive(Debug, Default)]
struct State {
    running: usize,
    tenants: HashMap<String, usize>,
    /// The due windows, and since when each has waited to be closed: since a sweep first found
    /// it due, or a sweep interval after the end of a close that left it due.
    waiting: HashMap<SandboxId, Instant>,
}

/// One close's place among the closers, until dropped.
struct Place {
    closing: Arc<Closing>,
    tenant: String,
    freed: bool,
}

impl Closing {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts `due` in the order its windows are closed in, the longest waiting first, as the
    /// loopback listener's sweep does. A window whose host did not confirm is therefore behind
    /// the windows found due before its retry was, and ahead of every one found due later,
    /// however many of those there are. The record of a window that is no longer due is dropped.
    fn order(&self, due: &mut [SandboxId], now: Instant) {
        let listed: HashSet<&SandboxId> = due.iter().collect();
        let mut state = self.lock();
        state.waiting.retain(|id, _| listed.contains(id));
        drop(listed);
        due.sort_by_cached_key(|id| *state.waiting.entry(id.clone()).or_insert(now));
    }

    /// Takes a place for a close of one of `tenant`'s windows, if the runner and the tenant
    /// each have one of `closers` left.
    fn place(self: &Arc<Self>, tenant: &str, closers: WindowClosers) -> Option<Place> {
        let mut state = self.lock();
        let held = state.tenants.get(tenant).copied().unwrap_or(0);
        if state.running >= closers.at_once || held >= closers.per_tenant {
            return None;
        }
        state.running += 1;
        state.tenants.insert(tenant.to_owned(), held + 1);
        drop(state);
        self.tasks.fetch_add(1, Ordering::AcqRel);
        Some(Place {
            closing: Arc::clone(self),
            tenant: tenant.to_owned(),
            freed: false,
        })
    }

    /// Records how a close of `id` ended: a window still due waits for its retry from a sweep
    /// interval after now.
    fn ended(&self, id: &SandboxId, settled: bool) {
        let mut state = self.lock();
        if settled {
            state.waiting.remove(id);
        } else {
            let retry = Instant::now() + REAP_INTERVAL;
            state.waiting.insert(id.clone(), retry);
        }
    }

    /// Whether no close is under way and none is about to be started by one that just ended.
    #[cfg(test)]
    pub(in crate::runner::service) fn idle(&self) -> bool {
        self.tasks.load(Ordering::Acquire) == 0
    }
}

impl Place {
    /// Gives the place back, so the sweep the caller runs next can hand it on.
    fn free(&mut self) {
        if std::mem::replace(&mut self.freed, true) {
            return;
        }
        let mut state = self.closing.lock();
        state.running = state.running.saturating_sub(1);
        match state.tenants.get_mut(&self.tenant) {
            Some(held) if *held > 1 => *held -= 1,
            _ => {
                state.tenants.remove(&self.tenant);
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.free();
        self.closing.tasks.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What one sweep needs of the runner, owned, so a close outlives the call that started it.
#[derive(Clone)]
struct Sweep {
    backend: Backend,
    windows: Arc<Windows>,
    turns: Arc<EgressTurns>,
    sandboxes: Arc<Sandboxes>,
    closing: Arc<Closing>,
}

impl Sweep {
    /// Starts a close for every window that has run out and has a place to be closed in.
    ///
    /// A sandbox whose egress another call is changing right now, a close of this sweep
    /// included, is left to that call and to the next sweep.
    fn run(&self) {
        let now = Instant::now();
        let mut due = self.windows.expired(now);
        self.closing.order(&mut due, now);
        let closers = self.backend.window_closers();
        for id in due {
            let Some(instance) = id.instance_id() else {
                self.windows.forget(&id);
                continue;
            };
            // A window whose sandbox the registry no longer holds is about to be forgotten by
            // the reaper; until then it is closed among the windows of no tenant.
            let tenant = self
                .sandboxes
                .owner_of(&id)
                .map(|owner| owner.tenant_id)
                .unwrap_or_default();
            let Some(mut place) = self.closing.place(&tenant, closers) else {
                continue;
            };
            let Some(turn) = self.turns.try_take(&id) else {
                place.free();
                continue;
            };
            let sweep = self.clone();
            tokio::spawn(async move {
                let (windows, sandbox) = (Arc::clone(&sweep.windows), id.clone());
                // The runner's own work, so it takes no tenant's admission place.
                let closed = sweep
                    .backend
                    .call(move |facade| {
                        let _turn = turn;
                        Change {
                            facade,
                            windows: &windows,
                            id: &sandbox,
                            instance: &instance,
                        }
                        .expire()
                    })
                    .await;
                let settled = matches!(closed, Ok((true, _)));
                sweep.closing.ended(&id, settled);
                place.free();
                // A close that got somewhere hands its place on at once, so a tenant with many
                // windows due does not have them closed one sweep apart. One that did not waits
                // for the next sweep, and never starts its own retry.
                if settled {
                    sweep.run();
                }
            });
        }
    }
}

impl Runner {
    /// One sweep of the egress windows: starts closing every window that has run out, whether
    /// or not its caller is still around, and returns without waiting for any of them.
    ///
    /// A close the host does not confirm is tried again by a later sweep, after the windows
    /// that have waited longer and before the ones found due later; a sandbox that is gone has nothing left to close. Must be called
    /// on the runner's asynchronous runtime.
    pub fn sweep_windows(&self) {
        Sweep {
            backend: self.backend.clone(),
            windows: Arc::clone(&self.windows),
            turns: Arc::clone(&self.egress_turns),
            sandboxes: Arc::clone(&self.sandboxes),
            closing: Arc::clone(&self.egress_closing),
        }
        .run();
    }

    /// After a restart the runner does not know which windows were open, and the timers died with
    /// it. Asking every recovered sandbox to deny closes whatever was open; a sandbox that holds
    /// no window answers that there is nothing to change, which is ignored. The ones that
    /// answered are windowed, and are recorded as such. One that answered with its egress still
    /// open is windowed too, and is not shut: this pass records no window for it, so nothing
    /// here asks it again, and it is logged for the operator.
    ///
    /// Each was recorded as one that may be windowed when it was adopted, and only its host's
    /// own word changes that. Until its host has answered, and for good when it could not be
    /// asked, an open asks the host instead of being refused.
    ///
    /// The hosts are asked one at a time, and the runner may be serving meanwhile, so each deny
    /// holds its sandbox's turn as any other change does.
    pub(in crate::runner::service) async fn close_recovered_windows(
        &self,
        recovered: &[SandboxId],
    ) {
        for id in recovered {
            let Some(instance) = id.instance_id() else {
                continue;
            };
            let turn = self.egress_turns.take(id).await;
            let (windows, sandbox) = (Arc::clone(&self.windows), id.clone());
            let asked = self
                .backend
                .call(move |facade| {
                    let _turn = turn;
                    Change {
                        facade,
                        windows: &windows,
                        id: &sandbox,
                        instance: &instance,
                    }
                    .recover();
                })
                .await;
            if asked.is_err() {
                eprintln!("soma-api: runner could not ask the host of {id} to deny its egress");
            }
        }
    }

    /// Forgets the network record of every sandbox this runner no longer holds at all.
    ///
    /// The record is made at create, before the launch. A destroy and a failed waiting create
    /// forget it on their way out, but a launch that fails after an early answer leaves a
    /// tombstone that the reaper's sweep drops later, and a create abandoned before its launch
    /// drops its record outright; neither passes through anything that forgets. Run after the
    /// sweep, this keeps the window table no larger than the sandbox table. The two tables are
    /// read one after the other, never one inside the other's lock.
    pub(in crate::runner::service) fn forget_gone_windows(&self) {
        for id in self.windows.known() {
            if !self.sandboxes.holds(&id) {
                self.windows.forget(&id);
            }
        }
        self.egress_turns.prune();
    }
}
