//! Encoding group 17 (durable volume) and optional group 18 (extra dynamic volume slots).

use super::super::{
    GenerationManifest, MAX_EXTRA_VOLUME_SLOTS, MAX_PERSISTENCE_PATHS, PersistenceBinding,
    is_volume_class,
};
use super::{Encoder, invalid, limit};
use crate::generation::error::CompileError;

impl Encoder {
    pub(super) fn persistence(&mut self, binding: &PersistenceBinding) -> Result<(), CompileError> {
        self.u8(17)?;
        if !binding.enabled && (!binding.paths.is_empty() || binding.size_class_gib != 0) {
            return Err(invalid());
        }
        if binding.enabled && !is_volume_class(binding.size_class_gib) {
            return Err(invalid());
        }
        if binding.paths.len() > MAX_PERSISTENCE_PATHS {
            return Err(limit());
        }
        self.u8(u8::from(binding.enabled))?;
        self.u16(u16::try_from(binding.size_class_gib).map_err(|_| limit())?)?;
        self.u8(u8::try_from(binding.paths.len()).map_err(|_| limit())?)?;
        for path in &binding.paths {
            self.short_string(path.as_bytes())?;
        }
        Ok(())
    }

    /// Encodes optional group 18 when `manifest.extra_volume_slots > 0`.
    ///
    /// Omitted completely when `extra_volume_slots == 0` so all pre-existing policy 1 through 9
    /// manifests retain bit-identical encodings and digests.
    pub(super) fn extra_volume_slots(
        &mut self,
        manifest: &GenerationManifest,
    ) -> Result<(), CompileError> {
        let slots = manifest.extra_volume_slots;
        if slots == 0 {
            return Ok(());
        }
        if manifest.compiler_policy_version < 4
            || !manifest.persistence.enabled
            || slots > MAX_EXTRA_VOLUME_SLOTS
        {
            return Err(invalid());
        }
        self.u8(18)?;
        self.u8(slots)
    }
}
