//! One sandbox on a real Docker daemon, destroyed when its test ends.

use std::{process::Command, sync::Once};

use soma::{
    DestroyMachineRequest, DirectCommand, ExecuteMachineRequest, ExecutionLimits, InstanceId,
    LaunchMachineRequest, MachineExecution, MachineShape, ManagedFailure, OciImage, OperationId,
};
use soma_local::{BackendSelection, LocalRuntime, LocalRuntimeConfig};

/// Tagged from `busybox:latest` under a name no registry serves, so a launch of it also proves
/// that an image which cannot be pulled runs from the daemon's own store.
pub(super) const LOCAL_IMAGE: &str = "soma-test-local-only:1";

static TAGGED: Once = Once::new();

pub(super) struct Fixture {
    pub(super) runtime: LocalRuntime,
    pub(super) instance: InstanceId,
    operations: u32,
    _state: tempfile::TempDir,
}

impl Fixture {
    pub(super) fn open(instance: &str) -> Self {
        // The daemon refuses to move one tag from two callers at once.
        TAGGED.call_once(|| docker(&["tag", "busybox:latest", LOCAL_IMAGE]));
        let state = tempfile::tempdir().expect("state root");
        let config = LocalRuntimeConfig::new(state.path()).with_backend(BackendSelection::Docker);
        Self {
            runtime: LocalRuntime::open(config).expect("Docker runtime"),
            instance: InstanceId::new(instance).expect("instance"),
            operations: 0,
            _state: state,
        }
    }

    pub(super) fn operation(&mut self) -> OperationId {
        self.operations += 1;
        OperationId::new(format!("{:032x}", self.operations)).expect("operation")
    }

    pub(super) fn launch(&mut self) {
        let request = LaunchMachineRequest::new(
            self.operation(),
            self.instance.clone(),
            OciImage::parse(LOCAL_IMAGE).expect("image"),
            MachineShape::new(1, 128, 1_024).expect("shape"),
        );
        self.runtime.launch_machine(request).expect("launch");
    }

    pub(super) fn exec(
        &mut self,
        script: &str,
        timeout_ms: u64,
        max_output: u64,
    ) -> Result<MachineExecution, ManagedFailure> {
        self.exec_program("/bin/sh", &["-c", script], timeout_ms, max_output)
    }

    pub(super) fn exec_program(
        &mut self,
        program: &str,
        arguments: &[&str],
        timeout_ms: u64,
        max_output: u64,
    ) -> Result<MachineExecution, ManagedFailure> {
        let request = ExecuteMachineRequest::new(
            self.operation(),
            self.instance.clone(),
            DirectCommand::new(program, arguments.iter().copied()).expect("command"),
            ExecutionLimits::new(timeout_ms, max_output).expect("limits"),
        );
        self.runtime.execute_machine(request)
    }

    pub(super) fn processes(&mut self) -> String {
        let listed = self
            .exec("cat /proc/[0-9]*/cmdline | tr '\\0' ' '", 10_000, 65_536)
            .expect("the sandbox was kept");
        String::from_utf8_lossy(listed.output().stdout()).into_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let operation = self.operation();
        let _ = self
            .runtime
            .destroy_machine(DestroyMachineRequest::new(operation, self.instance.clone()));
    }
}

pub(super) fn docker(arguments: &[&str]) {
    let status = Command::new("docker")
        .args(arguments)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("docker client");
    assert!(status.success(), "docker {arguments:?}");
}
