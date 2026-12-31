//! Who owns the Instances this Backend launches.
//!
//! A KVM sandbox used to be owned by nothing but the `Option<Live>` of one Backend, so the
//! Instance died with the command-line process that created it and a later `exec` or
//! `destroy` naming that Instance found nothing. The Host Runtime of `soma-hostd` owns
//! Instances across process lifetimes, so this Backend registers with it and afterwards
//! addresses its Instance by identity rather than by the handle it happens to hold.
//!
//! Where no Host Runtime is configured the Backend keeps exactly the one-shot in-process
//! lifecycle it has always had. The two cases are separate variants rather than one path with
//! a fallback inside it, so no operation can quietly report success against a Host that never
//! heard of it.

mod frame;
mod ready;

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

pub(crate) use ready::await_host_runtime;

use soma::{BackendFailureKind, InstanceId};
use soma_hostd::{
    FailureCode,
    client::{ClientError, HostClient, Registration},
};

use super::identity::LaunchIdentity;

/// The environment locator naming the Host Runtime socket this Backend registers with.
pub(super) const SOCKET_VARIABLE: &str = "SOMA_HOSTD_SOCKET";

/// The switch that keeps launches away from the Host Runtime while its socket is configured.
///
/// The socket also gives a host its durable volumes, and those need nothing of launch ownership:
/// the daemon's volume store is keyed by Instance identity and never consults its Instance table.
/// A host that wants the volumes alone sets this to `off`, and then no launch claims a worker of
/// the daemon's pool, so that pool does not have to be sized for every machine (SOMA#217).
/// Left unset, a configured socket still means ownership, as it always has.
pub(super) const OWNERSHIP_VARIABLE: &str = "SOMA_HOSTD_LAUNCH_OWNERSHIP";

/// Short retry backoffs for transient transport failures against `soma-hostd` (restart or burst).
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(5),
    Duration::from_millis(15),
    Duration::from_millis(40),
];

/// Who owns the Instances one Backend launches.
pub(super) enum Ownership {
    /// No Host Runtime is configured, so this process owns its Instance for as long as it
    /// runs and no longer, which is the development lifecycle unchanged.
    InProcess,
    /// The Host Runtime behind this socket owns every Instance this Backend launches, so
    /// a later process addresses the same Instance by identity.
    ///
    /// Each call opens a short-lived `HostClient` and closes it on return instead of holding an
    /// idle socket for the lifetime of a facade worker or primed machine host. That keeps idle
    /// `soma-hostd` connections at zero under large worker and prewarm pools and ensures calls
    /// naturally reach a restarted Host (SOMA#241).
    HostRuntime(PathBuf),
}

impl Ownership {
    /// Resolves who owns Instances from the locator an operator supplied.
    ///
    /// # Errors
    ///
    /// Returns the client refusal when a locator is configured but nothing serves it. A
    /// configured Runtime that cannot be reached is a failure rather than a reason to fall
    /// back: an operator who asked for persistent ownership and silently received the one-shot
    /// lifecycle would find their Instance gone with nothing having reported a problem.
    pub(super) fn resolve(locator: Option<&OsStr>) -> Result<Self, ClientError> {
        match locator {
            None => Ok(Self::InProcess),
            Some(path) => {
                let socket = PathBuf::from(path);
                // Probe once so an absent daemon still fails closed at open time, then drop the
                // connection immediately rather than holding a daemon slot idle.
                let _probe = HostClient::connect(&socket)?;
                Ok(Self::HostRuntime(socket))
            }
        }
    }

    /// Registers one Instance with the Host Runtime, if there is one.
    ///
    /// Registration happens before the machine is built so that the identity has an owner from
    /// the moment it exists; a Launch that then fails withdraws it through [`Self::withdraw`].
    ///
    /// The claim is this attempt's own and not the caller's operation: the Host never gives an
    /// operation a second worker, so the same request sent again after an interrupted attempt was
    /// cleaned up would be refused for good. An attempt whose Instance is still owned is refused.
    pub(super) fn register(
        &self,
        instance: &InstanceId,
        launch: LaunchIdentity,
    ) -> Result<(), BackendFailureKind> {
        let Self::HostRuntime(socket) = self else {
            return Ok(());
        };
        let frame = frame::launch_frame(instance, launch.operation, launch.guest_cid)?;
        match send_once(socket, |host| host.launch(&frame)) {
            Ok(Registration::Live { .. }) => Ok(()),
            // The Host holds a worker for this claim whose launch page it cannot repeat.
            Ok(Registration::Replayed { .. }) => Err(BackendFailureKind::ResourceConflict),
            Err(error) => Err(launch_refusal(error)),
        }
    }

    /// Withdraws a registration whose machine never reached Ready.
    ///
    /// The failure that is being reported is the one the caller already has, so a withdrawal
    /// that itself fails changes nothing it could act on; what it must not do is leave the
    /// Host owning an Instance no process is serving, which reconciliation would later have to
    /// discover.
    pub(super) fn withdraw(&self, instance: &InstanceId) {
        if let Self::HostRuntime(socket) = self
            && let Ok(instance) = frame::host_instance(instance)
        {
            let _ignored = call_idempotent(socket, |host| host.destroy(instance));
        }
    }

