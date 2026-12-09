//! The exact key a prepared machine is prepared for, and the recipe that builds one.
//!
//! Two requests share a pool only when every component matches byte for byte. Nothing is
//! rounded or widened, because a sterile machine prepared under one contract cannot serve a
//! request made under another: the guest has already been told how much memory it has and how
//! large its writable head will be, and those facts are baked into the captured state.

use sha2::{Digest as _, Sha256};
use soma_hostd::PoolKeyDigest;
use soma_kvm::DeviceSet;
use soma_kvm::MachineContract;

use soma_kvm::x86_64::{Hypervisor, SnapshotObjects};
use soma_vmm::sandbox::SterileSpec;

use crate::backend::kvm::prepared::PreparedGeneration;

/// Everything that must match before a prepared machine may serve a request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::backend::kvm) struct MachineKey {
    /// The Candidate the snapshot was captured from.
    pub(super) candidate: [u8; 32],
    /// The certified snapshot object identities the machine is restored from.
    pub(super) snapshot: [[u8; 32]; 3],
    /// Guest RAM in bytes.
    pub(super) memory_bytes: u64,
    /// The capacity of the private head this machine will be given.
    pub(super) overlay_capacity_bytes: u64,
    /// The vCPU count the Generation declares.
    ///
    /// A machine prepared under one count cannot serve a request made under another: the guest
    /// has already been told how many processors it has.
    pub(super) vcpus: u16,
    /// The machine contract the Generation was built under.
    ///
    /// Two contracts admit different shapes and boot with different arguments, so they are two
    /// pools even at the same size; without this a version 1 machine could serve a version 2
    /// request.
    pub(super) contract: MachineContract,
    /// The optional devices this machine was built with.
    ///
    /// A pool is keyed on this for the same reason it is keyed on the shape: a machine built
    /// with no overlay device has no slot to attach a private head to, so serving a request
    /// that wants writable storage from that pool would hand back a machine that cannot take
    /// the head it is about to be assigned.
    pub(super) devices: DeviceSet,
    /// The size of the resizable region, zero for a machine with no memory device.
    ///
    /// Two machines that differ only in this are different machines: the guest has been told
    /// where the region is and how large.
    pub(super) hotplug_bytes: u64,
}

impl MachineKey {
    /// The digest of the canonical encoding, which names the pool in slot bookkeeping.
    pub(super) fn digest(&self) -> PoolKeyDigest {
        let mut hasher = Sha256::new();
        hasher.update(b"SOMAKVMPOOL");
        hasher.update(self.candidate);
        hasher.update(self.memory_bytes.to_be_bytes());
        hasher.update(self.overlay_capacity_bytes.to_be_bytes());
        hasher.update(self.vcpus.to_be_bytes());
        hasher.update(self.contract.version().to_be_bytes());
        hasher.update([
            u8::from(self.devices.overlay()),
            u8::from(self.devices.net()),
        ]);
        // A machine without the device hashes exactly as it always has.
        if self.devices.mem() {
            hasher.update([1]);
            hasher.update(self.hotplug_bytes.to_be_bytes());
        }
        for digest in self.snapshot {
            hasher.update(digest);
        }
        PoolKeyDigest::from_bytes(hasher.finalize().into())
    }
}

/// The key plus everything needed to open the artifacts one more sterile machine requires.
///
/// The recipe reopens the immutable root for each worker rather than sharing one descriptor,
/// because each machine owns and closes the descriptors it was built from.
pub(in crate::backend::kvm) struct Recipe {
    key: MachineKey,
    prepared: PreparedGeneration,
    root: soma_generation::ArtifactDescriptor,
    memory: soma_generation::ArtifactDescriptor,
    overlay: soma_generation::ArtifactDescriptor,
    state: soma_generation::ArtifactDescriptor,
}

/// Everything [`Recipe::new`] needs to describe one pool and open its artifacts.
pub(in crate::backend::kvm) struct RecipeInputs<'a> {
    /// The admitted Generation whose retained handles supply every restore artifact.
    pub(in crate::backend::kvm) prepared: &'a PreparedGeneration,
    /// The immutable root every Instance of this Generation shares.
    pub(in crate::backend::kvm) root: soma_generation::ArtifactDescriptor,
    pub(in crate::backend::kvm) memory: soma_generation::ArtifactDescriptor,
    pub(in crate::backend::kvm) overlay: soma_generation::ArtifactDescriptor,
    pub(in crate::backend::kvm) state: soma_generation::ArtifactDescriptor,
    /// Guest RAM in bytes.
    pub(in crate::backend::kvm) memory_bytes: u64,
    /// The vCPU count.
    pub(in crate::backend::kvm) vcpus: u16,
    /// The machine contract the Generation was built under.
    pub(in crate::backend::kvm) contract: MachineContract,
    /// The Candidate the snapshot was captured from.
    pub(in crate::backend::kvm) candidate: [u8; 32],
    /// The optional devices machines in this pool are built with.
    pub(in crate::backend::kvm) devices: DeviceSet,
    /// The declared region size, zero for a machine with no memory device.
    pub(in crate::backend::kvm) hotplug_bytes: u64,
}

