//! What a host does once its guest ended the machine: release it, and start it again when the
//! guest asked for that (SOMA#258).

use std::path::Path;

use soma::{BackendFailureKind, InstanceId};

use super::super::{Launched, jail_record, wire::LaunchWire};
use crate::backend::kvm::{
    KvmBackend,
    lifecycle::{Force, LaunchExtras},
    prepared::PreparedGeneration,
};

/// Starts the machine again after its guest restarted it, and says whether it did.
pub(super) type Restart<'a> = &'a mut dyn FnMut(&mut KvmBackend) -> bool;

/// Releases the machine its guest ended, and answers whether a restart started it again.
///
/// What the machine held on this host is released either way. A restart starts it again only
/// over a release that proved every jail the record names gone, and only as a machine whose jail
/// is written down: otherwise this host leaves, and the record it leaves is what the jails are
/// reclaimed from.
pub(super) fn guest_ended(
    backend: &mut KvmBackend,
    socket: &Path,
    instance: &InstanceId,
    restart: Option<Restart<'_>>,
) -> bool {
    let released = jail_record::release(backend, instance, Force::Immediately, socket);
    let (Some(restart), true) = (restart, released.is_ok()) else {
        return false;
    };
    if !restart(backend) {
        jail_record::note_left(socket);
        return false;
    }
    if jail_record::note(socket, backend, instance).is_ok() {
        return true;
    }
    let _ignored = jail_record::release(backend, instance, Force::Immediately, socket);
    false
}

/// Generates a fresh 32-hex operation identity for a guest-triggered relaunch.
///
/// The host daemon records each launch under its operation identity and refuses a second launch
/// reusing the terminated one (`InstanceError::Terminated`), so an in-place reboot must carry a
/// new operation identity of its own.
fn fresh_operation_id() -> Result<soma::OperationId, BackendFailureKind> {
    use std::fmt::Write as _;

    let bytes = crate::backend::kvm::identity::fresh16();
    let hex = bytes
        .iter()
        .fold(String::with_capacity(32), |mut out, byte| {
            let _ignored = write!(out, "{byte:02x}");
            out
        });
    soma::OperationId::new(hex).map_err(|_| BackendFailureKind::Unavailable)
}

/// Starts the same Instance again after the guest restarted it: a fresh boot of the same
/// Generation with the same volume and shape, never the checkpoint or suspension it may first
/// have come from, which would undo everything since.
pub(super) fn relaunch(
    backend: &mut KvmBackend,
    request: &LaunchWire,
    prepared: &PreparedGeneration,
) -> Result<Launched, BackendFailureKind> {
    let operation = fresh_operation_id()?;
    backend.begin_operation(&operation);
    backend
        .launch_resident(
            &operation,
            &request.instance_id,
            prepared,
            &request.shape,
            LaunchExtras {
                volume: request.volume.clone(),
                windowed: request.windowed,
                checkpoint: None,
                resume: None,
                tuning: request.tuning(),
            },
        )
        .map_err(|failure| failure.kind())
}

#[cfg(test)]
mod tests {
    #[test]
    fn each_relaunch_operation_id_is_fresh_hex() {
        let first = super::fresh_operation_id().expect("first");
        let second = super::fresh_operation_id().expect("second");
        assert_eq!(first.as_str().len(), 32);
        assert_eq!(second.as_str().len(), 32);
        assert_ne!(first, second);
    }
}
