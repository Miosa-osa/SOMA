//! What a local compile of a rootfs archive checks from the archive bytes alone, before it
//! builds anything: the digest the caller states for the archive, and a digest pin.

mod support;

use std::{fs, path::Path};

use soma::OciDigest;
use soma_generation::{
    PreparedCompileHost, PreparedCompileInput, PreparedCompileRequest, PreparedCompileShape,
    PreparedPublishError, PreparedPublishErrorKind, Sha256Digest, build_oci_layout_from_rootfs_tar,
    compile_prepared_candidate, prepared::rootfs_tar_digests,
};

/// Compiles `tar` under `reference` on a host whose build inputs exist but are not real, so
/// only a refusal that precedes the build can be the answer.
fn compile(
    dir: &Path,
    label: &str,
    tar: &Path,
    reference: &str,
    stated: Option<&OciDigest>,
) -> PreparedPublishError {
    let file = dir.join(format!("input-{label}"));
    let tools = dir.join(format!("tools-{label}"));
    let staging = dir.join(format!("staging-{label}"));
    fs::write(&file, b"placeholder").expect("write input");
    fs::create_dir_all(&tools).expect("tools dir");
    fs::create_dir_all(&staging).expect("staging dir");
    compile_prepared_candidate(
        &staging,
        &PreparedCompileRequest {
            reference,
            input: PreparedCompileInput::RootfsTar(tar),
            shape: PreparedCompileShape::default(),
            rootfs_tar_digest: stated,
        },
        &PreparedCompileHost {
            kernel: &file,
            kernel_config: &file,
            early_init: &file,
            guest_agent: &file,
            erofs_tools: &tools,
            e2fsprogs: &tools,
        },
    )
    .expect_err("the request must be refused")
}

#[test]
fn a_rootfs_archive_is_held_to_its_stated_digest_and_a_pin_to_the_generated_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bytes = support::tar_layer(b"hello custom template\n");
    let tar = dir.path().join("rootfs.tar");
    fs::write(&tar, &bytes).expect("write tar");
    let archive = Sha256Digest::of(&bytes).to_oci();
    let layout = dir.path().join("layout");
    fs::create_dir_all(&layout).expect("layout dir");
    let manifest = build_oci_layout_from_rootfs_tar(&tar, &layout).expect("wrap the archive");
    assert_ne!(manifest, archive);
    // Both digests can be read from the archive alone, which is how an installed entry is
    // matched to the archive of a repeated request without compiling it again.
    let read = rootfs_tar_digests(&tar).expect("hash the archive");
    assert_eq!((&read.archive, &read.manifest), (&archive, &manifest));
    assert_gzip_digests_agree(dir.path(), &bytes);

    // Another archive than the one the caller hashed is refused, and the refusal names what
    // was read.
    let other = Sha256Digest::of(b"another archive").to_oci();
    let wrong = compile(dir.path(), "stated", &tar, "custom/tpl:v1", Some(&other));
    assert_eq!(wrong.kind(), PreparedPublishErrorKind::VerificationFailed);
    assert!(wrong.detail().contains(archive.as_str()));

    // The archive digest is not a pin: a pin names the generated OCI manifest, and the refusal
    // says which digest that is.
    let pinned = format!("custom/tpl@{}", archive.as_str());
    let refused = compile(dir.path(), "pinned", &tar, &pinned, Some(&archive));
    assert_eq!(refused.kind(), PreparedPublishErrorKind::VerificationFailed);
    assert!(refused.detail().contains(manifest.as_str()));

    // With both right, the request passes these checks and fails later, in the build.
    let right = format!("custom/tpl@{}", manifest.as_str());
    let built = compile(dir.path(), "right", &tar, &right, Some(&archive));
    assert_eq!(built.kind(), PreparedPublishErrorKind::CompileFailed);
}

/// A compressed archive has a second input to its manifest, the digest of the decompressed
/// bytes, so the layout written and the digests read must agree for it as well.
fn assert_gzip_digests_agree(dir: &Path, tar: &[u8]) {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut encoder, tar).expect("compress");
    let bytes = encoder.finish().expect("finish gzip");
    let path = dir.join("rootfs.tar.gz");
    fs::write(&path, &bytes).expect("write tar.gz");
    let layout = dir.join("layout-gz");
    fs::create_dir_all(&layout).expect("layout dir");
    let manifest = build_oci_layout_from_rootfs_tar(&path, &layout).expect("wrap the archive");
    let read = rootfs_tar_digests(&path).expect("hash the archive");
    assert_eq!(read.manifest, manifest);
    assert_eq!(read.archive, Sha256Digest::of(&bytes).to_oci());
}

/// Both digests of a compressed archive come from one open file. Read by path twice, a path
/// replaced between the reads yields the archive digest of one file with the manifest of another.
#[cfg(unix)]
#[test]
fn a_replaced_archive_path_never_mixes_the_digests_of_two_files() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let gzip = |content: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
        std::io::Write::write_all(&mut encoder, &support::tar_layer(content)).expect("compress");
        encoder.finish().expect("finish gzip")
    };
    let path = dir.path().join("rootfs.tar.gz");
    let mut settled = Vec::new();
    for content in [vec![b'a'; 1 << 18], vec![b'b'; 1 << 18]] {
        fs::write(&path, gzip(&content)).expect("write");
        settled.push(rootfs_tar_digests(&path).expect("hash the archive"));
    }

    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let bytes = [gzip(&vec![b'a'; 1 << 18]), gzip(&vec![b'b'; 1 << 18])];
            let next = dir.path().join("next");
            for turn in 0.. {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                fs::write(&next, &bytes[turn % 2]).expect("write");
                fs::rename(&next, &path).expect("replace");
            }
        });
        let reads: Vec<_> = (0..100).map(|_| rootfs_tar_digests(&path)).collect();
        stop.store(true, Ordering::Relaxed);
        for read in reads {
            let read = read.expect("hash the archive");
            assert!(settled.contains(&read), "digests of two different files");
        }
    });

    // A link at the path is refused by the open itself, with nothing read through it.
    let link = dir.path().join("link.tar.gz");
    std::os::unix::fs::symlink(&path, &link).expect("link");
    let error = rootfs_tar_digests(&link).expect_err("a link is refused");
    assert_eq!(error.kind(), PreparedPublishErrorKind::VerificationFailed);
    assert!(
        error.detail().contains("symbolic link"),
        "{}",
        error.detail()
    );
}
