//! The process that holds one machine.
//!
//! A sterile process waits without an Instance or machine, receives one complete launch
//! capability, binds that Instance's socket, launches exactly one machine, and reports what that
//! established on standard output.
//! It then answers one request at a time until the machine is released. The one thing that does
//! not wait its turn is the end of an egress window ([`window`]).
//!
//! It ends by releasing. Every path out of the serve loop passes through cleanup, so a client
//! that vanished, a host that was told to shut down, and a listener that failed all leave the
//! same thing behind: no machine, no overlay head, no lease, and no socket. A host whose lease the
//! broker did not confirm released stays without a machine to ask again, for a bounded time
//! ([`owed`]). The one thing a host may leave on disk is the record of a jail its release could not prove gone ([`jail_record`]), which is
//! what the next release of the Instance, finding no host, reclaims the jail from.

mod accept;
mod guest_end;
mod idle;
mod named;
mod owed;
mod requests;
mod restart;

pub(in crate::backend::kvm) use guest_end::worker_is_running;

use std::{
    io,
    os::fd::OwnedFd,
    os::unix::net::UnixListener,
    path::Path,
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, Instant},
};

use soma::BackendFailureKind;
use soma_kvm::x86_64::GuestEnd;

use crate::backend::kvm::{
    KvmBackend,
    lifecycle::{Force, LaunchExtras},
    prepared,
};

use guest_end::End;

use super::{
    Launched, channel, jail_record, window,
    wire::{Answer, Call, LaunchWire, Ready},
};

/// How long the host waits for a caller that has connected to state its request.
pub(super) const REQUEST_CEILING: Duration = Duration::from_secs(30);

const RELEASED: i32 = 0;
const REFUSED: i32 = 1;

pub(super) fn serve_machine(
    listener: &UnixListener,
    socket: &Path,
    request: &LaunchWire,
    prepared: &prepared::PreparedGeneration,
    mut backend: KvmBackend,
    restore_lease: &mut Option<OwnedFd>,
) -> i32 {
    let instance = request.instance_id.clone();
    // The launch is timed from the moment this process received it, not from the first milestone
    // that reads the clock: everything between is work this launch asked for, and a parent that
    // added its own elapsed time before the handoff would otherwise lose all of it.
    backend.begin_operation(&request.operation_id);
    // Claimed: leave the API unit's control group, so stopping or restarting the API does not kill
    // this machine. The Instance socket is already bound, so a restarted API finds it by identity.
    let joined = super::live_cgroup::join(&instance);
    // A jail an earlier host of this Instance could not prove gone may still hold its worker,
    // its memory and its volume lock, and the record of it is all that says so. It is reclaimed
    // before this host builds anything, and a launch over one that will not go is refused. So
    // is a launch over a leaf of this Instance's name that no record names and that holds a
    // process: that may be the machine of a host built before the record, and is not killed.
    if !jail_record::settled(socket, backend.jail.as_ref(), jail_record::Asked::ToLaunch) {
        channel::unbind(socket, listener);
        return refuse(BackendFailureKind::ResourceConflict);
    }
    let mut launched = match launch(&mut backend, request, prepared) {
        Ok(launched) => launched,
        Err(kind) => {
            // No machine, and so no release to come: a jail this launch could not prove gone is
            // written down before the host leaves.
            jail_record::note_left(socket);
            channel::unbind(socket, listener);
            return refuse(kind);
        }
    };
    launched.live_cgroup = joined.report();
    // A machine whose jail cannot be written down is not kept: nothing could reclaim the jail
    // once this host is gone. A client that is gone will never address this Instance, so the
    // machine it asked for must not outlive the answer it never received either.
    let recorded = jail_record::note(socket, &backend, &instance).is_ok();
    let answered =
        recorded && channel::write_line(&mut io::stdout(), &Ready::Launched(launched)).is_ok();
    if !answered {
        let _ignored = jail_record::release(&mut backend, &instance, Force::Immediately, socket);
        // Nobody is left to read an answer, so nobody waits for this process to end either.
        if recorded && backend.owes_network() {
            drop(restore_lease.take());
            drop(owed::settle(listener, socket, &mut backend, &instance));
        }
        channel::unbind(socket, listener);
        return if recorded {
            REFUSED
        } else {
            refuse(BackendFailureKind::Unavailable)
        };
    }
    backend.launch_answered();
    // The caller still owns a lease until its durable commit. A subsequent retry can now
    // contact this host by Instance socket if the caller exits without committing.
    drop(restore_lease.take());
    // After the launch has answered, so the create pays nothing for it, and before the first
    // request is accepted, so no request is ever interleaved with it.
    if !request.skip_warm {
        super::warm::warm(&mut backend, &instance);
    }
    let _ignored = std::fs::remove_file(guest_end::shutdown_marker(socket));
    let mut restart =
        |backend: &mut KvmBackend, had| restart::relaunch(backend, request, prepared, had).is_ok();
    answer_until_released(listener, socket, &mut backend, (request, &mut restart))
}

/// Builds the one machine this host will hold.
///
/// The prepared entry is found here rather than handed over, so what launches is what an entry
/// in this host's own store claims for the reference, read by exactly the check the one-shot
/// path performs.
fn launch(
    backend: &mut KvmBackend,
    request: &LaunchWire,
    found: &prepared::PreparedGeneration,
) -> Result<Launched, BackendFailureKind> {
    backend
        .launch_resident(
            &request.operation_id,
            &request.instance_id,
            found,
            &request.shape,
            LaunchExtras {
                volume: request.volume.clone(),
                windowed: request.windowed,
                checkpoint: request.checkpoint.as_ref().map(|checkpoint| {
                    (
                        request.fork_source.as_ref().unwrap_or(&request.instance_id),
                        checkpoint,
                    )
                }),
                resume: request.resume.clone(),
                tuning: request.tuning(),
            },
        )
        .map_err(|failure| failure.kind())
}

