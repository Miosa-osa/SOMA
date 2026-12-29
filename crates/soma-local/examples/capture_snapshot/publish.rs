//! Turning one capture outcome into a published, certified Generation.
//!
//! The ready identity is published last, so a prepared entry is either a Candidate or a
//! complete Generation, never a partially promoted mixture. Everything before that point is
//! reversible; the identity is the one step that makes the entry launchable.

use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    io::{Seek as _, Write as _},
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
};

use soma_generation::{
    ArtifactDescriptor, ArtifactRole, CompilerProfile, PublishedCandidate, Sha256Digest,
    SnapshotSource, certify_candidate, install_snapshot, promote_candidate,
};
use soma_kvm::x86_64::{Artifact, measure_artifact};
use soma_vmm::sandbox::SourceOutputs;

pub(super) fn candidate_bytes(hex: &str) -> Result<[u8; 32], Box<dyn Error>> {
    let hex = hex
        .strip_prefix("sha256:")
        .ok_or("candidate id is not sha256")?;
    if hex.len() != 64 {
        return Err("candidate id is not 32 bytes".into());
    }
    let mut bytes = [0_u8; 32];
    for (index, pair) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        bytes[index] = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
    }
    Ok(bytes)
}

/// Copies the sterile overlay template into the writable head the source machine boots with.
pub(super) fn source_head(template: &mut File, path: &Path) -> Result<File, Box<dyn Error>> {
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(true).read(true).write(true);
    let mut head = options.open(path)?;
    std::io::copy(template, &mut head)?;
    Ok(head)
}

