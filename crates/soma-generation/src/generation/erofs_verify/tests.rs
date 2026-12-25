use std::io::{Seek as _, SeekFrom, Write as _};

use super::*;

/// An image whose root directory holds `files` empty files and an entry `d` that is the root again.
fn root_inside_itself(files: usize) -> ErofsImage {
    const FILE_NID: u64 = 2;
    let mut names = vec![(b"d".to_vec(), 0_u64, FT_DIR)];
    for index in 0..files {
        let mut name = format!("f{index:03}").into_bytes();
        name.resize(255, b'x');
        names.push((name, FILE_NID, FT_REG));
    }
    let mut start = names.len() * 12;
    let mut directory = Vec::new();
    for (name, nid, file_type) in &names {
        directory.extend_from_slice(&nid.to_le_bytes());
        directory.extend_from_slice(&u16::try_from(start).expect("offset").to_le_bytes());
        directory.extend_from_slice(&[*file_type, 0]);
        start += name.len();
    }
    for (name, _, _) in &names {
        directory.extend_from_slice(name);
    }
    assert!(directory.len() <= 4096, "one directory block");

    let mut image = vec![0_u8; 3 * 4096];
    image[1024..1028].copy_from_slice(&0xE0F5_E1E2_u32.to_le_bytes());
    image[1024 + 12] = 12;
    image[1024 + 40] = 1;
    let mut inode = |nid: usize, mode: u16, size: usize, block: u32| {
        let at = 4096 + nid * 32;
        image[at + 4..at + 6].copy_from_slice(&mode.to_le_bytes());
        image[at + 8..at + 12].copy_from_slice(&u32::try_from(size).expect("size").to_le_bytes());
        image[at + 16..at + 20].copy_from_slice(&block.to_le_bytes());
    };
    inode(0, S_IFDIR | 0o755, directory.len(), 2);
    inode(2, S_IFREG | 0o644, 0, 0);
    image[2 * 4096..][..directory.len()].copy_from_slice(&directory);

    let mut file = tempfile::tempfile().expect("a file");
    file.write_all(&image).expect("written");
    file.seek(SeekFrom::Start(0)).expect("rewound");
    ErofsImage::from_file(file, 1 << 20).expect("a superblock")
}

#[test]
fn paths_longer_than_the_tree_are_refused_before_they_are_held() {
    let mut image = root_inside_itself(10);
    // Each round adds ten files under a path two bytes longer than the last: the first round fits.
    let refused = collect_nodes(&mut image, 0, 1_000_000, 4096).expect_err("a loop");
    assert_eq!(refused.kind(), CompileErrorKind::Integrity);
}
