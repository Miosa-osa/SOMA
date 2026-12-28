//! Opening a claimed Suspension for the one launch that resumes it.

use std::fs;

use soma::{LaunchMachineRequest, MachineShape, OciImage};
use soma_hostd::{SuspensionId, suspension::store::StoreError};

use super::{
    RESUME_GENERATION_FILE, ResumeRequest, SuspensionFailure,
    custody::{Claim, Plaintext},
    profile::host_profile,
    store::{Kept, Suspensions, describe, now_unix},
};

impl Suspensions {
    /// Claims the Suspension `request` names, for as long as the claim is held.
    pub(crate) fn claim_for(&self, request: &ResumeRequest) -> Result<Claim, SuspensionFailure> {
        // Looked for first, so an identity that names nothing leaves no claim behind it.
        let (id, _) = self.header(&request.suspension_id)?;
        self.claim(id)
    }

    /// Decrypts a claimed Suspension into a fresh directory, ready for a resume launch.
    pub(crate) fn open(
        &self,
        claim: &Claim,
        request: &ResumeRequest,
    ) -> Result<Opened, SuspensionFailure> {
        // Read under the claim: the holder before this one may have resumed it.
        let (id, header) = self.header(&claim.id.hex())?;
        // Left to the sweep, which knows when the host's clock can be believed.
        if header.expired_at(now_unix()) {
            return Err(SuspensionFailure::Expired);
        }
        let store = self.store();
        let here = host_profile()
            .map_err(|error| SuspensionFailure::Store(format!("processor: {error}")))?;
        if header.host_profile != here {
            return Err(SuspensionFailure::OtherHost);
        }
        let kept: Kept = fs::read(self.kept_path(id))
            .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
            .map_err(|error| SuspensionFailure::Store(format!("kept record: {error}")))?;
        let image = match (&request.image, kept.image) {
            (Some(image), _) => image.clone(),
            (None, Some(reference)) => {
                OciImage::parse(reference).map_err(|_| SuspensionFailure::NoImage)?
            }
            (None, None) => return Err(SuspensionFailure::NoImage),
        };
        self.check_disk()?;
        let name = format!("{}-{}", id.hex(), request.operation_id.as_str());
        let plaintext = Plaintext::create(&self.gate(), self.root.join("open").join(name))
            .map_err(|error| SuspensionFailure::Store(error.to_string()))?;
        let directory = plaintext.path();
        let opened = store
            .open(id, now_unix(), directory)
            .map_err(|error| match error {
                StoreError::Expired => SuspensionFailure::Expired,
                StoreError::Missing => SuspensionFailure::Unknown,
                other => SuspensionFailure::Store(describe(&other)),
            })
            .and_then(|header| {
                fs::write(
                    directory.join(RESUME_GENERATION_FILE),
                    header.generation.hex(),
                )
                .map_err(|error| SuspensionFailure::Store(error.to_string()))
            });
        if let Err(failure) = opened {
            if matches!(failure, SuspensionFailure::Expired) {
                let _ignored = fs::remove_file(self.kept_path(id));
            }
            return Err(failure);
        }
        Ok(Opened {
            id,
            plaintext,
            image,
            shape: kept.shape,
        })
    }
}

/// A Suspension decrypted for one resume.
pub(crate) struct Opened {
    id: SuspensionId,
    /// The members, removed with this value if the launch did not remove them already.
    plaintext: Plaintext,
    image: OciImage,
    shape: MachineShape,
}

impl Opened {
    /// The launch that resumes this Suspension as `request`'s new Instance.
    pub(crate) fn launch(&self, request: &ResumeRequest) -> LaunchMachineRequest {
        LaunchMachineRequest::new(
            request.operation_id.clone(),
            request.instance_id.clone(),
            self.image.clone(),
            self.shape.clone(),
        )
        .with_resume(self.id.hex(), self.plaintext.path().to_path_buf())
        .with_keep_alive(request.keep_alive)
    }
}
