//! The host's Suspension store, on the KVM host: sealing and destroying (ADR 0034).

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use soma::{ExecutionReceipt, MachineShape, WorkloadEvidence};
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

    pub(super) fn claim_path(&self, id: SuspensionId) -> PathBuf {
        self.root.join("claims").join(id.hex())
    }

    /// Whether a sealed Suspension of this identity is here.
    pub(super) fn holds(&self, id: SuspensionId) -> bool {
        self.root.join(id.hex()).exists()
    }

    /// Takes `id` for this caller alone, or refuses while a resume or a discard holds it.
    pub(super) fn claim(&self, id: SuspensionId) -> Result<Claim, SuspensionFailure> {
        Claim::take(id, self.claim_path(id))
    }

    /// Creates the staging directory for a new Suspension.
    pub(crate) fn stage(&self) -> std::io::Result<(SuspensionId, Plaintext)> {
        let id = SuspensionId::new(random16()?)
            .map_err(|_| std::io::Error::other("zero suspension id"))?;
        let staging = self.root.join("staging").join(id.hex());
        Ok((id, Plaintext::create(&self.gate(), staging)?))
    }

    /// Seals the members staged for `id` from what the suspended Instance's receipt states.
    pub(crate) fn seal(
        &self,
        id: SuspensionId,
        staging: &Plaintext,
        request: &SuspendRequest,
        receipt: &ExecutionReceipt,
    ) -> Result<Suspended, SuspensionFailure> {
        let store_failure = |what: &str| SuspensionFailure::Store(what.to_owned());
        let generation = receipt_generation(receipt).ok_or_else(|| store_failure("generation"))?;
        let shape = receipt.requested_shape();
        let created = now_unix();
        let retention = request.retention_secs.clamp(1, MAX_RETENTION_SECS);
        let header = Header {
            id,
            generation,
            host_profile: host_profile(),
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
            let _ignored = fs::remove_file(&kept_path);
            store_failure(&describe(&error))
        })?;
        Ok(Suspended {
            suspension_id: id.hex(),
            expires_unix: sealed.expires_unix,
            sealed_bytes: sealed.members.iter().map(|member| member.bytes).sum(),
            receipt: receipt.clone(),
        })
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
        let destroyed = if self.holds(id) {
            self.destroy_claimed(self.claim(id)?)
        } else {
            self.remove(id)
        };
        destroyed.map_err(SuspensionFailure::Store)
    }

    /// Destroys the Suspension this caller holds, and the claim on it last.
    pub(crate) fn destroy_claimed(&self, claim: Claim) -> Result<(), String> {
        self.remove(claim.id)?;
        // Its identity is never used again, so nobody needs this name to agree on a holder.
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

/// The processor this host restores on: a Suspension's vCPU state is only valid on the same one.
pub(super) fn host_profile() -> HostProfileDigest {
    let mut hash = Sha256::new();
    hash.update(b"soma.suspension.host-profile.v1\0");
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    // The first processor's identity and features; every processor of one host agrees on them.
    for line in cpuinfo.lines().take_while(|line| !line.is_empty()) {
        let key = line.split(':').next().unwrap_or("").trim();
        if matches!(
            key,
            "vendor_id" | "cpu family" | "model" | "model name" | "flags"
        ) {
            hash.update(line.as_bytes());
            hash.update(b"\n");
        }
    }
    let digest: [u8; 32] = hash.finalize().into();
    // A SHA-256 digest is never all zero, so the identity is always valid.
    HostProfileDigest::new(digest).unwrap_or_else(|_| unreachable!("sha256 digest is nonzero"))
}

fn random16() -> std::io::Result<[u8; 16]> {
    let mut bytes = [0_u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn now_unix() -> u64 {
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
