use super::{Digest, MAX_MEMORY_BYTES, MemoryDescriptor, MemoryError, Reader, Writer};
use crate::contract::{V2_MAX_MEMORY_BYTES, V5_MAX_MEMORY_BYTES};

fn digest() -> Digest {
    Digest::of(b"memory")
}

#[test]
fn accepts_a_descriptor_at_the_widest_contract_ceiling() {
    for bytes in [V2_MAX_MEMORY_BYTES, V5_MAX_MEMORY_BYTES] {
        let descriptor = MemoryDescriptor::new(digest(), bytes, 4096).expect("known ceiling");
        assert_eq!(descriptor.size(), bytes);
    }
}

#[test]
fn rejects_zero_unaligned_oversized_and_zero_digest() {
    assert_eq!(
        MemoryDescriptor::new(digest(), 0, 4096),
        Err(MemoryError::ZeroSize)
    );
    assert_eq!(
        MemoryDescriptor::new(digest(), 4097, 4096),
        Err(MemoryError::NotPageAligned {
            size: 4097,
            page_size: 4096
        })
    );
    assert_eq!(
        MemoryDescriptor::new(digest(), 4096, 0),
        Err(MemoryError::NotPageAligned {
            size: 4096,
            page_size: 0
        })
    );
    assert_eq!(
        MemoryDescriptor::new(digest(), MAX_MEMORY_BYTES + 4096, 4096),
        Err(MemoryError::SizeExceedsBound {
            size: MAX_MEMORY_BYTES + 4096,
            bound: MAX_MEMORY_BYTES
        })
    );
    assert_eq!(
        MemoryDescriptor::new(Digest::from_bytes([0; 32]), 4096, 4096),
        Err(MemoryError::ZeroDigest)
    );
}

#[test]
fn verifies_exact_size_and_digest() {
    let bytes = vec![7_u8; 8192];
    let descriptor = MemoryDescriptor::new(Digest::of(&bytes), 8192, 4096).unwrap();
    assert_eq!(descriptor.verify_bytes(&bytes), Ok(()));
    assert_eq!(
        descriptor.verify_bytes(&bytes[..4096]),
        Err(MemoryError::SizeMismatch {
            expected: 8192,
            actual: 4096
        })
    );
    let mut altered = bytes;
    altered[0] = 8;
    assert!(matches!(
        descriptor.verify_bytes(&altered),
        Err(MemoryError::DigestMismatch { .. })
    ));
    assert_eq!(
        descriptor.verify_generation(descriptor.digest(), 8192),
        Ok(())
    );
    assert!(matches!(
        descriptor.verify_generation(digest(), 8192),
        Err(MemoryError::DigestMismatch { .. })
    ));
}

#[test]
fn round_trips_through_the_wire() {
    let descriptor = MemoryDescriptor::new(digest(), 1 << 20, 4096).unwrap();
    let mut writer = Writer::default();
    descriptor.encode(&mut writer);
    let bytes = writer.finish();
    assert_eq!(bytes.len(), 40);
    let mut reader = Reader::new(&bytes);
    assert_eq!(MemoryDescriptor::decode(&mut reader, 4096), Ok(descriptor));
    assert!(matches!(
        MemoryDescriptor::decode(&mut Reader::new(&bytes), 1 << 21),
        Err(MemoryError::NotPageAligned { .. })
    ));
    assert!(matches!(
        MemoryDescriptor::decode(&mut Reader::new(&bytes[..10]), 4096),
        Err(MemoryError::Wire(_))
    ));
}
