use std::{
    sync::{Arc, Barrier},
    thread,
    time::Duration,
};

use super::FacadePool;

#[test]
fn every_facade_is_opened_before_the_pool_is_published() {
    let mut opened = 0;
    let pool = FacadePool::open(4, || {
        opened += 1;
        Ok::<_, ()>(opened)
    })
    .expect("open the pool");

    assert_eq!(opened, 4);
    assert!(
        *pool
            .acquire_timeout(Duration::from_millis(10))
            .expect("one facade is available")
            > 0
    );
}

#[test]
fn concurrent_callers_receive_distinct_facades() {
    let pool = FacadePool::open(8, || Ok::<_, ()>(())).expect("open the pool");
    let gate = Arc::new(Barrier::new(8));
    let mut callers = Vec::new();
    for _ in 0..8 {
        let pool = pool.clone();
        let gate = Arc::clone(&gate);
        callers.push(thread::spawn(move || {
            let _lease = pool
                .acquire_timeout(Duration::from_millis(10))
                .expect("one facade per caller");
            gate.wait();
        }));
    }
    for caller in callers {
        caller.join().expect("caller completed");
    }
}

#[test]
fn bounded_acquisition_times_out_and_a_returned_lease_is_reused() {
    let pool = FacadePool::open(1, || Ok::<_, ()>(7)).expect("open the pool");
    let held = pool
        .acquire_timeout(Duration::from_millis(10))
        .expect("initial facade");
    assert!(pool.acquire_timeout(Duration::ZERO).is_none());
    drop(held);
    assert_eq!(
        *pool
            .acquire_timeout(Duration::from_millis(10))
            .expect("returned facade is available"),
        7
    );
}

#[derive(Default)]
struct RecordingDataVolumeFacade {
    calls: Vec<&'static str>,
}

impl crate::facade::SandboxStorage for RecordingDataVolumeFacade {
    fn attach_data_volume(
        &mut self,
        _instance: &soma::InstanceId,
        request: &soma_hostd::DataVolumeStageRequest,
    ) -> Result<soma_local::ExtraVolumeSuccess, soma_local::ExtraVolumeFailure> {
        self.calls.push("attach_data_volume");
        Ok(soma_local::ExtraVolumeSuccess {
            volume_id: request.volume.hex(),
            slot: request.slot,
            device: "vdd".to_owned(),
            mount_point: "/mnt/volumes/0".to_owned(),
            read_only: request.read_only,
            size_bytes: Some(request.size_bytes),
            state: "attached".to_owned(),
        })
    }

    fn detach_data_volume(
        &mut self,
        _instance: &soma::InstanceId,
        request: &soma_hostd::DataVolumeSlotRequest,
    ) -> Result<soma_local::ExtraVolumeSuccess, soma_local::ExtraVolumeFailure> {
        self.calls.push("detach_data_volume");
        Ok(soma_local::ExtraVolumeSuccess {
            volume_id: request.volume.hex(),
            slot: request.slot,
            device: "vdd".to_owned(),
            mount_point: "/mnt/volumes/0".to_owned(),
            read_only: false,
            size_bytes: None,
            state: "detached".to_owned(),
        })
    }

    fn destroy_data_volume(
        &mut self,
        request: &soma_hostd::DataVolumeDestroyRequest,
    ) -> Result<crate::volumes::VolumeReport, crate::volumes::VolumeFailure> {
        self.calls.push("destroy_data_volume");
        Ok(crate::volumes::VolumeReport {
            volume_id: request.volume.hex(),
            operation: "volume.destroy",
            device: "",
            state: "deleting",
            ready: false,
            fsck: None,
            size_class_gib: None,
            kind: Some("data"),
            slot: None,
            mount_point: None,
            read_only: None,
            size_bytes: None,
        })
    }

    fn data_volumes_for_instance(
        &mut self,
        _instance: &str,
    ) -> Result<Vec<soma_hostd::DataVolumeEntry>, crate::volumes::VolumeFailure> {
        self.calls.push("data_volumes_for_instance");
        Ok(vec![soma_hostd::DataVolumeEntry {
            volume: soma_hostd::VolumeId::new([0x11; 16]).expect("volume id"),
            slot: 0,
            read_only: false,
            size_bytes: 64 * 1024 * 1024,
            state: soma_hostd::VolumeState::Attached.code(),
            tenant: "acme".to_owned(),
        }])
    }
}