impl Recipe {
    /// Describes the pool a request for this snapshot, shape, and head size belongs to.
    ///
    /// Returns `None` when the snapshot carries no sterile overlay template, because the head
    /// capacity is read from that template and a machine cannot be prepared without it.
    pub(in crate::backend::kvm) fn new(inputs: &RecipeInputs) -> Self {
        let RecipeInputs {
            prepared,
            root,
            memory,
            overlay,
            state,
            memory_bytes,
            vcpus,
            contract,
            candidate,
            devices,
            hotplug_bytes,
        } = *inputs;
        // A Generation that declared no writable storage published no overlay template, so
        // there is no capacity to read and none is needed: the machine has no overlay device
        // to attach a head to. Only a machine that wants one and cannot find it has no pool.
        let overlay_capacity_bytes = if devices.overlay() { overlay.size } else { 0 };
        Self {
            key: MachineKey {
                candidate,
                snapshot: [
                    *memory.digest.as_bytes(),
                    *overlay.digest.as_bytes(),
                    *state.digest.as_bytes(),
                ],
                memory_bytes,
                overlay_capacity_bytes,
                vcpus,
                contract,
                devices,
                hotplug_bytes,
            },
            prepared: prepared.clone(),
            root,
            memory,
            overlay,
            state,
        }
    }

    /// The key this recipe prepares for.
    pub(in crate::backend::kvm) const fn key(&self) -> &MachineKey {
        &self.key
    }

    /// Opens the artifacts for one more sterile machine.
    ///
    /// Returns `None` when the immutable root cannot be opened, which is an operator fault on
    /// the prepared store rather than a fault in any request.
    pub(in crate::backend::kvm) fn spec(&self) -> Option<SterileSpec> {
        let root = self.prepared.open_artifact(&self.root).ok()?;
        let state = self.prepared.open_artifact(&self.state).ok()?;
        let memory = self.prepared.open_artifact(&self.memory).ok()?;
        let overlay = self
            .key
            .devices
            .overlay()
            .then(|| self.prepared.open_artifact(&self.overlay))
            .transpose()
            .ok()?;
        let objects = SnapshotObjects::adopt(state, memory, overlay);
        Some(SterileSpec {
            objects,
            hypervisor: Hypervisor::Device,
            root,
            overlay_capacity_bytes: self
                .key
                .devices
                .overlay()
                .then_some(self.key.overlay_capacity_bytes),
            memory_bytes: self.key.memory_bytes,
            vcpus: self.key.vcpus,
            contract: self.key.contract,
            devices: self.key.devices,
            volume_capacity_bytes: self.key.devices.volume().then(|| {
                u64::from(self.prepared.manifest.persistence.size_class_gib) * 1024 * 1024 * 1024
            }),
            hotplug: super::super::hotplug::region_for(
                self.key.devices,
                self.key.memory_bytes,
                self.key.devices.mem().then_some(self.key.hotplug_bytes),
            )
            .ok()?,
            huge_pages: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use soma_kvm::DeviceSet;
    use soma_kvm::MachineContract;

    use super::MachineKey;

    fn key() -> MachineKey {
        MachineKey {
            candidate: [7; 32],
            snapshot: [[1; 32], [2; 32], [3; 32]],
            memory_bytes: 1 << 30,
            overlay_capacity_bytes: 256 << 20,
            vcpus: 1,
            contract: MachineContract::V1,
            devices: DeviceSet::new(true, true),
            hotplug_bytes: 0,
        }
    }

    /// A prepared machine may only serve a request that matches it in every dimension, so every
    /// dimension has to change the digest that names its pool.
    #[test]
    fn every_key_component_changes_the_digest() {
        type Mutation = (&'static str, fn(&mut MachineKey));
        let mutations: [Mutation; 6] = [
            ("candidate", |key| key.candidate = [8; 32]),
            ("snapshot", |key| key.snapshot[0] = [9; 32]),
            ("memory", |key| key.memory_bytes += 4096),
            ("overlay capacity", |key| key.overlay_capacity_bytes += 4096),
            ("vcpus", |key| key.vcpus += 1),
            ("contract", |key| key.contract = MachineContract::V2),
        ];
        let mut seen = vec![key().digest()];
        assert_eq!(key().digest(), seen[0], "the digest is not stable");
        for (component, mutate) in mutations {
            let mut mutated = key();
            mutate(&mut mutated);
            let digest = mutated.digest();
            assert!(
                !seen.contains(&digest),
                "{component} did not change the machine key digest"
            );
            seen.push(digest);
        }
    }

    /// A warm pool of region-less machines must never serve a Generation that declares a region,
    /// nor one of another size; a machine without the device still hashes as it always has.
    #[test]
    fn the_memory_device_and_its_size_name_their_own_pool() {
        let plain = key().digest();
        let with = |bytes: u64| {
            let mut key = key();
            key.devices = DeviceSet::FULL_WITH_MEM;
            key.hotplug_bytes = bytes;
            key.digest()
        };
        assert_ne!(with(1 << 30), plain, "the device alone");
        assert_ne!(with(1 << 30), with(2 << 30), "the size");
        assert_eq!(with(1 << 30), with(1 << 30));
        let mut stray = key();
        stray.hotplug_bytes = 1 << 30;
        assert_eq!(
            stray.digest(),
            plain,
            "a size without the device is not hashed"
        );
    }
}
