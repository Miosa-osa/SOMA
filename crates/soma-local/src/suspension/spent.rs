//! What is remembered of a Suspension a resume spent, so that resume sent again is answered.
//!
//! The record names one Instance and holds nothing of its state. It is a hint and never custody:
//! losing it costs a repeat its answer and nothing else.

use std::{
    fs::{self, File},
    io::Read as _,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use soma::{InstanceId, OperationId};
use soma_hostd::SuspensionId;

use super::{
    custody::{Claim, MAX_MARK_BYTES, Mark, entries, read_mark, write_durably},
    store::{Suspensions, create_private, parse_id},
};

/// How long a repeat of a resume is answered after its Suspension was spent.
pub(super) const KEPT_FOR: Duration = Duration::from_hours(24);
/// How many spent Suspensions are remembered; the oldest goes for a newer one.
pub(super) const MAX_KEPT: usize = 1024;

/// The resume that took a Suspension: which operation, for which Instance and which tenant.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Taken {
    pub(crate) operation_id: OperationId,
    pub(crate) instance_id: InstanceId,
    pub(crate) tenant: String,
}

impl Suspensions {
    fn spent(&self) -> PathBuf {
        self.root.join("spent")
    }

    /// The resume `operation` made or began of the Suspension `id`, while that is remembered.
    pub(crate) fn taken_by(
        &self,
        id: &str,
        operation: &OperationId,
    ) -> std::io::Result<Option<Taken>> {
        let Some(id) = parse_id(id) else {
            return Ok(None);
        };
        // Read before the record: a resume writes that one before it removes its mark.
        let begun = match File::open(self.claim_path(id)) {
            Ok(file) => read_mark(&file)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if let Some(mark) = begun.filter(|mark| &mark.operation_id == operation)
            && let Ok(header) = self.store().header(id)
        {
            return Ok(Some(Taken {
                operation_id: mark.operation_id,
                instance_id: mark.instance_id,
                tenant: header.tenant,
            }));
        }
        let mut bytes = Vec::new();
        match File::open(self.spent().join(id.hex())) {
            Ok(file) => file.take(MAX_MARK_BYTES).read_to_end(&mut bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        // One that does not read is one that is not there.
        Ok(serde_json::from_slice::<Taken>(&bytes)
            .ok()
            .filter(|taken| &taken.operation_id == operation))
    }

    /// Remembers that the claimed Suspension was taken by the resume `mark` names, then destroys
    /// it. The Suspension goes whether or not that could be written.
    pub(crate) fn destroy_resumed(&self, mut claim: Claim, mark: &Mark) -> Result<(), String> {
        if let Err(error) = self.remember(claim.id(), mark) {
            eprintln!("soma: a resume could not be remembered for its repeat: {error}");
        }
        // One that could not be destroyed stays marked as spent, and the sweep tries again. When
        // that note could not be written this is the only attempt before another resume or its
        // expiry.
        if !mark.ran
            && let Err(error) = claim.mark_ran()
        {
            eprintln!("soma: a resumed suspension could not be marked as spent: {error}");
        }
        self.destroy_claimed(claim)
    }

    fn remember(&self, id: SuspensionId, mark: &Mark) -> std::io::Result<()> {
        // Its header went in an interrupted destruction, which came after this was written.
        let Ok(header) = self.store().header(id) else {
            return Ok(());
        };
        create_private(&self.spent())?;
        self.forget_spent(MAX_KEPT - 1, None)?;
        let taken = Taken {
            operation_id: mark.operation_id.clone(),
            instance_id: mark.instance_id.clone(),
            tenant: header.tenant,
        };
        write_durably(&self.spent().join(id.hex()), &serde_json::to_vec(&taken)?)
    }

    /// Forgets what is older than `age`, when one is given, and then the oldest beyond `most`.
    pub(super) fn forget_spent(&self, most: usize, age: Option<Duration>) -> std::io::Result<()> {
        let now = SystemTime::now();
        let mut kept = Vec::new();
        for path in entries(&self.spent())? {
            // Another process may forget the same one.
            let Ok(written) = path.metadata().and_then(|it| it.modified()) else {
                continue;
            };
            let old = now.duration_since(written).unwrap_or_default();
            if age.is_some_and(|age| old > age) {
                let _ignored = fs::remove_file(&path);
            } else {
                kept.push((written, path));
            }
        }
        kept.sort();
        let beyond = kept.len().saturating_sub(most);
        for (_, path) in kept.into_iter().take(beyond) {
            let _ignored = fs::remove_file(path);
        }
        Ok(())
    }
}
