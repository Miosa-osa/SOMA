//! The QUIC stream of one HTTP/3 request, on `quinn` itself.
//!
//! `h3_quinn` accepts a request's stream as well, but keeps what `quinn` knows of its client: a
//! client that gives up on a request it has sent whole says so by stopping the answer, and
//! `h3_quinn` tells of that only once the answer is written. An accepted stream therefore comes
//! with its [`ClientLeft`], and with two halves that do for `h3` what `h3_quinn`'s do.

use std::{
    pin::{Pin, pin},
    sync::Arc,
    task::{Context, Poll, ready},
};

use bytes::{Buf, Bytes};
use h3::quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf};
use quinn::{ConnectionError, ReadError, VarInt, WriteError};

/// Ends once the client wants no answer any more: it stopped the answer, or its connection is
/// over. It also ends when the client has all of the answer.
pub(crate) type ClientLeft = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The wait for a connection's next request stream.
pub(super) type Accepting =
    Pin<Box<dyn Future<Output = Result<Accepted, ConnectionErrorIncoming>> + Send>>;

/// A request's stream as it was accepted.
pub(super) struct Accepted {
    pub(super) send: SendStream,
    pub(super) recv: RecvStream,
    pub(super) client_left: ClientLeft,
}

/// Waits for the next stream a client opens for a request.
pub(super) fn accepting(connection: quinn::Connection) -> Accepting {
    Box::pin(async move {
        let (send, recv) = connection.accept_bi().await.map_err(connection_error)?;
        let stopped = send.stopped();
        Ok(Accepted {
            send: SendStream {
                stream: send,
                writing: None,
            },
            recv: RecvStream(recv),
            client_left: Box::pin(async move {
                let _why = stopped.await;
            }),
        })
    })
}

/// The half of a request's stream its answer is sent on.
pub(crate) struct SendStream {
    stream: quinn::SendStream,
    writing: Option<WriteBuf<Bytes>>,
}

impl quic::SendStream<Bytes> for SendStream {
    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        if let Some(data) = self.writing.as_mut() {
            while data.has_remaining() {
                let written = Pin::new(&mut self.stream).poll_write(context, data.chunk());
                data.advance(ready!(written).map_err(write_error)?);
            }
        }
        self.writing = None;
        Poll::Ready(Ok(()))
    }

    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        // `h3` waits for `poll_ready` between two pieces.
        if self.writing.is_some() {
            return Err(StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::InternalError(
                    "a piece was sent before the last one was written".to_owned(),
                ),
            });
        }
        self.writing = Some(data.into());
        Ok(())
    }

    fn poll_finish(&mut self, _: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        Poll::Ready(self.stream.finish().map_err(unknown))
    }

    fn reset(&mut self, reset_code: u64) {
        let _ended = self.stream.reset(code(reset_code));
    }

    fn send_id(&self) -> StreamId {
        stream_id(self.stream.id())
    }
}

/// The half of a request's stream the request arrives on.
pub(crate) struct RecvStream(quinn::RecvStream);

impl quic::RecvStream for RecvStream {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        // The future holds nothing between two polls: what woke it is still there to be read.
        let chunk = ready!(pin!(self.0.read_chunk(usize::MAX, true)).poll(context));
        Poll::Ready(
            chunk
                .map(|chunk| chunk.map(|chunk| chunk.bytes))
                .map_err(read_error),
        )
    }

    fn stop_sending(&mut self, error_code: u64) {
        let _ended = self.0.stop(code(error_code));
    }

    fn recv_id(&self) -> StreamId {
        stream_id(self.0.id())
    }
}

fn code(code: u64) -> VarInt {
    VarInt::from_u64(code).unwrap_or(VarInt::MAX)
}

fn stream_id(id: quinn::StreamId) -> StreamId {
    StreamId::try_from(u64::from(id)).expect("a QUIC stream's id is below 2^62")
}

fn unknown(error: impl std::error::Error + Send + Sync + 'static) -> StreamErrorIncoming {
    StreamErrorIncoming::Unknown(Box::new(error))
}

fn connection_error(error: ConnectionError) -> ConnectionErrorIncoming {
    match error {
        ConnectionError::ApplicationClosed(close) => ConnectionErrorIncoming::ApplicationClose {
            error_code: close.error_code.into(),
        },
        ConnectionError::TimedOut => ConnectionErrorIncoming::Timeout,
        error => ConnectionErrorIncoming::Undefined(Arc::new(error)),
    }
}

fn read_error(error: ReadError) -> StreamErrorIncoming {
    match error {
        ReadError::Reset(code) => StreamErrorIncoming::StreamTerminated {
            error_code: code.into(),
        },
        ReadError::ConnectionLost(error) => StreamErrorIncoming::ConnectionErrorIncoming {
            connection_error: connection_error(error),
        },
        error => unknown(error),
    }
}

fn write_error(error: WriteError) -> StreamErrorIncoming {
    match error {
        WriteError::Stopped(code) => StreamErrorIncoming::StreamTerminated {
            error_code: code.into(),
        },
        WriteError::ConnectionLost(error) => StreamErrorIncoming::ConnectionErrorIncoming {
            connection_error: connection_error(error),
        },
        error => unknown(error),
    }
}
