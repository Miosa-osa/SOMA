//! The routes that read and change one sandbox's network (ADR 0096).

use super::{ApiError, InstanceId, Method, Route};
use crate::runner::windows::valid_window_id;

/// What a request asks of a sandbox's network.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NetworkRoute {
    /// `GET .../network`: the network the create named and the window this service holds open.
    Read,
    /// `POST .../network/egress`: open an egress window on a sandbox created windowed.
    Open,
    /// `DELETE .../network/egress/{window}`: close that window.
    Close(String),
}

impl NetworkRoute {
    /// Names the operation for the response envelope.
    #[must_use]
    pub const fn operation(&self) -> &'static str {
        match self {
            Self::Read => "sandbox.network",
            Self::Open => "sandbox.network.egress.open",
            Self::Close(_) => "sandbox.network.egress.close",
        }
    }
}

/// Resolves what follows `/v1/sandboxes/{instance}/network`.
pub(super) fn resolve(
    method: Method,
    instance: InstanceId,
    rest: &[&str],
) -> Result<Route, ApiError> {
    let network = match (rest, method) {
        ([], Method::Get) => NetworkRoute::Read,
        (["egress"], Method::Post) => NetworkRoute::Open,
        (["egress", window], Method::Delete) => {
            if !valid_window_id(window) {
                return Err(ApiError::invalid(
                    "window_id must be 1 to 64 letters, digits, '-', '_' or '.'",
                ));
            }
            NetworkRoute::Close((*window).to_owned())
        }
        ([] | ["egress"] | ["egress", _], _) => return Err(ApiError::method_not_allowed()),
        _ => return Err(ApiError::not_found()),
    };
    Ok(Route::Network(instance, network))
}