fn answer_until_released(
    listener: &UnixListener,
    socket: &Path,
    backend: &mut KvmBackend,
    (request, restart): (&LaunchWire, restart::Restart<'_>),
) -> i32 {
    let instance = &request.instance_id;
    let activity = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    // A machine asked to stay is its caller's to end, so nothing here watches it for idleness.
    let _watched = idle::watch(
        request.keep_alive,
        socket.to_path_buf(),
        listener.try_clone().ok(),
        Arc::clone(&activity),
        started,
    );
    let worker = Arc::new(named::Worker::default());
    named::watch(
        socket.to_path_buf(),
        listener.try_clone().ok(),
        Arc::clone(&worker),
    );
    worker.now(backend.worker_pid(instance));
    guest_end::watch(socket.to_path_buf(), Arc::clone(&worker));
    // What shuts this machine's egress window without waiting for this loop.
    let watch = window::Watch::start(socket, instance, backend.egress_denier(instance));
    let tunnels = super::tunnel::Relays::default();
    for mut stream in accept::connections(listener) {
        let Some(call) = requests::receive(&stream) else {
            continue;
        };
        let ended = match call {
            // It may have waited behind a request that used the machine after it was sent.
            Call::Shutdown
                if idle::ends(request.keep_alive, idle::idle_secs(&activity, started)) =>
            {
                break;
            }
            Call::Shutdown => continue,
            // Believed only of a machine this host sees ended: the watcher of a host whose name
            // was taken reaches the host that took it. The end of a machine asked to stay ends
            // its host as well, because nothing is left to keep.
            Call::WorkerEnded => match guest_end::noted(worker.pid(), socket) {
                None => continue,
                end => end,
            },
            _ => None,
        };
        let used = idle::is_use(&call);
        idle::stamp_use(used, &activity, started);
        watch.settle(backend, instance);
        if let Some(end) = ended {
            let again = end == End::Guest(GuestEnd::Reboot) && restart::may_start_again(request);
            if restart::machine_ended(backend, socket, instance, again.then_some(&mut *restart)) {
                worker.now(backend.worker_pid(instance));
                tunnels.end_all();
                watch.follow(backend, instance);
                idle::stamp(&activity, started);
                continue;
            }
            return owed::leave(listener, socket, (backend, instance), watch, None);
        }
        if let Call::SetEgress {
            instance_id,
            request,
        } = &call
        {
            let flip = || backend.set_egress_resident(instance_id, *request);
            watch.answer(&mut stream, *request, flip);
            continue;
        }
        if let Call::Tunnel { instance_id, port } = &call {
            // The caller's connection becomes the tunnel, so it is handed over and the loop
            // moves on to the next request.
            let dial = || backend.connect_resident(instance_id, *port);
            tunnels.serve(stream, dial, &activity, started);
            idle::stamp(&activity, started);
            continue;
        }
        if matches!(call, Call::ExecuteStreaming { .. }) {
            requests::stream(backend, &mut stream, call);
            idle::stamp(&activity, started);
            continue;
        }
        if let Call::Cleanup {
            instance_id,
            forced,
        } = &call
        {
            // A command that shut the guest down is followed by this rather than by the watcher.
            let _ended = guest_end::noted(worker.pid(), socket);
            let force = requests::force_for(*forced);
            let answer = requests::release(backend, instance_id, force, socket);
            let released = matches!(answer, Answer::Cleaned { .. });
            let _ignored = channel::answer(&stream, &answer);
            if released {
                return owed::leave(listener, socket, (backend, instance), watch, Some(stream));
            }
            continue;
        }
        let is_inspect = matches!(call, Call::Inspect { .. });
        let answer = requests::perform(backend, call);
        if is_inspect && matches!(answer, Answer::Refused(_)) {
            // The machine is gone, so the name goes before the caller hears the refusal, which it
            // reads from its connection closing, and its next look finds no host. A restart is
            // left to the watcher, which says so until this loop has heard it. A worker that
            // reports a failed operation has ended its machine and leaves right after, so one
            // that runs gave no answer: its guest may still serve. A read does not end it; the
            // refusal is answered, and a stop or a destroy ends it.
            let end = guest_end::noted(worker.pid(), socket);
            if end != Some(End::Guest(GuestEnd::Reboot)) && !backend.worker_alive(instance) {
                let _ignored = jail_record::release(backend, instance, Force::Immediately, socket);
                return owed::leave(listener, socket, (backend, instance), watch, Some(stream));
            }
        }
        let _ignored = channel::answer(&stream, &answer);
        idle::stamp_use(used, &activity, started);
    }
    // Nothing more is coming, so this host releases what it still holds rather than keeping a
    // machine alive that no process can reach. Nobody chose this moment, so the guest is asked to
    // write what it holds to its disks first.
    let _ignored = jail_record::release(backend, instance, idle::LAST_WRITES, socket);
    owed::leave(listener, socket, (backend, instance), watch, None)
}

/// Reports a launch that never produced a machine, on the one stream the client is reading.
pub(super) fn refuse(kind: BackendFailureKind) -> i32 {
    let _ignored = channel::write_line(&mut io::stdout(), &Ready::Refused(kind.into()));
    REFUSED
}

#[cfg(test)]
mod last_writes_tests;
#[cfg(test)]
mod worker_tests;
