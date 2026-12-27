//! Waiting for a Host Runtime that is still starting.
//!
//! After a host boots, `soma-hostd` settles every Instance of its ledger before it serves, which
//! takes longer the more machines the host held. A service started beside it that gave up at once
//! would use up its supervisor's restarts in that time and then stay down.

use std::{
    ffi::OsStr,
    thread,
    time::{Duration, Instant},
};

use soma_hostd::client::ClientError;

use super::{OWNERSHIP_VARIABLE, Ownership, SOCKET_VARIABLE, locator};

const PAUSE: Duration = Duration::from_millis(100);

/// Waits until the configured Host Runtime serves, for at most `limit`.
///
/// It returns at once where none is configured. It decides nothing: opening the Backend after it
/// still refuses a Host Runtime that nothing serves.
pub(crate) fn await_host_runtime(limit: Duration) {
    let switch = std::env::var_os(OWNERSHIP_VARIABLE);
    let socket = locator(std::env::var_os(SOCKET_VARIABLE), switch.as_deref());
    await_serving(socket.as_deref(), limit);
}

/// Whether the Host Runtime at `socket` answered, or none is configured, before `limit` ran out.
pub(super) fn await_serving(socket: Option<&OsStr>, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        match Ownership::resolve(socket) {
            Ok(_) => return true,
            Err(ClientError::Connect(_)) if Instant::now() < deadline => thread::sleep(PAUSE),
            Err(_) => return false,
        }
    }
}
