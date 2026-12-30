//! A live sandbox as a launch leaves it, for tests that have no machine.

use soma::{
    DnsPolicy, EffectiveNetwork, EgressPolicy, GenerationId, InstanceId, NetworkAttachment,
    Observation, PortActivationClass,
};

use super::Live;
use crate::backend::kvm::{held::Held, network::Egress};

impl Live {
    pub(in crate::backend::kvm) fn for_test(instance: &InstanceId, held: Held) -> Self {
        Self {
            instance: instance.clone(),
            held,
            workspace_offline: None,
            extra_volume_slots: 0,
            extra_volumes: [None; 4],
            paused: false,
            generation: GenerationId::new(format!("sha256:{}", "1".repeat(64))).expect("digest"),
            checkpoint_source: soma_vmm::sandbox::CheckpointSource {
                instance_id: [2; 16],
                candidate_id: [1; 32],
                root_digest: soma_kvm::snapshot::Digest::from_bytes([0; 32]),
                contract: soma_kvm::MachineContract::V7,
                has_overlay: false,
                has_volume: false,
            },
            egress: Egress::Declined,
            network: EffectiveNetwork::new(
                Observation::Observed(NetworkAttachment::Detached),
                Observation::Observed(EgressPolicy::Denied),
                Observation::Observed(DnsPolicy::Denied),
                Observation::Observed(Vec::new()),
                Observation::Observed(Vec::new()),
                Observation::Observed(PortActivationClass::NotApplicable),
            )
            .expect("network"),
            vcpus: 1,
            cpu_limit: 1,
            cpu_tier: soma::CpuTier::Shared,
            memory_mib: 512,
            given_mib: 512,
            windowed: false,
        }
    }
}
