//! A release asked once is carried out, however long the broker's other work keeps it waiting.

use std::os::fd::{AsRawFd, OwnedFd};

use super::{BRIEFLY, Slot, State, record, slot_of, state};
use crate::{
    MAX_FRAME, PeerIdentity, Reply,
    daemon::{custody::IN_FLIGHT, pacing::Permits, teardown::release_within},
    seqpacket_pair,
};

/// The reply of a release nothing keeps waiting.
pub(super) fn asked(state: &State, peer: PeerIdentity, slot: Slot) -> Reply {
    let (connection, _client) = seqpacket_pair().expect("pair");
    release_within(state, &connection, peer, slot, BRIEFLY).expect("nothing was in its way")
}

/// The next reply on `client`, waited for until the broker's end closes.
fn received(client: &OwnedFd) -> Option<Reply> {
    let mut frame = [0_u8; MAX_FRAME];
    // SAFETY: `frame` is a valid writable buffer of exactly the passed length.
    let read = unsafe {
        libc::recv(
            client.as_raw_fd(),
            frame.as_mut_ptr().cast(),
            frame.len(),
            0,
        )
    };
    let read = usize::try_from(read).expect("received");
    (read > 0).then(|| Reply::decode(&frame[..read]).expect("reply"))
}

/// Asks for one release, checks that it is answered incomplete while it waits, calls `clear`, and
/// returns once it ran to its end without a second answer.
fn outlasts(state: &State, peer: PeerIdentity, slot: Slot, clear: impl FnOnce()) {
    let (connection, client) = seqpacket_pair().expect("pair");
    std::thread::scope(|scope| {
        let serving = scope.spawn(move || {
            // The connection closes with this request, so the reads below always end.
            let connection = connection;
            release_within(state, &connection, peer, slot, BRIEFLY)
        });
        assert_eq!(
            received(&client),
            Some(Reply::Released { complete: false }),
            "the peer is answered while it still waits"
        );
        clear();
        assert_eq!(serving.join().expect("joined"), None);
    });
    assert_eq!(received(&client), None, "one request has one answer");
}

#[test]
fn a_release_that_outlasts_its_patience_is_still_carried_out_with_nobody_asking_again() {
    let root = tempfile::tempdir().expect("state");
    let mut state = state(root.path());
    state.teardowns = Permits::new(1, BRIEFLY);
    let recorded = record(4, 33);
    let slot = slot_of(&recorded);
    let owner = PeerIdentity::new(recorded.owner, 0, 1);
    let ledger = state.broker.ledger();
    ledger.record_assignment(&recorded).expect("assigned");

    // Every permit is taken.
    let turn = state.teardowns.acquire().expect("the only permit");
    outlasts(&state, owner, slot, || {
        assert_eq!(
            state.hold(slot, owner.uid(), BRIEFLY).map(|_| ()),
            Err(IN_FLIGHT),
            "the release keeps the bundle and its place until a permit comes free"
        );
        drop(turn);
    });

    // Another request holds the bundle, and releases it.
    assert!(matches!(state.hold(slot, owner.uid(), BRIEFLY), Ok(None)));
    outlasts(&state, owner, slot, || {
        // Already there where the teardown above could finish, which takes privilege.
        ledger.record_release(slot.0, slot.1).expect("release");
        state.settle(slot);
    });
    assert_eq!(
        asked(&state, owner, slot),
        Reply::Released { complete: true }
    );
}
