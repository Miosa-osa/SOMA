use std::os::fd::AsFd as _;

use soma::{BackendFailureKind, CheckpointGuest};
use soma_kvm::snapshot::Digest;
use soma_vmm::{
    control::{Outcome, Request},
    sandbox::{CheckpointJob, ceiling},
};

use crate::CheckpointFailure;

use super::{Jailed, WORKER_SLACK};

impl Jailed {
    pub(in crate::backend::kvm) fn checkpoint(
        &mut self,
        job: &CheckpointJob,
    ) -> Result<(Digest, CheckpointGuest), CheckpointFailure> {
        if !self.is_usable() || self.instance.as_bytes() != &job.source.instance_id {
            return Err(CheckpointFailure::Unconfirmed);
        }
        let mut descriptors = vec![job.state.as_fd(), job.memory.as_fd()];
        if let Some(overlay) = job.overlay.as_ref() {
            descriptors.push(overlay.as_fd());
        }
        if let Some(volume) = job.volume.as_ref() {
            descriptors.push(volume.as_fd());
        }
        let reply = self.control.ask_with_files(
            &Request::Checkpoint(job.source, job.flush_millis),
            &descriptors,
            ceiling::checkpoint(
                super::super::checkpoint::CHECKPOINT_CEILING,
                job.flush_millis,
            ) + WORKER_SLACK,
        );
        match reply {
            Ok(Outcome::Checkpointed(instance, digest, guest)) if instance == self.instance => {
                Ok((Digest::from_bytes(digest), guest))
            }
            Ok(Outcome::Rejected(reason)) if reason == "unknown request" => {
                Err(CheckpointFailure::Unsupported)
            }
            Ok(Outcome::Rejected(reason)) if reason == "extra volumes attached" => {
                Err(CheckpointFailure::ExtraVolumesAttached)
            }
            Ok(Outcome::Rejected(_)) => Err(CheckpointFailure::CaptureRefused),
            _ => {
                self.poison(BackendFailureKind::GuestFailure);
                Err(CheckpointFailure::Unconfirmed)
            }
        }
    }
}
