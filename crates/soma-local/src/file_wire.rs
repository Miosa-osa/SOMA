//! Binary-trailer wire codec for `soma-api <-> machine-host` filesystem transfers.
//!
//! Bulk byte payloads (`Write`, `Replace`, `WriteRange`, `Read`, `Range`) travel as a raw binary
//! trailer behind a small JSON metadata header rather than as JSON arrays of decimal integers,
//! avoiding 4x wire inflation and millions of integer parse steps per 4 MiB chunk.
//!
//! Frame layout:
//! - Request: `[BINARY_MAGIC][hdr_len: u32 BE][json header][payload_len: u32 BE][raw payload]`
//! - Reply:   `[BINARY_MAGIC][hdr_len: u32 BE][json header][payload_len: u32 BE][raw payload]`
//! - Yield:   `[YIELD_MAGIC]` (single byte written by `machine-host` before closing an idle stream
//!   so the client knows with certainty that no request was read before close)

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use soma::{FileAnswer, FileOperation, MAX_FILE_BYTES};

/// Magic tag marking a binary-trailer request or reply frame.
pub(crate) const BINARY_MAGIC: u8 = 0x01;
/// Single-byte sentinel sent by `machine-host` before closing an idle persistent stream.
pub(crate) const YIELD_MAGIC: u8 = 0x00;
/// Largest JSON metadata header (paths, directory entries, refusal metadata).
const MAX_HEADER_BYTES: usize = 256 * 1024;
/// Fixed framing header bytes before the JSON header: 1 magic + 4 header length.
const PREFIX_BYTES: usize = 1 + 4;

/// A binary-framed reply from `machine-host` for one filesystem operation.
#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileWireReply<R> {
    Answered(FileAnswer),
    Refused(R),
}

/// What was read from the reply side of a persistent binary file stream.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ReplyFrame<R> {
    /// The host yielded the idle stream before reading any request.
    Yielded,
    /// A complete reply to the operation just sent.
    Reply(FileWireReply<R>),
}

/// Writes one `FileOperation` without cloning its bulk byte payload.
///
/// # Errors
///
/// Returns an I/O or framing error if the frame exceeds bounds or cannot be written whole.
pub(crate) fn write_operation(
    writer: &mut impl Write,
    operation: &FileOperation,
) -> io::Result<()> {
    match operation {
        FileOperation::Write { path, bytes } => {
            let header = serde_json::to_vec(&FileOperation::Write {
                path: path.clone(),
                bytes: Vec::new(),
            })
            .map_err(io::Error::other)?;
            write_frame(writer, &header, bytes)
        }
        FileOperation::Replace { path, bytes } => {
            let header = serde_json::to_vec(&FileOperation::Replace {
                path: path.clone(),
                bytes: Vec::new(),
            })
            .map_err(io::Error::other)?;
            write_frame(writer, &header, bytes)
        }
        FileOperation::WriteRange {
            path,
            offset,
            create,
            shorten,
            bytes,
        } => {
            let header = serde_json::to_vec(&FileOperation::WriteRange {
                path: path.clone(),
                offset: *offset,
                create: *create,
                shorten: *shorten,
                bytes: Vec::new(),
            })
            .map_err(io::Error::other)?;
            write_frame(writer, &header, bytes)
        }
        other => {
            let header = serde_json::to_vec(other).map_err(io::Error::other)?;
            write_frame(writer, &header, &[])
        }
    }
}

/// Reads one binary-framed `FileOperation`.
///
/// # Errors
///
/// Returns an I/O or invalid-data error when the frame is truncated, oversized, or malformed.
pub(crate) fn read_operation(reader: &mut impl Read) -> io::Result<FileOperation> {
    let mut magic = [0_u8; 1];
    reader.read_exact(&mut magic)?;
    if magic[0] != BINARY_MAGIC {
        return Err(invalid("unexpected file operation frame magic"));
    }
    let (header, payload) = read_frame_body(reader)?;
    let operation: FileOperation = serde_json::from_slice(&header).map_err(io::Error::other)?;
    attach_operation_payload(operation, payload)
}

/// Writes one binary-framed reply without cloning bulk read bytes.
///
/// # Errors
///
/// Returns an I/O or framing error if the frame exceeds bounds or cannot be written whole.
pub(crate) fn write_reply<R: Serialize>(
    writer: &mut impl Write,
    reply: &FileWireReply<R>,
) -> io::Result<()> {
    match reply {
        FileWireReply::Answered(FileAnswer::Read { bytes }) => {
            let header = serde_json::to_vec(&FileWireReply::<&R>::Answered(FileAnswer::Read {
                bytes: Vec::new(),
            }))
            .map_err(io::Error::other)?;
            write_frame(writer, &header, bytes)
        }
        FileWireReply::Answered(FileAnswer::Range { bytes, end }) => {
            let header = serde_json::to_vec(&FileWireReply::<&R>::Answered(FileAnswer::Range {
                bytes: Vec::new(),
                end: *end,
            }))
            .map_err(io::Error::other)?;
            write_frame(writer, &header, bytes)
        }
        other => {
            let header = serde_json::to_vec(other).map_err(io::Error::other)?;
            write_frame(writer, &header, &[])
        }
    }
}

