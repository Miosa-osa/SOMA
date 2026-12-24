//! Which route a request names.

use crate::{http::request::Method, runner::files::FileCall};

#[path = "scope.rs"]
pub(super) mod scope;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route<'a> {
    Health,
    Create,
    /// `GET /api/v1/sandboxes/{id}`: inspect live sandbox state.
    Get(&'a str),
    /// `POST /api/v1/sandboxes/{id}/pause`: in-place KVM pause.
    Pause(&'a str),
    /// `POST /api/v1/sandboxes/{id}/resume`: in-place KVM resume.
    Resume(&'a str),
    /// `POST /api/v1/sandboxes/{id}/checkpoints`: capture a sandbox checkpoint.
    Checkpoint(&'a str),
    /// `DELETE /api/v1/checkpoints/{checkpoint_id}`: discard a retained checkpoint.
    DeleteCheckpoint(&'a str),
    /// `DELETE /api/v1/sandboxes/{id}/checkpoints/{checkpoint_id}`: discard a sandbox checkpoint.
    DeleteSandboxCheckpoint(&'a str, &'a str),
    Exec(&'a str),
    /// The same command, answered as server-sent events.
    ExecStream(&'a str),
    Destroy(&'a str),
    Restore(&'a str),
    Fork(&'a str),
    /// `GET .../{id}/tunnel/{port}`: an HTTP/1.1 upgrade to raw bytes to a guest port.
    Tunnel(&'a str, &'a str),
    /// `PATCH {"timeout": N}`: reset or extend the sandbox timeout.
    Extend(&'a str),
    /// `POST .../{id}/network/egress`: open an egress window.
    EgressOpen(&'a str),
    /// `DELETE .../{id}/network/egress/{window_id}`: close it.
    EgressClose(&'a str, &'a str),
    /// `GET .../{id}/network`: the network the sandbox was created with and what is in force.
    Network(&'a str),
    /// The caller's own sandboxes on this runner.
    List,
    /// One call of the platform's file contract (`fs/...` or `files/...`).
    Files(&'a str, FileCall),
    Forward(Forward<'a>),
    NotFound,
}

/// Any other per-sandbox route soma-api serves (contract C2), handed to the loopback handler
/// as `method /v1/sandboxes/<instance><suffix>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Forward<'a> {
    pub(super) id: &'a str,
    pub(super) method: Method,
    pub(super) suffix: &'a str,
}

impl<'a> Route<'a> {
    /// Whether the answer may be as long as what a guest or the runner holds for the caller.
    ///
    /// A tenant with its share of answers unread is refused these and nothing else. The answer of
    /// every other route is a few fields, and among them are the calls that keep a sandbox alive,
    /// that end it and that close its network.
    pub(super) fn answers_at_length(self) -> bool {
        match self {
            Self::Exec(_) | Self::ExecStream(_) | Self::List => true,
            Self::Files(_, call) => call.answers_at_length(),
            // A file or a terminal, whose reads are as long as a file read here.
            Self::Forward(forward) => ["/filesystem/", "/terminal/"]
                .iter()
                .any(|group| forward.suffix.starts_with(group)),
            _ => false,
        }
    }

    /// The sandbox id a route names, if it names one.
    pub(super) const fn sandbox_id(self) -> Option<&'a str> {
        match self {
            Self::Get(id)
            | Self::Pause(id)
            | Self::Resume(id)
            | Self::Checkpoint(id)
            | Self::DeleteSandboxCheckpoint(id, _)
            | Self::Exec(id)
            | Self::ExecStream(id)
            | Self::Destroy(id)
            | Self::Restore(id)
            | Self::Fork(id)
            | Self::Extend(id)
            | Self::EgressOpen(id)
            | Self::EgressClose(id, _)
            | Self::Network(id)
            | Self::Tunnel(id, _)
            | Self::Files(id, _) => Some(id),
            Self::Forward(forward) => Some(forward.id),
            Self::Health
            | Self::Create
            | Self::List
            | Self::DeleteCheckpoint(_)
            | Self::NotFound => None,
        }
    }
}

pub(super) fn route<'a>(method: &http::Method, path: &'a str) -> Route<'a> {
    if path == "/healthz" {
        return if method == http::Method::GET {
            Route::Health
        } else {
            Route::NotFound
        };
    }
    if let Some(rest) = path.strip_prefix("/api/v1/checkpoints/") {
        return if method == http::Method::DELETE && !rest.is_empty() && !rest.contains('/') {
            Route::DeleteCheckpoint(rest)
        } else {
            Route::NotFound
        };
    }
    let Some(rest) = path.strip_prefix("/api/v1/sandboxes") else {
        return Route::NotFound;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    let forward = |id: &'a str, method: Method| {
        Route::Forward(Forward {
            id,
            method,
            suffix: &rest[1 + id.len()..],
        })
    };
    match (method, segments.as_slice()) {
        (&http::Method::POST, [""]) => Route::Create,
        (&http::Method::GET, [""]) => Route::List,
        (&http::Method::GET, ["", id]) if !id.is_empty() => Route::Get(id),
        (&http::Method::POST, ["", id, "pause"]) if !id.is_empty() => Route::Pause(id),
        (&http::Method::POST, ["", id, "resume"]) if !id.is_empty() => Route::Resume(id),
        (&http::Method::POST, ["", id, "checkpoints"]) if !id.is_empty() => Route::Checkpoint(id),
        (&http::Method::DELETE, ["", id, "checkpoints", checkpoint_id])
            if !id.is_empty() && !checkpoint_id.is_empty() =>
        {
            Route::DeleteSandboxCheckpoint(id, checkpoint_id)
        }
        (&http::Method::POST, ["", id, "exec"]) if !id.is_empty() => Route::Exec(id),
        (&http::Method::POST, ["", id, "exec", "stream"]) if !id.is_empty() => {
            Route::ExecStream(id)
        }
        (&http::Method::GET, ["", id, "tunnel", port]) if !id.is_empty() => Route::Tunnel(id, port),
        (&http::Method::POST, ["", id, "network", "egress"]) if !id.is_empty() => {
            Route::EgressOpen(id)
        }
        (&http::Method::DELETE, ["", id, "network", "egress", window])
            if !id.is_empty() && !window.is_empty() =>
        {
            Route::EgressClose(id, window)
        }
        (&http::Method::GET, ["", id, "network"]) if !id.is_empty() => Route::Network(id),
        (&http::Method::DELETE, ["", id]) if !id.is_empty() => Route::Destroy(id),
        (&http::Method::POST, ["", id, "restore"]) if !id.is_empty() => Route::Restore(id),
        (&http::Method::POST, ["", id, "fork"]) if !id.is_empty() => Route::Fork(id),
        (&http::Method::PATCH, ["", id]) if !id.is_empty() => Route::Extend(id),
        (&http::Method::GET | &http::Method::PATCH, ["", id, "resources"]) if !id.is_empty() => {
            forward(
                id,
                if method == http::Method::GET {
                    Method::Get
                } else {
                    Method::Patch
                },
            )
        }
        (&http::Method::POST, ["", id, "stop"]) if !id.is_empty() => forward(id, Method::Post),
        (&http::Method::POST, ["", id, "filesystem" | "terminal", operation])
            if !id.is_empty() && !operation.is_empty() =>
        {
            forward(id, Method::Post)
        }
        // Phoenix ignores empty path segments, so `fs/` and `fs` are the same route there.
        (_, ["", id, prefix @ ("fs" | "files"), rest @ ..]) if !id.is_empty() => {
            let rest: Vec<&str> = rest.iter().copied().filter(|s| !s.is_empty()).collect();
            FileCall::resolve(method, prefix, &rest)
                .map_or(Route::NotFound, |call| Route::Files(id, call))
        }
        _ => Route::NotFound,
    }
}
