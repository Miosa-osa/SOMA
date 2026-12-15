//! Machine shape and compiler-profile selection for locally compiled Generations.

use super::{PreparedPublishError, PreparedPublishErrorKind};
use crate::generation::request::{CompilerProfile, ProfileLimits};

const MIB: u64 = 1024 * 1024;
const FIXED_POLICIES: &[u16] = &[1, 2, 5, 6, 7, 8, 9];
const LIVE_RESIZE_POLICIES: &[u16] = &[3, 4];

/// Machine shape and compiler policy requested for a locally compiled Generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreparedCompileShape {
    pub vcpus: u16,
    pub memory_mib: u64,
    pub ceiling_mib: Option<u64>,
    pub disk_mib: u64,
    pub compiler_policy: Option<u16>,
    pub ttl_seconds: u64,
}

impl Default for PreparedCompileShape {
    fn default() -> Self {
        Self {
            vcpus: 1,
            memory_mib: 1024,
            ceiling_mib: None,
            disk_mib: 1024,
            compiler_policy: None,
            ttl_seconds: 3600,
        }
    }
}

/// Selects the compiler profile satisfying `shape`, honoring an explicit `compiler_policy` when
/// provided or picking the lowest compatible profile otherwise.
///
/// # Errors
///
/// Returns [`PreparedPublishErrorKind::InvalidSource`] when no compiler profile supports `shape`.
pub fn select_compiler_profile(
    shape: &PreparedCompileShape,
) -> Result<CompilerProfile, PreparedPublishError> {
    let storage = shape
        .disk_mib
        .checked_mul(MIB)
        .ok_or_else(|| source_err("disk_mib exceeds supported size"))?;
    let mut profile = if let Some(version) = shape.compiler_policy {
        let candidate = CompilerProfile::from_policy_version(version)
            .ok_or_else(|| source_err("compiler_policy is not supported by this build"))?;
        if !profile_supports(&candidate, shape, storage) {
            return Err(source_err(
                "requested compiler_policy does not support the requested machine shape",
            ));
        }
        candidate
    } else {
        let policies = if shape.ceiling_mib.is_some() {
            LIVE_RESIZE_POLICIES
        } else {
            FIXED_POLICIES
        };
        policies
            .iter()
            .filter_map(|&version| CompilerProfile::from_policy_version(version))
            .find(|candidate| profile_supports(candidate, shape, storage))
            .ok_or_else(|| source_err("no compiler profile supports the requested machine shape"))?
    };

    if let Some(ceiling) = shape.ceiling_mib {
        let region_mib = ceiling
            .checked_sub(shape.memory_mib)
            .filter(|region| *region > 0)
            .ok_or_else(|| source_err("ceiling_mib must exceed memory_mib"))?;
        let region_bytes = region_mib
            .checked_mul(MIB)
            .ok_or_else(|| source_err("ceiling_mib exceeds supported size"))?;
        profile = profile.with_hotplug_bytes(region_bytes);
    }
    if storage > 0 {
        profile.overlay_capacities = vec![storage];
    }
    profile
        .validate()
        .map_err(|_| source_err("selected compiler profile failed validation for this shape"))?;
    Ok(profile)
}

fn profile_supports(profile: &CompilerProfile, shape: &PreparedCompileShape, storage: u64) -> bool {
    let Some(limits) = ProfileLimits::for_version(profile.policy_version) else {
        return false;
    };
    let live_resize = shape.ceiling_mib.is_some() == profile.machine_contract.has_memory_device();
    live_resize
        && (1..=limits.max_vcpus).contains(&shape.vcpus)
        && (128..=limits.max_memory_mib).contains(&shape.memory_mib)
        && (storage == 0 || profile.overlay_capacities.contains(&storage))
}

fn source_err(detail: &str) -> PreparedPublishError {
    PreparedPublishError::new(PreparedPublishErrorKind::InvalidSource, detail)
}
