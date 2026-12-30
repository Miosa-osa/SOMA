//! Sealing the members of a machine that has ended into the store (ADR 0034).

use std::{
    fs, thread,
    time::{Duration, Instant},
};

use soma::{ExecutionReceipt, WorkloadEvidence};
use soma_hostd::{
    GenerationId, HostProfileDigest, SuspensionId,
    suspension::{Header, MAX_RETENTION_SECS, MemberRecord, Shape},
};

use super::{
    SuspendRequest, Suspended, SuspensionFailure,
    custody::{Plaintext, sync_directory, write_durably},
    lost::noted,
    size::at_the_end,
    store::{Kept, Suspensions, answer, create_private, describe, hex_bytes, now_unix},
};

/// How long after its first failure a seal is still begun again.
const SEAL_AGAIN: Duration = Duration::from_secs(5);

impl Suspensions {
    /// Seals the members staged for `id` from what the suspended Instance's receipt states, on the
    /// processor [`Self::ready`] read.
    ///
    /// The machine has ended, so the staged members are all that is left of it: a seal that fails
    /// is tried again until [`SEAL_AGAIN`] has passed since the first failure. One that got as far
    /// as the Suspension's name is not repeated, and only its names are synced again.
    pub(crate) fn seal(
        &self,
        id: SuspensionId,
        staging: &Plaintext,
        request: &SuspendRequest,
        machine: (&ExecutionReceipt, HostProfileDigest),
    ) -> Result<Suspended, SuspensionFailure> {
        self.seal_waiting(id, staging, request, machine, thread::sleep)
    }

    /// [`Self::seal`] with what it does between a failed attempt and the next.
    pub(crate) fn seal_waiting(
        &self,
        id: SuspensionId,
        staging: &Plaintext,
        request: &SuspendRequest,
        (receipt, host_profile): (&ExecutionReceipt, HostProfileDigest),
        mut wait: impl FnMut(Duration),
    ) -> Result<Suspended, SuspensionFailure> {
        let mut attempt = self.seal_once(id, staging, request, (receipt, host_profile));
        let (failed, mut pause) = (Instant::now(), Duration::from_millis(100));
        // Never unlearned: one that is here and then gone was discarded, not left unsealed.
        let mut named = false;
        while let Err(error) = &attempt {
            named |= matches!(self.holds(id), Ok(true));
            // The last pause is cut to what is left, so a last attempt begins as the time is up.
            let left = SEAL_AGAIN.saturating_sub(failed.elapsed());
            if left.is_zero() {
                break;
            }
            eprintln!(
                "soma: the seal of suspension {} is tried again: {error:?}",
                id.hex()
            );
            wait(pause.min(left));
            pause *= 2;
            attempt = if named {
                self.sealed(id, request, receipt, now_unix())
                    .map_err(|error| SuspensionFailure::Unsealed(format!("{error:?}")))
            } else {
                self.seal_once(id, staging, request, (receipt, host_profile))
            };
        }
        attempt
    }

    fn seal_once(
        &self,
        id: SuspensionId,
        staging: &Plaintext,
        request: &SuspendRequest,
        (receipt, host_profile): (&ExecutionReceipt, HostProfileDigest),
    ) -> Result<Suspended, SuspensionFailure> {
        let store_failure = |what: &str| SuspensionFailure::Unsealed(what.to_owned());
        let generation = receipt_generation(receipt).ok_or_else(|| store_failure("generation"))?;
        let shape = at_the_end(staging.path(), receipt.requested_shape());
        let created = now_unix();
        let retention = request.retention_secs.clamp(1, MAX_RETENTION_SECS);
        let header = Header {
            id,
            generation,
            host_profile,
            tenant: request.tenant.clone(),
            shape: Shape {
                vcpus: shape.vcpu_count(),
                memory_mib: u32::try_from(shape.memory_mib())
                    .map_err(|_| store_failure("shape"))?,
                storage_mib: u32::try_from(shape.storage_mib())
                    .map_err(|_| store_failure("shape"))?,
            },
            created_unix: created,
            expires_unix: created + retention,
            members: [MemberRecord {
                bytes: 0,
                sha256: [0; 32],
            }; 3],
        };
        let kept = Kept {
            image: request
                .image
                .as_ref()
                .map(|image| image.as_str().to_owned()),
            shape,
            writes_lost: noted(staging.path())
                .map_err(|error| store_failure(&error.to_string()))?,
        };
        let kept_path = self.kept_path(id);
        create_private(kept_path.parent().unwrap_or(&self.root))
            .map_err(|error| store_failure(&error.to_string()))?;
        // Durable before the seal is, so a Suspension that survives a crash has its sidecar.
        serde_json::to_vec(&kept)
            .map_err(std::io::Error::from)
            .and_then(|kept| write_durably(&kept_path, &kept))
            .and_then(|()| sync_directory(&self.root))
            .map_err(|error| store_failure(&error.to_string()))?;
        let sealed = self.store().seal(staging.path(), header).map_err(|error| {
            // One whose sealing got as far as its name is still resumed with its sidecar.
            if matches!(self.holds(id), Ok(false)) {
                let _ignored = fs::remove_file(&kept_path);
            }
            store_failure(&describe(&error))
        })?;
        Ok(answer(&sealed, receipt, kept.writes_lost))
    }
}

fn receipt_generation(receipt: &ExecutionReceipt) -> Option<GenerationId> {
    let WorkloadEvidence::Resolved { identity } = receipt.workload() else {
        return None;
    };
    let hex = identity.generation_id()?.as_str().strip_prefix("sha256:")?;
    GenerationId::new(hex_bytes(hex)?).ok()
}
