use super::render;
use crate::{
    cli::OutputFormat,
    model::{CommandReport, FailureBody, OutputBytes, Response, ResultBody},
};

#[test]
fn json_failure_has_a_stable_null_receipt() {
    let response = Response::failure(
        "run",
        FailureBody::new("backend_failure", "sandbox backend operation failed", true),
    );
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();

    render(&response, OutputFormat::Json, &mut stdout, &mut stderr).expect("render JSON");

    let value: serde_json::Value = serde_json::from_slice(&stdout).expect("JSON");
    assert_eq!(value["schema"], "soma.cli.v1");
    assert_eq!(value["receipt"], serde_json::Value::Null);
    assert!(stderr.is_empty());
}

#[test]
fn human_output_names_a_sandbox_that_may_be_left_and_is_otherwise_the_guests() {
    let instance = "0123456789abcdef0123456789abcdef";
    let left = format!("soma: cleanup_incomplete: not proven (instance {instance})\n");
    for (code, guest, expected) in [
        ("cleanup_incomplete", "warn", format!("warn\n{left}")),
        ("cleanup_incomplete", "warn\n", format!("warn\n{left}")),
        ("cleanup_incomplete", "", left.clone()),
        ("guest_nonzero", "warn", "warn".to_owned()),
    ] {
        let response = Response::failure_with_result(
            "run",
            ResultBody::Command(CommandReport {
                instance_id: soma::InstanceId::new(instance).expect("instance"),
                execution: soma::CommandStatus::Exited { code: 0 },
                stdout: OutputBytes::new(b"out"),
                stderr: OutputBytes::new(guest.as_bytes()),
            }),
            FailureBody::new(code, "not proven", false),
        );
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();

        render(&response, OutputFormat::Human, &mut stdout, &mut stderr).expect("render");

        assert_eq!(stdout, b"out");
        assert_eq!(String::from_utf8(stderr).expect("UTF-8"), expected);
    }
}
