//! A daemon that runs out of descriptors serves again once it has some.
//!
//! This lives in its own test binary because the descriptor limit is the whole process's.

#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

mod support;

use std::{fs::File, iter, thread, time::Duration};

use soma_hostd::Request;

use support::{client, harness, limits};

#[test]
fn a_daemon_out_of_descriptors_serves_again_once_it_has_some() {
    let harness = harness(limits(2, 6));
    let directory = tempfile::tempdir().expect("a scratch directory");
    let socket = directory.path().join("allocator.sock");
    client::daemon_on(&harness.runtime, &harness.volumes, &socket);

    let limit = libc::rlimit {
        rlim_cur: 128,
        rlim_max: 128,
    };
    // SAFETY: `setrlimit` reads one valid `rlimit` local.
    assert_eq!(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) },
        0
    );
    let mut taken: Vec<File> = iter::from_fn(|| File::open("/dev/null").ok()).collect();
    // The one descriptor left becomes this client's, so the daemon has none for the next accept.
    drop(taken.pop().expect("a descriptor was free"));
    let waiting = client::connect(&socket);
    thread::sleep(Duration::from_millis(300));
    drop(taken);

    assert!(waiting.call(&Request::Reconcile).is_ok());
    assert!(client::connect(&socket).call(&Request::Reconcile).is_ok());
}