    /// Ends the Host Runtime's ownership of one Instance.
    ///
    /// Returns whether ownership is proven ended. An Instance no Host Runtime owns is ended by
    /// definition; a receipt the Host could not complete leaves ownership uncertain, which a
    /// caller must not report as a complete cleanup.
    ///
    /// # Errors
    ///
    /// Returns [`BackendFailureKind::CleanupFailure`] when the Host refused the terminal
    /// operation, because a Machine record that no client has ended is a leak.
    pub(super) fn release(&self, instance: &InstanceId) -> Result<bool, BackendFailureKind> {
        let Self::HostRuntime(socket) = self else {
            return Ok(true);
        };
        let identity = frame::host_instance(instance)?;
        match call_idempotent(socket, |host| host.destroy(identity)) {
            Ok(receipt) => Ok(receipt.complete),
            // An Instance no durable record carries was never owned, so there is nothing left
            // to end; every other refusal leaves ownership unresolved and is reported.
            Err(ClientError::Refused(FailureCode::Unknown)) => Ok(true),
            Err(_) => Err(BackendFailureKind::CleanupFailure),
        }
    }

    /// Whether the Host Runtime still reports this Instance as live.
    pub(super) fn is_live(&self, instance: &InstanceId) -> bool {
        let Self::HostRuntime(socket) = self else {
            return false;
        };
        frame::host_instance(instance)
            .is_ok_and(|identity| call_idempotent(socket, |host| host.get(identity)).is_ok())
    }
}

/// The Host Runtime socket launches register with, from the two values an operator sets.
///
/// Only an explicit `off`, `0` or `false` turns ownership off; anything else leaves a configured
/// socket meaning what it meant before the switch existed.
pub(super) fn locator(socket: Option<OsString>, ownership: Option<&OsStr>) -> Option<OsString> {
    let off = ownership
        .and_then(OsStr::to_str)
        .is_some_and(|value| matches!(value, "off" | "0" | "false"));
    socket.filter(|value| !off && !value.is_empty())
}

/// The failure kind one refused registration reports.
///
/// A refusal by the Host is about the Host or the request, never about the guest, so none of
/// these may become a guest failure: an operator reading `GuestFailure` would look inside a
/// machine that was never built.
pub(super) const fn launch_refusal(error: ClientError) -> BackendFailureKind {
    match error {
        ClientError::Refused(FailureCode::Conflict | FailureCode::Terminated) => {
            BackendFailureKind::ResourceConflict
        }
        ClientError::Refused(FailureCode::Capacity | FailureCode::Exhausted) => {
            BackendFailureKind::CapacityExhausted
        }
        _ => BackendFailureKind::Unavailable,
    }
}

const fn is_transient_connect(errno: i32) -> bool {
    matches!(errno, libc::EAGAIN | libc::EINTR | libc::ECONNREFUSED)
}

/// Connects on demand for one non-idempotent call (`launch`), retrying only when the request was
/// never sent (transient connect or send failure). A `Receive` failure is never retried because
/// the Host may have already processed the launch.
pub(super) fn send_once<T>(
    socket: &Path,
    call: impl Fn(&HostClient) -> Result<T, ClientError>,
) -> Result<T, ClientError> {
    let mut attempt = 0;
    loop {
        let outcome = HostClient::connect(socket).and_then(|client| call(&client));
        let retryable = match &outcome {
            Err(ClientError::Send(_)) => true,
            Err(ClientError::Connect(errno)) => is_transient_connect(*errno),
            _ => false,
        };
        if !retryable || attempt >= RETRY_DELAYS.len() {
            return outcome;
        }
        thread::sleep(RETRY_DELAYS[attempt]);
        attempt += 1;
    }
}

/// Connects on demand for one idempotent call (`destroy`, `get`), retrying briefly on transient
/// transport errors (such as a Host restart or burst saturation) and never on typed Host refusals.
pub(super) fn call_idempotent<T>(
    socket: &Path,
    call: impl Fn(&HostClient) -> Result<T, ClientError>,
) -> Result<T, ClientError> {
    let mut attempt = 0;
    loop {
        let outcome = HostClient::connect(socket).and_then(|client| call(&client));
        let retryable = match &outcome {
            Err(ClientError::Send(_) | ClientError::Receive(_)) => true,
            Err(ClientError::Connect(errno)) => is_transient_connect(*errno),
            _ => false,
        };
        if !retryable || attempt >= RETRY_DELAYS.len() {
            return outcome;
        }
        thread::sleep(RETRY_DELAYS[attempt]);
        attempt += 1;
    }
}

#[cfg(test)]
#[path = "runtime/ready_tests.rs"]
mod ready_tests;
#[cfg(test)]
#[path = "runtime_tests.rs"]
pub(super) mod tests;
