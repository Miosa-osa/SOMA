//! Counts what the tar reader takes from a bundle archive and keeps the headers it took.

use std::{
    cell::{Cell, RefCell},
    io,
};

/// Bytes one entry's headers may take, including long names and the map of a sparse file.
pub(super) const MAX_ENTRY_METADATA_BYTES: u64 = 8 * 1024 * 1024;

/// What the archive may still take, where the reader stands, and the header bytes of the entry
/// being opened.
///
/// The tar reader consumes the extension blocks of a sparse map itself and shows only the four
/// slots of the entry's own header, so the header bytes are kept for the map to be checked from
/// the bytes the reader really took.
pub(super) struct Meter {
    allowance: Cell<u64>,
    position: Cell<u64>,
    /// Stream position of the first byte in `kept`; nothing is kept while it is `u64::MAX`.
    keep_from: Cell<u64>,
    kept: RefCell<Vec<u8>>,
    /// Body bytes taken past the tar reader, which it has yet to step over.
    taken: Cell<u64>,
}

impl Meter {
    pub(super) fn new() -> Self {
        Self {
            allowance: Cell::new(0),
            position: Cell::new(0),
            keep_from: Cell::new(u64::MAX),
            kept: RefCell::new(Vec::new()),
            taken: Cell::new(0),
        }
    }

    /// Allows the headers of the next entry, behind `stepped_over` body bytes of the last one.
    ///
    /// Only the bytes behind the stepped-over body are kept, so at most
    /// [`MAX_ENTRY_METADATA_BYTES`] are held.
    pub(super) fn expect_headers(&self, stepped_over: u64) {
        self.allowance
            .set(MAX_ENTRY_METADATA_BYTES.saturating_add(stepped_over));
        self.keep_from
            .set(self.position.get().saturating_add(stepped_over));
        self.kept.borrow_mut().clear();
    }

    /// Allows exactly the stored bytes of the entry that is about to be read back.
    pub(super) fn expect_body(&self, stored: u64) {
        self.allowance.set(stored);
        self.keep_from.set(u64::MAX);
    }

    /// Notes that a [`BodyReader`] took the `stored` bytes of the entry the tar reader stands at.
    ///
    /// The tar reader still means to step over them, so that many bytes it asks for next are
    /// answered without touching the stream or the allowance.
    pub(super) fn answer_taken(&self, stored: u64) {
        self.taken.set(stored);
    }

    /// Whether the archive took every byte it was last allowed.
    pub(super) fn exhausted(&self) -> bool {
        self.allowance.get() == 0
    }

    /// Hands `read` every header byte taken from stream position `from` up to where the reader
    /// stands, or `None` when those bytes were not kept.
    pub(super) fn headers_from<T>(&self, from: u64, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let offset = usize::try_from(from.checked_sub(self.keep_from.get())?).ok()?;
        let kept = self.kept.borrow();
        let end = self.position.get().checked_sub(self.keep_from.get())?;
        if usize::try_from(end).ok()? != kept.len() {
            return None;
        }
        kept.get(offset..).map(read)
    }

    fn took(&self, bytes: &[u8]) {
        let start = self.position.get();
        let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.position.set(start.saturating_add(length));
        self.allowance
            .set(self.allowance.get().saturating_sub(length));
        // The bytes in front of `keep_from` belong to a body that is being stepped over.
        let skip = self.keep_from.get().saturating_sub(start);
        if let Some(wanted) = usize::try_from(skip)
            .ok()
            .and_then(|skip| bytes.get(skip..))
        {
            self.kept.borrow_mut().extend_from_slice(wanted);
        }
    }
}

/// The stream as the tar reader sees it.
///
/// Fails once the archive has taken every byte its current allowance grants.
pub(super) struct MeteredReader<'a, R> {
    pub(super) inner: &'a RefCell<R>,
    pub(super) meter: &'a Meter,
}

impl<R: io::Read> io::Read for MeteredReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let taken = self.meter.taken.get();
        if taken == 0 {
            return BodyReader {
                inner: self.inner,
                meter: self.meter,
            }
            .read(buffer);
        }
        let length = usize::try_from(taken)
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        buffer[..length].fill(0);
        self.meter
            .taken
            .set(taken.saturating_sub(u64::try_from(length).unwrap_or(u64::MAX)));
        Ok(length)
    }
}

/// The stream itself, for an entry body that is read past the tar reader under the same meter.
pub(super) struct BodyReader<'a, R> {
    pub(super) inner: &'a RefCell<R>,
    pub(super) meter: &'a Meter,
}

impl<R: io::Read> io::Read for BodyReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let allowed = self.meter.allowance.get();
        if allowed == 0 {
            return Err(io::Error::other("archive read allowance exhausted"));
        }
        let length = usize::try_from(allowed)
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let count = self.inner.borrow_mut().read(&mut buffer[..length])?;
        self.meter.took(&buffer[..count]);
        Ok(count)
    }
}
