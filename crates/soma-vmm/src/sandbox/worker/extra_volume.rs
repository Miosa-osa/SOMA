//! Coordinates the guest extra-volume mounts and the resident virtio-blk slots (`7..=10`).

use std::fs::File;
use std::time::Duration;

use soma_guest::{
    EXTRA_VOLUME_SLOT_COUNT, ExtraVolumeStatus, GuestApi, HostControlIo, RepairedHostControl,
};
use soma_kvm::x86_64::SandboxMachine;

use super::super::{
    ExtraVolumeChange, SessionError,
    ceiling::{LAST_PAUSE_GRACE, PAUSE_GRACE},
    identity::fresh16,
    io::HostIo,
};
use super::files::nonce_text;

type Control<'a> = RepairedHostControl<HostIo<'a>>;
type Exchange<'a> = Result<(Control<'a>, ExtraVolumeStatus), SessionError>;

/// Per-worker live attachment state for extra data-volume slots `0..4`.
///
/// Each entry holds `None` when detached (4 KiB placeholder) or `Some(read_only)` when attached.
#[derive(Default)]
pub(super) struct ExtraVolumes {
    slots: [Option<bool>; EXTRA_VOLUME_SLOT_COUNT as usize],
}

impl ExtraVolumes {
    pub(super) fn any_attached(&self) -> bool {
        self.slots.iter().any(Option::is_some)
    }

    pub(super) fn change<'a>(
        &mut self,
        machine: &SandboxMachine,
        control: Control<'a>,
        change: ExtraVolumeChange,
        api: &mut Option<GuestApi>,
    ) -> Exchange<'a> {
        let slot = change.slot();
        let declared = machine.extra_volume_slot_count();
        if declared == 0 {
            return Ok((control, ExtraVolumeStatus::Unsupported));
        }
        if slot >= declared || slot >= EXTRA_VOLUME_SLOT_COUNT {
            return Ok((control, ExtraVolumeStatus::InvalidSlot));
        }
        let (control, level) = control
            .ensure_guest_api(api, || nonce_text(&fresh16()).into_bytes())
            .map_err(|_| SessionError::ExtraVolume)?;
        if !level.has_extra_volumes() {
            return Ok((control, ExtraVolumeStatus::Unsupported));
        }
        match change {
            ExtraVolumeChange::Attach {
                slot,
                file,
                read_only,
            } => self.attach(machine, control, slot, file, read_only),
            ExtraVolumeChange::Detach { slot } => self.detach(machine, control, slot),
        }
    }

    fn is_attached(&self, machine: &SandboxMachine, slot: u8) -> bool {
        let bit = 1_u8 << slot;
        self.slots[usize::from(slot)].is_some() || (machine.extra_volume_attached_mask() & bit != 0)
    }

    fn attach<'a>(
        &mut self,
        machine: &SandboxMachine,
        control: Control<'a>,
        slot: u8,
        file: File,
        read_only: bool,
    ) -> Exchange<'a> {
        if self.is_attached(machine, slot) {
            return Ok((control, ExtraVolumeStatus::AlreadyMounted));
        }
        if !set_backing(machine, slot, Some((file, read_only)), PAUSE_GRACE)? {
            return Ok((control, ExtraVolumeStatus::MountFailed));
        }
        let (control, status) = mount_in_guest(control, slot, read_only)?;
        if status == ExtraVolumeStatus::Done {
            self.slots[usize::from(slot)] = Some(read_only);
            return Ok((control, ExtraVolumeStatus::Done));
        }
        // Roll back immediately so no half-attached FD or kernel flock leaks in the worker.
        if !set_backing(machine, slot, None, LAST_PAUSE_GRACE)? {
            return Err(SessionError::ExtraVolume);
        }
        Ok((control, status))
    }

    fn detach<'a>(
        &mut self,
        machine: &SandboxMachine,
        control: Control<'a>,
        slot: u8,
    ) -> Exchange<'a> {
        if !self.is_attached(machine, slot) {
            return Ok((control, ExtraVolumeStatus::Done));
        }
        let was_read_only = self.slots[usize::from(slot)].unwrap_or(false);
        let (control, status) = unmount_in_guest(control, slot)?;
        if status != ExtraVolumeStatus::Done {
            // Leave the host block device safely attached when guest unmount is Busy or refused.
            return Ok((control, status));
        }
        if set_backing(machine, slot, None, PAUSE_GRACE)? {
            self.slots[usize::from(slot)] = None;
            return Ok((control, ExtraVolumeStatus::Done));
        }
        // The host could not pause or flush the departing backing; restore the guest mount so
        // host and guest do not diverge.
        let (control, rollback) = mount_in_guest(control, slot, was_read_only)?;
        if rollback != ExtraVolumeStatus::Done {
            return Err(SessionError::ExtraVolume);
        }
        Ok((control, ExtraVolumeStatus::UnmountFailed))
    }
}

fn mount_in_guest<I: HostControlIo>(
    control: RepairedHostControl<I>,
    slot: u8,
    read_only: bool,
) -> Result<(RepairedHostControl<I>, ExtraVolumeStatus), SessionError> {
    let (control, status) = control
        .mount_extra_volume(slot, read_only)
        .map_err(|_| SessionError::ExtraVolume)?;
    if status == ExtraVolumeStatus::Inconsistent {
        return Err(SessionError::ExtraVolume);
    }
    Ok((control, status))
}

