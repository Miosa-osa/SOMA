//! The host's Suspension store, on the KVM host: sealing and destroying (ADR 0034).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use soma::{BackendFailureKind, ExecutionReceipt, MachineShape, ManagedFailure, WorkloadEvidence};
use soma_hostd::suspension::store::{Store, StoreError};
use soma_hostd::suspension::{Header, MAX_RETENTION_SECS, MemberRecord, Shape};
use soma_hostd::{GenerationId, HostProfileDigest, SuspensionId};

use super::{
    SuspendRequest, Suspended, SuspensionFailure,
    custody::{Claim, Plaintext, sync_directory, write_durably},
};

/// What the runtime keeps beside a sealed Suspension, which the header does not carry.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Kept {
    pub(super) image: Option<String>,
    pub(super) shape: MachineShape,
}

/// The suspension store of one state root.
pub(crate) struct Suspensions {
    pub(super) root: PathBuf,
}

impl Suspensions {
    pub(crate) fn at(state_root: &Path) -> Self {
        Self {
            root: state_root.join(crate::file_store::SUSPENSION_DIRECTORY),
        }
    }

    pub(super) fn store(&self) -> Store {
        Store::new(&self.root, self.root.join("master.key"))
    }

    pub(super) fn kept_path(&self, id: SuspensionId) -> PathBuf {
        self.root.join("kept").join(format!("{}.json", id.hex()))
    }

    /// The lock under which plaintext directories are created and swept.
    pub(super) fn gate(&self) -> PathBuf {
        self.root.join("plaintext.lock")
    }

    pub(crate) fn claim_path(&self, id: SuspensionId) -> PathBuf {
        self.root.join("claims").join(id.hex())
    }

    pub(super) fn staging_path(&self, id: SuspensionId) -> PathBuf {
        self.root.join("staging").join(id.hex())
    }

    /// Whether a sealed Suspension of this identity is here.
    ///
    /// A path that cannot be looked up is an error and never an absence: what is not held here is
    /// removed, with its key.
    pub(super) fn holds(&self, id: SuspensionId) -> std::io::Result<bool> {
        self.root.join(id.hex()).try_exists()
    }

    /// Takes `id` for this caller alone, or refuses while a resume or a discard holds it.
    pub(super) fn claim(&self, id: SuspensionId) -> Result<Claim, SuspensionFailure> {
        Claim::take(id, self.claim_path(id))
    }

    /// Whether `id` was used already and something of it is still here: a sealed Suspension, or
    /// the claim of one that was resumed or destroyed.
    pub(crate) fn uses(&self, id: SuspensionId) -> std::io::Result<bool> {
        Ok(self.holds(id)? || self.claim_path(id).try_exists()?)
    }

    /// Creates the staging directory of the Suspension `id`, which holds the identity for this
    /// caller. Answers `WouldBlock` while another caller is suspending under it.
    pub(crate) fn stage(&self, id: SuspensionId) -> std::io::Result<Plaintext> {
        Plaintext::create(&self.gate(), self.staging_path(id))
    }

    /// Answers a suspension whose caller lost the first answer, from the header it was sealed
    /// under.
    pub(crate) fn sealed(
        &self,
        id: SuspensionId,
        request: &SuspendRequest,
        receipt: &ExecutionReceipt,
        now_unix: u64,
    ) -> Result<Suspended, SuspensionFailure> {
        let store = self.store();
        let header = store.header(id).map_err(|error| {
            SuspensionFailure::Store(match error {
                // Its seal failed or was cut short, or it was resumed, destroyed or swept since.
                StoreError::Missing => "the suspension is no longer held here".to_owned(),
                other => describe(&other),
            })
        })?;
        if header.tenant != request.tenant {
            return Err(SuspensionFailure::Unknown);
        }
        // The sweep has not come by yet, but nothing can be resumed from it any more.
        if header.expired_at(now_unix) {
            return Err(SuspensionFailure::Expired);
        }
        // The first attempt may have failed at exactly this, with every member sealed.
        store
            .sync_names(id)
            .map_err(|error| SuspensionFailure::Store(describe(&error)))?;
        Ok(answer(&header, receipt))
    }

    /// Seals the members staged for `id` from what the suspended Instance's receipt states, on the
    /// processor [`Self::ready`] read.
    pub(crate) fn seal(
        &self,
        id: SuspensionId,
        staging: &Plaintext,
        request: &SuspendRequest,
        (receipt, host_profile): (&ExecutionReceipt, HostProfileDigest),
    ) -> Result<Suspended, SuspensionFailure> {
        let store_failure = |what: &str| SuspensionFailure::Unsealed(what.to_owned());
        let generation = receipt_generation(receipt).ok_or_else(|| store_failure("generation"))?;
        let shape = receipt.requested_shape();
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
            shape: shape.clone(),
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
        Ok(answer(&sealed, receipt))
    }

