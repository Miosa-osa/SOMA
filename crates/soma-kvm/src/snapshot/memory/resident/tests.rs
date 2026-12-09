use std::io::{Seek as _, SeekFrom, Write as _};

use super::{MappingError, ResidentMapping};

#[test]
fn resident_mapping_copies_sparse_and_dense_extents_and_preserves_zero_holes() {
    let mut file = tempfile::tempfile().expect("tempfile");
    // 6 MiB sparse image: non-zero data at offset 0 and offset 4 MiB, hole in the middle.
    let len: u64 = 6 * 1024 * 1024;
    file.set_len(len).expect("set_len");
    file.seek(SeekFrom::Start(0)).expect("seek 0");
    file.write_all(&[0xaa; 8192]).expect("write head");
    file.seek(SeekFrom::Start(4 * 1024 * 1024))
        .expect("seek 4M");
    file.write_all(&[0x55; 4096]).expect("write tail");
    file.flush().expect("flush");

    let mapping = ResidentMapping::map(&file, len).expect("map");
    assert_eq!(mapping.len(), usize::try_from(len).expect("usize"));
    let slice = mapping.as_slice();
    assert!(slice[..8192].iter().all(|b| *b == 0xaa));
    assert!(slice[8192..4 * 1024 * 1024].iter().all(|b| *b == 0));
    assert!(
        slice[4 * 1024 * 1024..4 * 1024 * 1024 + 4096]
            .iter()
            .all(|b| *b == 0x55)
    );
    assert!(slice[4 * 1024 * 1024 + 4096..].iter().all(|b| *b == 0));
}

#[test]
fn resident_mapping_rejects_zero_short_oversized_and_directory() {
    let mut file = tempfile::tempfile().expect("tempfile");
    file.write_all(&[1_u8; 4096]).expect("write");
    assert_eq!(
        ResidentMapping::map(&file, 0).unwrap_err(),
        MappingError::ZeroLength
    );
    assert_eq!(
        ResidentMapping::map(&file, 4097).unwrap_err(),
        MappingError::FileShorterThanMapping {
            file_len: 4096,
            requested: 4097
        }
    );
    assert_eq!(
        ResidentMapping::map(&file, u64::MAX).unwrap_err(),
        MappingError::LengthExceedsAddressSpace(u64::MAX)
    );
    let dir = std::fs::File::open("/").expect("root dir");
    assert_eq!(
        ResidentMapping::map(&dir, 4096).unwrap_err(),
        MappingError::NotRegularFile
    );
}
