//! The request bodies whose required fields the surface text names.

use super::INSTANCE;
use crate::handler::checkpoint::{CheckpointBody, DiscardBody};

pub(super) fn checkpoint_requires_its_operation() {
    let operation_field = format!(r#"{{"operation_id":"{INSTANCE}"}}"#);
    assert!(serde_json::from_str::<CheckpointBody>(&operation_field).is_ok());
    assert!(serde_json::from_str::<CheckpointBody>("{}").is_err());
}

pub(super) fn discard_requires_both_its_fields() {
    let digest_field = format!(r#"{{"state_digest":"sha256:{}"}}"#, "a".repeat(64));
    let discard_fields = format!(
        r#"{{"checkpoint_id":"{INSTANCE}","state_digest":"sha256:{}"}}"#,
        "a".repeat(64)
    );
    assert!(serde_json::from_str::<DiscardBody>(&discard_fields).is_ok());
    let checkpoint_field = format!(r#"{{"checkpoint_id":"{INSTANCE}"}}"#);
    assert!(serde_json::from_str::<DiscardBody>(&checkpoint_field).is_err());
    assert!(serde_json::from_str::<DiscardBody>(&digest_field).is_err());
}
