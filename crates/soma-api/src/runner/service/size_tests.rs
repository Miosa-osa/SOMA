//! The create size vocabulary: which machine `size` selects, and the network it carries.
//!
//! The two sizes are checked here against the shape they resolve to rather than against a
//! constant, so a runner that misconfigures its large shape is refused on this path.

use super::{
    params::CreateParams,
    tests::{launch, launch_serving_large, shape},
};
use crate::runner::config::{LargeShape, LaunchConfig};

#[test]
fn a_large_create_is_served_the_large_shape() {
    let parsed = CreateParams::parse(br#"{"size":"large"}"#, 3_600, &launch_serving_large(), true)
        .expect("a runner that configured the large shape serves it");

    assert_eq!(parsed.shape.vcpu_count(), 8);
    assert_eq!(parsed.shape.memory_mib(), 16 * 1024);
    assert_eq!(parsed.shape.storage_mib(), 20 * 1024);
    assert_eq!(
        parsed.shape.capabilities().network_policy().egress(),
        soma::EgressPolicy::PublicInternet,
        "a large create reaches the public internet by default"
    );
    assert_eq!(
        parsed.shape.capabilities().network_policy().dns(),
        &soma::DnsPolicy::System,
    );
}

#[test]
fn a_large_create_is_refused_by_a_runner_that_does_not_serve_it() {
    // The refusal is the same one an unknown size gets, so a caller cannot tell a size this
    // host does not build from a size the platform does not define.
    let refused = CreateParams::parse(br#"{"size":"large"}"#, 3_600, &launch(), true)
        .expect_err("a runner without a large shape refuses one");

    assert_eq!(refused.status, 400);
    assert_eq!(refused.code, "RUNNER_UNSUPPORTED_REQUEST");
}

#[test]
fn the_size_field_only_ever_selects_one_of_the_two_named_shapes() {
    let config = launch_serving_large();
    // `xs` and an absent size both select the runner's own shape, so the byte-for-byte
    // behaviour of every create written before `large` existed is unchanged.
    for body in [r#"{"size":"xs"}"#, "{}"] {
        let parsed = CreateParams::parse(body.as_bytes(), 3_600, &config, true).expect("accepted");
        assert_eq!(parsed.shape, shape(), "{body} selects the runner's shape");
    }
    for body in [
        r#"{"size":"m"}"#,
        r#"{"size":"medium"}"#,
        r#"{"size":"Large"}"#,
        r#"{"size":null}"#,
        r#"{"size":8}"#,
    ] {
        assert_eq!(
            CreateParams::parse(body.as_bytes(), 3_600, &config, true).map_err(|error| error.code),
            Err("RUNNER_UNSUPPORTED_REQUEST"),
            "{body} must be refused"
        );
    }
}

#[test]
fn a_large_create_is_checked_against_the_large_shape() {
    let config = launch_serving_large();
    assert!(
        CreateParams::parse(
            br#"{"size":"large","cpu_count":8,"memory_mb":16384}"#,
            3_600,
            &config,
            true
        )
        .is_ok(),
        "the large shape's own numbers are accepted"
    );
    for body in [
        r#"{"size":"large","cpu_count":1}"#,
        r#"{"size":"large","cpu_count":4}"#,
        r#"{"size":"large","memory_mb":512}"#,
        r#"{"size":"large","memory_mb":32768}"#,
    ] {
        assert!(
            CreateParams::parse(body.as_bytes(), 3_600, &config, true).is_err(),
            "{body} must be refused against the large shape"
        );
    }
}

#[test]
fn a_machine_of_the_large_size_can_be_built_without_a_network() {
    let config = LaunchConfig {
        large: Some(LargeShape {
            public_egress: false,
            ..launch_serving_large().large.expect("large")
        }),
        ..launch()
    };
    let parsed =
        CreateParams::parse(br#"{"size":"large"}"#, 3_600, &config, true).expect("accepted");
    assert_eq!(
        parsed.shape.capabilities().network_policy().egress(),
        soma::EgressPolicy::Denied,
        "public_egress: false builds the same machine with no network"
    );
}

#[test]
fn configured_small_medium_and_image_generations_resolve_and_unknowns_fall_back() {
    use crate::runner::config::SizedShape;

    let mut config = launch();
    config.small = Some(SizedShape {
        image: None,
        vcpu_count: 2,
        memory_mib: 1_024,
        storage_mib: 4_096,
        public_egress: true,
    });
    config.medium = Some(SizedShape {
        image: None,
        vcpu_count: 4,
        memory_mib: 4_096,
        storage_mib: 8_192,
        public_egress: false,
    });
    config.image_generations.insert(
        "ubuntu:24.04".into(),
        "docker.io/library/miosa-ubuntu-2404:latest".into(),
    );

    let small = CreateParams::parse(
        br#"{"size":"small","image":"docker.io/library/ubuntu:24.04"}"#,
        3_600,
        &config,
        true,
    )
    .expect("configured small + mapped image");
    assert_eq!(small.shape.vcpu_count(), 2);
    assert_eq!(small.shape.memory_mib(), 1_024);
    assert_eq!(
        small.image.as_ref().map(soma::OciImage::as_str),
        Some("docker.io/library/miosa-ubuntu-2404:latest")
    );

    let medium = CreateParams::parse(br#"{"size":"medium"}"#, 3_600, &config, true)
        .expect("configured medium");
    assert_eq!(medium.shape.vcpu_count(), 4);
    assert_eq!(medium.shape.memory_mib(), 4_096);

    let custom_image = CreateParams::parse(br#"{"image":"alpine:3.20"}"#, 3_600, &config, true)
        .expect_err("custom image falls back");
    assert_eq!(custom_image.status, 400);
    assert_eq!(custom_image.code, "RUNNER_UNSUPPORTED_REQUEST");
}

#[test]
fn large_and_medium_per_size_image_overrides_resolve_while_keeping_fallback_safety() {
    use crate::runner::config::SizedShape;

    let mut config = launch();
    config.medium = Some(SizedShape {
        image: Some("soma-default:G20-v12".into()),
        vcpu_count: 4,
        memory_mib: 8_192,
        storage_mib: 20_480,
        public_egress: true,
    });
    config.large = Some(LargeShape {
        image: Some("soma-default:G40-v12".into()),
        vcpu_count: 8,
        memory_mib: 16_384,
        storage_mib: 40_960,
        public_egress: true,
    });
    config
        .image_generations
        .insert("ubuntu:24.04".into(), "miosa-ubuntu-2404:G10-v2".into());

    // `size: "large"` with no explicit image uses `large.image` (`soma-default:G40-v12`).
    let large = CreateParams::parse(
        br#"{"size":"large","cpu_count":8,"memory_mb":16384,"disk_mb":40960}"#,
        3_600,
        &config,
        true,
    )
    .expect("configured large with image override");
    assert_eq!(large.shape.vcpu_count(), 8);
    assert_eq!(large.shape.memory_mib(), 16_384);
    assert_eq!(large.shape.storage_mib(), 40_960);
    assert_eq!(
        large.image.as_ref().map(soma::OciImage::as_str),
        Some("soma-default:G40-v12")
    );

    // Explicitly naming the large size's configured image also succeeds.
    let explicit_same = CreateParams::parse(
        br#"{"size":"large","image":"soma-default:G40-v12"}"#,
        3_600,
        &config,
        true,
    )
    .expect("explicit match on large.image");
    assert_eq!(
        explicit_same.image.as_ref().map(soma::OciImage::as_str),
        Some("soma-default:G40-v12")
    );

    // An explicit mapped image in `image_generations` overrides the size default.
    let explicit_mapped = CreateParams::parse(
        br#"{"size":"large","image":"ubuntu:24.04"}"#,
        3_600,
        &config,
        true,
    )
    .expect("mapped image overrides size default");
    assert_eq!(
        explicit_mapped.image.as_ref().map(soma::OciImage::as_str),
        Some("miosa-ubuntu-2404:G10-v2")
    );

    // Unmapped custom image on large still falls back with RUNNER_UNSUPPORTED_REQUEST.
    let unmapped = CreateParams::parse(
        br#"{"size":"large","image":"alpine:3.20"}"#,
        3_600,
        &config,
        true,
    )
    .expect_err("unmapped custom image falls back");
    assert_eq!(unmapped.code, "RUNNER_UNSUPPORTED_REQUEST");

    // `medium` uses its own override while `xs` keeps default (`None`).
    let medium = CreateParams::parse(br#"{"size":"medium"}"#, 3_600, &config, true)
        .expect("medium with image override");
    assert_eq!(
        medium.image.as_ref().map(soma::OciImage::as_str),
        Some("soma-default:G20-v12")
    );
    let xs = CreateParams::parse(br#"{"size":"xs"}"#, 3_600, &config, true).expect("xs");
    assert_eq!(xs.image, None);
}
