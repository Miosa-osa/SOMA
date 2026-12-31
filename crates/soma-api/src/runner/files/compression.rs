//! Optional `zstd` HTTP body compression and decompression for filesystem routes.
//!
//! `PUT /fs/raw` and `POST /fs/write` accept `Content-Encoding: zstd` (decompressed with a strict
//! output size cap to reject compression bombs), and `GET /fs/download` streams fast level-1
//! `zstd` when the client sends `Accept-Encoding: zstd` (with `Vary: Accept-Encoding`). Requests
//! without those headers pass through untouched.

use std::io;

use zstd::stream::raw::{Decoder, Encoder, InBuffer, Operation as _, OutBuffer};

use super::{error::FileError, upload::too_large};

/// Fast zstd level-1 compression (>600 MiB/s per core, ~25% shrink on base64 random payloads).
pub(crate) const ZSTD_LEVEL: i32 = 1;
/// Scratch output buffer for streaming zstd decompression and compression steps.
const SCRATCH_BYTES: usize = 256 * 1024;

/// Whether the request's `Accept-Encoding` header allows `zstd` with non-zero quality.
#[must_use]
pub(crate) fn accepts_zstd(header: Option<&str>) -> bool {
    let Some(header) = header else {
        return false;
    };
    for part in header.split(',') {
        let mut segments = part.split(';');
        let Some(token) = segments.next().map(str::trim) else {
            continue;
        };
        if !token.eq_ignore_ascii_case("zstd") {
            continue;
        }
        let rejected = segments.any(|param| {
            param
                .trim()
                .strip_prefix("q=")
                .or_else(|| param.trim().strip_prefix("Q="))
                .and_then(|value| value.trim().parse::<f32>().ok())
                .is_some_and(|quality| quality <= 0.0)
        });
        if !rejected {
            return true;
        }
    }
    false
}

/// Parses `Content-Encoding`: `Ok(true)` for `zstd`, `Ok(false)` for absent/`identity`.
///
/// # Errors
///
/// Returns `400 INVALID_BODY` for any unsupported content encoding token.
pub(crate) fn is_zstd_request(header: Option<&str>) -> Result<bool, FileError> {
    let Some(raw) = header.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(false);
    };
    if raw.eq_ignore_ascii_case("zstd") {
        Ok(true)
    } else if raw.eq_ignore_ascii_case("identity") {
        Ok(false)
    } else {
        Err(FileError::invalid_body(
            "unsupported content-encoding; expected zstd or identity",
        ))
    }
}

/// Streaming bounded `zstd` decompressor for `PUT /fs/raw`.
pub(crate) struct ZstdDecompressor {
    decoder: Decoder<'static>,
    limit: u64,
    produced: u64,
    finished_frame: bool,
    scratch: Vec<u8>,
}

impl ZstdDecompressor {
    /// Creates a new bounded streaming decoder rejecting output beyond `limit` bytes.
    ///
    /// # Errors
    ///
    /// Returns `INVALID_BODY` if the zstd context cannot be initialized.
    pub(crate) fn new(limit: u64) -> Result<Self, FileError> {
        let decoder = Decoder::new().map_err(|_| invalid_zstd())?;
        Ok(Self {
            decoder,
            limit,
            produced: 0,
            finished_frame: false,
            scratch: vec![0_u8; SCRATCH_BYTES],
        })
    }

    /// Feeds compressed `input` bytes and invokes `emit` with each decompressed slice.
    ///
    /// # Errors
    ///
    /// Returns `FILE_TOO_LARGE` when decompressed output exceeds `limit`, `INVALID_BODY` on
    /// corrupt zstd streams, or propagates any error returned by `emit`.
    pub(crate) fn push<E>(
        &mut self,
        input: &[u8],
        mut emit: impl FnMut(&[u8]) -> Result<(), E>,
        map_err: impl Fn(FileError) -> E,
    ) -> Result<(), E> {
        let mut cursor = 0;
        while cursor < input.len() {
            let mut in_buf = InBuffer::around(&input[cursor..]);
            let mut out_buf = OutBuffer::around(&mut self.scratch);
            let remaining = self
                .decoder
                .run(&mut in_buf, &mut out_buf)
                .map_err(|_| map_err(invalid_zstd()))?;
            let consumed = in_buf.pos();
            let written = out_buf.pos();
            self.finished_frame = remaining == 0;
            cursor += consumed;
            if written > 0 {
                self.produced = self
                    .produced
                    .saturating_add(u64::try_from(written).unwrap_or(u64::MAX));
                if self.produced > self.limit {
                    return Err(map_err(too_large()));
                }
                emit(&self.scratch[..written])?;
            }
            if consumed == 0 && written == 0 {
                return Err(map_err(invalid_zstd()));
            }
        }
        Ok(())
    }

