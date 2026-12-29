//! What a caller asks of the guest around a capture, and what it is told of it (ADR 0121).

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use soma::CheckpointGuest;
use soma_local::CheckpointReceipt;

use crate::{facade::SandboxFacade, version::ApiVersion};

/// The first API version whose callers are sent what a guest did around its checkpoint.
/// Every other one is sent the receipt it knows, member for member.
const GUEST_SINCE: ApiVersion = ApiVersion::new(1, 19);

/// How long the guest may take to write its files before the capture; naming it asks for that.
#[derive(Clone, Copy, Deserialize)]
#[serde(try_from = "u32")]
pub(crate) struct FlushTimeout(u32);

impl TryFrom<u32> for FlushTimeout {
    type Error = String;

    fn try_from(millis: u32) -> Result<Self, String> {
        if (1..=CheckpointGuest::MAX_FLUSH_MILLIS).contains(&millis) {
            return Ok(Self(millis));
        }
        let most = CheckpointGuest::MAX_FLUSH_MILLIS;
        Err(format!("flush_timeout_ms must be from 1 to {most}"))
    }
}

impl FlushTimeout {
    pub(crate) const fn millis(self) -> u32 {
        self.0
    }
}

/// One published checkpoint as a caller reads it.
#[derive(Serialize)]
pub(super) struct Taken {
    #[serde(flatten)]
    receipt: CheckpointReceipt,
    #[serde(skip_serializing_if = "Option::is_none")]
    guest: Option<CheckpointGuest>,
}

impl Taken {
    /// `receipt`, with what the guest did for a caller that states a version that knows it or
    /// that `asked` the guest for something.
    pub(super) fn of<F: SandboxFacade + ?Sized>(
        facade: &F,
        receipt: CheckpointReceipt,
        asked: bool,
    ) -> Self {
        let told = asked || crate::failure::stated_since(GUEST_SINCE);
        let guest = told.then(|| facade.checkpoint_guest(&receipt));
        Self { receipt, guest }
    }
}

/// Reads a receipt a caller sends back as it was answered, `guest` included, which authorizes
/// nothing and is dropped.
pub(crate) fn echoed<'de, D: Deserializer<'de>>(body: D) -> Result<CheckpointReceipt, D::Error> {
    let mut answered = serde_json::Map::deserialize(body)?;
    answered.remove("guest");
    serde_json::from_value(answered.into()).map_err(D::Error::custom)
}

#[cfg(test)]
pub(crate) mod tests {
    use soma::{CheckpointFlush, CheckpointPrograms};

    use super::*;

    /// What the doubles of this crate answer for every checkpoint.
    pub(crate) const HELD: CheckpointGuest = CheckpointGuest {
        programs: CheckpointPrograms::Frozen,
        stopped_ms: Some(41),
        flush: CheckpointFlush::Written,
    };

    #[test]
    fn a_receipt_is_read_back_as_it_was_answered_and_as_it_always_was() {
        let id = "a".repeat(32);
        let digest = format!("sha256:{}", "1".repeat(64));
        let receipt = serde_json::json!({
            "instance_id": id, "checkpoint_id": id, "generation_id": digest,
            "state_digest": digest, "memory_digest": digest, "memory_bytes": 1,
            "overlay_bytes": 0, "overlay_digest": null,
        });
        let known: CheckpointReceipt = serde_json::from_value(receipt.clone()).expect("receipt");
        let taken = Taken {
            receipt: known.clone(),
            guest: Some(HELD),
        };
        let mut answered = serde_json::to_value(&taken).expect("answer");
        assert_eq!(answered["guest"]["programs"], "frozen");
        assert_eq!(echoed(&answered).expect("with the note"), known);
        assert_eq!(echoed(&receipt).expect("without"), known);
        answered["more"] = true.into();
        assert!(echoed(&answered).is_err(), "nothing else is let through");
    }
}
