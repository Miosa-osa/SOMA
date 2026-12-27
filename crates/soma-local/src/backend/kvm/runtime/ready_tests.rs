use std::{
    os::unix::fs::symlink,
    thread,
    time::{Duration, Instant},
};

use super::{ready::await_serving, tests::Host};

#[test]
fn a_host_runtime_that_starts_later_is_waited_for() {
    let host = Host::serve();
    let directory = tempfile::tempdir().expect("directory");
    let socket = directory.path().join("later.sock");
    let (target, link) = (host.socket().to_path_buf(), socket.clone());
    let started = thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        symlink(target, link).expect("link");
    });
    assert!(await_serving(
        Some(socket.as_os_str()),
        Duration::from_secs(20)
    ));
    started.join().expect("starter");
}

#[test]
fn a_host_runtime_that_never_starts_is_given_up_when_the_time_is_over() {
    let directory = tempfile::tempdir().expect("directory");
    let socket = directory.path().join("never.sock");
    let begun = Instant::now();
    let limit = Duration::from_millis(300);
    assert!(!await_serving(Some(socket.as_os_str()), limit));
    assert!(begun.elapsed() >= limit);
    assert!(await_serving(None, limit), "none is configured");
}
