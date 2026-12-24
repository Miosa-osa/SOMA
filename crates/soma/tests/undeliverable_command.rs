//! What a sandbox is left as when its backend cannot carry a command.

mod support;

use soma::{
    CommandContext, DirectCommand, Engine, ExecuteMachineRequest, ExecutionLimits, InstanceId,
    LaunchMachineRequest, MachineShape, OciImage, OperationId,
};
use support::{Mode, TestBackend};

fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

/// Refuses `command` as unsupported, and answers whether the sandbox still runs a later one.
fn still_serves_after(mode: Mode, command: DirectCommand) -> bool {
    let (backend, _) = TestBackend::new(mode);
    let mut engine = Engine::new(backend);
    let instance = InstanceId::new("22222222222222222222222222222222").expect("instance");
    engine
        .launch_machine(LaunchMachineRequest::new(
            operation('1'),
            instance.clone(),
            OciImage::parse("node:22").expect("image"),
            MachineShape::new(1, 1_024, 8_192).expect("shape"),
        ))
        .expect("launch");
    let mut execute = |digit, command| {
        engine.execute_machine(ExecuteMachineRequest::new(
            operation(digit),
            instance.clone(),
            command,
            ExecutionLimits::new(30_000, 1_024).expect("limits"),
        ))
    };
    execute('4', command).expect_err("the backend refuses the command");
    execute('5', bare()).is_ok()
}

fn bare() -> DirectCommand {
    DirectCommand::new("/bin/cat", ["-"]).expect("command")
}

fn with_input() -> DirectCommand {
    let context = CommandContext::new(Vec::new(), None, None, b"input".to_vec()).expect("context");
    bare().with_context(context).expect("bounded command")
}

/// A backend that cannot deliver standard input decides so without addressing the machine.
#[test]
fn a_command_context_the_backend_cannot_deliver_leaves_the_sandbox_serving() {
    assert!(still_serves_after(Mode::Unsupported, with_input()));
}

/// Every backend delivers a bare command, so this one means the machine cannot be served.
#[test]
fn a_bare_command_the_backend_cannot_serve_ends_the_sandbox() {
    assert!(!still_serves_after(Mode::Unsupported, bare()));
}

/// A backend that delivers contexts refuses none for having one, so its `Unsupported` is about
/// the machine. Keeping that sandbox would leave one that answers nothing reported as running.
#[test]
fn a_command_with_a_context_that_a_delivering_backend_cannot_serve_ends_the_sandbox() {
    assert!(!still_serves_after(Mode::SessionLost, with_input()));
}
