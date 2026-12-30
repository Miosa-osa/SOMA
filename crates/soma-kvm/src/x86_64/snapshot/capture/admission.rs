//! What decides that a running machine may be suspended, asked before its guest is told to.
//!
//! A guest that acknowledged a Suspend has retired its session, so a capture that then refuses
//! ends the Instance with nothing saved. Everything a capture would refuse for how the machine
//! is built or resized, and a disk without room for it, is therefore refused here, and [`super::CapturePoint::Acknowledged`]
//! takes the admission, so no suspension can be read without having been admitted.

use std::path::Path;

use super::super::error::{Artifact, SnapshotError};
use super::room::Room;
use crate::virtio::MmioBus;
use crate::x86_64::SandboxMachine;

/// Proof that a machine held nothing a Suspension leaves out when its owner asked.
///
/// Only [`SandboxMachine::admit_suspension`] makes one.
/// Take it before the guest is told anything, and change neither the machine's volume nor its
/// memory between the two.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SuspendAdmission(());

impl SandboxMachine {
    /// Admits this machine to a suspension, or says why a capture of it could only fail.
    ///
    /// Nothing is changed and the guest is told nothing, so a refused machine runs on.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotError::VolumeNotPlaceholder`] while the machine serves a volume, a
    /// scratch one included, [`SnapshotError::MemoryPlugged`] while the guest holds plugged
    /// memory or has been offered some it may still plug, and [`SnapshotError::NoRoom`] when a
    /// Suspension staged in `staging` may not fit in the `available` bytes of its filesystem.
    pub fn admit_suspension(
        &self,
        staging: &Path,
        available: u64,
    ) -> Result<SuspendAdmission, SnapshotError> {
        let bus = self.bus();
        let admission = admit(&bus)?;
        let head = bus
            .overlay()
            .and_then(|overlay| {
                let device = overlay.device();
                let file = device.checkpoint_backing_file()?;
                Some(
                    file.try_clone()
                        .map(|file| (file, device.capacity_sectors() * 512)),
                )
            })
            .transpose()
            .map_err(|error| SnapshotError::io(Artifact::Overlay, "duplicate", &error))?;
        // The guest's devices run on while its disk is measured.
        drop(bus);
        let room = Room {
            ram_bytes: self.ram_bytes(),
            head: head.as_ref().map(|(file, length)| (file, *length)),
        };
        room.check(staging, available)?;
        Ok(admission)
    }
}

pub(in crate::x86_64::snapshot) fn admit(bus: &MmioBus) -> Result<SuspendAdmission, SnapshotError> {
    require_placeholder_volume(bus)?;
    if let Some(mem) = bus
        .mem()
        .filter(|mem| !mem.device().is_quiescent() || mem.device().requested_size() != 0)
    {
        return Err(SnapshotError::MemoryPlugged {
            plugged_bytes: mem.device().plugged_size(),
        });
    }
    Ok(SuspendAdmission(()))
}

/// Generation and suspension artifacts do not contain durable or extra account volume data.
pub(in crate::x86_64::snapshot) fn require_placeholder_volume(
    bus: &MmioBus,
) -> Result<(), SnapshotError> {
    if bus
        .volume()
        .is_some_and(|volume| !volume.device().is_placeholder())
        || bus.any_extra_volume_attached()
    {
        return Err(SnapshotError::VolumeNotPlaceholder);
    }
    Ok(())
}

/// Closes what the host still holds open towards a guest that acknowledged its Suspend.
///
/// The guest has taken its own interface down and retired its session. The host's link gate and
/// what is left of the control connection are the host's to close, and a capture refuses both.
pub(in crate::x86_64::snapshot) fn retire_ingress(bus: &mut MmioBus) {
    if let Some(net) = bus.net_mut() {
        net.device_mut().set_link(false);
    }
    bus.vsock_mut().device_mut().retire_for_suspension();
}
