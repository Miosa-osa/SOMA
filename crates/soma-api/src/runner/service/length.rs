//! How long the answer of a route may be, and what a tenant that leaves its answers unread is
//! refused for it.
//!
//! An answer is held until its client has taken it, long after its call gave its place back, so
//! what a tenant may leave unread is bounded here. A tenant has two shares of
//! [`MAX_TENANT_ANSWER_BYTES`](crate::runner::unread::MAX_TENANT_ANSWER_BYTES): one for what a
//! sandbox produced, and one for everything else. A client that leaves a few files unread
//! therefore does not cost its tenant's other clients their writes. Each route says in
//! [`Route::length`] which its answer counts in, with no arm for the rest, so one added later says
//! so before it compiles; and every answer given to an admitted key passes [`Runner::counted`].

use crate::runner::{
    files::FileCall,
    ids::SandboxId,
    keys::Principal,
    public_wire::{MAX_REFUSAL_BYTES, PlatformError},
    unread::Account,
};

use super::{
    Runner, RunnerResponse,
    routing::{Forward, Route},
};

/// How long a caller refused for its tenant's unread answers is told to wait.
const UNREAD_RETRY_MS: u64 = 1_000;

/// What decides how long the answer of a route is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Length {
    /// Nothing the caller or a guest says: ids, times and words of the runner's own. Served
    /// whatever its tenant leaves unread.
    Fields,
    /// What the caller sent, within the bounds its fields have: a path, a file's name, the shape
    /// of a machine in its receipt. Refused while the share it counts in is full.
    Echo,
    /// What a guest wrote or holds, or how many sandboxes there are. Refused while the share it
    /// counts in, which is its own, is full.
    Open,
}

impl Length {
    /// The most bytes such an answer has.
    ///
    /// The longest echo is an upload's: a path of 4,096 bytes and a file name of 16 KiB, the most
    /// a multipart header may have, each six times as long as JSON when it is control characters.
    const fn most(self) -> usize {
        match self {
            Self::Fields => MAX_REFUSAL_BYTES,
            Self::Echo => 128 * 1024,
            Self::Open => usize::MAX,
        }
    }
}

impl Route<'_> {
    /// How long the answer of this route may be when it is served; a refusal is always `Fields`.
    ///
    /// A create is `Fields` for its own. One that carries a command answers with what the command
    /// wrote, which only its body can say, so the create asks for `Open` room itself.
    pub(super) const fn length(self) -> Length {
        match self {
            Self::Health
            | Self::NotFound
            | Self::Create
            | Self::Get(_)
            | Self::Pause(_)
            | Self::Resume(_)
            | Self::Checkpoint(_)
            | Self::DeleteCheckpoint(_)
            | Self::DeleteSandboxCheckpoint(..)
            | Self::Destroy(_)
            | Self::Tunnel(..)
            | Self::Extend(_)
            | Self::EgressOpen(_)
            | Self::EgressClose(..)
            | Self::Network(_) => Length::Fields,
            Self::Restore(_) | Self::Fork(_) => Length::Echo,
            Self::Exec(_) | Self::ExecStream(_) | Self::List | Self::ListCheckpoints => {
                Length::Open
            }
            Self::Files(_, call) => match call {
                FileCall::Write
                | FileCall::Upload
                | FileCall::RawUpload
                | FileCall::Stat
                | FileCall::MakeDirectory
                | FileCall::Rename
                | FileCall::Chmod
                | FileCall::Delete => Length::Echo,
                FileCall::List | FileCall::Read | FileCall::Download | FileCall::Unserved(_) => {
                    Length::Open
                }
            },
            Self::Forward(Forward { suffix, .. }) => match suffix.as_bytes() {
                b"/resources" | b"/stop" => Length::Echo,
                _ => Length::Open,
            },
        }
    }
}

impl Runner {
    /// Where an answer of this length for `tenant` counts until it has been taken.
    pub(super) fn owing(&self, tenant: &str, length: Length) -> Account {
        match length {
            Length::Fields | Length::Echo => self.unread_short.account(tenant),
            Length::Open => self.unread.account(tenant),
        }
    }

    /// Refuses a call while the share its answer would count in is full.
    ///
    /// Asked when a request is let in and again right before it is admitted: it may have waited
    /// for its sandbox in between, and its tenant's others been answered meanwhile. What the
    /// calls then running answer is bounded by their places. A listing takes none, and is looked
    /// at again on its facade.
    pub(super) fn has_read(
        &self,
        principal: &Principal,
        route: Route<'_>,
    ) -> Result<(), Box<RunnerResponse>> {
        let Err(refused) = self.has_room(principal, route.length()) else {
            return Ok(());
        };
        // The caller is using the sandbox all the same, so it does not count as idle.
        if let Some(id) = route.sandbox_id().and_then(SandboxId::parse) {
            drop(self.sandboxes.hold(&id, principal));
        }
        Err(refused)
    }

    /// Refuses an answer of this length while the share it would count in is full.
    pub(super) fn has_room(
        &self,
        principal: &Principal,
        length: Length,
    ) -> Result<(), Box<RunnerResponse>> {
        if length != Length::Fields && self.owing(&principal.key.tenant_id, length).full() {
            return Err(Box::new(RunnerResponse::platform(&unread_answers())));
        }
        Ok(())
    }

    /// Counts the answer of `route` among its tenant's unread ones, where every answer to an
    /// admitted key passes, a refusal and a forwarded answer included.
    ///
    /// The work it tells of is done, and its client must hear of it, so one that is longer than
    /// its route says is sent all the same: a unit test fails on it, and a service logs it.
    pub(super) fn counted(
        &self,
        principal: &Principal,
        route: Route<'_>,
        answered: RunnerResponse,
    ) -> RunnerResponse {
        let length = if answered.status >= 400 {
            Length::Fields
        } else if answered.room.is_some() {
            // It took its room where what a guest produced counts.
            Length::Open
        } else {
            route.length()
        };
        let bytes = answered.body.len();
        if bytes > length.most() {
            let status = answered.status;
            #[cfg(test)]
            panic!("{route:?} answered {status} with {bytes} bytes");
            #[cfg(not(test))]
            eprintln!("soma-api: runner answered {status} with {bytes} bytes, over its bound");
        }
        answered.owed(&self.owing(&principal.key.tenant_id, route.length()))
    }
}

/// The platform error for a call of a tenant whose unread answers fill its share.
pub(super) fn unread_answers() -> PlatformError {
    PlatformError::new(
        429,
        "TENANT_BUSY",
        "this tenant has as many bytes of unread answers on this runner as it may; read or close \
         them, then retry",
        true,
    )
    .with_retry_after_ms(UNREAD_RETRY_MS)
}

#[cfg(test)]
#[path = "length_tests.rs"]
mod tests;