    /// Flushes any remaining buffered output and verifies the zstd frame terminated cleanly.
    ///
    /// # Errors
    ///
    /// Returns `INVALID_BODY` if the zstd stream was truncated or malformed.
    pub(crate) fn finish<E>(
        mut self,
        mut emit: impl FnMut(&[u8]) -> Result<(), E>,
        map_err: impl Fn(FileError) -> E,
    ) -> Result<(), E> {
        loop {
            let mut out_buf = OutBuffer::around(&mut self.scratch);
            let remaining = self
                .decoder
                .flush(&mut out_buf)
                .map_err(|_| map_err(invalid_zstd()))?;
            let written = out_buf.pos();
            if written > 0 {
                self.produced = self
                    .produced
                    .saturating_add(u64::try_from(written).unwrap_or(u64::MAX));
                if self.produced > self.limit {
                    return Err(map_err(too_large()));
                }
                emit(&self.scratch[..written])?;
            }
            if remaining == 0 {
                break;
            }
        }
        if !self.finished_frame {
            return Err(map_err(invalid_zstd()));
        }
        Ok(())
    }
}

/// Decompresses a complete zstd request body up to `limit` bytes (for `POST /fs/write`).
///
/// # Errors
///
/// Returns `FILE_TOO_LARGE` when decompressed bytes exceed `limit`, or `INVALID_BODY` if corrupt.
pub(crate) fn decompress_bounded(input: &[u8], limit: usize) -> Result<Vec<u8>, FileError> {
    let mut decoder = ZstdDecompressor::new(u64::try_from(limit).unwrap_or(u64::MAX))?;
    let mut output = Vec::with_capacity(input.len().min(limit));
    decoder.push(
        input,
        |slice| {
            output.extend_from_slice(slice);
            Ok(())
        },
        |err| err,
    )?;
    decoder.finish(
        |slice| {
            output.extend_from_slice(slice);
            Ok(())
        },
        |err| err,
    )?;
    Ok(output)
}

/// Streaming level-1 zstd encoder for `GET /fs/download`.
pub(crate) struct ZstdCompressor {
    encoder: Encoder<'static>,
    scratch: Vec<u8>,
}

impl ZstdCompressor {
    /// Creates a new fast level-1 zstd encoder.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if libzstd fails to initialize the context.
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            encoder: Encoder::new(ZSTD_LEVEL)?,
            scratch: vec![0_u8; SCRATCH_BYTES],
        })
    }

    /// Compresses `input` and flushes a decodable block so HTTP clients receive bytes immediately.
    ///
    /// # Errors
    ///
    /// Returns any encoder I/O error.
    pub(crate) fn compress_chunk(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(input.len() / 2 + 64);
        let mut cursor = 0;
        while cursor < input.len() {
            let mut in_buf = InBuffer::around(&input[cursor..]);
            let mut out_buf = OutBuffer::around(&mut self.scratch);
            self.encoder.run(&mut in_buf, &mut out_buf)?;
            cursor += in_buf.pos();
            let written = out_buf.pos();
            if written > 0 {
                out.extend_from_slice(&self.scratch[..written]);
            }
        }
        loop {
            let mut out_buf = OutBuffer::around(&mut self.scratch);
            let remaining = self.encoder.flush(&mut out_buf)?;
            let written = out_buf.pos();
            if written > 0 {
                out.extend_from_slice(&self.scratch[..written]);
            }
            if remaining == 0 {
                break;
            }
        }
        Ok(out)
    }

    /// Finishes the zstd frame and returns any trailing frame bytes.
    ///
    /// # Errors
    ///
    /// Returns any encoder I/O error.
    pub(crate) fn finish(mut self) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let mut out_buf = OutBuffer::around(&mut self.scratch);
            let remaining = self.encoder.finish(&mut out_buf, true)?;
            let written = out_buf.pos();
            if written > 0 {
                out.extend_from_slice(&self.scratch[..written]);
            }
            if remaining == 0 {
                break;
            }
        }
        Ok(out)
    }
}

fn invalid_zstd() -> FileError {
    FileError::invalid_body("the request body is not a valid zstd stream")
}

#[cfg(test)]
mod tests;
