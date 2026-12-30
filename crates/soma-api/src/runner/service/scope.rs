//! The API-key scope each route requires, by the control plane's own table.
//!
//! The control plane's standard pipeline checks a key's scopes on every route
//! (`Web.Authz`); a runner that only authenticated the key would let one minted for creates run
//! commands, read files and destroy sandboxes. The scope a route requires here is the one the
//! same route requires there, so a key does on a runner exactly what it does on the platform.

use super::{Forward, Route};
use crate::runner::{
    files::FileCall,
    keys::Principal,
    public_wire::PlatformError,
    service::{Runner, RunnerResponse},
};

const CREATE_SCOPE: &str = "sandboxes:create";
const READ_SCOPE: &str = "sandboxes:read";
const WRITE_SCOPE: &str = "sandboxes:write";
pub(in crate::runner::service) const EXEC_SCOPE: &str = "sandboxes:exec";

impl Route<'_> {
    /// The scope a key needs for this route; `None` for a route that needs no key at all.
    ///
    /// A create that carries a command needs [`EXEC_SCOPE`] as well, which only its body can
    /// say, so the create checks that itself once the body is parsed.
    fn required_scope(self) -> Option<&'static str> {
        Some(match self {
            Self::Health | Self::NotFound => return None,
            Self::Create => CREATE_SCOPE,
            Self::Get(_) | Self::List | Self::ListCheckpoints | Self::Network(_) => READ_SCOPE,
            Self::Pause(_)
            | Self::Resume(_)
            | Self::Checkpoint(_)
            | Self::DeleteCheckpoint(_)
            | Self::DeleteSandboxCheckpoint(..)
            | Self::Destroy(_)
            | Self::Restore(_)
            | Self::Fork(_)
            | Self::Extend(_)
            | Self::EgressOpen(_)
            | Self::EgressClose(..) => WRITE_SCOPE,
            Self::Exec(_) | Self::ExecStream(_) | Self::Tunnel(..) => EXEC_SCOPE,
            Self::Files(_, call) => file_scope(call),
            Self::Forward(forward) => forward_scope(forward),
        })
    }
}

/// `Web.SandboxFilesController`: the calls that only read need `sandboxes:read`, and every
/// other one needs `sandboxes:exec`. A platform route this runner does not serve is a read, so
/// its caller is still told that it is not served here.
const fn file_scope(call: FileCall) -> &'static str {
    match call {
        FileCall::List
        | FileCall::Read
        | FileCall::Stat
        | FileCall::Download
        | FileCall::Unserved(_) => READ_SCOPE,
        FileCall::Write
        | FileCall::MakeDirectory
        | FileCall::Rename
        | FileCall::Delete
        | FileCall::Chmod
        | FileCall::Upload
        | FileCall::RawUpload => EXEC_SCOPE,
    }
}

/// The forwarded routes: reading `resources` is a read, changing them or stopping the sandbox
/// is a write, and the filesystem and terminal operations act inside the guest as an exec does.
fn forward_scope(forward: Forward<'_>) -> &'static str {
    let resources = forward.suffix.starts_with("/resources");
    let stop = forward.suffix.starts_with("/stop");
    match forward.method {
        crate::http::request::Method::Get if resources => READ_SCOPE,
        _ if resources || stop => WRITE_SCOPE,
        _ => EXEC_SCOPE,
    }
}

impl Runner {
    /// Refuses a key whose scopes do not grant the scope `route` requires.
    ///
    /// The dispatcher asks before a request is forwarded: the owning runner checks again, but a
    /// key that may not make the call is told so here, without a peer being asked on its behalf.
    pub(in crate::runner::service) fn route_scoped(
        &self,
        principal: &Principal,
        route: Route<'_>,
    ) -> Result<(), Box<RunnerResponse>> {
        route
            .required_scope()
            .map_or(Ok(()), |scope| self.scoped(principal, scope))
    }

    /// Refuses a key whose scopes do not grant `scope`, as the control plane refuses it.
    pub(in crate::runner::service) fn scoped(
        &self,
        principal: &Principal,
        scope: &'static str,
    ) -> Result<(), Box<RunnerResponse>> {
        if principal
            .key
            .scopes
            .permits(scope, self.config.require_key_scopes)
        {
            return Ok(());
        }
        let refusal = PlatformError::new(
            403,
            "FORBIDDEN",
            &format!("insufficient scope - this action requires the '{scope}' scope"),
            false,
        )
        .with_details(serde_json::json!({"required_scope": scope}));
        Err(Box::new(RunnerResponse::platform(&refusal)))
    }
}

#[cfg(test)]
#[path = "key_scope_tests.rs"]
mod tests;
