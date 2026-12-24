//! Handing an owner's answer on to the client that asked this runner for it.

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Body;
use tokio::sync::mpsc;

use crate::runner::{body::sent_whole, unread::Stream};

/// Passes an answer's bytes to its reader; `true` only when the owner ended it cleanly and all of
/// it was passed on.
///
/// Each frame is counted among its tenant's unread answers, and waiting for room there is waiting
/// for the reader. A reader is held to the pace a download is held to by its owner (see
/// [`Stream::waiting`]), so one that takes each frame just in time is not one that reads, while a
/// large file may take as long as it needs. Past the limit the body is dropped, which resets its
/// stream: the owner stops producing, and the call's place and link are given up.
pub(super) async fn relay(
    mut body: impl Body<Data = Bytes> + Unpin,
    reader: &mpsc::Sender<Bytes>,
    unread: &Stream,
) -> bool {
    loop {
        match body.frame().await {
            Some(Ok(frame)) => {
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                let passed = async {
                    let (_, room) = unread.next(data.len()).await;
                    reader.send(room.keep(data)).await
                };
                if !matches!(unread.waiting(passed).await, Some(Ok(()))) {
                    return false;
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