/// Reads either a yield sentinel or one binary-framed reply.
///
/// # Errors
///
/// Returns an I/O or invalid-data error when the frame is truncated, oversized, or malformed.
pub(crate) fn read_reply<R: DeserializeOwned>(reader: &mut impl Read) -> io::Result<ReplyFrame<R>> {
    let mut magic = [0_u8; 1];
    reader.read_exact(&mut magic)?;
    match magic[0] {
        YIELD_MAGIC => Ok(ReplyFrame::Yielded),
        BINARY_MAGIC => {
            let (header, payload) = read_frame_body(reader)?;
            let reply: FileWireReply<R> =
                serde_json::from_slice(&header).map_err(io::Error::other)?;
            match reply {
                FileWireReply::Answered(answer) => Ok(ReplyFrame::Reply(FileWireReply::Answered(
                    attach_answer_payload(answer, payload)?,
                ))),
                FileWireReply::Refused(refusal) if payload.is_empty() => {
                    Ok(ReplyFrame::Reply(FileWireReply::Refused(refusal)))
                }
                FileWireReply::Refused(_) => Err(invalid("unexpected binary payload on refusal")),
            }
        }
        _ => Err(invalid("unexpected file reply frame magic")),
    }
}

/// Writes the single-byte yield sentinel signaling that the host yielded without reading a call.
///
/// # Errors
///
/// Returns the underlying write error.
pub(crate) fn write_yield(writer: &mut impl Write) -> io::Result<()> {
    writer.write_all(&[YIELD_MAGIC])
}

fn write_frame(writer: &mut impl Write, header: &[u8], payload: &[u8]) -> io::Result<()> {
    if header.is_empty() || header.len() > MAX_HEADER_BYTES || payload.len() > MAX_FILE_BYTES {
        return Err(invalid("file wire frame length out of bounds"));
    }
    let header_len = u32::try_from(header.len()).map_err(io::Error::other)?;
    let payload_len = u32::try_from(payload.len()).map_err(io::Error::other)?;
    let mut prefix = Vec::with_capacity(PREFIX_BYTES + header.len() + 4);
    prefix.push(BINARY_MAGIC);
    prefix.extend_from_slice(&header_len.to_be_bytes());
    prefix.extend_from_slice(header);
    prefix.extend_from_slice(&payload_len.to_be_bytes());
    writer.write_all(&prefix)?;
    if !payload.is_empty() {
        writer.write_all(payload)?;
    }
    Ok(())
}

fn read_frame_body(reader: &mut impl Read) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut len_buf = [0_u8; 4];
    reader.read_exact(&mut len_buf)?;
    let header_len = u32::from_be_bytes(len_buf) as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(invalid("file wire header length out of bounds"));
    }
    let mut header = vec![0_u8; header_len];
    reader.read_exact(&mut header)?;
    reader.read_exact(&mut len_buf)?;
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > MAX_FILE_BYTES {
        return Err(invalid("file wire payload length out of bounds"));
    }
    let mut payload = vec![0_u8; payload_len];
    if payload_len > 0 {
        reader.read_exact(&mut payload)?;
    }
    Ok((header, payload))
}

fn attach_operation_payload(
    operation: FileOperation,
    payload: Vec<u8>,
) -> io::Result<FileOperation> {
    match operation {
        FileOperation::Write { path, bytes } if bytes.is_empty() => Ok(FileOperation::Write {
            path,
            bytes: payload,
        }),
        FileOperation::Replace { path, bytes } if bytes.is_empty() => Ok(FileOperation::Replace {
            path,
            bytes: payload,
        }),
        FileOperation::WriteRange {
            path,
            offset,
            create,
            shorten,
            bytes,
        } if bytes.is_empty() => Ok(FileOperation::WriteRange {
            path,
            offset,
            create,
            shorten,
            bytes: payload,
        }),
        other if payload.is_empty() => Ok(other),
        _ => Err(invalid("unexpected binary payload on file operation")),
    }
}

fn attach_answer_payload(answer: FileAnswer, payload: Vec<u8>) -> io::Result<FileAnswer> {
    match answer {
        FileAnswer::Read { bytes } if bytes.is_empty() => Ok(FileAnswer::Read { bytes: payload }),
        FileAnswer::Range { bytes, end } if bytes.is_empty() => Ok(FileAnswer::Range {
            bytes: payload,
            end,
        }),
        other if payload.is_empty() => Ok(other),
        _ => Err(invalid("unexpected binary payload on file answer")),
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(test)]
mod tests;
