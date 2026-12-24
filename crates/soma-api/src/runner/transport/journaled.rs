//! The response body every runner answer is sent as over HTTP/1.1 and HTTP/2.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use tokio::sync::mpsc::Receiver;

use super::stall::Clock;
use crate::runner::{
    journal::{Entry, Journal},
    limits::ANSWER_PIECE_BYTES,
    service::RunnerResponse,
    unread::PIECE_COST,
};

/// A response body that journals its request once the body is gone.
///
/// Hyper drops the body after its last frame is written, or when the connection fails first, so
/// the journal entry is written strictly after the response left this process: the paperwork is
/// never on the request path (contract C4).
///
/// A streamed answer (server-sent events, a forwarded response) sends its first bytes, then
/// every chunk its producer sends, and ends when the producer drops its sender.
///
/// Hyper asks for the next piece only once the client has made room for the last one, so an
/// answer nobody reads stays here. Each piece is told to the clock of what sends the answer,
/// which gives the answer up when none is taken for too long (see `stall`).
#[derive(Default)]
pub struct JournaledBody {
    head: Bytes,
    /// The length of the allocation `head` is what is left of.
    whole: usize,
    stream: Option<Receiver<Bytes>>,
    /// The producer's word that it sent everything (see `RunnerResponse::complete`).
    complete: Option<Arc<AtomicBool>>,
    after: Option<(Journal, Entry)>,
    clock: Arc<Clock>,
}

impl JournaledBody {
    /// Takes the body, or the stream, out of `response`.
    pub(super) fn new(response: &mut RunnerResponse, after: Option<(Journal, Entry)>) -> Self {
        let head = response.take_body();
        Self {
            whole: head.len(),
            head,
            stream: response.stream.take(),
            complete: response.complete.take(),
            after,
            clock: Clock::current(),
        }
    }

    fn next(&mut self, context: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        while self.head.is_empty() {
            let Some(stream) = self.stream.as_mut() else {
                return Poll::Ready(None);
            };
            match stream.poll_recv(context) {
                Poll::Ready(Some(bytes)) => {
                    self.whole = bytes.len();
                    self.head = bytes;
                }
                // A producer that stopped before its last byte: an error makes hyper abort the
                // response, a reset on HTTP/2 and a closed connection on HTTP/1.1, where ending it
                // would hand the client a short body that reads as whole.
                Poll::Ready(None) if cut_short(self.complete.as_ref()) => {
                    self.complete = None;
                    return Poll::Ready(Some(Err(io::Error::other("the body was cut short"))));
                }
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => {
                    self.clock.has_none();
                    return Poll::Pending;
                }
            }
        }
        self.clock.handed_a_piece();
        let next = piece(self.head.len(), self.whole);
        Poll::Ready(Some(Ok(self.head.split_to(next))))
    }
}

/// How much of the `left` bytes of an allocation of `whole` is handed over next.
///
/// Over HTTP/2 a piece is let go as soon as the client has room for one byte of it, and hyper is
/// done with an answer whose last piece it has let go, though the rest of that piece waits in
/// `h2`. So the last byte goes on its own: until there is room for all before it, hyper still has
/// that one, and the clock runs. Not of an allocation that is no longer than what any piece costs;
/// a short end of a longer one would keep all of it.
fn piece(left: usize, whole: usize) -> usize {
    if left == 1 || whole <= PIECE_COST || left > ANSWER_PIECE_BYTES {
        left.min(ANSWER_PIECE_BYTES)
    } else {
        left - 1
    }
}

impl Body for JournaledBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.next(context)
            .map(|piece| piece.map(|piece| piece.map(Frame::data)))
    }

    fn is_end_stream(&self) -> bool {
        self.stream.is_none() && self.head.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        match self.stream {
            None => SizeHint::with_exact(self.head.len() as u64),
            Some(_) => SizeHint::default(),
        }
    }
}

impl Drop for JournaledBody {
    fn drop(&mut self) {
        self.clock.has_none();
        if let Some((journal, entry)) = self.after.take() {
            journal.record(entry);
        }
    }
}

/// Whether a stream that just ended was cut short by its producer.
pub(crate) fn cut_short(complete: Option<&Arc<AtomicBool>>) -> bool {
    complete.is_some_and(|complete| !complete.load(Ordering::Acquire))
}