fn unmount_in_guest<I: HostControlIo>(
    control: RepairedHostControl<I>,
    slot: u8,
) -> Result<(RepairedHostControl<I>, ExtraVolumeStatus), SessionError> {
    let (control, status) = control
        .unmount_extra_volume(slot)
        .map_err(|_| SessionError::ExtraVolume)?;
    if status == ExtraVolumeStatus::Inconsistent {
        return Err(SessionError::ExtraVolume);
    }
    Ok((control, status))
}

/// Swaps the host backing behind extra slot `slot` while paused, raising
/// `VIRTIO_MMIO_INT_CONFIG` so Linux refreshes block capacity upon resume.
///
/// Returns `Ok(false)` if pausing timed out or `set_paused_extra_volume` refused cleanly,
/// leaving the machine running with its previous backing intact.
fn set_backing(
    machine: &SandboxMachine,
    slot: u8,
    backing: Option<(File, bool)>,
    grace: Duration,
) -> Result<bool, SessionError> {
    if !machine.try_pause(grace).map_err(|_| SessionError::Pause)? {
        eprintln!(
            "soma-vmm: extra volume slot {slot} backing change refused: the machine was slow to stop"
        );
        return Ok(false);
    }
    let swapped = match machine.set_paused_extra_volume(slot, backing) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("soma-vmm: extra volume slot {slot} backing change refused: {error}");
            false
        }
    };
    machine.resume().map_err(|_| SessionError::Resume)?;
    if swapped {
        machine.wake_devices();
    }
    Ok(swapped)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use soma_guest::{
        ExtraVolumeAction, ExtraVolumeStatus, FileOutcome, FileRequest, GuestApi, GuestRequest,
        OperationId,
    };

    use super::super::suspend::tests::served_by;
    use super::{mount_in_guest, unmount_in_guest};

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn guest_mount_and_unmount_helpers_fail_closed_on_inconsistent_and_gate_old_guests() {
        let (control, guest) = served_by(|mut guest| {
            let deadline = Instant::now() + LONG;
            let (next, request) = guest.next_request(deadline).expect("probe");
            let GuestRequest::File {
                request: FileRequest::Read { path, .. },
                ..
            } = request
            else {
                panic!("expected api probe");
            };
            let nonce = path.rsplit(|byte| *byte == b'/').next().expect("nonce");
            guest = next
                .file_outcome(
                    &FileOutcome::Read {
                        bytes: [b"8 ", nonce, b"\n"].concat().into(),
                        end: true,
                    },
                    deadline,
                )
                .expect("probe answer");

            for expected_status in [
                ExtraVolumeStatus::Done,
                ExtraVolumeStatus::Busy,
                ExtraVolumeStatus::Inconsistent,
            ] {
                let (next, request) = guest.next_request(deadline).expect("extra volume");
                let GuestRequest::ExtraVolume { request, .. } = request else {
                    panic!("expected extra volume request");
                };
                if expected_status == ExtraVolumeStatus::Done {
                    assert_eq!(
                        request.action(),
                        ExtraVolumeAction::Mount { read_only: true }
                    );
                } else {
                    assert_eq!(request.action(), ExtraVolumeAction::Unmount);
                }
                guest = next
                    .extra_volume_outcome(request.outcome(expected_status), deadline)
                    .expect("extra outcome");
            }
        });

        let mut api: Option<GuestApi> = None;
        let (control, level) = control
            .ensure_guest_api(&mut api, || b"evprobe".to_vec())
            .expect("probe");
        assert!(level.has_extra_volumes());
        let (control, status) = mount_in_guest(control, 0, true).expect("mount ro");
        assert_eq!(status, ExtraVolumeStatus::Done);
        let (control, status) = unmount_in_guest(control, 0).expect("unmount busy");
        assert_eq!(status, ExtraVolumeStatus::Busy);
        assert!(matches!(
            unmount_in_guest(control, 0),
            Err(super::SessionError::ExtraVolume)
        ));
        guest.join().expect("guest");

        // Verify a level-7 guest receives zero ExtraVolume frames and stays healthy.
        let (control, guest) = served_by(|guest| {
            let deadline = Instant::now() + LONG;
            let (guest, request) = guest.next_request(deadline).expect("probe");
            let GuestRequest::File {
                request: FileRequest::Read { path, .. },
                ..
            } = request
            else {
                panic!("expected probe");
            };
            let nonce = path.rsplit(|byte| *byte == b'/').next().expect("nonce");
            let guest = guest
                .file_outcome(
                    &FileOutcome::Read {
                        bytes: [b"7 ", nonce, b"\n"].concat().into(),
                        end: true,
                    },
                    deadline,
                )
                .expect("probe answer");
            let (guest, request) = guest.next_request(deadline).expect("shutdown");
            assert!(matches!(request, GuestRequest::Shutdown { .. }));
            guest.shutdown_ack(deadline).expect("ack");
        });
        let (control, level) = control.probe_guest_api(b"old7").expect("probe");
        assert!(!level.has_extra_volumes());
        let (control, status) = mount_in_guest(control, 0, false).expect("unsupported");
        assert_eq!(status, ExtraVolumeStatus::Unsupported);
        control
            .shutdown(OperationId::new([5; 16]).expect("op"))
            .expect("session survived");
        guest.join().expect("guest");
    }
}
