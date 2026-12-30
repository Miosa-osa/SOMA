//! What the Suspensions here still need of the prepared store (ADR 0054).

use std::collections::BTreeSet;

use soma::{GenerationId, InstanceId};
use soma_hostd::suspension::store::StoreError;

use super::{
    custody::entries,
    grace::Moment,
    store::{Suspensions, now_unix, parse_id},
};
use crate::InstanceHolds;

impl Suspensions {
    /// The Generation every Suspension that can still be resumed was captured over, which its
    /// resume launches again.
    ///
    /// The Instance has ended by then, so its record names nothing. A Suspension is named here by
    /// its own identity. One still being sealed, and one whose header does not read, could need
    /// any Generation. One that expired holds its own for the hour it is kept, because a clock
    /// that is set right makes it one that can be resumed, and needs none after it.
    ///
    /// Read after the listing of the Instances: one that was still in that listing holds its
    /// Generation there, and one that had ended is staged or sealed here by now.
    ///
    /// # Errors
    ///
    /// Returns the failure to read the store. A state root that never held a Suspension has none.
    pub(crate) fn generation_holds(&self) -> std::io::Result<InstanceHolds> {
        self.generation_holds_at(Moment::now().as_ref())
    }

    pub(super) fn generation_holds_at(
        &self,
        moment: Option<&Moment>,
    ) -> std::io::Result<InstanceHolds> {
        let ids = |directory: &std::path::Path| {
            Ok::<_, std::io::Error>(
                entries(directory)?
                    .into_iter()
                    .filter_map(|path| parse_id(path.file_name()?.to_str()?))
                    .collect::<BTreeSet<_>>(),
            )
        };
        // The staging directory goes only after the seal it is for has its final name.
        let staged = ids(&self.root.join("staging"))?;
        let sealed = ids(&self.root)?;
        let now = now_unix();
        let mut holds = InstanceHolds::default();
        for id in staged.union(&sealed) {
            let name = InstanceId::new(id.hex()).map_err(std::io::Error::other)?;
            match self.store().header(*id) {
                Ok(header)
                    if header.expired_at(now)
                        && self.kept_its_hour(*id, header.expires_unix, moment) => {}
                Ok(header) => {
                    let generation = format!("sha256:{}", header.generation.hex());
                    let generation =
                        GenerationId::new(generation).map_err(std::io::Error::other)?;
                    holds.held.push((name, generation));
                }
                // Resumed or destroyed since it was listed, or resumed from another process.
                Err(StoreError::Missing) if !staged.contains(id) => {
                    if self.holds(*id).unwrap_or(true) {
                        holds.unattributed.push(name);
                    }
                }
                Err(_) => holds.unattributed.push(name),
            }
        }
        Ok(holds)
    }
}
