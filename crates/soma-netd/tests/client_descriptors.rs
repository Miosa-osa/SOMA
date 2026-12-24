//! What the broker's client answers when its process has no descriptor left.
//!
//! In a file of its own, because it lowers the descriptor limit of the whole test process.

#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use std::{fs::File, iter};

use soma_netd::{BrokerClient, ClientError};

#[test]
fn a_client_out_of_descriptors_does_not_answer_that_there_is_no_broker() {
    let directory = tempfile::tempdir().expect("directory");
    let absent = directory.path().join("absent.sock");
    let limit = libc::rlimit {
        rlim_cur: 64,
        rlim_max: 64,
    };
    // SAFETY: `setrlimit` only reads one fully initialised `rlimit` local.
    let lowered = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) };
    assert_eq!(lowered, 0);
    let taken: Vec<File> = iter::from_fn(|| File::open("/dev/null").ok()).collect();

    let short = BrokerClient::connect(&absent).expect_err("no descriptor");
    drop(taken);
    let unanswered = BrokerClient::connect(&absent).expect_err("no broker");

    assert_eq!(short, ClientError::Protocol);
    assert_eq!(unanswered, ClientError::Unreachable);
}