    /// Reads the header a Suspension was sealed under, which names its tenant.
    pub(crate) fn header(&self, id: &str) -> Result<(SuspensionId, Header), SuspensionFailure> {
        let id = parse_id(id).ok_or(SuspensionFailure::Unknown)?;
        let header = self.store().header(id).map_err(|error| match error {
            StoreError::Missing => SuspensionFailure::Unknown,
            other => SuspensionFailure::Store(describe(&other)),
        })?;
        Ok((id, header))
    }

    /// Destroys a Suspension its owner discards, unless a resume holds it.
    pub(crate) fn destroy(&self, suspension_id: &str) -> Result<(), SuspensionFailure> {
        let id = parse_id(suspension_id).ok_or(SuspensionFailure::Unknown)?;
        let looked_up = |there: std::io::Result<bool>| {
            there.map_err(|error| SuspensionFailure::Store(error.to_string()))
        };
        // Looked for first: it goes only once the Suspension it is sealed into has its name.
        let staged = looked_up(self.staging_path(id).try_exists())?;
        let destroyed = if looked_up(self.holds(id))? {
            self.destroy_claimed(self.claim(id)?)
        } else if staged {
            // Its key is already recorded, and is all that would open what is being sealed.
            return Err(SuspensionFailure::Managed(ManagedFailure::Backend(
                BackendFailureKind::ResourceConflict,
            )));
        } else {
            self.remove(id)
        };
        destroyed.map_err(SuspensionFailure::Store)
    }

    /// Destroys the Suspension this caller holds, and the claim on it last.
    pub(crate) fn destroy_claimed(&self, claim: Claim) -> Result<(), String> {
        self.remove(claim.id)?;
        // A caller that opened this name before it went sees that once it gets the lock.
        let _ignored = fs::remove_file(&claim.path);
        drop(claim);
        Ok(())
    }

    /// Removes the members, the key and then the sidecar, by which a sweep finds an unfinished
    /// removal.
    pub(super) fn remove(&self, id: SuspensionId) -> Result<(), String> {
        self.store().destroy(id).map_err(|error| describe(&error))?;
        let _ignored = fs::remove_file(self.kept_path(id));
        Ok(())
    }
}

/// The identity of the Suspension one operation makes of one Instance.
///
/// Derived rather than drawn, so the same suspension sent again names the Suspension the first
/// attempt sealed. It is no secret: whoever names one is checked against the tenant it was
/// sealed for.
pub(crate) fn suspension_id(request: &SuspendRequest) -> SuspensionId {
    let mut hash = Sha256::new();
    hash.update(b"soma.suspension.identity.v1\0");
    // Both are of one fixed length, so no two pairs hash alike.
    hash.update(request.instance_id.as_str().as_bytes());
    hash.update(request.operation_id.as_str().as_bytes());
    let digest: [u8; 32] = hash.finalize().into();
    let mut id = [0; 16];
    id.copy_from_slice(&digest[..16]);
    // Zero is no identity, so the one digest in 2^128 that begins with it takes another.
    SuspensionId::new(id)
        .or_else(|_| SuspensionId::new([1; 16]))
        .unwrap_or_else(|_| unreachable!("a nonzero identity is valid"))
}

fn answer(header: &Header, receipt: &ExecutionReceipt) -> Suspended {
    Suspended {
        suspension_id: header.id.hex(),
        expires_unix: header.expires_unix,
        sealed_bytes: header.members.iter().map(|member| member.bytes).sum(),
        receipt: receipt.clone(),
    }
}

fn receipt_generation(receipt: &ExecutionReceipt) -> Option<GenerationId> {
    let WorkloadEvidence::Resolved { identity } = receipt.workload() else {
        return None;
    };
    let hex = identity.generation_id()?.as_str().strip_prefix("sha256:")?;
    GenerationId::new(hex_bytes(hex)?).ok()
}

pub(super) fn parse_id(text: &str) -> Option<SuspensionId> {
    SuspensionId::new(hex_bytes(text)?).ok()
}

fn hex_bytes<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let mut bytes = [0_u8; N];
    for (index, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(bytes)
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

pub(super) fn create_private(directory: &Path) -> std::io::Result<()> {
    fs::create_dir_all(directory)?;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
}

pub(super) fn describe(error: &StoreError) -> String {
    match error {
        StoreError::Io(error) => format!("io: {error}"),
        StoreError::Key(error) => format!("key: {error:?}"),
        StoreError::Seal(error) => format!("seal: {error:?}"),
        StoreError::Header(error) => format!("header: {error}"),
        StoreError::Expired => "expired".to_owned(),
        StoreError::Missing => "missing".to_owned(),
    }
}
