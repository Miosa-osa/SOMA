//! Test host combining `FakeFacade` with a real `soma_hostd::DirectoryVolumes` store.

#[path = "facade.rs"]
mod facade;

use std::{collections::BTreeMap, fs, path::PathBuf, sync::Mutex};

use soma::InstanceId;
use soma_api::{
    SandboxStorage,
    owners::Owners,
    volumes::{VolumeBody, VolumeFailure, VolumeOperation, VolumeReport},
};
use soma_hostd::{
    CleanRepair, DataVolumeDestroyRequest, DataVolumeEntry, DataVolumeSlotRequest,
    DataVolumeStageRequest, DirectoryVolumes, VolumeError, VolumeId, VolumeState, VolumeStore as _,
    failure_code, volume::keyring::HostKeyring, volume_failure_code,
};
use soma_local::{
    CheckpointFailure, ExtraVolumeFailure, ExtraVolumeSuccess, data_volume_device,
    data_volume_mount_point,
};

use super::support::{FakeFacade, Mode};

pub(super) struct DataVolumeHost {
    pub(self) inner: FakeFacade,
    root: PathBuf,
    pub(super) store: DirectoryVolumes,
    pub(self) locks: Mutex<BTreeMap<(String, u8), fs::File>>,
    pub(super) busy_slot: Option<u8>,
    pub(super) fail_attach_slot: Option<(u8, ExtraVolumeFailure)>,
    pub(super) destroyed_instances: Vec<String>,
}

impl Drop for DataVolumeHost {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl DataVolumeHost {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "soma-dv-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).expect("temp dir");
        let records = root.join("records");
        let keys = HostKeyring::at(root.join("volume-master.key"), &records);
        let store = DirectoryVolumes::open_with_keys(
            &root.join("volumes"),
            &records,
            Box::new(CleanRepair),
            true,
            Box::new(keys),
        )
        .expect("store");
        Self {
            inner: FakeFacade::new(Mode::Succeed),
            root,
            store,
            locks: Mutex::new(BTreeMap::new()),
            busy_slot: None,
            fail_attach_slot: None,
            destroyed_instances: Vec::new(),
        }
    }

    fn host_err(e: &VolumeError) -> ExtraVolumeFailure {
        ExtraVolumeFailure::HostRefused(failure_code(volume_failure_code(e)))
    }

    fn vol_err(e: &VolumeError) -> VolumeFailure {
        VolumeFailure::Refused(failure_code(volume_failure_code(e)))
    }
}

fn data_report(
    volume_id: String,
    operation: &'static str,
    state: &'static str,
    slot: Option<u8>,
    ro_size: Option<(bool, u64)>,
) -> VolumeReport {
    VolumeReport {
        volume_id,
        operation,
        device: slot.and_then(data_volume_device).unwrap_or(""),
        state,
        ready: state == "attached",
        fsck: None,
        size_class_gib: None,
        kind: Some("data"),
        slot,
        mount_point: slot.and_then(data_volume_mount_point),
        read_only: ro_size.map(|(ro, _)| ro),
        size_bytes: ro_size.map(|(_, sz)| sz),
    }
}

impl SandboxStorage for DataVolumeHost {
    fn owners(&self) -> Option<&Owners> {
        self.inner.owners()
    }

    fn checkpoint(
        &mut self,
        instance: &InstanceId,
        op: &soma::OperationId,
        flush: Option<u32>,
    ) -> Result<soma_local::CheckpointReceipt, CheckpointFailure> {
        if let Ok(id) = soma_hostd::InstanceId::from_hex(instance.as_str())
            && !self
                .store
                .list_data_volumes_for_instance(id)
                .unwrap_or_default()
                .is_empty()
        {
            return Err(CheckpointFailure::ExtraVolumesAttached);
        }
        self.inner.checkpoint(instance, op, flush)
    }