/// Publishes the ready identity last so a prepared entry is either a Candidate or a complete
/// Generation, never a partially promoted mixture.
fn publish_generation_id(entry: &Path, identity: &str) -> Result<(), Box<dyn Error>> {
    let path = entry.join("generation.id");
    if path.exists() {
        return existing_generation_id(&path, identity);
    }
    let temporary = entry.join(format!(
        ".generation.id.{}.{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true).mode(0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(identity.as_bytes())?;
    file.sync_all()?;
    match fs::hard_link(&temporary, &path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            fs::remove_file(&temporary)?;
            return existing_generation_id(&path, identity);
        }
        Err(error) => {
            let _ignored = fs::remove_file(&temporary);
            return Err(error.into());
        }
    }
    fs::remove_file(&temporary)?;
    File::open(entry)?.sync_all()?;
    Ok(())
}

fn existing_generation_id(path: &Path, identity: &str) -> Result<(), Box<dyn Error>> {
    let existing = fs::read_to_string(path)?;
    if existing == identity {
        Ok(())
    } else {
        Err("generation.id already names another Generation".into())
    }
}

/// The three objects of a snapshot, which a capture writes and this program publishes.
///
/// They have staging names until [`Self::publish`], and the state manifest is named last, so a
/// directory that contains it contains everything it names.
pub(super) struct Staged {
    memory: File,
    overlay: File,
    state: File,
    memory_bytes: u64,
    overlay_bytes: u64,
}

impl Staged {
    /// Creates the objects with the lengths they will have, because a jailed capture may not set
    /// a length.
    pub(super) fn create(
        snapshot: &Path,
        memory_bytes: u64,
        overlay_bytes: u64,
    ) -> Result<Self, Box<dyn Error>> {
        let create = |name: &str, bytes| {
            let mut options = OpenOptions::new();
            options.create_new(true).read(true).write(true);
            let file = options.open(snapshot.join(name).with_extension("staging"))?;
            file.set_len(bytes).map(|()| file)
        };
        Ok(Self {
            memory: create(MEMORY, memory_bytes)?,
            overlay: create(OVERLAY, overlay_bytes)?,
            state: create(STATE, 0)?,
            memory_bytes,
            overlay_bytes,
        })
    }

    pub(super) fn outputs(&self, console: File) -> Result<SourceOutputs, Box<dyn Error>> {
        Ok(SourceOutputs {
            state: self.state.try_clone()?,
            memory: self.memory.try_clone()?,
            console,
            overlay: Some(self.overlay.try_clone()?),
        })
    }

    /// Describes the memory, the overlay and the state as they are now, and leaves each file at
    /// its start for the one who reads it next.
    fn measured(&mut self) -> Result<[ArtifactDescriptor; 3], Box<dyn Error>> {
        let describe = |role, artifact, file: &mut File| -> Result<_, Box<dyn Error>> {
            let measured = measure_artifact(artifact, file)?;
            file.rewind()?;
            Ok(ArtifactDescriptor {
                role,
                digest: Sha256Digest::from_bytes(*measured.digest.as_bytes()),
                size: measured.size,
            })
        };
        Ok([
            describe(
                ArtifactRole::MemorySnapshot,
                Artifact::Memory,
                &mut self.memory,
            )?,
            describe(
                ArtifactRole::OverlaySnapshot,
                Artifact::Overlay,
                &mut self.overlay,
            )?,
            describe(
                ArtifactRole::StateManifest,
                Artifact::State,
                &mut self.state,
            )?,
        ])
    }

    /// Checks the lengths, syncs the objects, and gives them their names.
    pub(super) fn publish(&self, snapshot: &Path) -> Result<(), Box<dyn Error>> {
        if self.memory.metadata()?.len() != self.memory_bytes
            || self.overlay.metadata()?.len() != self.overlay_bytes
        {
            return Err("the capture left an object of another length".into());
        }
        for (file, name) in [
            (&self.memory, MEMORY),
            (&self.overlay, OVERLAY),
            (&self.state, STATE),
        ] {
            file.sync_all()?;
            let path = snapshot.join(name);
            fs::rename(path.with_extension("staging"), path)?;
        }
        File::open(snapshot)?.sync_all()?;
        Ok(())
    }
}

const MEMORY: &str = "memory.raw";
const OVERLAY: &str = "overlay.raw";
const STATE: &str = "state.somasnap";

/// Installs the objects by what they are now, whatever the capture said of them, certifies the
/// Candidate with them, and publishes the ready identity.
pub(super) fn install_and_publish(
    entry: &Path,
    store: &Path,
    candidate: &PublishedCandidate,
    staged: &mut Staged,
) -> Result<(), Box<dyn Error>> {
    let [memory, overlay, state] = staged.measured()?;
    let report = format!(
        "  memory {} bytes\n  overlay {} bytes\n  state {} bytes",
        memory.size, overlay.size, state.size
    );
    let binding = install_snapshot(
        store,
        SnapshotSource::new(&mut staged.memory, memory),
        SnapshotSource::new(&mut staged.overlay, overlay),
        SnapshotSource::new(&mut staged.state, state),
    )?;
    // The profile is the one the Candidate itself declares. A Candidate built under a newer
    // machine contract cannot be certified under the older profile, and the manifest is what
    // names the contract this machine was actually built as.
    let profile = CompilerProfile::from_policy_version(candidate.manifest.compiler_policy_version)
        .ok_or("the Candidate names a compiler policy this build does not implement")?;
    let certification = certify_candidate(store, candidate, &profile, binding)?;
    let generation = promote_candidate(store, candidate, &certification)?;
    publish_generation_id(entry, generation.id.as_str())?;
    println!(
        "captured {}\n  generation {}\n{report}",
        entry.join("snapshot").display(),
        generation.id.as_str(),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;

    #[test]
    fn what_a_capture_wrote_is_measured_and_can_then_be_read_whole() {
        let directory = tempfile::tempdir().expect("directory");
        let mut staged = Staged::create(directory.path(), 8192, 4096).expect("staged");
        let console = tempfile::tempfile().expect("console");
        let mut outputs = staged.outputs(console).expect("outputs");
        outputs.memory.write_all(&[7; 4096]).expect("memory");
        outputs.state.write_all(b"state").expect("state");
        assert!(!directory.path().join(STATE).exists(), "not published yet");

        staged.publish(directory.path()).expect("published");
        let [memory, _, state] = staged.measured().expect("measured");
        let named = fs::read(directory.path().join(MEMORY)).expect("the name");
        assert_eq!(named, [vec![7; 4096], vec![0; 4096]].concat());
        assert_eq!((memory.size, state.size), (8192, 5));
        assert_eq!(state.digest, Sha256Digest::of(b"state"));
        let mut read = Vec::new();
        staged.memory.read_to_end(&mut read).expect("read");
        assert_eq!(read, named);
    }

    #[test]
    fn an_object_of_another_length_is_not_published() {
        let directory = tempfile::tempdir().expect("directory");
        let staged = Staged::create(directory.path(), 8192, 4096).expect("staged");
        staged.memory.set_len(4096).expect("shorter");
        assert!(staged.publish(directory.path()).is_err());
        assert!(!directory.path().join(MEMORY).exists());
    }
}
