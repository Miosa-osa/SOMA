//! One checkpoint exchange with the thread that owns the running VM.

use std::{fs::File, time::Duration};

use soma::CheckpointGuest;
use soma_kvm::{
    MachineContract,
    snapshot::{Digest, manifest::CheckpointManifest},
    x86_64::{
        CheckpointError, CheckpointRequest, CheckpointTargets, SandboxMachine, capture_checkpoint,
    },
};

use super::{
    Session, SessionError, ceiling,
    session::{Request, Response},
};

/// Generous pause grace so vCPUs finishing heavy in-flight virtio block I/O leave `KVM_RUN`
/// cleanly instead of aborting the live checkpoint.
const KICK_GRACE: Duration = Duration::from_secs(15);

/// The launch identity and disk geometry selected by the owning broker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CheckpointSource {
    pub instance_id: [u8; 16],
    pub candidate_id: [u8; 32],
    pub root_digest: Digest,
    pub contract: MachineContract,
    pub has_overlay: bool,
    pub has_volume: bool,
}

/// Owns the descriptor capabilities transferred to the sandbox thread.
pub struct CheckpointJob {
    pub source: CheckpointSource,
    pub state: File,
    pub memory: File,
    pub overlay: Option<File>,
    pub volume: Option<File>,
    /// How long the guest may take to write its files first; `None` leaves them as they are.
    pub flush_millis: Option<u32>,
}

/// The result distinguishes a staged-file failure from uncertain guest execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckpointJobError {
    CaptureRefused,
    /// One or more extra data volumes (`slots 7..=10`) are still attached; detach them first.
    ExtraVolumesAttached,
    SourceUnconfirmed,
}

impl CheckpointJob {
    /// Runs on the worker that has the original VM and authenticated session. `resumed` runs as
    /// soon as a source that was paused runs again.
    ///
    /// # Errors
    ///
    /// Returns a refusal after the source resumed, or reports that the source state is uncertain.
    pub fn capture(
        &self,
        machine: &SandboxMachine,
        resumed: impl FnOnce(),
    ) -> Result<CheckpointManifest, CheckpointJobError> {
        let CheckpointSource {
            instance_id,
            candidate_id,
            root_digest,
            contract,
            ..
        } = self.source;
        capture_checkpoint(
            machine,
            &CheckpointRequest {
                instance_id,
                candidate_id,
                root_digest,
                contract,
                grace: KICK_GRACE,
                targets: CheckpointTargets {
                    state: &self.state,
                    memory: &self.memory,
                    overlay: self.overlay.as_ref(),
                    volume: self.volume.as_ref(),
                },
            },
            resumed,
        )
        .map_err(|error| {
            eprintln!("soma-vmm: checkpoint: {error}");
            match error {
                CheckpointError::Capture(_) => CheckpointJobError::CaptureRefused,
                CheckpointError::Pause(_) | CheckpointError::Resume { .. } => {
                    CheckpointJobError::SourceUnconfirmed
                }
            }
        })
    }
}