impl crate::facade::SandboxFacade for RecordingDataVolumeFacade {
    fn hosts_addressable_sandboxes(&self) -> bool {
        true
    }

    fn launch(
        &mut self,
        _: soma::LaunchMachineRequest,
    ) -> Result<crate::facade::LifecycleOutcome, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn inspect(
        &mut self,
        _: soma::InspectMachineRequest,
    ) -> Result<crate::facade::SandboxSnapshot, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn execute(
        &mut self,
        _: soma::ExecuteMachineRequest,
    ) -> Result<crate::facade::CommandOutcome, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn file(
        &mut self,
        _: soma::FileMachineRequest,
    ) -> Result<crate::facade::FileOutcome, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn terminal(
        &mut self,
        _: soma::PtyMachineRequest,
    ) -> Result<crate::facade::TerminalOutcome, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn list(&mut self) -> Result<soma::MachineListing, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn terminal_census(&mut self) -> Result<soma::TerminalCensus, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn release(
        &mut self,
        _: &soma::InstanceId,
    ) -> Result<soma::MachineRelease, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn stop(
        &mut self,
        _: soma::StopMachineRequest,
    ) -> Result<crate::facade::LifecycleOutcome, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }

    fn destroy(
        &mut self,
        _: soma::DestroyMachineRequest,
    ) -> Result<crate::facade::LifecycleOutcome, soma::ManagedFailure> {
        unreachable!("unused in pool storage forwarding test")
    }
}

#[test]
fn facade_lease_forwards_all_portable_data_volume_methods() {
    use crate::facade::{SandboxFacade, SandboxStorage};

    let pool = FacadePool::open(1, || Ok::<_, ()>(RecordingDataVolumeFacade::default()))
        .expect("open the pool");
    let mut lease = pool
        .acquire_timeout(Duration::from_millis(10))
        .expect("acquire lease");
    let facade: &mut dyn SandboxFacade = &mut lease;

    let instance_hex = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let instance_id = soma::InstanceId::new(instance_hex).expect("instance id");
    let host_instance = soma_hostd::InstanceId::from_hex(instance_hex).expect("host instance");
    let volume_id = soma_hostd::VolumeId::new([0x11; 16]).expect("volume id");
    let op_id = soma_hostd::OperationId::new([0x22; 16]).expect("operation id");
    let fingerprint = soma_hostd::RequestFingerprint::new([0x33; 32]).expect("fingerprint");

    let attached = facade
        .attach_data_volume(
            &instance_id,
            &soma_hostd::DataVolumeStageRequest {
                operation: op_id,
                instance: host_instance,
                volume: volume_id,
                fingerprint,
                slot: 0,
                read_only: false,
                size_bytes: 64 * 1024 * 1024,
                tenant: "acme".to_owned(),
            },
        )
        .expect("attach forwards to inner facade");
    assert_eq!(attached.volume_id, volume_id.hex());
    assert_eq!(attached.state, "attached");
    assert_eq!(attached.slot, 0);

    let listed = facade
        .data_volumes_for_instance(instance_hex)
        .expect("list forwards to inner facade");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].volume, volume_id);

    let detached = facade
        .detach_data_volume(
            &instance_id,
            &soma_hostd::DataVolumeSlotRequest {
                operation: op_id,
                instance: host_instance,
                volume: volume_id,
                fingerprint,
                slot: 0,
                tenant: "acme".to_owned(),
            },
        )
        .expect("detach forwards to inner facade");
    assert_eq!(detached.state, "detached");

    let destroyed = SandboxStorage::destroy_data_volume(
        &mut lease,
        &soma_hostd::DataVolumeDestroyRequest {
            operation: op_id,
            volume: volume_id,
            fingerprint,
            tenant: "acme".to_owned(),
        },
    )
    .expect("destroy forwards to inner facade");
    assert_eq!(destroyed.volume_id, volume_id.hex());
    assert_eq!(destroyed.state, "deleting");

    assert_eq!(
        lease.calls,
        vec![
            "attach_data_volume",
            "data_volumes_for_instance",
            "detach_data_volume",
            "destroy_data_volume",
        ]
    );
}
