//! The minimal broker daemon: prepared bundles served over one `SOCK_SEQPACKET` socket.
//!
//! One request frame yields one reply frame; a successful claim additionally sends the TAP
//! descriptor with its typed transfer header on the same connection, and returns the
//! assignment's single-use activation challenge.
//! Every lifecycle mutation commits before its reply is delivered, and delivery is complete or
//! terminal: [`delivery`] states the exact recovery each undelivered reply leaves, and
//! [`claim`] makes a claim idempotent under its Instance and Launch operation so an uncertain
//! delivery is replayed rather than turned into a second lease.
//! Activation requires the receipt this assignment's challenge authenticates; the receipt that
//! succeeded is retained, so a peer that lost its `Activated` reply replays the same request
//! and is answered from that record instead of having its running Machine torn down.
//! A receipt that fails to authenticate still releases the assignment.
//! An operation identity stays reserved until its release actually completes, so a teardown
//! that left kernel objects behind can never be answered with a second lease.
//! The claiming peer identity is also recorded durably, so releasing a bundle that only the
//! ledger still names - every live Machine after a broker restart - is refused to any peer but
//! the one that claimed it.
//!
//! Every connection is authenticated by [`crate::ControlListener`] before a byte is read, every
//! request needs the [`crate::Capability`] its operation requires, and an assignment can only be
//! activated or released by the exact peer identity that claimed it, so the transferred
//! descriptor and every later reply stay bound to one authenticated owner.
//! Every admitted connection is served on its own thread and carries the listener's receive
//! deadline, so a peer that connects and stays silent disconnects itself instead of holding a
//! thread. Lifecycle requests run concurrently: the shared maps are locked only to look an
//! assignment up or to move it in and out, and every kernel operation runs outside them.
//! Reconciliation takes the exclusive side of the lifecycle gate, so it never observes a claim
//! half-built.
//! An assignment taken out of the map for kernel work is marked busy, so a release of the same
//! slot waits for that work instead of tearing the bundle down underneath it.
//! A pool of prepared bundles is kept topped up by background workers, so a claim takes a
//! bundle that is already built instead of building one on the request path.
//! A failure of one connection never stops the accept loop, and a failure of the listener
//! itself stops every background thread, so [`serve`] returns and a supervisor can restart it.
//! The library is the deliverable and the daemon is the smallest honest composition of it.

