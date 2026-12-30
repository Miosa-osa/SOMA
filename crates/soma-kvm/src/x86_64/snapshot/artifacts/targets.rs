//! Where a capture writes its objects: names in a directory, or files the caller opened.

use std::fs::File;
use std::io::{Error, ErrorKind};

use super::{Artifact, SnapshotError, SnapshotPaths, Staging};

/// Where one capture writes its three objects.
pub enum CaptureTargets {
    /// Staged under private names in this directory, then published under the certified ones.
    Directory(SnapshotPaths),
    /// Written into these files, whose owner publishes them.
    Files(SnapshotFiles),
}

/// Three files that take one snapshot, for a process that has no directory to create them in.
///
/// Memory and the overlay must already have the length of the guest's RAM and of its head, all of
/// it zeros, because the jail admits no call that sets a length. The state must be empty.
pub struct SnapshotFiles {
    memory: Option<File>,
    overlay: Option<File>,
    state: Option<File>,
}

impl SnapshotFiles {
    /// Names the file each object is written into; a machine without a head has no overlay.
    #[must_use]
    pub const fn new(memory: File, overlay: Option<File>, state: File) -> Self {
        Self {
            memory: Some(memory),
            overlay,
            state: Some(state),
        }
    }
}

impl CaptureTargets {
    /// Opens the object `artifact` is written to.
    ///
    /// # Errors
    ///
    /// Returns the refusal or the failure to create a staging object, or that no file was handed
    /// over for this artifact.
    pub(in crate::x86_64::snapshot) fn create(
        &mut self,
        artifact: Artifact,
    ) -> Result<Staging, SnapshotError> {
        match self {
            Self::Directory(paths) => {
                let published = match artifact {
                    Artifact::Memory => paths.memory(),
                    Artifact::Overlay => paths.overlay(),
                    _ => paths.state(),
                };
                Staging::create(paths, artifact, published)
            }
            Self::Files(files) => {
                let file = match artifact {
                    Artifact::Memory => files.memory.take(),
                    Artifact::Overlay => files.overlay.take(),
                    _ => files.state.take(),
                };
                file.map(|file| Staging::over(artifact, file, None))
                    .ok_or_else(|| {
                        let missing = Error::from(ErrorKind::NotFound);
                        SnapshotError::io(artifact, "take the file handed over", &missing)
                    })
            }
        }
    }

    /// Makes the published names durable; files that were handed over have none.
    ///
    /// # Errors
    ///
    /// Returns the open or sync failure.
    pub(in crate::x86_64::snapshot) fn sync_directory(&self) -> Result<(), SnapshotError> {
        match self {
            Self::Directory(paths) => super::sync_directory(paths.directory()),
            Self::Files(_) => Ok(()),
        }
    }
}

impl Staging {
    /// Gives a staged object the length of what was written, which a trailing hole left short, and
    /// checks that a file that was handed over has it.
    pub(super) fn settle_length(&self) -> Result<(), SnapshotError> {
        if self.names.is_some() {
            return self
                .file
                .set_len(self.written)
                .map_err(|error| SnapshotError::io(self.artifact, "set length", &error));
        }
        let length = self
            .file
            .metadata()
            .map_err(|error| SnapshotError::io(self.artifact, "stat", &error))?
            .len();
        if length == self.written {
            return Ok(());
        }
        let wrong = Error::from(ErrorKind::InvalidInput);
        Err(SnapshotError::io(
            self.artifact,
            "match the length of the file handed over",
            &wrong,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;
    use crate::snapshot::Digest;

    fn handed(length: u64) -> (File, CaptureTargets) {
        let file = tempfile::tempfile().expect("file");
        file.set_len(length).expect("length");
        let targets = CaptureTargets::Files(SnapshotFiles::new(
            file.try_clone().expect("the same file"),
            None,
            tempfile::tempfile().expect("state"),
        ));
        (file, targets)
    }

    #[test]
    fn a_file_that_was_handed_over_takes_the_object_with_its_holes() {
        let (mut file, mut targets) = handed(3 * 4096);
        let mut object = targets.create(Artifact::Memory).expect("object");
        let bytes = [vec![0_u8; 4096], vec![7; 4096], vec![0; 4096]];
        for page in &bytes {
            object.write(page).expect("write");
        }
        let expected = bytes.concat();
        assert_eq!(object.seal().expect("seal"), Digest::of(&expected));
        object.link().expect("nothing to publish");
        targets.sync_directory().expect("nothing to sync");

        let mut read = Vec::new();
        std::io::Seek::rewind(&mut file).expect("rewind");
        file.read_to_end(&mut read).expect("read");
        assert_eq!(read, expected);
    }

    #[test]
    fn a_file_of_another_length_or_with_old_bytes_is_refused() {
        let (_file, mut targets) = handed(3 * 4096);
        let mut object = targets.create(Artifact::Memory).expect("object");
        object.write(&[7; 2 * 4096]).expect("write");
        assert!(matches!(object.seal(), Err(SnapshotError::Io { .. })));

        let (file, mut targets) = handed(4096);
        std::os::unix::fs::FileExt::write_all_at(&file, b"old", 0).expect("old bytes");
        let mut object = targets.create(Artifact::Memory).expect("object");
        object.write(&[0; 4096]).expect("write");
        assert!(matches!(
            object.seal(),
            Err(SnapshotError::StagingDigestMismatch(Artifact::Memory))
        ));
        assert!(targets.create(Artifact::Overlay).is_err(), "none was given");
    }
}
