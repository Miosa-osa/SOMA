//! The window table's own rules, through the runner's sandbox ids.

use std::time::{Duration, Instant};

use super::{Opening, Window, Windows, valid_window_id};
use crate::runner::ids::SandboxId;

fn sandbox() -> SandboxId {
    SandboxId::mint('a')
}

fn window(id: &str, lasting: Duration) -> Window {
    Window {
        id: id.to_owned(),
        dns: true,
        expires: Instant::now() + lasting,
        opening: false,
    }
}

#[test]
fn a_window_is_opened_once_and_the_same_id_is_the_same_window() {
    let windows = Windows::default();
    let id = sandbox();
    windows.created(&id, "denied", true);

    assert_eq!(
        windows.begin_open(&id, window("w1", Duration::from_secs(30))),
        Opening::Fresh
    );
    // A second call while the first is still being opened must not be answered as done.
    assert_eq!(
        windows.begin_open(&id, window("w1", Duration::from_secs(30))),
        Opening::InFlight
    );
    windows.opened(&id, "w1");
    let Opening::Already(open) = windows.begin_open(&id, window("w1", Duration::from_secs(99)))
    else {
        panic!("the same id is the same window");
    };
    // And it extends nothing: the second request's longer ttl is ignored.
    assert!(open.expires < Instant::now() + Duration::from_secs(40));
}

#[test]
fn a_second_window_is_refused_while_one_is_open() {
    let windows = Windows::default();
    let id = sandbox();
    windows.created(&id, "denied", true);
    assert_eq!(
        windows.begin_open(&id, window("w1", Duration::from_secs(30))),
        Opening::Fresh
    );
    windows.opened(&id, "w1");

    assert!(matches!(
        windows.begin_open(&id, window("w2", Duration::from_secs(30))),
        Opening::Conflict(open) if open.id == "w1"
    ));
    windows.closed(&id);
    assert_eq!(
        windows.begin_open(&id, window("w2", Duration::from_secs(30))),
        Opening::Fresh
    );
}

#[test]
fn an_expired_window_is_found_for_closing_and_a_live_one_is_not() {
    let windows = Windows::default();
    let (gone, live, never_opened) = (sandbox(), sandbox(), sandbox());
    for id in [&gone, &live, &never_opened] {
        windows.created(id, "denied", true);
    }
    windows.begin_open(&gone, window("w", Duration::ZERO));
    windows.begin_open(&live, window("w", Duration::from_mins(5)));
    let now = Instant::now() + Duration::from_millis(1);

    assert_eq!(windows.expired(now), vec![gone.clone()]);
    // A window that never finished opening is closed the same way once it runs out.
    windows.opened(&gone, "w");
    windows.closed(&gone);
    assert!(windows.expired(now).is_empty());
}

#[test]
fn only_sandboxes_created_windowed_are_known_as_windowed() {
    let windows = Windows::default();
    let (windowed, plain, plain_named) = (sandbox(), sandbox(), sandbox());
    windows.created(&windowed, "denied", true);
    windows.created(&plain_named, "denied", false);

    assert!(windows.is_windowed(&windowed));
    assert!(!windows.is_windowed(&plain));
    assert!(
        !windows.is_windowed(&plain_named),
        "a named denied sandbox is not windowed"
    );
    assert_eq!(windows.base(&plain_named), Some("denied"));
    assert_eq!(windows.base(&plain), None);
    windows.forget(&windowed);
    assert!(!windows.is_windowed(&windowed));
}

#[test]
fn a_window_id_is_short_and_plain() {
    assert!(valid_window_id("0b9f2a4e-1c3d-4e5f-8a7b-9c0d1e2f3a4b"));
    assert!(valid_window_id("call_17.retry-2"));
    for bad in ["", "has space", "a/b", "line\nbreak", "ü", &"x".repeat(65)] {
        assert!(!valid_window_id(bad), "{bad:?}");
    }
}

/// The loopback listener records the network after a launch that may be a replay, so naming it
/// again must not drop the window that is still to be closed.
#[test]
fn naming_the_network_again_keeps_the_window_that_is_open() {
    let windows = Windows::default();
    let id = sandbox();
    windows.created(&id, "denied", true);
    windows.begin_open(&id, window("w1", Duration::ZERO));
    windows.opened(&id, "w1");

    windows.created(&id, "denied", true);
    assert_eq!(windows.expired(Instant::now()), vec![id]);
}
