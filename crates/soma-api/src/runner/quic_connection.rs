//! The QUIC connection handed to `h3`.
//!
//! It accepts the client's requests on `quinn` itself, so that whoever serves one can be told that
//! its client left, and gives `h3` each stream it reads with its framing checked, as `quic_stream`
//! describes. Everything else is `h3_quinn`'s, passed through.

use std::{
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, ready},
};

use bytes::Bytes;
use h3::{
    error::Code,
    quic::{self, ConnectionErrorIncoming, StreamErrorIncoming},
};

use crate::runner::{
    quic_frames::FrameBoundaries,
    quic_request::{Accepting, Client, Piece, accepting},
    quic_stream::{BidiStream, RecvStream},
};

/// A client's QUIC connection, as `h3` is given it.
pub(crate) struct Connection {
    requests: quinn::Connection,
    /// Accepts the client's other streams and opens this side's.
    others: h3_quinn::Connection,
    accepting: Option<Accepting>,
    last_accepted: LastAccepted,
}

/// The client of the request stream accepted last, for whoever serves it.
///
/// `h3` hands a request on without the stream it came on, but it hands on the one it has just
/// accepted, before it accepts another.
#[derive(Clone, Default)]
pub(crate) struct LastAccepted(Arc<Mutex<Option<Client>>>);

impl LastAccepted {
    fn held(&self) -> MutexGuard<'_, Option<Client>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn take(&self) -> Client {
        let last = self.held().take();
        last.unwrap_or_else(|| Client {
            left: Box::pin(std::future::pending()),
            piece: Piece::default(),
        })
    }
}

impl Connection {
    pub(crate) fn new(connection: quinn::Connection) -> Self {
        Self {
            others: h3_quinn::Connection::new(connection.clone()),
            requests: connection,
            accepting: None,
            last_accepted: LastAccepted::default(),
        }
    }

    pub(crate) fn last_accepted(&self) -> LastAccepted {
        self.last_accepted.clone()
    }
}

impl quic::Connection<Bytes> for Connection {
    type RecvStream = RecvStream<h3_quinn::RecvStream>;
    type OpenStreams = Opener;

    fn poll_accept_recv(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Self::RecvStream, ConnectionErrorIncoming>> {
        let stream = ready!(quic::Connection::<Bytes>::poll_accept_recv(
            &mut self.others,
            context
        ))?;
        Poll::Ready(Ok(RecvStream::new(
            stream,
            FrameBoundaries::unidirectional(),
        )))
    }

    fn poll_accept_bidi(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, ConnectionErrorIncoming>> {
        let accepting = self
            .accepting
            .get_or_insert_with(|| accepting(self.requests.clone()));
        let accepted = ready!(accepting.as_mut().poll(context));
        self.accepting = None;
        let accepted = accepted?;
        *self.last_accepted.held() = Some(accepted.client);
        Poll::Ready(Ok(BidiStream::new(accepted.send, accepted.recv)))
    }

    fn opener(&self) -> Self::OpenStreams {
        Opener(quic::Connection::<Bytes>::opener(&self.others))
    }
}

/// Opens this side's streams on a [`Connection`]. None of them is a request's: only a client
/// opens those.
pub(crate) struct Opener(h3_quinn::OpenStreams);

fn no_request_of_ours() -> StreamErrorIncoming {
    StreamErrorIncoming::Unknown(Box::new(io::Error::other(
        "a server opens no request stream",
    )))
}

impl quic::OpenStreams<Bytes> for Connection {
    type BidiStream = BidiStream;
    type SendStream = h3_quinn::SendStream<Bytes>;

    fn poll_open_bidi(
        &mut self,
        _: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        Poll::Ready(Err(no_request_of_ours()))
    }

    fn poll_open_send(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        quic::OpenStreams::<Bytes>::poll_open_send(&mut self.others, context)
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        quic::OpenStreams::<Bytes>::close(&mut self.others, code, reason);
    }
}

impl quic::OpenStreams<Bytes> for Opener {
    type BidiStream = BidiStream;
    type SendStream = h3_quinn::SendStream<Bytes>;

    fn poll_open_bidi(
        &mut self,
        _: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        Poll::Ready(Err(no_request_of_ours()))
    }

    fn poll_open_send(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        quic::OpenStreams::<Bytes>::poll_open_send(&mut self.0, context)
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        quic::OpenStreams::<Bytes>::close(&mut self.0, code, reason);
    }
}
