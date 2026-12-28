use std::{
    fs::File,
    io::{self, BufRead, BufReader, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use crate::runner::journal::{OffsetOnly, corrupt};

/// The journal files of `runner` in `directory`, oldest boot epoch first.
///
/// # Errors
///
/// Returns the failure to list the directory.
pub fn epoch_files(directory: &Path, runner: &str) -> io::Result<Vec<(String, PathBuf)>> {
    let prefix = format!("{runner}.");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Some(epoch) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".ndjson"))
            .filter(|epoch| !epoch.is_empty() && !epoch.contains('.'))
        {
            files.push((epoch.to_owned(), path.clone()));
        }
    }
    files.sort();
    Ok(files)
}

/// One shipped line: its offset, where it starts in the file, and its bytes with the newline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShippedLine {
    pub offset: u64,
    pub position: u64,
    pub bytes: Vec<u8>,
}

/// How every journal line starts. A string value cannot hold it, because its quotes would be
/// escaped there, so inside a line it can only be the start of another line.
const LINE_START: &[u8] = b"{\"runner\":";

/// The offset of one journal line, with `line` left holding exactly the line that carries it.
///
/// A writer that failed part way through a batch and wrote the batch again leaves a fragment of
/// a line directly in front of a whole one, with no newline between them. The whole line is
/// recovered from behind the fragment. `None` is a line with nothing readable in it, which the
/// caller passes over: one bad line must not stop every later line, and every later epoch, from
/// shipping.
fn line_offset(line: &mut Vec<u8>) -> Option<u64> {
    if let Ok(entry) = serde_json::from_slice::<OffsetOnly>(line) {
        return Some(entry.offset);
    }
    let start = line
        .windows(LINE_START.len())
        .rposition(|window| window == LINE_START)
        .filter(|start| *start > 0)?;
    let entry = serde_json::from_slice::<OffsetOnly>(&line[start..]).ok()?;
    line.drain(..start);
    Some(entry.offset)
}

/// A sequential reader over the journal for the shipper.
///
/// It keeps its byte position, so shipping does not rescan the file. Repositioning to an
/// arbitrary offset scans from the start once, which only happens at startup and when the
/// control plane acknowledges something new outside the batch it was sent.
pub struct Reader {
    path: PathBuf,
    position: u64,
    /// Where the last [`Self::batch`] began to read, unreadable lines directly before it included.
    began: u64,
    /// Where the unreadable lines directly before `position` start, when there are any.
    gap: Option<u64>,
}

impl Reader {
    /// A reader positioned at the first line whose offset is greater than `acked`.
    ///
    /// # Errors
    ///
    /// Returns the failure to open or read the journal.
    pub fn after(path: &Path, acked: u64) -> io::Result<Self> {
        let mut reader = Self {
            path: path.to_owned(),
            position: 0,
            began: 0,
            gap: None,
        };
        reader.seek_after(acked)?;
        Ok(reader)
    }

    /// Moves to the first line whose offset is greater than `acked`, scanning from the start.
    ///
    /// Lines with nothing readable directly before it are left to be read too, so one that is
    /// mended later is found where it stands.
    ///
    /// # Errors
    ///
    /// Returns the failure to read the journal.
    pub fn seek_after(&mut self, acked: u64) -> io::Result<()> {
        let mut file = BufReader::new(File::open(&self.path)?);
        let (mut position, mut read_to) = (0, 0);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = file.read_until(b'\n', &mut line)?;
            if read == 0 || line.last() != Some(&b'\n') {
                break;
            }
            read_to += read as u64;
            match line_offset(&mut line) {
                Some(offset) if offset > acked => break,
                Some(_) => position = read_to,
                None => {}
            }
        }
        self.seek_to(position);
        Ok(())
    }

    /// Moves to a position a previous [`Self::batch`] reported.
    pub const fn seek_to(&mut self, position: u64) {
        self.position = position;
        self.gap = None;
    }

    /// Moves back to where the last [`Self::batch`] began, before any line it skipped and any the
    /// read before it skipped last.
    pub const fn rewind(&mut self) {
        self.seek_to(self.began);
    }

    /// Reads up to `max_lines` complete lines whose offsets are at most `durable`.
    ///
    /// # Errors
    ///
    /// Returns the failure to read the journal.
    pub fn batch(&mut self, max_lines: usize, durable: u64) -> io::Result<Vec<ShippedLine>> {
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.position))?;
        let mut file = BufReader::new(file);
        let mut lines = Vec::new();
        self.began = self.gap.unwrap_or(self.position);
        let mut position = self.position;
        while lines.len() < max_lines {
            let mut bytes = Vec::new();
            let read = file.read_until(b'\n', &mut bytes)?;
            if read == 0 || bytes.last() != Some(&b'\n') {
                break;
            }
            match line_offset(&mut bytes) {
                Some(offset) if offset > durable => break,
                Some(offset) => {
                    self.gap = None;
                    lines.push(ShippedLine {
                        offset,
                        position,
                        bytes,
                    });
                }
                None => {
                    self.gap.get_or_insert(position);
                    eprintln!(
                        "soma-api: runner shipper skipped an unreadable journal line at byte {position} of {}",
                        self.path.display()
                    );
                }
            }
            position += read as u64;
        }
        self.position = position;
        Ok(lines)
    }
}

/// The shipper's record of the highest offset the control plane has stored.
pub struct AckFile {
    path: PathBuf,
}

impl AckFile {
    #[must_use]
    pub fn beside(journal: &Path) -> Self {
        Self {
            path: journal.with_extension("acked"),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stored acknowledgement, or 0 when nothing was ever acknowledged.
    ///
    /// # Errors
    ///
    /// Returns a read failure other than the file being absent, or unparseable contents.
    pub fn load(&self) -> io::Result<u64> {
        match std::fs::read_to_string(&self.path) {
            Ok(contents) => contents
                .trim()
                .parse()
                .map_err(|_| corrupt("the acknowledgement file is not a number")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error),
        }
    }

    /// Replaces the stored acknowledgement atomically.
    ///
    /// # Errors
    ///
    /// Returns the write, sync, or rename failure.
    pub fn store(&self, acked: u64) -> io::Result<()> {
        let temporary = self.path.with_extension("acked.tmp");
        let mut file = File::create(&temporary)?;
        file.write_all(acked.to_string().as_bytes())?;
        file.sync_data()?;
        std::fs::rename(&temporary, &self.path)
    }
}
