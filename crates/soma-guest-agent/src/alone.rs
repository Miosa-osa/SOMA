//! Runs one test in a process of its own.
//!
//! Some of what the agent does as init acts on every child of the calling process: the reap
//! that collects orphans is a wait for any child. Inside the shared test process that would
//! take the children of whichever tests run beside it, so such a test runs its body in a second
//! copy of the test binary that runs nothing else. That process is not init either; it only has
//! no children but its own, which is all the code under test needs.

use std::env;
use std::process::Command;

const VARIABLE: &str = "SOMA_GUEST_AGENT_TEST_ALONE";

/// Whether the caller is the process that runs the test named `name` alone.
///
/// `name` is the test's full name as the harness prints it. In the shared test process this
/// starts the second process, fails the test unless exactly that one test ran and passed
/// there, and returns `false`; the caller then has nothing left to do. A name the harness does
/// not know runs no test, so a misspelt one fails here instead of passing unseen.
pub fn alone(name: &str) -> bool {
    if env::var(VARIABLE).is_ok_and(|running| running == name) {
        return true;
    }
    let output = Command::new(env::current_exe().expect("the test binary's own path"))
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env(VARIABLE, name)
        .output()
        .expect("a second test process");
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("test result: ok. 1 passed"),
        "{name} did not pass alone:\n{report}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