    fn volume(
        &mut self,
        op: VolumeOperation,
        body: &VolumeBody,
    ) -> Result<VolumeReport, VolumeFailure> {
        if op != VolumeOperation::Read {
            return self.inner.volume(op, body);
        }
        let id = VolumeId::from_hex(&body.volume_id).map_err(|_| VolumeFailure::Malformed)?;
        let sc = self.store.inspect(id).map_err(|e| Self::vol_err(&e))?;
        let state = match sc.state {
            VolumeState::Attached => "attached",
            VolumeState::Detached => "detached",
            VolumeState::Staging => "staging",
            VolumeState::Deleting => "deleting",
        };
        Ok(data_report(
            sc.volume.hex(),
            op.name(),
            state,
            sc.slot,
            Some((sc.read_only, sc.size_bytes)),
        ))
    }

    fn attach_data_volume(
        &mut self,
        instance: &InstanceId,
        req: &DataVolumeStageRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        if let Some((slot, failure)) = self.fail_attach_slot
            && slot == req.slot
        {
            return Err(failure);
        }
        let binding = self
            .store
            .stage_data_volume(req)
            .map_err(|e| Self::host_err(&e))?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&binding.path)
            .expect("backing");
        file.try_lock().expect("lock");
        let commit_req = DataVolumeSlotRequest {
            operation: req.operation,
            instance: req.instance,
            volume: req.volume,
            fingerprint: req.fingerprint,
            slot: req.slot,
            tenant: req.tenant.clone(),
        };
        let att = self
            .store
            .commit_data_volume(&commit_req)
            .map_err(|e| Self::host_err(&e))?;
        self.locks
            .lock()
            .unwrap()
            .insert((instance.as_str().to_owned(), req.slot), file);
        Ok(ExtraVolumeSuccess {
            volume_id: att.volume.hex(),
            slot: att.slot,
            device: att.device.to_owned(),
            mount_point: data_volume_mount_point(att.slot).unwrap(),
            read_only: att.read_only,
            size_bytes: Some(att.size_bytes),
            state: "attached".to_owned(),
        })
    }

    fn detach_data_volume(
        &mut self,
        instance: &InstanceId,
        req: &DataVolumeSlotRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        if self.busy_slot == Some(req.slot) {
            return Err(ExtraVolumeFailure::Busy);
        }
        self.locks
            .lock()
            .unwrap()
            .remove(&(instance.as_str().to_owned(), req.slot));
        let out = self
            .store
            .detach_data_volume(req)
            .map_err(|e| Self::host_err(&e))?;
        Ok(ExtraVolumeSuccess {
            volume_id: out.volume.hex(),
            slot: req.slot,
            device: data_volume_device(req.slot).unwrap().to_owned(),
            mount_point: data_volume_mount_point(req.slot).unwrap(),
            read_only: false,
            size_bytes: None,
            state: "detached".to_owned(),
        })
    }

    fn destroy_data_volume(
        &mut self,
        req: &DataVolumeDestroyRequest,
    ) -> Result<VolumeReport, VolumeFailure> {
        self.store
            .destroy_data_volume(req)
            .map_err(|e| Self::vol_err(&e))?;
        Ok(data_report(
            req.volume.hex(),
            "volume.destroy",
            "deleting",
            None,
            None,
        ))
    }

    fn data_volumes_for_instance(
        &mut self,
        instance: &str,
    ) -> Result<Vec<DataVolumeEntry>, VolumeFailure> {
        let id =
            soma_hostd::InstanceId::from_hex(instance).map_err(|_| VolumeFailure::Malformed)?;
        let list = self
            .store
            .list_data_volumes_for_instance(id)
            .map_err(|e| Self::vol_err(&e))?;
        Ok(list
            .into_iter()
            .map(|i| DataVolumeEntry {
                volume: i.volume,
                slot: i.slot,
                read_only: i.read_only,
                size_bytes: i.size_bytes,
                state: i.state.code(),
                tenant: i.tenant,
            })
            .collect())
    }
}
