//! The framing of one HTTP/3 stream, followed as its bytes arrive and bounded before `h3` sees it.
//!
//! `h3` 0.0.8 has two faults a client can reach with the bytes it sends, and both are settled
//! here, because the bytes are hostile input.
//!
//! It answers `None` from `recv_data` for three different things: the end of the stream, a DATA
//! frame with no payload, and a stream the client finished part of the way through a DATA frame.
//! Nothing public tells them apart, and asking it for the next frame in the third case trips an
//! assertion, which ends the process under `panic = "abort"`. So a DATA frame with no payload is
//! taken out of the stream, and a stream that ends inside a frame is reported as a failure by the
//! receive stream that owns this state, never as an end. What is left for `recv_data` to mean by
//! `None` is the end of the body.
//!
//! It also keeps every byte of a frame other than DATA until the whole of it is there, whatever
//! length the frame declares, and it does so before the request has a key to check. So such a
//! frame is gathered here instead, up to [`MAX_FRAME_BYTES`], and handed over whole; a longer one
//! is refused at its header. `h3` then never waits for the rest of a frame, on any stream. The
//! same holds only while both agree where a frame ends, and `h3` reads the frames that carry one
//! identifier by the identifier and not by their length: one whose payload is anything else is
//! refused as well.
//!
//! Nor does `h3` ever rest between frames that mean nothing to it. A frame of a type it does not
//! know is therefore taken out as an empty DATA frame is, and a request stream may carry only
//! [`MAX_EMPTY_FRAMES`] of the two in a row. A control stream may carry any number, because some
//! clients send a hint there for every request; it is followed a few at a time, so that whoever
//! else has work for the thread gets it.
//!
//! Only the framing of RFC 9114 sections 6.2 and 7.1 is read: the type of a unidirectional
//! stream, and for each frame a type, a length, and that many bytes. Every byte of any other frame
//! is passed on unchanged and in order.

use bytes::{Bytes, BytesMut};

use crate::runner::limits::MAX_HEADER_BYTES;

/// The longest payload of a frame other than DATA. The largest one a client has reason to send is
/// a header block, whose fields may be no longer than this once decoded.
const MAX_FRAME_BYTES: u64 = MAX_HEADER_BYTES as u64;

/// The longest piece of a DATA payload handed on at once. The transport can hold a whole flow
/// control window in one piece, and what is queued behind this is counted in pieces.
const MAX_PIECE_BYTES: usize = 64 * 1024;

/// The most frames without a byte of the body that a request stream may carry in a row, and the
/// most that any stream is followed past at once.
const MAX_EMPTY_FRAMES: usize = 64;

/// The unidirectional stream type whose content is frames; every other type `h3` either drops or
/// never reads.
const CONTROL_STREAM: u64 = 0x00;

/// The DATA frame type.
const DATA: u64 = 0x00;
const CANCEL_PUSH: u64 = 0x03;
const PUSH_PROMISE: u64 = 0x05;
const GOAWAY: u64 = 0x07;
const MAX_PUSH_ID: u64 = 0x0d;

/// The WebTransport stream marker, which carries no length and is never negotiated here.
const WEBTRANSPORT_STREAM: u64 = 0x41;

/// Why a stream is not followed any further.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Refused {
    /// A frame whose length or payload is not what its type says.
    Unframed,
    /// A frame other than DATA that is longer than [`MAX_FRAME_BYTES`].
    TooLong,
    /// More than [`MAX_EMPTY_FRAMES`] of them.
    TooMany,
}

/// What the next byte of a stream belongs to.
#[derive(Debug)]
enum At {
    /// The type a unidirectional stream begins with.
    StreamType,
    /// A frame's header.
    Header,
    /// The payload of a frame other than DATA, gathered behind its header.
    Gathered {
        kind: u64,
        frame: BytesMut,
        payload: usize,
        whole: usize,
    },
    /// The payload of a DATA frame, with how much of it has not arrived.
    Data(u64),
    /// The payload of a frame that is taken out, with how much of it has not arrived.
    Dropped(u64),
    /// A stream that is not made of frames.
    Unframed,
}

/// Where a stream stands between and inside its frames.
#[derive(Debug)]
pub(crate) struct FrameBoundaries {
    /// The bytes of a stream type or frame header that is not complete yet: at most two
    /// variable-length integers of eight bytes each.
    header: Vec<u8>,
    at: At,
    /// Whether this is a request's stream.
    request: bool,
    /// The frames taken out since the last byte of a body.
    dropped: usize,
}

impl FrameBoundaries {
    /// A request stream, which begins with a frame.
    pub(crate) const fn request() -> Self {
        Self {
            header: Vec::new(),
            at: At::Header,
            request: true,
            dropped: 0,
        }
    }

    /// A stream only the client sends on, which begins with its type.
    pub(crate) const fn unidirectional() -> Self {
        Self {
            header: Vec::new(),
            at: At::StreamType,
            request: false,
            dropped: 0,
        }
    }