#![allow(unsafe_code)]
// Socket ABI values are fixed-width by definition; the casts below convert `libc` constants
// and structure sizes whose ranges are bounded by the kernel structures they describe.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_ptr_alignment
)]

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    os::fd::{AsFd, AsRawFd, OwnedFd},
    path::Path,
    sync::{
        Condvar, Mutex, MutexGuard, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

mod activation;
mod claim;
mod connect;
mod custody;
mod delivery;
mod egress;
mod endpoints;
mod instance_lock;
mod pacing;
mod pool;
mod startup;
mod teardown;

use claim::claim;
use connect::connect;
use custody::operation_of;
use delivery::deliver;
pub use egress::EGRESS_ANSWER_CEILING;
use endpoints::Endpoints;
use instance_lock::InstanceLock;
use pacing::{Permits, Traffic};
use teardown::release_request;

use crate::{
    Accepted, Assigned, Broker, BundleId, Capability, CleanupGeneration, ControlAuthority,
    ControlListener, Error, InstanceId, MAX_FRAME, NetworkIntent, OperationId, PeerIdentity, Reply,
    Request, Step, SterileBundle, error_code,
};

/// Connections served at once; one more is closed so a flood cannot exhaust threads.
const MAX_CONNECTIONS: usize = 1024;
/// Workers that build bundles in parallel; the kernel commit each one waits on is a grace
/// period, so overlapping them is what makes the refill rate keep up with a burst of claims.
const PREPARE_WORKERS: usize = 4;
/// Teardowns allowed to run at once.
const MAX_TEARDOWNS: usize = 8;
/// How long the accept loop waits when the process or the host is out of descriptors or
/// buffers, before it tries again.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

/// One assignment and the authenticated peer identity that claimed it.
struct Owned {
    peer: u32,
    assigned: Assigned,
}

/// The bundle slot one assignment occupies.
type Slot = (BundleId, CleanupGeneration);

/// The assignments this broker holds.
#[derive(Default)]
struct Maps {
    assigned: BTreeMap<Slot, Owned>,
    /// The slot each Instance and Launch operation holds, so a replayed claim never takes another.
    operations: BTreeMap<(InstanceId, OperationId), Slot>,
    /// Claims being built, so two concurrent copies of one claim cannot take two bundles.
    pending: BTreeSet<(InstanceId, OperationId)>,
    /// The bundle each refused claim could not release; see `claim::earlier`.
    refused: BTreeMap<(InstanceId, OperationId), Slot>,
    /// Slots a request holds out of `assigned` while it does kernel work on them.
    busy: BTreeSet<Slot>,
    /// The intent in force on each bundle a previous process assigned whose egress this one changed.
    earlier: BTreeMap<Slot, NetworkIntent>,
    /// Releases being served, by slot and the user that asked, until each has run to its end.
    releasing: BTreeSet<(Slot, u32)>,
}

struct State {
    broker: Broker,
    maps: Mutex<Maps>,
    /// Wakes a claim waiting for another copy of itself to be owned or abandoned.
    settled: Condvar,
    pool: Mutex<VecDeque<SterileBundle>>,
    /// Wakes the workers when the pool drops below its target.
    refill: Condvar,
    /// Bundles workers are building right now, counted toward the target.
    building: AtomicUsize,
    target: usize,
    /// Held shared by every lifecycle request and exclusively by reconciliation.
    gate: RwLock<()>,
    /// What the request path is doing, so background work can stay out of its way.
    traffic: Traffic,
    /// Bounds the teardowns running at once.
    teardowns: Permits,
    /// Host endpoints bound again at start for assignments a previous process published.
    recovered: Mutex<Endpoints>,
    /// How a claim binds an endpoint the start could not; a test stands in a kernel refusal.
    reserve: endpoints::Bind,
    /// Set when the listener failed, so every background thread ends and `serve` returns.
    stopping: AtomicBool,
}

impl State {
    /// A broker's state with nothing claimed, nothing prepared and nothing recovered.
    fn new(broker: Broker, target: usize) -> Self {
        Self {
            broker,
            maps: Mutex::new(Maps::default()),
            settled: Condvar::new(),
            pool: Mutex::new(VecDeque::with_capacity(target)),
            refill: Condvar::new(),
            building: AtomicUsize::new(0),
            target,
            gate: RwLock::new(()),
            traffic: Traffic::new(),
            teardowns: Permits::new(MAX_TEARDOWNS, teardown::TURN_PATIENCE),
            recovered: Mutex::new(Endpoints::default()),
            reserve: crate::ingress::reserve_at,
            stopping: AtomicBool::new(false),
        }
    }

    fn recovered(&self) -> MutexGuard<'_, Endpoints> {
        self.recovered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn maps(&self) -> MutexGuard<'_, Maps> {
        self.maps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn pool(&self) -> MutexGuard<'_, VecDeque<SterileBundle>> {
        self.pool
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Takes one prepared bundle and tells the workers the pool shrank.
    fn take_bundle(&self) -> Option<SterileBundle> {
        let bundle = self.pool().pop_front();
        self.refill.notify_all();
        bundle
    }

    /// Takes ownership of one assignment under both of its identities.
    fn own(&self, owned: Owned) {
        let record = owned.assigned.record();
        let slot = (record.bundle, record.generation);
        let operation = (record.instance, record.operation);
        let mut maps = self.maps();
        maps.pending.remove(&operation);
        maps.busy.remove(&slot);
        maps.operations.insert(operation, slot);
        maps.assigned.insert(slot, owned);
        drop(maps);
        self.settled.notify_all();
    }

    /// Gives up a claim that never became an assignment.
    fn abandon(&self, operation: (InstanceId, OperationId)) {
        self.maps().pending.remove(&operation);
        self.settled.notify_all();
    }

    /// Frees the operation identity of an assignment whose release completed.
    fn forget(&self, operation: (InstanceId, OperationId)) {
        self.maps().operations.remove(&operation);
    }

    /// Makes the lease index and zone of a verified release available to the next bundle.
    ///
    /// Only the first completed release of an assignment may recycle: a replayed release finds
    /// the index possibly held by a newer bundle. The generation that recorded the assignment
    /// does not matter, because every unreleased record was reserved at start.
    fn recycle(&self, record: &crate::AssignmentRecord) {
        self.broker.recycle(record.lease_index, record.zone);
    }

    /// Waits `total`, or until the daemon is stopping; answers whether to carry on.
    fn pause(&self, total: Duration) -> bool {
        let deadline = Instant::now() + total;
        while !self.stopping.load(Ordering::Acquire) {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return true;
            };
            std::thread::sleep(left.min(Duration::from_millis(500)));
        }
        false
    }
}

