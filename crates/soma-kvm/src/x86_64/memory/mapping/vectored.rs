//! Zero-copy vectored positional I/O (`preadv`/`pwritev`) between host files and guest RAM.
//!
//! Guest memory is addressed exclusively through raw pointers whose bounds were verified against
//! live `RamMapping` regions, never constructing Rust slice references into guest memory.

use std::{fs::File, io, os::fd::AsRawFd as _};

/// Upper bound on `iovec` entries passed to a single Linux `preadv`/`pwritev` call.
const MAX_IOV: usize = 256;

/// Reads directly from `file` at `file_offset` into `iovecs` via `preadv`, retrying `EINTR`
/// and advancing across partial reads until all bytes are transferred or EOF is reached.
///
/// # Safety
/// Every `(iov_base, iov_len)` in `iovecs` must point to a writable byte range inside a live
/// host mapping that remains mapped for the duration of this call.
#[allow(unsafe_code)]
pub(crate) unsafe fn preadv_all(
    file: &File,
    mut file_offset: u64,
    iovecs: &mut [libc::iovec],
) -> io::Result<usize> {
    let fd = file.as_raw_fd();
    let mut index = 0_usize;
    let mut total = 0_usize;
    while index < iovecs.len() {
        let count = (iovecs.len() - index).min(MAX_IOV);
        let offset = libc::off_t::try_from(file_offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file offset overflow"))?;
        let iovcnt = libc::c_int::try_from(count).unwrap_or(libc::c_int::MAX);
        // SAFETY: Caller guarantees every `iovec` targets a live, bounds-checked mapping range
        // and `fd` is borrowed from a live `File`.
        let rc = unsafe { libc::preadv(fd, iovecs[index..].as_ptr(), iovcnt, offset) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if rc == 0 {
            break;
        }
        let n = usize::try_from(rc).map_err(|_| io::Error::other("negative preadv count"))?;
        total = total.saturating_add(n);
        file_offset = file_offset.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        advance(iovecs, &mut index, n);
    }
    Ok(total)
}

/// Writes directly from `iovecs` into `file` at `file_offset` via `pwritev`, retrying `EINTR`
/// and advancing across partial writes until all bytes are written.
///
/// # Safety
/// Every `(iov_base, iov_len)` in `iovecs` must point to a readable byte range inside a live
/// host mapping that remains mapped for the duration of this call.
#[allow(unsafe_code)]
pub(crate) unsafe fn pwritev_all(
    file: &File,
    mut file_offset: u64,
    iovecs: &mut [libc::iovec],
) -> io::Result<usize> {
    let fd = file.as_raw_fd();
    let mut index = 0_usize;
    let mut total = 0_usize;
    while index < iovecs.len() {
        let count = (iovecs.len() - index).min(MAX_IOV);
        let offset = libc::off_t::try_from(file_offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file offset overflow"))?;
        let iovcnt = libc::c_int::try_from(count).unwrap_or(libc::c_int::MAX);
        // SAFETY: Caller guarantees every `iovec` targets a live, bounds-checked mapping range
        // and `fd` is borrowed from a live `File`.
        let rc = unsafe { libc::pwritev(fd, iovecs[index..].as_ptr(), iovcnt, offset) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "pwritev wrote zero bytes",
            ));
        }
        let n = usize::try_from(rc).map_err(|_| io::Error::other("negative pwritev count"))?;
        total = total.saturating_add(n);
        file_offset = file_offset.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        advance(iovecs, &mut index, n);
    }
    Ok(total)
}

#[allow(unsafe_code)]
fn advance(iovecs: &mut [libc::iovec], index: &mut usize, mut consumed: usize) {
    while *index < iovecs.len() && consumed > 0 {
        let current = &mut iovecs[*index];
        if consumed >= current.iov_len {
            consumed -= current.iov_len;
            *index += 1;
        } else {
            // SAFETY: `consumed < current.iov_len`, so advancing `iov_base` by `consumed` stays
            // strictly inside the validated mapping range.
            current.iov_base = unsafe { current.iov_base.cast::<u8>().add(consumed).cast() };
            current.iov_len -= consumed;
            consumed = 0;
        }
    }
}
