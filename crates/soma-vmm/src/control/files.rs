//! Bounded binary-safe filesystem messages on a private socket lent for one request.
//!
//! Bulk byte payloads (`Write`, `WriteRange`, `Read`, `Range`) travel as a raw binary trailer
//! behind a small JSON metadata header rather than as JSON arrays of decimal integers, avoiding
//! 4x wire inflation and millions of integer parse steps per 4 MiB transfer. The reader still
//! accepts legacy pure-JSON frames (which never begin with [`BINARY_MAGIC`]).

use std::io::{self, Read, Write};
use std::time::Duration;

use soma::{FileAnswer, FileOperation, MAX_FILE_BYTES};

/// Tag byte marking a binary-trailer frame inside the outer length-prefixed envelope.
const BINARY_MAGIC: u8 = 0x01;
/// Largest JSON metadata header (paths, directory entries, error variants).
const MAX_HEADER_FRAME: usize = 256 * 1024;
/// Upper bound on any frame, including legacy pure-JSON frames where each byte is up to 4 ASCII chars.
const MAX_FRAME: usize = 4 * MAX_FILE_BYTES + MAX_HEADER_FRAME;
/// Fixed overhead inside a binary frame: 1 magic byte + 4-byte header length + 4-byte payload length.
const BINARY_OVERHEAD: usize = 1 + 4 + 4;

/// How long a worker's owner waits for one filesystem operation, without its [`file_work`].
pub const FILE_CONTROL_CEILING: Duration =
    crate::sandbox::ceiling::FILE.saturating_add(Duration::from_secs(5));

/// How much longer than its ceiling everyone who waits for `operation` waits.
///
/// Some operations are as much work as what they name is large: see
/// [`soma_guest::FILE_WORK_BUDGET`]. Each wait around the guest adds that budget for them, so the
/// waits keep their order and the guest's always ends first.
#[must_use]
pub const fn file_work(operation: &FileOperation) -> Duration {
    match operation {
        FileOperation::Remove {
            recursive: true, ..
        }
        | FileOperation::Write { .. }
        | FileOperation::WriteRange { .. }
        | FileOperation::Replace { .. }
        | FileOperation::SetMode { .. }
        | FileOperation::Rename { .. } => soma_guest::FILE_WORK_BUDGET,
        _ => Duration::ZERO,
    }
}

/// Sends a checked operation on the socket attached to the file control request.
///
/// # Errors
/// Returns the socket or framing error when the whole request could not be sent.
pub fn write_file_request(socket: &mut impl Write, operation: &FileOperation) -> io::Result<()> {
    match operation {
        FileOperation::Write { path, bytes } => {
            let header = serde_json::to_vec(&FileOperation::Write {
                path: path.clone(),
                bytes: Vec::new(),
            })
            .map_err(io::Error::other)?;
            write_binary_frame(socket, &header, bytes)
        }
        FileOperation::Replace { path, bytes } => {
            let header = serde_json::to_vec(&FileOperation::Replace {
                path: path.clone(),
                bytes: Vec::new(),
            })
            .map_err(io::Error::other)?;
            write_binary_frame(socket, &header, bytes)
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
            write_binary_frame(socket, &header, bytes)
        }
        other => {
            let header = serde_json::to_vec(other).map_err(io::Error::other)?;
            write_binary_frame(socket, &header, &[])
        }
    }
}

/// Receives an operation from the supervisor without buffering beyond the frame bound.
///
/// # Errors
/// Returns the socket, framing, or decoding error when the operation is not complete.
pub fn read_file_request(socket: &mut impl Read) -> io::Result<FileOperation> {
    match read_envelope(socket)? {
        Envelope::Legacy(frame) => serde_json::from_slice(&frame).map_err(io::Error::other),
        Envelope::Binary { header, payload } => {
            let operation: FileOperation =
                serde_json::from_slice(&header).map_err(io::Error::other)?;
            attach_request_payload(operation, payload)
        }
    }
}

