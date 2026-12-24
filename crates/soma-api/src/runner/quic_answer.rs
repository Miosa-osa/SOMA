//! Sending one answer over HTTP/3.

use bytes::Bytes;

use crate::runner::{
    limits::{ANSWER_PIECE_BYTES, ANSWER_STALL_TIMEOUT},
    quic_request::{Piece, SendStream},
    service::{Runner, RunnerResponse},
    transport::{apply_headers, journaled::cut_short},
};

type Answered = h3::server::RequestStream<SendStream, Bytes>;

/// Sends the runner's answer, and journals the request once it is out.
///
/// A client that takes nothing for [`ANSWER_STALL_TIMEOUT`], the headers included, has its stream
/// reset, which lets go of what is left of the answer here and in `quinn`.
pub(crate) async fn answer(
    stream: &mut Answered,
    mut response: RunnerResponse,
    piece: &Piece,
    runner: &Runner,
) -> Result<(), h3::error::StreamError> {
    let mut head = http::Response::new(());
    *head.status_mut() = http::StatusCode::from_u16(response.status)
        .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
    apply_headers(head.headers_mut(), &response.headers);
    let entry = response.journal.take();
    let body = response.take_body();
    let mut rest = response.stream.take();
    let complete = response.complete.take();
    let sent = async {
        let mut whole = in_time(stream.send_response(head)).await?;
        if whole && (!body.is_empty() || rest.is_none()) {
            whole = send(stream, piece, body).await?;
        }
        if let Some(rest) = rest.as_mut() {
            while whole && let Some(chunk) = rest.recv().await {
                whole = send(stream, piece, chunk).await?;
            }
        }
        // A stream its producer cut short is reset rather than finished, as on TCP.
        if !whole || cut_short(complete.as_ref()) || !in_time(stream.finish()).await? {
            stream.stop_stream(h3::error::Code::H3_INTERNAL_ERROR);
        }
        Ok(())
    }
    .await;
    // Journaled once the answer is out, or once sending it failed: as on TCP, the request was
    // served either way.
    if let Some(entry) = entry {
        runner.journal().record(entry);
    }
    sent
}

/// Waits for the client to take what `sending` writes; `false` once it took none of it for too long.
async fn in_time(
    sending: impl Future<Output = Result<(), h3::error::StreamError>>,
) -> Result<bool, h3::error::StreamError> {
    match tokio::time::timeout(ANSWER_STALL_TIMEOUT, sending).await {
        Ok(sent) => sent.map(|()| true),
        Err(_elapsed) => Ok(false),
    }
}

/// Sends `bytes`, or answers `false` once the client took none of them for too long.
async fn send(
    stream: &mut Answered,
    piece: &Piece,
    mut bytes: Bytes,
) -> Result<bool, h3::error::StreamError> {
    loop {
        let next = bytes.split_to(bytes.len().min(ANSWER_PIECE_BYTES));
        piece.set(next.clone());
        let taken = in_time(stream.send_data(next)).await;
        piece.set(Bytes::new());
        if !taken? {
            return Ok(false);
        }
        if bytes.is_empty() {
            return Ok(true);
        }
    }
}
