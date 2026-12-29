use crate::{
    DestroyRequest, RuntimeRequest, RuntimeResponse, ToolRuntime, identity::generate_operation_id,
    input::LaunchInput,
};
use rmcp::{
    ErrorData, handler::server::wrapper::Parameters, model::CallToolResult, tool, tool_router,
};
use tokio_util::sync::CancellationToken;

use super::super::{
    SomaMcpServer,
    failure::{runtime_failure_result, wrong_result_type},
};

#[tool_router(router = launch_router, vis = "pub(super)")]
impl<R: ToolRuntime> SomaMcpServer<R> {
    #[tool(
        name = "soma_launch",
        description = "Launch a managed SOMA VM from an OCI image. macOS is development-only, a container backend serves only when the server's operator chose it, and unsupported backends fail closed. Cancelling this call destroys the sandbox it made, unless the call named an instance_id.",
        annotations(
            title = "SOMA Launch",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn launch(
        &self,
        cancelled: CancellationToken,
        Parameters(input): Parameters<LaunchInput>,
    ) -> Result<CallToolResult, ErrorData> {
        // Only a sandbox this server named is new for certain, and lost to a caller that gets no
        // answer. One the caller named may be the answer to a repeat, and be in use.
        let unnamed = input.instance_id.is_none();
        let request = crate::LaunchRequest::try_from(input)
            .map_err(|error| ErrorData::invalid_params(error.message(), None))?;
        let operation_id = request.operation_id().clone();
        let instance_id = request.instance_id().clone();
        let backend = request.backend();
        match self.invoke_runtime(RuntimeRequest::Launch(request)).await {
            Ok(RuntimeResponse::Launch(result)) => {
                if cancelled.is_cancelled() && unnamed {
                    self.undo(DestroyRequest::new(
                        generate_operation_id(),
                        instance_id.clone(),
                        backend,
                    ))
                    .await;
                }
                crate::result::machine_result("launch", &operation_id, &instance_id, &result)
                    .map_err(|_| {
                        ErrorData::internal_error(
                            "SOMA runtime returned an invalid managed result",
                            None,
                        )
                    })
            }
            Ok(_) => Err(wrong_result_type()),
            Err(failure) => Ok(runtime_failure_result(
                "launch",
                Some(&operation_id),
                Some(&instance_id),
                &failure,
                None,
            )),
        }
    }
}

impl<R: ToolRuntime> SomaMcpServer<R> {
    /// Destroys the sandbox of a launch whose caller gave it up, and so gets no answer that names
    /// it. It does not take a place among the calls: this one still has the work to end.
    async fn undo(&self, request: DestroyRequest) {
        let instance = request.instance_id().clone();
        if let Err(failure) = self.runtime.invoke(RuntimeRequest::Destroy(request)).await {
            eprintln!(
                "soma-mcp: sandbox {} of a cancelled launch is not destroyed: {:?}",
                instance.as_str(),
                failure.kind()
            );
        }
    }
}
