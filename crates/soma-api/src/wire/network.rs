//! The `network` object of a create: the egress a sandbox starts with (ADR 0096).
//!
//! It is the runner's `network` object, served on the loopback listener too, so the control
//! plane states a sandbox's egress in the same words on both.

use serde::{Deserialize, Serialize};
use soma::{Capabilities, MachineShape};

use crate::envelope::ApiError;

/// The egress a create asks for.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Egress {
    /// No TCP, no UDP, no DNS.
    Denied,
    /// Public destinations only, with the system resolvers.
    Internet,
    /// The operator-admitted unfiltered network.
    Unrestricted,
}

impl Egress {
    /// The word the create body used and its answer echoes.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Internet => "internet",
            Self::Unrestricted => "unrestricted",
        }
    }

    fn capabilities(self) -> Capabilities {
        match self {
            Self::Denied => Capabilities::isolated(),
            Self::Internet => Capabilities::isolated().with_network_access(),
            Self::Unrestricted => Capabilities::isolated().with_unrestricted_network(),
        }
    }
}

/// The `network` object of a create body.
///
/// An unknown key or an unknown egress word is refused, so a misspelling is never served as the
/// default network.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct NetworkBody {
    pub egress: Egress,
    /// Start denied and hold a broker bundle, so an egress window can be opened later.
    #[serde(default)]
    pub windowed: bool,
}

/// What a create that named a network answers with: the network its launch was asked for, which
/// is in force because a launch reports success only once its network is proven (ADR 0086).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct NetworkEcho {
    pub egress: Egress,
    /// Present, and `true`, only for a sandbox created windowed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windowed: Option<bool>,
}

impl NetworkBody {
    /// `shape` with its network capability replaced by the one `named` names, or `shape` as it
    /// is when the create named none.
    ///
    /// The object states the whole network, as it does on the runner: a create that needs a
    /// policy these three words cannot say leaves the object out and states it in the shape.
    ///
    /// # Errors
    ///
    /// Returns a 400 refusal for a window asked next to a network that is not denied: a window
    /// opens the internet on a sandbox that starts with none, so it only makes sense there.
    pub fn shaped(named: Option<Self>, shape: MachineShape) -> Result<MachineShape, ApiError> {
        let Some(named) = named else {
            return Ok(shape);
        };
        if named.windowed && named.egress != Egress::Denied {
            return Err(ApiError::invalid(
                "network.windowed needs network.egress \"denied\"",
            ));
        }
        Ok(shape.with_capabilities(named.egress.capabilities()))
    }

    /// What the create's answer says of this network.
    #[must_use]
    pub fn echo(self) -> NetworkEcho {
        NetworkEcho {
            egress: self.egress,
            windowed: self.windowed.then_some(true),
        }
    }
}
