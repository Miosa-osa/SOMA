//! An import into an Instance's checkpoints, and the end of that Instance's record, one at a time.
//!
//! A destroy decides by the published checkpoints whether it keeps the record, and an import
//! decides by the record whether it may publish. Each decides and acts under one lock here, so an
//! import either publishes before the destroy looks, which then keeps the record, or finds no
//! owner. The lock is held for that step alone: never while a machine is ended or a bundle is
//! verified, and never while the Instance turn or its restore lease is waited for.

use std::path::Path;

use soma::{
    Backend, DestroyMachineRequest, Engine, InstanceId, MachineDestroy, ManagedFailure, StateStore,
};

/// Destroys an Instance, or records it as stopped when `published` says that it has checkpoints.
///
/// `state_root` is that of a runtime that can import checkpoints.
pub(super) fn destroy_unless_published<B: Backend, S: StateStore>(
    engine: &mut Engine<B, S>,
    state_root: Option<&Path>,
    request: DestroyMachineRequest,
    mut published: impl FnMut() -> Result<bool, ManagedFailure>,
) -> Result<MachineDestroy, ManagedFailure> {
    let instance = request.instance_id().clone();
    // The first look only refuses a destroy that could not list them: the machine still runs.
    let mut looked = false;
    let mut settled = None;
    engine.destroy_machine_unless_kept(request, || {
        if looked && settled.is_none() {
            settled = settle(state_root, &instance)?;
        }
        looked = true;
        published()
    })
}

/// Holds the checkpoints of `instance` as they are until the returned file is closed.
pub(super) fn settle(
    state_root: Option<&Path>,
    instance: &InstanceId,
) -> Result<Option<std::fs::File>, ManagedFailure> {
    state_root
        .map(|root| crate::file_store::publication_lock(root, instance))
        .transpose()
        .map_err(|failure| ManagedFailure::StateStore(failure.kind()))
}

/// Runs `publish` for an import whose Instance `owner` still owns when nothing can end its record.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn publish_owned<B: Backend, S: StateStore>(
    engine: &mut Engine<B, S>,
    state_root: &Path,
    owner: &soma::MachineName,
    expected: &crate::CheckpointReceipt,
    publish: impl FnOnce() -> Result<(), crate::CheckpointFailure>,
) -> Result<(), crate::CheckpointFailure> {
    let _settled = settle(Some(state_root), &expected.instance_id)
        .map_err(|_| crate::CheckpointFailure::Unconfirmed)?;
    super::checkpoints::check_owner(engine, owner, expected)?;
    publish()
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests;