/// Sends the guest's typed answer, including any bytes, on the same private socket.
///
/// # Errors
/// Returns the socket or framing error when the whole answer could not be sent.
pub fn write_file_answer(socket: &mut impl Write, answer: &FileAnswer) -> io::Result<()> {
    match answer {
        FileAnswer::Read { bytes } => {
            let header = serde_json::to_vec(&FileAnswer::Read { bytes: Vec::new() })
                .map_err(io::Error::other)?;
            write_binary_frame(socket, &header, bytes)
        }
        FileAnswer::Range { bytes, end } => {
            let header = serde_json::to_vec(&FileAnswer::Range {
                bytes: Vec::new(),
                end: *end,
            })
            .map_err(io::Error::other)?;
            write_binary_frame(socket, &header, bytes)
        }
        other => {
            let header = serde_json::to_vec(other).map_err(io::Error::other)?;
            write_binary_frame(socket, &header, &[])
        }
    }
}

/// Receives the guest's typed answer after one file operation.
///
/// # Errors
/// Returns the socket, framing, or decoding error when the answer is not complete.
pub fn read_file_answer(socket: &mut impl Read) -> io::Result<FileAnswer> {
    match read_envelope(socket)? {
        Envelope::Legacy(frame) => serde_json::from_slice(&frame).map_err(io::Error::other),
        Envelope::Binary { header, payload } => {
            let answer: FileAnswer = serde_json::from_slice(&header).map_err(io::Error::other)?;
            attach_answer_payload(answer, payload)
        }
    }
}

enum Envelope {
    Legacy(Vec<u8>),
    Binary { header: Vec<u8>, payload: Vec<u8> },
}

fn attach_request_payload(operation: FileOperation, payload: Vec<u8>) -> io::Result<FileOperation> {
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
        _ => Err(invalid("unexpected binary payload on file request")),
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

fn write_binary_frame(socket: &mut impl Write, header: &[u8], payload: &[u8]) -> io::Result<()> {
    if header.len() > MAX_HEADER_FRAME || payload.len() > MAX_FILE_BYTES {
        return Err(invalid("file frame length"));
    }
    let total = BINARY_OVERHEAD
        .checked_add(header.len())
        .and_then(|len| len.checked_add(payload.len()))
        .ok_or_else(|| invalid("file frame length"))?;
    let total = frame_length(total)?;
    let header_len = u32::try_from(header.len()).map_err(io::Error::other)?;
    let payload_len = u32::try_from(payload.len()).map_err(io::Error::other)?;
    let mut prefix = Vec::with_capacity(4 + BINARY_OVERHEAD + header.len());
    prefix.extend_from_slice(&total.to_be_bytes());
    prefix.push(BINARY_MAGIC);
    prefix.extend_from_slice(&header_len.to_be_bytes());
    prefix.extend_from_slice(header);
    prefix.extend_from_slice(&payload_len.to_be_bytes());
    socket.write_all(&prefix)?;
    if !payload.is_empty() {
        socket.write_all(payload)?;
    }
    Ok(())
}

fn read_envelope(socket: &mut impl Read) -> io::Result<Envelope> {
    let mut prefix = [0_u8; 4];
    socket.read_exact(&mut prefix)?;
    let length = frame_length(u32::from_be_bytes(prefix) as usize)? as usize;
    let mut magic = [0_u8; 1];
    socket.read_exact(&mut magic)?;
    if magic[0] != BINARY_MAGIC {
        let mut frame = vec![0_u8; length];
        frame[0] = magic[0];
        socket.read_exact(&mut frame[1..])?;
        return Ok(Envelope::Legacy(frame));
    }
    if length < BINARY_OVERHEAD {
        return Err(invalid("file frame length"));
    }
    let mut len_buf = [0_u8; 4];
    socket.read_exact(&mut len_buf)?;
    let header_len = u32::from_be_bytes(len_buf) as usize;
    if header_len == 0 || header_len > MAX_HEADER_FRAME || header_len > length - BINARY_OVERHEAD {
        return Err(invalid("file header length"));
    }
    let mut header = vec![0_u8; header_len];
    socket.read_exact(&mut header)?;
    socket.read_exact(&mut len_buf)?;
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > MAX_FILE_BYTES || BINARY_OVERHEAD + header_len + payload_len != length {
        return Err(invalid("file payload length"));
    }
    let mut payload = vec![0_u8; payload_len];
    if payload_len > 0 {
        socket.read_exact(&mut payload)?;
    }
    Ok(Envelope::Binary { header, payload })
}

fn frame_length(length: usize) -> io::Result<u32> {
    if length == 0 || length > MAX_FRAME {
        return Err(invalid("file frame length"));
    }
    u32::try_from(length).map_err(io::Error::other)
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(test)]
mod tests;
