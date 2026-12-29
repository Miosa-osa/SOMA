//! How long a store remembers what an operation asked for.

use super::super::operations::KEPT;
use super::*;

fn numbered(number: usize, fingerprint_byte: u8) -> DetachRequest {
    let mut operation = [0xAA; 16];
    operation[..8].copy_from_slice(&number.to_be_bytes());
    DetachRequest {
        operation: OperationId::new(operation).expect("nonzero"),
        ..detach(1, 9, fingerprint_byte)
    }
}

/// None of these volumes exists, so only the memory of the operation can call one changed.
#[test]
fn a_store_remembers_its_recent_operations_and_forgets_the_oldest() {
    let (_work, volumes) = store();
    let missing = Err(VolumeError::Missing("no sidecar names this volume"));
    for number in 0..=KEPT {
        assert_eq!(volumes.detach(&numbered(number, 1)), missing);
    }
    for recent in [1, KEPT] {
        assert_eq!(
            volumes.detach(&numbered(recent, 2)),
            Err(VolumeError::ChangedIntent)
        );
    }
    assert_eq!(volumes.detach(&numbered(0, 2)), missing);
}
