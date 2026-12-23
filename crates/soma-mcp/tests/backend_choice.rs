//! Which backend a tool call may choose, and which only the server's operator may.

use soma_mcp::{
    BackendTarget, DoctorStatus, LocalToolRuntime, RuntimeFailureKind, RuntimeRequest,
    RuntimeResponse, ToolRuntime as _,
};

async fn refused(runtime: &LocalToolRuntime, backend: BackendTarget) -> bool {
    let listing = runtime.invoke(RuntimeRequest::List { backend }).await;
    let doctor = runtime.invoke(RuntimeRequest::Doctor { backend }).await;
    let Ok(RuntimeResponse::Doctor(report)) = doctor else {
        panic!("doctor always reports");
    };
    let refused = listing.is_err_and(|error| error.kind() == RuntimeFailureKind::Unsupported);
    assert_eq!(refused, report.status == DoctorStatus::Unsupported);
    refused
}

/// An agent that could pick a container would trade the machine boundary away on its own.
#[tokio::test]
async fn a_call_cannot_choose_a_container_the_operator_did_not() {
    let state = std::env::temp_dir().join(format!("soma-mcp-backend-{}", std::process::id()));
    let server = LocalToolRuntime::new(None, Some(state.clone()));

    assert!(refused(&server, BackendTarget::Docker).await);
    assert!(
        refused(
            &server.clone().with_backend(BackendTarget::Kvm),
            BackendTarget::Docker
        )
        .await
    );

    let docker = server.with_backend(BackendTarget::Docker);
    assert!(!refused(&docker, BackendTarget::Docker).await);
    assert!(!refused(&docker, BackendTarget::Auto).await);
    assert!(refused(&docker, BackendTarget::Kvm).await);
    let _ = std::fs::remove_dir_all(state);
}
