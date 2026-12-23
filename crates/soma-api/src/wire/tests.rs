use super::*;

#[test]
fn create_sandbox_body_defaults_tuning_off_and_forwards_opt_in() {
    let default_body: CreateSandboxBody =
        serde_json::from_str(r#"{"image":"docker.io/library/node:22"}"#).expect("valid body");
    let (_, default_req) = default_body.into_facade().expect("facade");
    assert!(
        !default_req.ephemeral_writeback()
            && !default_req.huge_pages()
            && default_req.cpu_tier() == CpuTier::Shared
            && !default_req.dedicated_cpu()
            && !default_req.keep_alive()
    );
    let shared_body: CreateSandboxBody =
        serde_json::from_str(r#"{"image":"docker.io/library/node:22","cpu_tier":"shared"}"#)
            .expect("shared body");
    let (_, shared_req) = shared_body.into_facade().expect("facade");
    assert_eq!(shared_req.cpu_tier(), CpuTier::Shared);
    assert!(!shared_req.dedicated_cpu() && !shared_req.keep_alive());
    let eco_body: CreateSandboxBody =
        serde_json::from_str(r#"{"image":"docker.io/library/node:22","cpu_tier":"eco"}"#)
            .expect("eco body");
    let (_, eco_req) = eco_body.into_facade().expect("facade");
    assert_eq!(eco_req.cpu_tier(), CpuTier::Eco);
    assert!(!eco_req.dedicated_cpu() && !eco_req.keep_alive());
    let tuned_body: CreateSandboxBody = serde_json::from_str(
        r#"{"image":"docker.io/library/node:22","ephemeral_writeback":true,"huge_pages":true,"cpu_tier":"dedicated","keep_alive":true}"#,
    )
    .expect("tuned body");
    let (_, tuned_req) = tuned_body.into_facade().expect("facade");
    assert!(
        tuned_req.ephemeral_writeback()
            && tuned_req.huge_pages()
            && tuned_req.cpu_tier() == CpuTier::Dedicated
            && tuned_req.dedicated_cpu()
            && tuned_req.keep_alive()
    );
    let bad: CreateSandboxBody =
        serde_json::from_str(r#"{"image":"docker.io/library/node:22","cpu_tier":"bogus"}"#)
            .expect("parses");
    let err = bad.into_facade().expect_err("bogus cpu_tier is refused");
    assert_eq!(err.status(), 400);
    assert_eq!(
        err.body().message,
        "cpu_tier must be \"shared\", \"dedicated\", or \"eco\""
    );
}
