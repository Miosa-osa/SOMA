//! Backing file open/lock and hostd wire helpers for extra data volumes.

use std::{
    fs::{File, OpenOptions},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
};

use soma_guest::ExtraVolumeStatus;
use soma_hostd::{
    DATA_VOLUME_ALIGN_BYTES, DataVolumeSlotRequest, DataVolumeStageRequest, Reply, Request,
    VolumeId, client::HostClient,
};
use soma_vmm::sandbox::{VOLUME_LOCK_WAIT, lock_volume};

use crate::backend::kvm::{identity::fresh16, runtime::SOCKET_VARIABLE};
use crate::{ExtraVolumeFailure, ExtraVolumeSuccess, data_volume_device, data_volume_mount_point};

pub(super) fn slot_request_of(request: &DataVolumeStageRequest) -> DataVolumeSlotRequest {
    DataVolumeSlotRequest {
        operation: request.operation,
        instance: request.instance,
        volume: request.volume,
        fingerprint: request.fingerprint,
        slot: request.slot,
        tenant: request.tenant.clone(),
    }
}

pub(super) fn open_locked(
    path: &Path,
    expected_bytes: u64,
    read_only: bool,
) -> Result<File, ExtraVolumeFailure> {
    let file = OpenOptions::new()
        .read(true)
        .write(!read_only)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| ExtraVolumeFailure::Unavailable)?;
    let info = file
        .metadata()
        .map_err(|_| ExtraVolumeFailure::Unavailable)?;
    if !info.is_file()
        || info.len() != expected_bytes
        || expected_bytes == 0
        || !expected_bytes.is_multiple_of(DATA_VOLUME_ALIGN_BYTES)
    {
        return Err(ExtraVolumeFailure::InvalidRequest);
    }
    match lock_volume(&file, path, VOLUME_LOCK_WAIT) {
        Ok(()) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            Err(ExtraVolumeFailure::AlreadyAttached)
        }
        Err(_) => Err(ExtraVolumeFailure::Unavailable),
    }
}

pub(super) const fn status_failure(status: ExtraVolumeStatus) -> ExtraVolumeFailure {
    match status {
        ExtraVolumeStatus::Unsupported => ExtraVolumeFailure::SlotsUnavailable,
        ExtraVolumeStatus::InvalidSlot => ExtraVolumeFailure::InvalidSlot,
        ExtraVolumeStatus::Busy => ExtraVolumeFailure::Busy,
        ExtraVolumeStatus::AlreadyMounted => ExtraVolumeFailure::AlreadyAttached,
        ExtraVolumeStatus::NotMounted => ExtraVolumeFailure::NotMounted,
        ExtraVolumeStatus::InvalidFilesystem => ExtraVolumeFailure::InvalidFilesystem,
        ExtraVolumeStatus::MissingDevice
        | ExtraVolumeStatus::MountFailed
        | ExtraVolumeStatus::UnmountFailed
        | ExtraVolumeStatus::Inconsistent
        | ExtraVolumeStatus::Done => ExtraVolumeFailure::MountFailed,
    }
}

pub(super) const fn reply_refusal(reply: &Reply) -> ExtraVolumeFailure {
    match reply {
        Reply::Failed(code) => ExtraVolumeFailure::HostRefused(*code),
        _ => ExtraVolumeFailure::Unavailable,
    }
}

pub(super) fn success_report(
    volume: VolumeId,
    slot: u8,
    read_only: bool,
    size_bytes: Option<u64>,
    state: &str,
) -> ExtraVolumeSuccess {
    ExtraVolumeSuccess {
        volume_id: volume.hex(),
        slot,
        device: data_volume_device(slot).unwrap_or("vdd").to_owned(),
        mount_point: data_volume_mount_point(slot).unwrap_or_default(),
        read_only,
        size_bytes,
        state: state.to_owned(),
    }
}

pub(super) fn hostd_socket() -> Result<PathBuf, ExtraVolumeFailure> {
    std::env::var_os(SOCKET_VARIABLE)
        .map(PathBuf::from)
        .ok_or(ExtraVolumeFailure::Unavailable)
}

pub(super) fn call(socket: &Path, request: &Request) -> Result<Reply, ExtraVolumeFailure> {
    HostClient::connect(socket)
        .and_then(|host| host.call(request))
        .map_err(|_| ExtraVolumeFailure::Unavailable)
}

pub(super) fn nonzero16() -> [u8; 16] {
    let mut bytes = fresh16();
    if bytes == [0; 16] {
        bytes[15] = 1;
    }
    bytes
}

pub(super) fn nonzero32() -> [u8; 32] {
    let mut out = [0_u8; 32];
    out[..16].copy_from_slice(&nonzero16());
    out[16..].copy_from_slice(&nonzero16());
    out
}
