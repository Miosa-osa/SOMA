use std::time::Duration;

use super::{MAX_ARTIFACT_BYTES, announced_length, platform_only, receive_limit};
use crate::envelope::ApiError;
use crate::http::request::{Method, Request};

fn request(headers: &[(&str, &str)]) -> Request {
    Request::from_parts(
        Method::Put,
        "/v1/checkpoints/imports/0123456789abcdef0123456789abcdef/memory".to_owned(),
        headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        Vec::new(),
    )
}

#[test]
fn only_the_platform_reaches_a_transfer_route() {
    assert_eq!(
        platform_only(&request(&[("x-soma-tenant", "soma-platform")])),
        Ok(())
    );
    let tenant = platform_only(&request(&[("x-soma-tenant", "acme")])).expect_err("a tenant");
    assert_eq!(tenant.status(), 404);
    let anonymous = platform_only(&request(&[])).expect_err("no identity");
    assert_eq!(anonymous.status(), 401);
}

#[test]
fn a_received_artifact_needs_an_exact_bounded_length() {
    assert_eq!(
        announced_length(&request(&[("content-length", "4096")])),
        Ok(4096)
    );
    let chunked = announced_length(&request(&[("transfer-encoding", "chunked")]));
    assert_eq!(chunked.map_err(ApiError::status), Err(411));
    assert_eq!(
        announced_length(&request(&[])).map_err(ApiError::status),
        Err(411)
    );
    let too_large = (MAX_ARTIFACT_BYTES + 1).to_string();
    assert_eq!(
        announced_length(&request(&[("content-length", too_large.as_str())]))
            .map_err(ApiError::status),
        Err(413)
    );
    assert_eq!(
        announced_length(&request(&[("content-length", "ten")])).map_err(ApiError::status),
        Err(400)
    );
}

/// The body of an artifact had no total limit at all, so a sender could drip it for ever.
#[test]
fn an_artifact_has_a_total_time_that_grows_with_its_announced_length() {
    let minute = Duration::from_secs(60);
    assert_eq!(receive_limit(0), minute);
    // 8 GiB at the slowest speed that is still served.
    assert_eq!(
        receive_limit(8 << 30),
        minute + Duration::from_secs(8 * 4_096)
    );
    assert!(receive_limit(MAX_ARTIFACT_BYTES) > receive_limit(8 << 30));
}