/// Prepares `prepared` bundles and serves requests until the listener fails.
///
/// `prepared` is also the pool target the background workers hold the pool at.
///
/// # Errors
///
/// Returns the first preparation or listener failure. A listener failure is returned once the
/// requests already being served have been answered.
pub fn serve(
    broker: Broker,
    socket: &Path,
    prepared: usize,
    authority: ControlAuthority,
) -> Result<(), Error> {
    // First of all: everything below opens descriptors, and the endpoints of published ports
    // are bound again before anything is served. Under the usual soft limit a host with a few
    // hundred publishing sandboxes could not bind them all, and each one missed would be a
    // live translation whose port the next claim could take.
    startup::raise_descriptor_limit();
    let state = State::new(broker, prepared);
    // One broker per state root. A second process would see the first one's live pool as unowned
    // and reap it, and would unlink the first one's control socket.
    let _only_broker = InstanceLock::acquire(state_root(&state.broker)?)?;
    let plan = startup::plan_reap(&state.broker);
    let unrestored = startup::restore_bases(&state.broker);
    *state.recovered() = startup::rebind(&state.broker);
    let listener = ControlListener::bind(socket, authority)?;
    let live = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| startup::reap(&state.broker, plan));
        scope.spawn(|| startup::prune_loop(&state, unrestored));
        for _ in 0..PREPARE_WORKERS {
            scope.spawn(|| pool::prepare_worker(&state));
        }
        if let Some(config) = crate::snapshot::Config::from_env() {
            let state = &state;
            scope.spawn(move || {
                crate::snapshot::run(&state.broker, &config, &|interval| state.pause(interval));
            });
        }
        loop {
            match listener.accept() {
                Ok(Accepted::Authorized(connection, peer)) => {
                    if live.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
                        live.fetch_sub(1, Ordering::AcqRel);
                        continue;
                    }
                    let (state, live, authority) = (&state, &live, listener.authority());
                    scope.spawn(move || {
                        serve_connection(state, authority, &connection, peer);
                        live.fetch_sub(1, Ordering::AcqRel);
                    });
                }
                Ok(Accepted::Rejected(_)) => {}
                // Out of descriptors or buffers: the listener is intact and the connections
                // already served will give some back, so this is waited out.
                Err(error) if startup::exhausted(&error) => std::thread::sleep(ACCEPT_BACKOFF),
                Err(error) => {
                    // The scope joins every thread, so each of them has to be told to end or
                    // this would be a live process that answers nobody.
                    eprintln!("soma-netd: the control listener failed, stopping: {error}");
                    state.stopping.store(true, Ordering::Release);
                    // Taken and dropped so a worker between its check and its wait is woken.
                    drop(state.pool());
                    state.refill.notify_all();
                    break Err(error);
                }
            }
        }
    })
}

fn serve_connection(
    state: &State,
    authority: &ControlAuthority,
    connection: &OwnedFd,
    peer: PeerIdentity,
) {
    let mut frame = [0_u8; MAX_FRAME + 1];
    loop {
        // SAFETY: `frame` is a valid writable buffer of exactly the passed length.
        let received = unsafe {
            libc::recv(
                connection.as_raw_fd(),
                frame.as_mut_ptr().cast(),
                frame.len(),
                0,
            )
        };
        if received <= 0 {
            return;
        }
        let reply = match Request::decode(&frame[..received as usize]) {
            Ok(request) if authority.permits(&peer, Capability::required_for(&request)) => {
                handle(state, request, connection, peer)
            }
            Ok(_) => Some(Reply::Failed(error_code(&Error::Unauthorized(
                "peer capability",
            )))),
            Err(error) => Some(Reply::Failed(error_code(&error))),
        };
        if reply.is_some_and(|reply| deliver(connection.as_fd(), &reply.encode()).is_err())
            || state.stopping.load(Ordering::Acquire)
        {
            return;
        }
    }
}

/// Serves one request and returns the reply, or none when the peer was already answered.
fn handle(
    state: &State,
    request: Request,
    connection: &OwnedFd,
    peer: PeerIdentity,
) -> Option<Reply> {
    match request {
        Request::Reconcile => {
            let _exclusive = state
                .gate
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let window_open = |bundle: crate::BundleId, generation: crate::CleanupGeneration| {
                state.window_open((bundle, generation))
            };
            let reconciled = crate::reconcile::reconcile_with(&state.broker, &window_open);
            Some(match reconciled {
                Ok(report) => {
                    let (consistent, drifted, orphaned) = report.counts();
                    Reply::Reconciled {
                        consistent,
                        drifted,
                        orphaned,
                        unowned: report.unowned(),
                    }
                }
                Err(error) => Reply::Failed(error_code(&error)),
            })
        }
        lifecycle => {
            let _shared = state
                .gate
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            handle_lifecycle(state, lifecycle, connection, peer)
        }
    }
}

fn handle_lifecycle(
    state: &State,
    request: Request,
    connection: &OwnedFd,
    peer: PeerIdentity,
) -> Option<Reply> {
    Some(match request {
        Request::Claim {
            instance,
            operation,
            vsock_cid,
            intent,
        } => {
            let _busy = state.traffic.enter();
            claim(
                state,
                connection,
                peer,
                (instance, operation, vsock_cid, &intent),
            )
        }
        Request::Activate {
            bundle,
            generation,
            receipt,
        } => activation::activate_request(state, peer, (bundle, generation), &receipt),
        Request::Release { bundle, generation } => {
            return release_request(state, connection, peer, (bundle, generation));
        }
        Request::Connect {
            instance,
            bundle,
            generation,
            port,
        } => connect(
            state,
            connection,
            peer,
            (instance, bundle, generation, port),
        ),
        change @ Request::SetEgress { .. } => egress::set_egress(state, connection, peer, &change),
        Request::Reconcile => Reply::Failed(error_code(&Error::InvalidState("reconcile"))),
    })
}

/// The directory that holds this broker's ledger and namespace pins.
fn state_root(broker: &Broker) -> Result<&std::path::Path, Error> {
    broker.namespace_dir().parent().ok_or(Error::Kernel {
        step: Step::LedgerOpen,
        errno: libc::EINVAL,
    })
}

#[cfg(test)]
mod tests;
