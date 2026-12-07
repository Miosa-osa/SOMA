//! Kernel `SEEK_DATA`/`SEEK_HOLE` extent discovery for sparse snapshot files.

use std::{fs::File, io, os::unix::io::AsRawFd as _};

pub(super) const COPY_CHUNK: usize = 1 << 20;

pub(super) enum Extent {
    Data { start: u64, end: u64 },
    Eof,
    Unsupported,
}

pub(super) fn next_extent(file: &File, offset: u64, length: u64) -> Extent {
    let Ok(seek_offset) = libc::off_t::try_from(offset) else {
        return Extent::Unsupported;
    };
    let fd = file.as_raw_fd();
    // SAFETY: `fd` is borrowed from a live `File`, and `SEEK_DATA` only queries file extents.
    let data = unsafe { libc::lseek(fd, seek_offset, libc::SEEK_DATA) };
    if data < 0 {
        return if io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) {
            Extent::Eof
        } else {
            Extent::Unsupported
        };
    }
    let Ok(start) = u64::try_from(data) else {
        return Extent::Unsupported;
    };
    if start >= length {
        return Extent::Eof;
    }
    // SAFETY: `fd` is live and `data` is a valid non-negative byte offset returned above.
    let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
    if hole < 0 {
        return Extent::Unsupported;
    }
    let Ok(hole_offset) = u64::try_from(hole) else {
        return Extent::Unsupported;
    };
    let end = hole_offset.min(length);
    if end <= start {
        return Extent::Unsupported;
    }
    Extent::Data { start, end }
}