    /// Takes the next piece the stream keeps off the front of `chunk`; `None` once `chunk` is
    /// used up and what it ended with is still incomplete, or once enough has been taken out for
    /// one call and `chunk` is to be brought again.
    ///
    /// # Errors
    ///
    /// Returns why the stream cannot be followed or a frame of it is not accepted.
    pub(crate) fn next(&mut self, chunk: &mut Bytes) -> Result<Option<Bytes>, Refused> {
        let mut most = MAX_EMPTY_FRAMES;
        while !chunk.is_empty() && most > 0 {
            match &mut self.at {
                At::Dropped(left) => {
                    let most = usize::try_from(*left).unwrap_or(usize::MAX);
                    let gone = chunk.split_to(most.min(chunk.len()));
                    *left = left.saturating_sub(u64::try_from(gone.len()).unwrap_or(u64::MAX));
                    if *left == 0 {
                        self.at = At::Header;
                    }
                }
                At::Unframed => return Ok(Some(chunk.split_to(chunk.len().min(MAX_PIECE_BYTES)))),
                At::Data(left) => {
                    let most = usize::try_from(*left).unwrap_or(usize::MAX);
                    let piece = chunk.split_to(most.min(chunk.len()).min(MAX_PIECE_BYTES));
                    *left = left.saturating_sub(u64::try_from(piece.len()).unwrap_or(u64::MAX));
                    if *left == 0 {
                        self.at = At::Header;
                    }
                    return Ok(Some(piece));
                }
                At::Gathered {
                    kind,
                    frame,
                    payload,
                    whole,
                } => {
                    let missing = whole.saturating_sub(frame.len());
                    frame.extend_from_slice(&chunk.split_to(missing.min(chunk.len())));
                    if frame.len() < *whole {
                        continue;
                    }
                    let agreed = holds_what_it_says(*kind, &frame[*payload..]);
                    let frame = std::mem::take(frame).freeze();
                    self.at = At::Header;
                    return if agreed {
                        Ok(Some(frame))
                    } else {
                        Err(Refused::Unframed)
                    };
                }
                At::StreamType => {
                    self.header.push(chunk.split_to(1)[0]);
                    if let Some((kind, _)) = variable_integer(&self.header) {
                        self.at = if kind == CONTROL_STREAM {
                            At::Header
                        } else {
                            At::Unframed
                        };
                        return Ok(Some(std::mem::take(&mut self.header).into()));
                    }
                }
                At::Header => {
                    self.header.push(chunk.split_to(1)[0]);
                    if let Some((kind, length)) = header(&self.header) {
                        if let Some(piece) = self.begin(kind, length)? {
                            return Ok(Some(piece));
                        }
                        most -= 1;
                    }
                }
            }
        }
        Ok(None)
    }

    /// Begins the frame whose header is complete, and returns what can be passed on already.
    fn begin(&mut self, kind: u64, length: u64) -> Result<Option<Bytes>, Refused> {
        let header = std::mem::take(&mut self.header);
        if kind == WEBTRANSPORT_STREAM {
            return Err(Refused::Unframed);
        }
        if kind == DATA {
            if length == 0 {
                return self.take_out(0);
            }
            self.dropped = 0;
            self.at = At::Data(length);
            return Ok(Some(header.into()));
        }
        if length > MAX_FRAME_BYTES {
            return Err(Refused::TooLong);
        }
        // What is above them `h3` has no use for; the ones among them that it does not know are
        // those of HTTP/2, which it refuses.
        if kind > MAX_PUSH_ID || matches!(kind, 0x0a..=0x0c) {
            return self.take_out(length);
        }
        if length == 0 {
            return if holds_what_it_says(kind, &[]) {
                Ok(Some(header.into()))
            } else {
                Err(Refused::Unframed)
            };
        }
        let payload = header.len();
        self.at = At::Gathered {
            kind,
            frame: header.as_slice().into(),
            payload,
            whole: payload + usize::try_from(length).map_err(|_| Refused::TooLong)?,
        };
        Ok(None)
    }

    /// Begins a frame of `length` bytes that is not passed on.
    fn take_out(&mut self, length: u64) -> Result<Option<Bytes>, Refused> {
        self.dropped = self.dropped.saturating_add(1);
        if self.request && self.dropped > MAX_EMPTY_FRAMES {
            return Err(Refused::TooMany);
        }
        if length > 0 {
            self.at = At::Dropped(length);
        }
        Ok(None)
    }

    /// Whether the stream stands where it may end.
    pub(crate) fn may_end(&self) -> bool {
        self.header.is_empty() && matches!(self.at, At::StreamType | At::Header | At::Unframed)
    }
}

/// Whether `payload` ends where `h3` stops reading it, for the frames `h3` reads by content: with
/// less than one identifier it would wait for more of a frame that is over, and with more it
/// would read the rest as further frames.
fn holds_what_it_says(kind: u64, payload: &[u8]) -> bool {
    match (kind, variable_integer(payload)) {
        (CANCEL_PUSH | GOAWAY | MAX_PUSH_ID, identifier) => {
            identifier.is_some_and(|(_, rest)| rest.is_empty())
        }
        (PUSH_PROMISE, identifier) => identifier.is_some(),
        _ => true,
    }
}

/// The type and length of a frame header, once all of its bytes are in `bytes`.
fn header(bytes: &[u8]) -> Option<(u64, u64)> {
    let (kind, rest) = variable_integer(bytes)?;
    let (length, _payload) = variable_integer(rest)?;
    Some((kind, length))
}

/// A QUIC variable-length integer at the front of `bytes`, and what follows it.
fn variable_integer(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let first = *bytes.first()?;
    let size = 1_usize << (first >> 6);
    let (encoded, rest) = bytes.split_at_checked(size)?;
    let value = encoded[1..]
        .iter()
        .fold(u64::from(first & 0x3f), |value, byte| {
            (value << 8) | u64::from(*byte)
        });
    Some((value, rest))
}

#[cfg(test)]
#[path = "quic_frames_tests.rs"]
mod tests;
