//! The volume a fork's child receives, and whose it is.
//!
//! A host copies the durable volume of a checkpoint for the child. No attach is sent for that
//! copy, so the fork itself records its owner, as an attach does for a volume it creates.

use soma::InstanceId;
use soma_hostd::VolumeId;

use crate::{
    facade::SandboxFacade,
    owners::Resource,
    report::VolumeReady,
    tenant::TenantId,
    volumes::{READ_LIMIT, VOLUME_DEVICE},
};

use super::super::scope;

/// The owner record of the volume one fork may make.
pub(super) struct Clone {
    /// The volume this request recorded its tenant for.
    recorded: Option<String>,
}

impl Clone {
    /// Records `tenant` as the owner of the volume a fork into `child` makes, before it is made,
    /// so that a fork which ends without an answer leaves no copy its tenant cannot destroy.
    ///
    /// Nothing is recorded while a volume is already bound to `child`. It is the one an earlier
    /// attempt recorded, or, after a reboot cleared the owner records, another tenant's.
    pub(super) fn claim<F: SandboxFacade + ?Sized>(
        facade: &mut F,
        child: &InstanceId,
        tenant: &TenantId,
    ) -> Self {
        let unbound = matches!(
            facade.volume_owned(child.as_str(), Some(READ_LIMIT)),
            Ok(None)
        );
        let recorded = unbound
            .then(|| soma_hostd::InstanceId::from_hex(child.as_str()).ok())
            .flatten()
            .and_then(|child| VolumeId::of_fork(child).ok())
            .map(|volume| volume.hex())
            .filter(|volume| {
                matches!(
                    scope::claim(facade, Resource::Volume, volume, tenant),
                    Ok(true)
                )
            });
        Self { recorded }
    }

    /// The volume the fork left bound to `child`, as its answer names it.
    ///
    /// The owner record goes when the host has no such volume. A volume recorded as anybody
    /// else's is not named, as a stop does not name it. Nor is one the host could not be asked
    /// about: the machine runs all the same, and the same fork sent again names it.
    pub(super) fn settle<F: SandboxFacade + ?Sized>(
        self,
        facade: &mut F,
        child: &InstanceId,
        tenant: &TenantId,
    ) -> Option<VolumeReady> {
        let Some(bound) = facade.volume_owned(child.as_str(), None).ok()? else {
            if let Some(volume) = self.recorded {
                scope::release(facade, Resource::Volume, &volume);
            }
            return None;
        };
        let named = scope::owns(facade, Resource::Volume, &bound.volume, tenant);
        matches!(named, Ok(true)).then(|| VolumeReady {
            volume_id: bound.volume.to_ascii_lowercase(),
            state: bound.state,
            device: VOLUME_DEVICE,
        })
    }
}
