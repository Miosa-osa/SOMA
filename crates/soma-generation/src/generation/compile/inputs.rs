use std::{fs::File, io::Read as _, path::Path};

use soma::WorkloadIdentity;

use crate::generation::{
    artifacts::Sha256Digest,
    error::{CompileError, CompileErrorKind, CompilePhase},
    initramfs::{InitramfsContents, build_initramfs, verify_initramfs},
    kernel::{VerifiedKernel, verify_kernel},
    kernel_config::{MAX_CONFIG_BYTES, VerifiedKernelConfig, verify_kernel_config_for},
    request::{CompileGeneration, CompilerProfile},
    template::{NetworkPolicyClass, TemplateRevision},
};
use crate::{ImportPhase, normalize::TREE_MEDIA_TYPE, oci::Descriptor, store::Store};

/// The largest tree manifest this decoder reads.
const MAX_TREE_MANIFEST_BYTES: u64 = 512 * 1024 * 1024;

/// The bounded, verified machine inputs read before any formatter runs.
pub(super) struct MachineArtifacts {
    pub(super) kernel_bytes: Vec<u8>,
    pub(super) kernel: VerifiedKernel,
    pub(super) config: VerifiedKernelConfig,
    pub(super) initramfs: Vec<u8>,
    pub(super) contents: InitramfsContents,
    pub(super) guest_agent: Vec<u8>,
}

impl MachineArtifacts {
    pub(super) fn build(
        request: CompileGeneration<'_>,
        profile: &CompilerProfile,
    ) -> Result<Self, CompileError> {
        let inputs = request.host.inputs;
        let kernel_bytes = read_bounded(
            inputs.kernel,
            profile.max_kernel_bytes,
            CompilePhase::VerifyKernel,
        )?;
        let kernel = verify_kernel(&kernel_bytes)?;
        let config_limit = u64::try_from(MAX_CONFIG_BYTES).unwrap_or(u64::MAX);
        let config = verify_kernel_config_for(
            profile.policy_version,
            request.template.shape().vcpu_count(),
            &read_bounded(
                inputs.kernel_config,
                config_limit,
                CompilePhase::VerifyKernel,
            )?,
        )?;
        let early_init = read_bounded(
            inputs.early_init,
            profile.max_executable_bytes,
            CompilePhase::BuildInitramfs,
        )?;
        let guest_agent = read_bounded(
            inputs.guest_agent,
            profile.max_executable_bytes,
            CompilePhase::BuildInitramfs,
        )?;
        let capture_warm = request.template.startup().capture_warm();
        let initramfs = build_initramfs(
            &early_init,
            &guest_agent,
            capture_warm,
            profile.max_initramfs_bytes,
        )?;
        let contents = verify_initramfs(&initramfs)?;
        if contents.guest_agent_digest != Sha256Digest::of(&guest_agent)
            || contents.capture_warm.as_ref() != capture_warm
        {
            return Err(CompileError::new(
                CompilePhase::VerifyInitramfs,
                CompileErrorKind::Integrity,
            ));
        }
        Ok(Self {
            kernel_bytes,
            kernel,
            config,
            initramfs,
            contents,
            guest_agent,
        })
    }
}

pub(super) fn read_tree(
    store: &Store,
    digest: &Sha256Digest,
    size: u64,
) -> Result<Vec<u8>, CompileError> {
    let descriptor = Descriptor {
        media_type: TREE_MEDIA_TYPE.to_owned(),
        digest: digest.to_oci(),
        size,
        platform: None,
    };
    let mut file = store
        .open_verified_blob(&descriptor, MAX_TREE_MANIFEST_BYTES, ImportPhase::Publish)
        .map_err(|error| CompileError::from_import(CompilePhase::ResolveInputs, error))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| CompileError::new(CompilePhase::ResolveInputs, CompileErrorKind::Io))?;
    Ok(bytes)
}

pub(super) fn read_bounded(
    path: &Path,
    maximum: u64,
    phase: CompilePhase,
) -> Result<Vec<u8>, CompileError> {
    let file = File::open(path).map_err(|_| CompileError::new(phase, CompileErrorKind::Io))?;
    let mut bytes = Vec::new();
    file.take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| CompileError::new(phase, CompileErrorKind::Io))?;
    let length = u64::try_from(bytes.len())
        .map_err(|_| CompileError::new(phase, CompileErrorKind::LimitExceeded))?;
    if length > maximum {
        return Err(CompileError::new(phase, CompileErrorKind::LimitExceeded));
    }
    Ok(bytes)
}

/// Refuses a Template revision that is not of this workload and profile, or that no launch of could
/// succeed.
pub(super) fn require_template_matches(
    template: &TemplateRevision,
    workload: &WorkloadIdentity,
    profile: &CompilerProfile,
) -> Result<(), CompileError> {
    if template.image().manifest_digest() != workload.manifest_digest()
        || template.image().platform() != workload.platform()
    {
        return Err(CompileError::new(
            CompilePhase::ResolveInputs,
            CompileErrorKind::Integrity,
        ));
    }
    let storage = template.writable_storage_bytes();
    // The guest agent writes a network's resolver and hosts files, and without writable storage
    // its root is read-only: every launch of the pair would fail.
    let networked =
        NetworkPolicyClass::of(template.network_policy()) != NetworkPolicyClass::Isolated;
    if template.profile_version() != profile.policy_version
        || (storage != 0 && !profile.overlay_capacities.contains(&storage))
        || (storage == 0 && networked)
    {
        return Err(CompileError::new(
            CompilePhase::ResolveInputs,
            CompileErrorKind::Unsupported,
        ));
    }
    Ok(())
}
