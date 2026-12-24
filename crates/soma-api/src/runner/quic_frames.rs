//! The frame boundaries of one HTTP/3 request stream, followed as its bytes arrive.
//!
//! `h3` 0.0.8 answers `None` from `recv_data` for three different things: the end of the
//! stream, a DATA frame with no payload, and a stream the client finished part of the way
//! through a DATA frame. Nothing public tells them apart, and asking it for the next frame in
//! the third case trips an assertion, which ends the process under `panic = "abort"`. The bytes
//! are a client's, so they are hostile input, and the question is settled here before `h3` sees
//! them: a DATA frame with no payload is taken out of the stream, and a stream that ends inside
//! a frame is reported as a failure by the receive stream that owns this state, never as an end.
//! What is left for `recv_data` to mean by `None` is the end of the body.
//!
//! Only the framing of RFC 9114 section 7.1 is read: a type, a length, and that many bytes.
//! Every byte other than an empty DATA frame's header is passed on unchanged and in order.

use std::collections::VecDeque;

use bytes::Bytes;

/// The DATA frame type.
const DATA: u64 = 0x00;

/// The WebTransport stream marker, which carries no length and is never negotiated here.
const WEBTRANSPORT_STREAM: u64 = 0x41;

/// A frame header is two variable-length integers of at most eight bytes each.
const MAX_HEADER_BYTES: usize = 16;

/// A frame that cannot be followed: its length is not where a frame's length is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Unframed;

/// Where a request stream stands between and inside its frames.
#[derive(Debug, Default)]
pub(crate) struct FrameBoundaries {
    /// The bytes of a frame header that is not complete yet.
    header: Vec<u8>,
    /// Payload bytes of the current frame that have not arrived yet.
    payload: u64,
}

impl FrameBoundaries {
    /// Follows `chunk`, pushing onto `passed` every byte the stream keeps.
    ///
    /// # Errors
    ///
    /// Returns [`Unframed`] for a frame type whose bytes do not carry a length.
    pub(crate) fn follow(
        &mut self,
        mut chunk: Bytes,
        passed: &mut VecDeque<Bytes>,
    ) -> Result<(), Unframed> {
        while !chunk.is_empty() {
            if self.payload > 0 {
                let take = usize::try_from(self.payload)
                    .unwrap_or(usize::MAX)
                    .min(chunk.len());
                passed.push_back(chunk.split_to(take));
                self.payload = self
                    .payload
                    .saturating_sub(u64::try_from(take).unwrap_or(u64::MAX));
                continue;
            }
            self.header.push(chunk.split_to(1)[0]);
            let Some((kind, length)) = header(&self.header) else {
                continue;
            };
            if kind == WEBTRANSPORT_STREAM {
                return Err(Unframed);
            }
            if kind == DATA && length == 0 {
                self.header.clear();
            } else {
                passed.push_back(Bytes::from(std::mem::take(&mut self.header)));
                self.payload = length;
            }
        }
        Ok(())
    }

    /// Whether the stream stands between two frames, which is the only place it may end.
    pub(crate) fn between_frames(&self) -> bool {
        self.header.is_empty() && self.payload == 0
    }
}

/// The type and length of a frame header, once all of its bytes are in `bytes`.
fn header(bytes: &[u8]) -> Option<(u64, u64)> {
    debug_assert!(bytes.len() <= MAX_HEADER_BYTES);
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
mod tests {
    use std::collections::VecDeque;

    use bytes::Bytes;

    use super::FrameBoundaries;

    fn followed(pieces: &[&[u8]]) -> (Vec<u8>, bool) {
        let mut frames = FrameBoundaries::default();
        let mut passed = VecDeque::new();
        for piece in pieces {
            frames
                .follow(Bytes::copy_from_slice(piece), &mut passed)
                .expect("framed");
        }
        let kept = passed.iter().flat_map(|bytes| bytes.iter().copied());
        (kept.collect(), frames.between_frames())
    }

    #[test]
    fn an_empty_data_frame_is_taken_out_however_its_header_is_split_or_encoded() {
        // HEADERS(2), DATA(0), DATA(0) with a two-byte length, DATA(3), an unknown frame.
        let stream: &[u8] = &[
            1, 2, 9, 9, 0, 0, 0, 0x40, 0, 0, 3, b'a', b'b', b'c', 0x21, 1, 7,
        ];
        let kept: &[u8] = &[1, 2, 9, 9, 0, 3, b'a', b'b', b'c', 0x21, 1, 7];
        assert_eq!(followed(&[stream]), (kept.to_vec(), true));
        let bytewise: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(followed(&bytewise), (kept.to_vec(), true));
    }

    #[test]
    fn a_stream_inside_a_frame_is_not_between_frames() {
        assert!(!followed(&[&[0, 5, b'a', b'b']]).1, "inside a payload");
        assert!(!followed(&[&[0]]).1, "inside a header");
        assert!(!followed(&[&[0, 0x40]]).1, "inside a length");
        assert!(followed(&[&[0, 2, b'a', b'b']]).1);
    }
}
