//! The copy of a checkpoint's durable volume that a fork makes for its child.

use std::path::{Path, PathBuf};

use soma_hostd::{
    DetachFrame, FailureCode, Reply, Request, VolumeId, client::HostClient,
    volume::CheckpointVolumeRequest,
};

/// A copy this launch makes, destroyed when dropped before the launch is answered as Ready.
///
/// Nobody was told of the copy of a fork that failed, so it would stay on the host for good.
pub(in crate::backend::kvm) struct NewClone {
    socket: PathBuf,
    destroy: DetachFrame,
    kept: bool,
}

impl NewClone {
    /// The copy the store at `socket` is about to make for `checkpoint`'s destination.
    ///
    /// `None` unless the store says that the destination owns no volume yet. The store answers a
    /// repeated request with the copy it made before, and that one may hold what the child wrote.
    pub(super) fn expected(socket: &Path, checkpoint: &CheckpointVolumeRequest) -> Option<Self> {
        let instance = checkpoint.destination;
        let owned = HostClient::connect(socket)
            .and_then(|client| client.call(&Request::VolumeOwned { instance }));
        let missing = matches!(owned, Ok(Reply::Failed(code))
            if FailureCode::from_wire(code) == Some(FailureCode::VolumeMissing));
        if !missing {
            return None;
        }
        Some(Self {
            socket: socket.to_owned(),
            destroy: DetachFrame {
                operation: checkpoint.checkpoint,
                instance,
                volume: VolumeId::of_fork(instance).ok()?,
                fingerprint: checkpoint.digest,
            },
            kept: false,
        })
    }

    /// Leaves the copy to the machine that runs on it.
    pub(in crate::backend::kvm) fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for NewClone {
    /// The store refuses this while any process holds the disk's lock, so the copy stays when the
    /// failed machine is not proven gone.
    fn drop(&mut self) {
        if !self.kept {
            let _ = HostClient::connect(&self.socket)
                .and_then(|client| client.call(&Request::VolumeDestroy(self.destroy)));
        }
    }
}