impl Session {
    /// Runs a checkpoint that may take `deadline` while retaining the same live session.
    ///
    /// # Errors
    ///
    /// A capture refusal keeps the session usable. A lost response or an unconfirmed source
    /// state poisons it so a caller cannot mistake it for a known running machine.
    pub fn checkpoint(
        &mut self,
        job: CheckpointJob,
        deadline: Duration,
    ) -> Result<(CheckpointManifest, CheckpointGuest), CheckpointJobError> {
        let ceiling = ceiling::checkpoint(deadline, job.flush_millis);
        if self.poisoned || self.settle().is_err() {
            return Err(CheckpointJobError::SourceUnconfirmed);
        }
        if self
            .requests
            .send(Request::Checkpoint(Box::new(job)))
            .is_err()
        {
            self.poison(SessionError::Gone);
            return Err(CheckpointJobError::SourceUnconfirmed);
        }
        match self.await_response(ceiling) {
            Ok(Response::Checkpointed(Ok(checkpoint))) => Ok(*checkpoint),
            Ok(
                Response::Checkpointed(Err(CheckpointJobError::CaptureRefused))
                | Response::GuestPaused,
            ) => Err(CheckpointJobError::CaptureRefused),
            Ok(Response::Checkpointed(Err(CheckpointJobError::ExtraVolumesAttached))) => {
                Err(CheckpointJobError::ExtraVolumesAttached)
            }
            _ => {
                self.poison(SessionError::Gone);
                Err(CheckpointJobError::SourceUnconfirmed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use soma_kvm::{MachineContract, snapshot::Digest};

    use super::{CheckpointJob, CheckpointJobError, CheckpointSource, KICK_GRACE};
    use crate::sandbox::{
        Session,
        session::{Request, Response},
    };

    fn dummy_job() -> CheckpointJob {
        CheckpointJob {
            source: CheckpointSource {
                instance_id: [1; 16],
                candidate_id: [2; 32],
                root_digest: Digest::from_bytes([3; 32]),
                contract: MachineContract::V1,
                has_overlay: false,
                has_volume: false,
            },
            state: tempfile::tempfile().expect("state"),
            memory: tempfile::tempfile().expect("memory"),
            overlay: None,
            volume: None,
            flush_millis: None,
        }
    }

    #[test]
    fn kick_grace_covers_heavy_in_flight_block_io() {
        assert!(KICK_GRACE >= Duration::from_secs(15));
    }

    #[test]
    fn capture_refused_keeps_the_live_session_usable_and_unpoisoned() {
        let (request_tx, request_rx) = channel::<Request>();
        let (response_tx, response_rx) = channel();
        let worker = std::thread::spawn(move || {
            while let Ok(request) = request_rx.recv() {
                match request {
                    Request::Checkpoint(_) => {
                        response_tx
                            .send(Response::Checkpointed(Err(
                                CheckpointJobError::CaptureRefused,
                            )))
                            .expect("send");
                    }
                    Request::Pause => {
                        response_tx.send(Response::Paused).expect("send");
                    }
                    _ => {}
                }
            }
        });
        let mut session = Session {
            requests: request_tx,
            responses: response_rx,
            thread: None,
            poisoned: false,
            pending: None,
            head_reads: Vec::new(),
        };

        let err = session
            .checkpoint(dummy_job(), Duration::from_secs(5))
            .unwrap_err();
        assert_eq!(err, CheckpointJobError::CaptureRefused);
        assert!(
            session.is_usable(),
            "a refused checkpoint (including recoverable pause timeout) must not poison the live session"
        );
        session
            .pause()
            .expect("the live session continues serving requests after a refused checkpoint");
        drop(session);
        worker.join().expect("worker");
    }

    #[test]
    fn extra_volumes_attached_refuses_checkpoint_without_poisoning_the_session() {
        let (request_tx, request_rx) = channel::<Request>();
        let (response_tx, response_rx) = channel();
        let worker = std::thread::spawn(move || {
            while let Ok(request) = request_rx.recv() {
                match request {
                    Request::Checkpoint(_) => {
                        response_tx
                            .send(Response::Checkpointed(Err(
                                CheckpointJobError::ExtraVolumesAttached,
                            )))
                            .expect("send");
                    }
                    Request::Pause => {
                        response_tx.send(Response::Paused).expect("send");
                    }
                    _ => {}
                }
            }
        });
        let mut session = Session {
            requests: request_tx,
            responses: response_rx,
            thread: None,
            poisoned: false,
            pending: None,
            head_reads: Vec::new(),
        };

        let err = session
            .checkpoint(dummy_job(), Duration::from_secs(5))
            .unwrap_err();
        assert_eq!(err, CheckpointJobError::ExtraVolumesAttached);
        assert!(session.is_usable());
        session.pause().expect("session stays usable");
        drop(session);
        worker.join().expect("worker");
    }

    #[test]
    fn source_unconfirmed_poisons_the_session() {
        let (request_tx, request_rx) = channel::<Request>();
        let (response_tx, response_rx) = channel();
        let worker = std::thread::spawn(move || {
            if let Ok(Request::Checkpoint(_)) = request_rx.recv() {
                response_tx
                    .send(Response::Checkpointed(Err(
                        CheckpointJobError::SourceUnconfirmed,
                    )))
                    .expect("send");
            }
        });
        let mut session = Session {
            requests: request_tx,
            responses: response_rx,
            thread: None,
            poisoned: false,
            pending: None,
            head_reads: Vec::new(),
        };

        let err = session
            .checkpoint(dummy_job(), Duration::from_secs(5))
            .unwrap_err();
        assert_eq!(err, CheckpointJobError::SourceUnconfirmed);
        assert!(
            !session.is_usable(),
            "an unconfirmed source state must still fail closed and poison the session"
        );
        drop(session);
        worker.join().expect("worker");
    }
}
