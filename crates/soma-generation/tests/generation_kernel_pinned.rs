//! What the kernel configuration this checkout pins can build.

use soma_generation::{CompileErrorKind, verify_kernel_config_for};

/// The kernel this checkout builds serves the shapes it is documented to serve, such as a
/// one-processor Template with the default disk, which only policy 8 has.
#[test]
fn the_pinned_kernel_builds_a_small_machine_of_every_fixed_policy() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel");
    let pinned = std::fs::read(root.join("config-x86_64-soma-v1")).unwrap();
    for policy in [1, 2, 5, 6, 7, 8, 9] {
        verify_kernel_config_for(policy, 1, &pinned)
            .unwrap_or_else(|error| panic!("policy {policy}: {error:?}"));
    }
    assert_eq!(
        verify_kernel_config_for(8, 16, &pinned).unwrap_err().kind(),
        CompileErrorKind::Unsupported,
    );
}
