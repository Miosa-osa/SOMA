//! The QUIC streams `h3` reads, with their framing checked first.
//!
//! `h3` reads a stream through the [`quic::RecvStream`] it is given. This module gives it one
//! that follows the stream's frames as [`FrameBoundaries`] describes, so that `h3` never meets an
//! empty DATA frame, never sees a request stream end inside a frame, and never holds more of any
//! stream it reads than the frame bound. The two QPACK streams it does not read at all: what they
//! hold is bounded by the connection's receive window (`QUIC_WINDOW_WITHOUT_A_KEY_BYTES`).

use std::{
    fmt,
    pin::Pin,
    task::{Context, Poll, ready},
};

use bytes::Bytes;
use h3::{
    error::{Code, StreamError},
    quic::{self, StreamErrorIncoming, StreamId, WriteBuf},
};

use crate::runner::{
    limits::HEADER_READ_TIMEOUT,
    quic_frames::{FrameBoundaries, Refused},
    quic_request::{self, SendStream},
};

/// Both directions of one request stream, until its headers have been read: a request that has
/// its headers is split.
pub(crate) struct BidiStream {
    send: SendStream,
    recv: RecvStream,
    headers_due: Pin<Box<tokio::time::Sleep>>,
}

impl BidiStream {
    pub(crate) fn new(send: SendStream, recv: quic_request::RecvStream) -> Self {
        Self {
            send,
            recv: RecvStream::new(recv, FrameBoundaries::request()),
            headers_due: Box::pin(tokio::time::sleep(HEADER_READ_TIMEOUT)),
        }
    }
}

impl quic::BidiStream<Bytes> for BidiStream {
    type SendStream = SendStream;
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

    /// A request refused before its headers have been read, or whose headers did not arrive in
    /// time, is reset here: `h3` would finish it, which reads as an answer with nothing in it.
    fn poll_data(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        // Looked at first, so that frames which are not headers do not put the time off.
        if self.recv.end.is_none() && self.headers_due.as_mut().poll(context).is_ready() {
            self.recv.refuse(Code::H3_REQUEST_INCOMPLETE);
        }
        let polled = self.recv.poll_data(context);
        if let Some(End::Refused(code)) = self.recv.end {
            quic::SendStream::<Bytes>::reset(&mut self.send, code.value());
        }
        polled
    }

    fn stop_sending(&mut self, error_code: u64) {
        self.recv.stop_sending(error_code);
    }

    fn recv_id(&self) -> StreamId {
        self.recv.recv_id()
    }
}

/// How a stream ended.
#[derive(Clone, Copy)]
enum End {
    /// The client finished it between two frames.
    Finished,
    /// The client finished it inside a frame, sent a frame that is not accepted, or sent no
    /// headers in time, which this code names.
    Refused(Code),
}

/// Why reading a stream failed when the client's bytes were refused.
#[derive(Debug)]
struct RefusedStream(Code);

impl fmt::Display for RefusedStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "the stream's frames are refused: {}", self.0)
    }
}

impl std::error::Error for RefusedStream {}

/// The code a request stream is reset with after reading its body failed with `error`.
pub(crate) fn reset_code(error: &StreamError) -> Code {
    match error {
        StreamError::Undefined { 0: cause, .. } => cause
            .downcast_ref::<RefusedStream>()
            .map_or(Code::H3_REQUEST_INCOMPLETE, |refused| refused.0),
        _ => Code::H3_REQUEST_INCOMPLETE,
    }
}

/// The receiving half of a stream: the client's bytes, with their framing checked.
pub(crate) struct RecvStream<S = quic_request::RecvStream> {
    stream: S,
    frames: FrameBoundaries,
    /// Bytes that arrived and have not been followed yet.
    arrived: Bytes,
    end: Option<End>,
}

impl<S> RecvStream<S> {
    pub(crate) const fn new(stream: S, frames: FrameBoundaries) -> Self {
        Self {
            stream,
            frames,
            arrived: Bytes::new(),
            end: None,
        }
    }
}

impl<S: quic::RecvStream> RecvStream<S> {
    /// Ends the stream: what is still in flight is not wanted, and what has arrived is let go.
    fn refuse(&mut self, code: Code) {
        self.arrived = Bytes::new();
        self.stream.stop_sending(code.value());
        self.end = Some(End::Refused(code));
    }
}

impl<S: quic::RecvStream<Buf = Bytes>> quic::RecvStream for RecvStream<S> {
    type Buf = Bytes;

    /// The next bytes; `None` only once the client has finished the stream between two frames.
    fn poll_data(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        loop {
            match self.end {
                Some(End::Finished) => return Poll::Ready(Ok(None)),
                Some(End::Refused(code)) => {
                    return Poll::Ready(Err(StreamErrorIncoming::Unknown(Box::new(
                        RefusedStream(code),
                    ))));
                }
                None => {}
            }
            // Neither this loop nor the one `h3` calls it in waits while bytes are there.
            let turn = ready!(tokio::task::coop::poll_proceed(context));
            let refused = match self.frames.next(&mut self.arrived) {
                Ok(Some(piece)) => {
                    turn.made_progress();
                    return Poll::Ready(Ok(Some(piece)));
                }
                Ok(None) if !self.arrived.is_empty() => {
                    turn.made_progress();
                    continue;
                }
                Ok(None) => match ready!(self.stream.poll_data(context))? {
                    Some(chunk) => {
                        turn.made_progress();
                        self.arrived = chunk;
                        continue;
                    }
                    None if self.frames.may_end() => {
                        self.end = Some(End::Finished);
                        continue;
                    }
                    None => Code::H3_REQUEST_INCOMPLETE,
                },
                Err(Refused::Unframed) => Code::H3_FRAME_ERROR,
                Err(Refused::TooLong | Refused::TooMany) => Code::H3_EXCESSIVE_LOAD,
            };
            self.refuse(refused);
        }
    }

    fn stop_sending(&mut self, error_code: u64) {
        self.stream.stop_sending(error_code);
    }

    fn recv_id(&self) -> StreamId {
        self.stream.recv_id()
    }
}
