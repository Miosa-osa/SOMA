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
//! same thing behind: no machine, no overlay head, no lease, and no socket. The one thing a host
//! may leave is the record of a jail its release could not prove gone ([`jail_record`]), which is
//! what the next release of the Instance, finding no host, reclaims the jail from.

mod guest_end;
mod idle;
mod named;
mod requests;

use std::{
    io,
    os::fd::OwnedFd,
    os::unix::net::UnixListener,
    path::Path,
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, Instant},
};

use soma::BackendFailureKind;

use crate::backend::kvm::{
    KvmBackend, held,
    lifecycle::{Force, LaunchExtras},
    prepared,
};

use super::{
    Launched, channel, jail_record, window,
    wire::{Answer, Call, LaunchWire, Ready},
};

/// How long the host waits for a caller that has connected to state its request.
const REQUEST_CEILING: Duration = Duration::from_secs(30);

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
        channel::unbind(socket, listener);
        return if recorded {
            REFUSED
        } else {
            refuse(BackendFailureKind::Unavailable)
        };
    }
    // The caller still owns a lease until its durable commit. A subsequent retry can now
    // contact this host by Instance socket if the caller exits without committing.
    drop(restore_lease.take());
    // After the launch has answered, so the create pays nothing for it, and before the first
    // request is accepted, so no request is ever interleaved with it.
    if !request.skip_warm {
        super::warm::warm(&mut backend, &instance);
    }
    let _ignored = std::fs::remove_file(guest_end::shutdown_marker(socket));
    answer_until_released(listener, socket, &mut backend, (request, prepared))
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
    (request, prepared): (&LaunchWire, &prepared::PreparedGeneration),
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
    guest_end::watch(socket.to_path_buf(), worker.pid());
    // What shuts this machine's egress window without waiting for this loop.
    let watch = window::Watch::start(socket, instance, backend.egress_denier(instance));
    for accepted in listener.incoming() {
        let Ok(mut stream) = accepted else {
            break;
        };
        let Some(call) = requests::receive(&stream) else {
            continue;
        };
        if matches!(call, Call::Shutdown) {
            // It may have waited behind a request that used the machine after it was sent.
            if idle::ends(request.keep_alive, idle::idle_secs(&activity, started)) {
                break;
            }
            continue;
        }
        idle::stamp(&activity, started);
        watch.settle(backend, instance);
        if let Call::SetEgress {
            instance_id,
            request,
        } = &call
        {
            let flip = || backend.set_egress_resident(instance_id, *request);
            watch.answer(&mut stream, *request, flip);
            continue;
        }
        if let Call::GuestEnded { reboot } = call {
            if !reboot {
                let _ignored = std::fs::write(guest_end::shutdown_marker(socket), b"");
            }
            if guest_ended(backend, socket, (request, prepared), reboot) {
                worker.now(backend.worker_pid(instance));
                guest_end::watch(socket.to_path_buf(), worker.pid());
                watch.rebind(backend.egress_denier(instance));
                idle::stamp(&activity, started);
                continue;
            }
            watch.retire(socket, listener);
            held::finish_released();
            return RELEASED;
        }
        if let Call::Tunnel { instance_id, port } = &call {
            // The caller's connection becomes the tunnel, so it is handed over and the loop
            // moves on to the next request.
            super::tunnel::serve(backend, stream, (instance_id, *port), &activity, started);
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
            let force = requests::force_for(*forced);
            let answer = requests::release(backend, instance_id, force, socket);
            let released = matches!(answer, Answer::Cleaned { .. });
            let _ignored = channel::write_line(&mut stream, &answer);
            if released {
                // Release the address before the old host confirms EOF. The same Instance can
                // bind immediately after this exchange, and only one host owns its pathname.
                watch.retire(socket, listener);
                // The caller waits for this connection to close. It closes here, once the guest
                // can no longer run, rather than when the VM's memory has been returned.
                drop(stream);
                held::finish_released();
                return RELEASED;
            }
            continue;
        }
        let is_inspect = matches!(call, Call::Inspect { .. });
        let answer = requests::perform(backend, call);
        if is_inspect
            && matches!(answer, Answer::Refused(_))
            && guest_end::observed_power_off(worker.pid())
        {
            let _ignored = std::fs::write(guest_end::shutdown_marker(socket), b"");
        }
        let _ignored = channel::write_line(&mut stream, &answer);
        idle::stamp(&activity, started);
    }
    // Nothing more is coming, so this host releases what it still holds rather than keeping a
    // machine alive that no process can reach.
    let _ignored = jail_record::release(backend, instance, Force::Immediately, socket);
    watch.retire(socket, listener);
    held::finish_released();
    RELEASED
}

/// Releases the machine its guest ended, and answers whether a restart started it again.
///
/// What the machine held on this host is released either way. A restart starts it again only
/// over a release that proved every jail the record names gone, and only as a machine whose jail
/// is written down: otherwise this host leaves, and the record it leaves is what the jails are
/// reclaimed from.
fn guest_ended(
    backend: &mut KvmBackend,
    socket: &Path,
    (request, prepared): (&LaunchWire, &prepared::PreparedGeneration),
    reboot: bool,
) -> bool {
    let instance = &request.instance_id;
    let released = jail_record::release(backend, instance, Force::Immediately, socket);
    if !reboot || released.is_err() {
        return false;
    }
    if guest_end::relaunch(backend, request, prepared).is_err() {
        jail_record::note_left(socket);
        return false;
    }
    if jail_record::note(socket, backend, instance).is_ok() {
        return true;
    }
    let _ignored = jail_record::release(backend, instance, Force::Immediately, socket);
    false
}

/// Reports a launch that never produced a machine, on the one stream the client is reading.
pub(super) fn refuse(kind: BackendFailureKind) -> i32 {
    let _ignored = channel::write_line(&mut io::stdout(), &Ready::Refused(kind.into()));
    REFUSED
}
