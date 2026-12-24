//! The answers the transport gives before a request reaches the runner: a body that was too
//! large or too slow to arrive, or that the body budget had no room for. All are refused before
//! any stage ran, so all carry a `Server-Timing` header of zeroes, as every answer carries the
//! header.

use bytes::{Bytes, BytesMut};

use crate::runner::{
    body::sent_whole,
    public_wire,
    service::{BodyRoom, RunnerResponse, Unkept},
};

/// Reads a request body whole, up to `limit`, charging `room` for each piece as it arrives; a
/// body that is too long, or that there is no room for, is answered instead of read to its end.
pub(super) async fn read_whole<B>(
    mut body: B,
    version: http::Version,
    limit: usize,
    room: &mut BodyRoom,
) -> Result<Bytes, Box<RunnerResponse>>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
{
    use http_body_util::BodyExt as _;
    let mut whole = BytesMut::new();
    while let Some(frame) = body.frame().await {
        // A body that broke off cannot be answered at all; this is what it always got.
        let frame = frame.map_err(|_| Box::new(payload_too_large()))?;
        if let Some(piece) = frame.data_ref() {
            room.keep(&mut whole, piece, limit)
                .map_err(|why| Box::new(unkept(why)))?;
        }
    }
    if !sent_whole(&body, version) {
        return Err(Box::new(payload_too_large()));
    }
    Ok(whole.freeze())
}

/// The answer to a body one of whose pieces was not kept.
pub(crate) fn unkept(why: Unkept) -> RunnerResponse {
    match why {
        Unkept::TooLarge => payload_too_large(),
        Unkept::NoRoom => no_room(),
    }
}

/// `429 runtime_busy`, as the admission cap answers: this runner is holding as many body bytes
/// as it will, for everyone or for this tenant, and the caller retries at once or elsewhere
/// instead of waiting here for room.
fn no_room() -> RunnerResponse {
    let mut response = payload_too_large();
    response.status = 429;
    response.headers.push(("retry-after", "0".to_owned()));
    response.body = public_wire::refusal("runtime_busy");
    response
}

pub(crate) fn request_timeout() -> RunnerResponse {
    let mut response = payload_too_large();
    response.status = 408;
    response.body = public_wire::refusal("request_timeout");
    response
}

pub(crate) fn payload_too_large() -> RunnerResponse {
    RunnerResponse {
        status: 413,
        // Refused before any stage ran, but every answer carries the header all the same.
        headers: vec![(
            "server-timing",
            "auth;dur=0.000,pool;dur=0.000,exec;dur=0.000".to_owned(),
        )],
        body: public_wire::refusal("payload_too_large"),
        room: None,
        stream: None,
        journal: None,
        tunnel: None,
        complete: None,
    }
}
