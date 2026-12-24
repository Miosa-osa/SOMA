//! What the command route answers for a command the guest stopped.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

/// The engine's own test backend, so the failure below is one a real engine produced.
#[allow(
    dead_code,
    unused_imports,
    reason = "the engine fixtures serve many tests and this one uses a few"
)]
#[path = "../../soma/tests/support/mod.rs"]
mod engine_support;

/// A sandbox whose command's process died, on the same engine.
#[path = "../../soma-cli/src/app/failure_tests/abandoned.rs"]
mod abandoned;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use soma::{
    DirectCommand, Engine, ExecuteMachineRequest, ExecutionLimits, InstanceId,
    LaunchMachineRequest, MachineShape, ManagedFailure, OciImage, OperationId,
};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified};

const OUTPUT_ALLOWANCE: u64 = 10;

fn operation(digit: char) -> OperationId {
    OperationId::new(digit.to_string().repeat(32)).expect("operation")
}

/// Runs one command on a real engine whose guest stops it in `mode`, and returns the failure.
fn stopped_by_the_guest(mode: engine_support::Mode) -> ManagedFailure {
    let (backend, _calls) = engine_support::TestBackend::new(mode);
    let mut engine = Engine::new(backend);
    let instance = InstanceId::new(FIXTURE_INSTANCE_ID).expect("instance");
    engine
        .launch_machine(LaunchMachineRequest::new(
            operation('1'),
            instance.clone(),
            OciImage::parse("node:22").expect("image"),
            MachineShape::new(1, 1_024, 8_192).expect("shape"),
        ))
        .expect("launch");
    engine
        .execute_machine(ExecuteMachineRequest::new(
            operation('2'),
            instance,
            DirectCommand::new("/usr/local/bin/node", ["--version"]).expect("command"),
            ExecutionLimits::new(30_000, OUTPUT_ALLOWANCE).expect("limits"),
        ))
        .expect_err("the guest stopped the command")
}

fn run(failure: ManagedFailure) -> (u16, serde_json::Value) {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.command_failure = Some(failure);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/commands");
    call(
        &mut facade,
        &identified("POST", &path, r#"{"executable":"/usr/local/bin/node"}"#),
    )
}

/// The command ran until its output allowance was spent. The refusal says so under the status
/// and code it always had, and now carries the output the guest had captured, so a caller is not
/// told that a command with side effects wrote nothing.
#[test]
fn a_command_over_its_output_allowance_is_refused_with_the_output_it_wrote() {
    let failure = stopped_by_the_guest(engine_support::Mode::OutputLimit);
    let ManagedFailure::Operation(run_failure) = &failure else {
        panic!("an operation failure: {failure:?}");
    };
    let kept = run_failure.output().expect("the engine keeps the output");
    let (stdout, stderr) = (kept.stdout().to_vec(), kept.stderr().to_vec());
    assert!(!stdout.is_empty(), "the fixture wrote something");
    assert!((stdout.len() + stderr.len()) as u64 <= OUTPUT_ALLOWANCE);

    let (status, body) = run(failure);

    assert_eq!(status, 413);
    assert_eq!(body["status"], "error");
    assert_eq!(body["error"]["code"], "output_limit");
    assert_eq!(body["error"]["retryable"], false);
    let result = &body["result"];
    assert_eq!(result["instance_id"], FIXTURE_INSTANCE_ID);
    assert_eq!(result["execution"], "output_limit_exceeded");
    assert_eq!(result["stdout"]["encoding"], "base64");
    assert_eq!(result["stdout"]["data"], STANDARD.encode(&stdout));
    assert_eq!(result["stdout"]["byte_length"], stdout.len());
    assert_eq!(result["stderr"]["data"], STANDARD.encode(&stderr));
}

#[test]
fn a_command_past_its_deadline_is_refused_with_the_output_it_wrote() {
    let (status, body) = run(stopped_by_the_guest(engine_support::Mode::Timeout));

    assert_eq!(status, 504);
    assert_eq!(body["error"]["code"], "guest_timeout");
    assert_eq!(body["result"]["execution"], "timed_out");
    assert_eq!(
        body["result"]["stdout"]["data"],
        STANDARD.encode(b"v22.23.2\n")
    );
}

/// A failure that ran nothing has no output to report, and its envelope still has no result.
#[test]
fn a_refusal_with_no_output_carries_no_result() {
    let mut facade = FakeFacade::new(Mode::NotFound);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/commands");
    let (status, body) = call(
        &mut facade,
        &identified("POST", &path, r#"{"executable":"/bin/true"}"#),
    );

    assert_eq!(status, 404);
    assert!(body["result"].is_null());
}

/// Finding a command whose process died releases the sandbox, so the same command can never run.
/// This route said it was worth sending again while the CLI and the MCP server said it was not.
/// Only a stop is, as there: the identical stop then records the sandbox as stopped.
#[test]
fn only_a_stop_that_finds_an_abandoned_command_is_worth_sending_again() {
    let engine = || abandoned::engine_after_an_abandoned_command();
    let command = engine().execute_machine(abandoned::abandoned_command());
    let (status, body) = run(command.expect_err("the command's process died"));
    assert_eq!((status, &body["error"]["retryable"]), (502, &false.into()));
    assert_eq!(body["error"]["code"], "guest_interrupted");

    let stop = soma::StopMachineRequest::new(abandoned::operation('5'), abandoned::instance());
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.stop_failure = Some(engine().stop_machine(stop).expect_err("the same"));
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/stop");
    let (status, body) = call(&mut facade, &identified("POST", &path, ""));
    assert_eq!((status, &body["error"]["retryable"]), (502, &true.into()));
    assert_eq!(body["error"]["code"], "guest_interrupted");
}
