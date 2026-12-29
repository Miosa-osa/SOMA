//! A window that outlives a restart of the guest it was opened for.

use std::time::Instant;

use soma::InstanceId;

use super::{
    Deny, EgressSetFailure, EgressSetOutcome, EgressSetRequest, KvmBackend, Watch, locked,
};

impl Watch {
    /// Goes on with the machine a restart started in place of the one that ended.
    pub(in crate::backend::kvm::host) fn follow(
        &self,
        backend: &mut KvmBackend,
        instance: &InstanceId,
    ) {
        self.rebind(backend.egress_denier(instance));
        self.reopen(|request| backend.set_egress_resident(instance, request));
    }

    /// Replaces what denies, for the machine a restart started in place of the one that ended.
    ///
    /// The new machine holds a new bundle, which starts denied, so nothing is due. What was open
    /// opens again with [`Self::reopen`].
    pub(in crate::backend::kvm::host) fn rebind(&self, deny: Option<Deny>) {
        let mut turn = locked(&self.shared.turn);
        *turn = deny;
        let mut state = locked(&self.shared.state);
        (state.due, state.shut) = (None, false);
    }

    /// Opens the window the machine before this one had, for the rest of its time.
    ///
    /// Whoever opened it was answered that it is open until then, and is not told of a guest that
    /// restarted itself. A window that was shut since, or that somebody asked to shut, stays shut.
    pub(in crate::backend::kvm::host) fn reopen(
        &self,
        open: impl FnOnce(EgressSetRequest) -> Result<EgressSetOutcome, EgressSetFailure>,
    ) {
        let turn = locked(&self.shared.turn);
        let window = locked(&self.shared.state).open.take();
        let Some((request, end)) =
            window.filter(|(_, end)| turn.is_some() && *end > Instant::now())
        else {
            return;
        };
        if let Err(failure) = self.flip(true, request, Some(end), || open(request)) {
            eprintln!("soma: a restarted guest does not get its egress window back: {failure:?}");
        }
    }
}
