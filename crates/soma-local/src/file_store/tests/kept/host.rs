//! A host that is rebooted: its state root is lost and its checkpoint root is not.

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use soma::{
    Engine, InstanceId, LaunchMachineRequest, MachineLaunch, MachineName, MachineShape,
    ManagedFailure, OciImage, OperationId, StateStoreFailure, StopMachineRequest,
};

use super::instance;
use crate::{
    file_store::{
        FileStateStore,
        kept::{Checkpoints, KeptRecords},
    },
    test_support::{
        TempRoot,
        engine::{Mode, TestBackend},
    },
};

/// One published checkpoint of the test's Instance, for as long as `published` says.
struct Published(Arc<AtomicBool>);

impl Checkpoints for Published {
    fn has(&self, _: &InstanceId) -> Result<bool, StateStoreFailure> {
        Ok(self.0.load(Ordering::SeqCst))
    }

    fn instances(&self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        Ok(if self.has(&instance())? {
            vec![instance()]
        } else {
            Vec::new()
        })
    }
}

/// A host whose state root is in memory and whose checkpoint root is on a disk.
pub(super) struct Host {
    pub(super) base: TempRoot,
    pub(super) backend: TestBackend,
    pub(super) published: Arc<AtomicBool>,
    pub(super) machine: &'static str,
    pub(super) keeps: bool,
}

impl Host {
    pub(super) fn new(label: &str) -> Self {
        let base = TempRoot::new(label);
        let checkpoints = base.path().join("checkpoints");
        fs::create_dir_all(&checkpoints).expect("checkpoint root");
        fs::set_permissions(&checkpoints, fs::Permissions::from_mode(0o700)).expect("private");
        Self {
            base,
            backend: TestBackend::new(Mode::Happy).0,
            published: Arc::new(AtomicBool::new(true)),
            machine: "one-machine",
            keeps: true,
        }
    }

    pub(super) fn state_root(&self) -> PathBuf {
        self.base.path().join("state")
    }

    pub(super) fn checkpoints(&self) -> PathBuf {
        self.base.path().join("checkpoints")
    }

    /// A store of a build that does not know of kept records.
    pub(super) fn older_store(&self) -> FileStateStore {
        FileStateStore::open(self.state_root()).expect("store")
    }

    /// A store as a service opens it: settled first.
    pub(super) fn store(&self) -> FileStateStore {
        let store = self.older_store();
        let kept = KeptRecords::new(
            &self.checkpoints(),
            self.machine,
            &self.state_root(),
            Box::new(Published(Arc::clone(&self.published))),
            self.keeps,
        );
        let store = store.with_kept(Some(kept.expect("kept records")));
        store.settle_kept();
        store
    }

    pub(super) fn engine(&self) -> Engine<TestBackend, FileStateStore> {
        Engine::with_state_store(self.backend.clone(), self.store())
    }

    pub(super) fn reboot(&self) {
        fs::remove_dir_all(self.state_root()).expect("a state root in memory is gone");
    }

    /// Launches the Instance and stops it, as a pause does after its checkpoint.
    pub(super) fn pause(&self, store: FileStateStore) {
        let mut engine = Engine::with_state_store(self.backend.clone(), store);
        engine.launch_machine(request('1')).expect("launch");
        engine
            .stop_machine(StopMachineRequest::new(operation('2'), instance()))
            .expect("stop");
    }

    pub(super) fn resume(&self, digit: char) -> Result<MachineLaunch, ManagedFailure> {
        self.engine()
            .restore_machine(request(digit), &operation('c'))
    }

    /// Every file under the checkpoint root.
    pub(super) fn copies(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let mut directories = vec![self.checkpoints()];
        while let Some(directory) = directories.pop() {
            for entry in fs::read_dir(directory).expect("listed") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    directories.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        files
    }
}

pub(super) fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

pub(super) fn request(digit: char) -> LaunchMachineRequest {
    LaunchMachineRequest::new(
        operation(digit),
        instance(),
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    )
    .with_name(MachineName::parse("owner").expect("name"))
}
