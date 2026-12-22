//! Wire compatibility and idle-watcher policy for `keep_alive` launches.

use std::{
    io::BufReader,
    os::unix::net::UnixListener,
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, Instant},
};

use super::{LaunchWireWithoutWindowed, ONE, channel, instance, launch_wire_with};
use crate::backend::kvm::host::{
    serve,
    wire::{Call, LaunchWire},
};

#[test]
fn ordinary_launch_omits_keep_alive_so_older_hosts_still_decode_it() {
    let ordinary = launch_wire_with(false, false);
    let value = serde_json::to_value(&ordinary).expect("encodes");
    assert!(value.get("keep_alive").is_none(), "{value}");

    let text = serde_json::to_string(&ordinary).expect("encodes");
    assert!(
        serde_json::from_str::<LaunchWireWithoutWindowed>(&text).is_ok(),
        "older hosts must decode launches with keep_alive disabled"
    );

    let decoded: LaunchWire = serde_json::from_str(&text).expect("decodes");
    assert!(!decoded.keep_alive);
}

#[test]
fn keep_alive_launch_encodes_field_and_fails_closed_on_older_hosts() {
    let mut keep_alive = launch_wire_with(false, false);
    keep_alive.keep_alive = true;

    let value = serde_json::to_value(&keep_alive).expect("encodes");
    assert_eq!(value.get("keep_alive"), Some(&serde_json::json!(true)));

    let text = serde_json::to_string(&keep_alive).expect("encodes");
    assert!(
        serde_json::from_str::<LaunchWireWithoutWindowed>(&text).is_err(),
        "older hosts without keep_alive support must fail closed instead of silently killing after 30m"
    );

    let decoded: LaunchWire = serde_json::from_str(&text).expect("decodes");
    assert!(decoded.keep_alive);
}

#[test]
fn idle_ceiling_is_thirty_minutes_by_default_and_disabled_when_keep_alive() {
    assert_eq!(serve::idle_ceiling(false), Some(Duration::from_mins(30)));
    assert_eq!(serve::idle_ceiling(true), None);
}

#[test]
fn idle_watcher_sends_shutdown_when_enabled_and_is_skipped_when_keep_alive() {
    let directory = tempfile::tempdir().expect("tempdir");
    let socket = channel::socket_path(directory.path(), &instance(ONE));
    let listener = UnixListener::bind(&socket).expect("bind");
    listener
        .set_nonblocking(false)
        .expect("blocking listener for accept");

    assert!(serve::idle_ceiling(true).is_none());

    let activity = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    serve::watch_for_idleness(
        socket,
        activity,
        started,
        Duration::from_millis(30),
        Duration::from_millis(10),
    );
    let (stream, _) = listener.accept().expect("watcher connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    let mut reader = BufReader::new(stream);
    let call = channel::read_line::<Call>(&mut reader).expect("shutdown call");
    assert!(matches!(call, Call::Shutdown));
}
