//! A release asked once is carried out, however long the broker's other work keeps it waiting.

use std::{
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::mpsc,
    time::Duration,
};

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

/// Longer than anything here takes, so that what never comes fails a test instead of holding it.
const NEVER: Duration = Duration::from_secs(20);

/// The next reply on `client`, waited for until the broker's end closes.
fn received(client: &UnixStream) -> Result<Option<Reply>, &'static str> {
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
    let read = usize::try_from(read).map_err(|_| "neither an answer nor the end")?;
    Ok((read > 0).then(|| Reply::decode(&frame[..read]).expect("reply")))
}

/// Asks for one release, checks that it is answered incomplete and its connection ended while it
/// waits, calls `clear`, and returns once it ran to its end.
fn outlasts(state: &State, peer: PeerIdentity, slot: Slot, clear: impl FnOnce()) {
    let (connection, client) = seqpacket_pair().expect("pair");
    let client = UnixStream::from(client);
    client.set_read_timeout(Some(NEVER)).expect("limit");
    std::thread::scope(|scope| {
        let serving = scope.spawn(move || {
            let connection = connection;
            release_within(state, &connection, peer, slot, BRIEFLY)
        });
        let answers = [received(&client), received(&client)];
        clear();
        assert_eq!(
            answers,
            [Ok(Some(Reply::Released { complete: false })), Ok(None)],
            "the peer is answered once, and its next request would not go unread"
        );
        assert_eq!(serving.join().expect("joined"), None);
    });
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
        let state = &state;
        // Asked again meanwhile, on a new connection, it is answered and leaves nothing behind.
        std::thread::scope(|scope| {
            let (answer, repeated) = mpsc::channel();
            scope.spawn(move || {
                let (connection, _client) = seqpacket_pair().expect("pair");
                let reply = release_within(state, &connection, owner, slot, BRIEFLY);
                answer.send(reply).expect("waited for");
            });
            let repeated = repeated.recv_timeout(NEVER);
            drop(turn);
            assert_eq!(repeated, Ok(Some(Reply::Released { complete: false })));
        });
    });

    // Another request holds the bundle, and releases it. A release another peer asked for, which
    // may be refused, does not stand in for the owner's.
    let _stranger = state.releasing(slot, owner.uid() + 1).expect("marked");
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
