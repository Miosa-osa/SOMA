//! A file call behind a command, by the API version its caller stated (ADR 0118).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use std::{
    sync::mpsc::channel,
    thread,
    time::{Duration, Instant},
};

use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, stating};

/// An HTTP client commonly waits 30 seconds. One whose file call waited longer behind a command
/// could not tell whether it was carried out.
#[test]
fn a_file_call_behind_a_command_is_told_to_retry_before_its_client_gives_up() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    facade.command_running = Some(Box::new(|caller| {
        let caller = caller.expect("the call has a bound");
        while !caller.is_gone() {
            thread::sleep(Duration::from_millis(20));
        }
    }));
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/filesystem/write");
    let write = r#"{"path":"/workspace/a","content":"b2xk"}"#;

    let started = Instant::now();
    let (status, body) = call(&mut facade, &stating("1.19", "POST", &path, write));
    let waited = started.elapsed().as_secs();
    assert!((20..29).contains(&waited), "it waited {waited} seconds");
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["error"]["code"], "turn_busy");
    assert_eq!(body["error"]["retryable"], true);

    // Sent again to a sandbox that is free it is served.
    let (status, body) = call(&mut facade, &stating("1.19", "POST", &path, write));
    assert_eq!(status, 200, "{body}");
}

/// A caller written before the bound existed waits for the sandbox as it always has.
#[test]
fn an_earlier_version_waits_on() {
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/filesystem/exists");
    let body = r#"{"path":"/workspace/a"}"#;
    for request in [
        stating("1.18", "POST", &path, body),
        support::identified("POST", &path, body),
    ] {
        let (bounded, seen) = channel();
        let mut facade = FakeFacade::new(Mode::Succeed);
        facade.command_running = Some(Box::new(move |caller| {
            bounded.send(caller.is_some()).expect("the test waits");
        }));
        assert_eq!(call(&mut facade, &request).0, 200);
        assert_eq!(seen.recv(), Ok(false), "nothing ends its wait");
    }
}
