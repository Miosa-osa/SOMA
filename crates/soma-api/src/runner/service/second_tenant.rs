//! A second tenant on a test runner, for the tests of what one tenant may do to another.

use std::time::Instant;

use super::Runner;
use crate::runner::keys::tests::{event, hash_of};

pub(super) const OTHER_TOKEN: &str = "msk_us_other_tenant";
pub(super) const OTHER_TENANT: &str = "7d1f0c9e-2b3a-4c5d-8e6f-0a1b2c3d4e5f";

/// Publishes `OTHER_TOKEN` for `OTHER_TENANT`, unscoped and enabled, as feed events `first_seq`
/// and the one after it.
pub(super) fn admit(runner: &Runner, first_seq: u64) {
    for line in [
        format!(
            r#"{{"seq":{first_seq},"kind":"key_upsert","key_hash":"{}","key_id":"k-2","tenant_id":"{OTHER_TENANT}","user_id":null,"projects":"*","rate_per_s":null}}"#,
            hash_of(OTHER_TOKEN)
        ),
        format!(
            r#"{{"seq":{},"kind":"tenant_policy","tenant_id":"{OTHER_TENANT}","soma":true,"suspended":false,"max_concurrent_share":null}}"#,
            first_seq + 1
        ),
    ] {
        runner
            .keys()
            .apply(&event(&line), Instant::now())
            .expect("applies");
    }
}
