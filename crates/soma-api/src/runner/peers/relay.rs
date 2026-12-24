//! Handing an owner's answer on to the client that asked this runner for it.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Body;
use tokio::{sync::mpsc, time::Instant};

use crate::runner::body::sent_whole;

/// How many bytes a reader must take before it has a whole stall limit again: the piece a
/// download is held to by its owner.
const PIECE: usize = soma::MAX_FILE_BYTES;

/// Passes an answer's bytes to its reader; `true` only when the owner ended it cleanly and all of
/// it was passed on.
///
/// A reader may keep the answer waiting for `stall` in all over each [`PIECE`] it takes. The wait
/// is added up over the frames, so a reader that takes each one just in time is not one that
/// reads, while a large file may take as long as it needs. Past the limit the body is dropped,
/// which resets its stream: the owner stops producing, and the call's place and link are given up.
pub(super) async fn relay(
    mut body: impl Body<Data = Bytes> + Unpin,
    reader: &mpsc::Sender<Bytes>,
    stall: Duration,
) -> bool {
    let (mut left, mut taken) = (stall, 0);
    loop {
        match body.frame().await {
            Some(Ok(frame)) => {
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                let (length, began) = (data.len(), Instant::now());
                if reader.send_timeout(data, left).await.is_err() {
                    return false;
                }
                left = left.saturating_sub(began.elapsed());
                taken += length;
                if taken >= PIECE {
                    (left, taken) = (stall, 0);
                }
            }
            Some(Err(_)) => return false,
            None => return sent_whole(&body, http::Version::HTTP_2),
        }
    }
}

#[cfg(test)]
#[path = "relay_tests.rs"]
mod tests;
