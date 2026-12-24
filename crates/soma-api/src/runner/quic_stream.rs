//! The QUIC connection handed to `h3`, with each request stream's framing checked first.
//!
//! `h3` reads a request stream through the [`quic::RecvStream`] it is given. This module gives
//! it one that follows the stream's frames as [`FrameBoundaries`] describes, so that `h3` never
//! meets an empty DATA frame and never sees a stream end inside a frame. Everything else is
//! `h3_quinn`'s, passed through.

use std::{
    collections::VecDeque,
    io,
    task::{Context, Poll, ready},
};

use bytes::Bytes;
use h3::{
    error::Code,
    quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf},
};

use crate::runner::quic_frames::FrameBoundaries;

type QuinnSend = h3_quinn::SendStream<Bytes>;

/// A client's QUIC connection, as `h3` is given it.
pub(crate) struct Connection(h3_quinn::Connection);

impl Connection {
    pub(crate) fn new(connection: quinn::Connection) -> Self {
        Self(h3_quinn::Connection::new(connection))
    }
}

impl quic::Connection<Bytes> for Connection {
    type RecvStream = h3_quinn::RecvStream;
    type OpenStreams = Opener;

    fn poll_accept_recv(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Self::RecvStream, ConnectionErrorIncoming>> {
        quic::Connection::<Bytes>::poll_accept_recv(&mut self.0, context)
    }

    fn poll_accept_bidi(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, ConnectionErrorIncoming>> {
        let stream = ready!(quic::Connection::<Bytes>::poll_accept_bidi(
            &mut self.0,
            context
        ))?;
        Poll::Ready(Ok(BidiStream::checked(stream)))
    }

    fn opener(&self) -> Self::OpenStreams {
        Opener(quic::Connection::<Bytes>::opener(&self.0))
    }
}

impl quic::OpenStreams<Bytes> for Connection {
    type BidiStream = BidiStream;
    type SendStream = QuinnSend;

    fn poll_open_bidi(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        let stream = ready!(quic::OpenStreams::<Bytes>::poll_open_bidi(
            &mut self.0,
            context
        ))?;
        Poll::Ready(Ok(BidiStream::checked(stream)))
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

/// Opens streams on a [`Connection`].
pub(crate) struct Opener(h3_quinn::OpenStreams);

impl quic::OpenStreams<Bytes> for Opener {
    type BidiStream = BidiStream;
    type SendStream = QuinnSend;

    fn poll_open_bidi(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        let stream = ready!(quic::OpenStreams::<Bytes>::poll_open_bidi(
            &mut self.0,
            context
        ))?;
        Poll::Ready(Ok(BidiStream::checked(stream)))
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

/// Both directions of one request stream.
pub(crate) struct BidiStream {
    send: QuinnSend,
    recv: RecvStream,
}

impl BidiStream {
    fn checked(stream: h3_quinn::BidiStream<Bytes>) -> Self {
        let (send, recv) = quic::BidiStream::split(stream);
        Self {
            send,
            recv: RecvStream {
                stream: recv,
                frames: FrameBoundaries::default(),
                passed: VecDeque::new(),
                end: None,
            },
        }
    }
}

impl quic::BidiStream<Bytes> for BidiStream {
    type SendStream = QuinnSend;
    type RecvStream = RecvStream;

    fn split(self) -> (Self::SendStream, Self::RecvStream) {
        (self.send, self.recv)
    }
}

impl quic::SendStream<Bytes> for BidiStream {
    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.send.poll_ready(context)
    }

    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        self.send.send_data(data)
    }

    fn poll_finish(&mut self, context: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.send.poll_finish(context)
    }

    fn reset(&mut self, reset_code: u64) {
        self.send.reset(reset_code);
    }

    fn send_id(&self) -> StreamId {
        self.send.send_id()
    }
}

impl quic::RecvStream for BidiStream {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        self.recv.poll_data(context)
    }

    fn stop_sending(&mut self, error_code: u64) {
        self.recv.stop_sending(error_code);
    }

    fn recv_id(&self) -> StreamId {
        self.recv.recv_id()
    }
}

/// How a request stream ended.
#[derive(Clone, Copy)]
enum End {
    /// The client finished it between two frames.
    Finished,
    /// The client finished it inside a frame, or sent a frame that cannot be followed.
    Malformed,
}

/// The receiving half of a request stream: the client's bytes, with their framing checked.
pub(crate) struct RecvStream {
    stream: h3_quinn::RecvStream,
    frames: FrameBoundaries,
    /// Bytes followed and not yet taken by `h3`.
    passed: VecDeque<Bytes>,
    end: Option<End>,
}

impl quic::RecvStream for RecvStream {
    type Buf = Bytes;

    /// The next bytes; `None` only once the client has finished the stream between two frames.
    fn poll_data(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        loop {
            if let Some(bytes) = self.passed.pop_front() {
                return Poll::Ready(Ok(Some(bytes)));
            }
            match self.end {
                Some(End::Finished) => return Poll::Ready(Ok(None)),
                Some(End::Malformed) => {
                    return Poll::Ready(Err(StreamErrorIncoming::Unknown(Box::new(
                        io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "the request stream does not end where its frames do",
                        ),
                    ))));
                }
                None => {}
            }
            match ready!(self.stream.poll_data(context))? {
                Some(chunk) => {
                    if self.frames.follow(chunk, &mut self.passed).is_err() {
                        self.end = Some(End::Malformed);
                    }
                }
                None if self.frames.between_frames() => self.end = Some(End::Finished),
                None => self.end = Some(End::Malformed),
            }
        }
    }

    fn stop_sending(&mut self, error_code: u64) {
        self.stream.stop_sending(error_code);
    }

    fn recv_id(&self) -> StreamId {
        self.stream.recv_id()
    }
}
