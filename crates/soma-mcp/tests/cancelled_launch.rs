//! What becomes of a launch its caller cancels while it runs.

use std::sync::{Arc, Mutex};

use rmcp::{
    ServiceExt as _,
    model::{CallToolRequest, CallToolRequestParams, ClientRequest},
    service::PeerRequestOptions,
};
use soma_mcp::{
    ExecutionReceipt, ListResult, MachineResult, MachineState, RuntimeFailure, RuntimeRequest,
    RuntimeResponse, SomaMcpServer, ToolRuntime,
};
use tokio::sync::Semaphore;

/// A runtime whose launches wait until the test lets them end.
#[derive(Clone)]
struct SlowRuntime {
    requests: Arc<Mutex<Vec<RuntimeRequest>>>,
    begun: Arc<Semaphore>,
    may_end: Arc<Semaphore>,
}

impl ToolRuntime for SlowRuntime {
    async fn invoke(&self, request: RuntimeRequest) -> Result<RuntimeResponse, RuntimeFailure> {
        self.requests.lock().expect("ledger").push(request.clone());
        let done = |instance: &soma::InstanceId, state| {
            let receipt = ExecutionReceipt::new(serde_json::json!({"schema_version": 1}));
            MachineResult::new(instance.clone(), state, receipt.expect("receipt"))
        };
        Ok(match request {
            RuntimeRequest::Launch(request) => {
                self.begun.add_permits(1);
                let _ended = self.may_end.acquire().await.expect("open");
                RuntimeResponse::Launch(done(request.instance_id(), MachineState::Ready))
            }
            RuntimeRequest::Destroy(request) => {
                RuntimeResponse::Destroy(done(request.instance_id(), MachineState::Destroyed))
            }
            RuntimeRequest::List { .. } => RuntimeResponse::List(ListResult::new(Vec::new())),
            other => panic!("not asked for: {other:?}"),
        })
    }
}

/// Launches with `named` identities, cancels, and returns the sandbox launched and the ones
/// destroyed once the server has ended.
async fn cancel_a_launch(named: serde_json::Value) -> (String, Vec<String>) {
    let runtime = SlowRuntime {
        requests: Arc::default(),
        begun: Arc::new(Semaphore::new(0)),
        may_end: Arc::new(Semaphore::new(0)),
    };
    let watched = runtime.clone();
    let (server_transport, client_transport) = tokio::io::duplex(128 * 1024);
    let server = tokio::spawn(async move {
        let server = SomaMcpServer::new(runtime).serve(server_transport).await;
        server.expect("server starts").waiting().await
    });
    let client = ().serve(client_transport).await.expect("client connects");
    let mut arguments = named.as_object().cloned().expect("arguments");
    arguments.insert("image".to_owned(), "ubuntu:24.04".into());
    let call = CallToolRequestParams::new("soma_launch").with_arguments(arguments);
    let launch = client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(CallToolRequest::new(call)),
            PeerRequestOptions::no_options(),
        )
        .await
        .expect("sent");
    let _begun = watched.begun.acquire().await.expect("the launch begins");

    launch.cancel(None).await.expect("cancelled");
    // Messages are read in order, so an answer to this one says the cancel was read.
    let listed = client.call_tool(CallToolRequestParams::new("soma_list"));
    listed.await.expect("listed");
    watched.may_end.add_permits(1);
    client.cancel().await.expect("client closes");
    server.await.expect("server task").expect("server closes");

    let requests = watched.requests.lock().expect("ledger");
    let mut launched = None;
    let mut destroyed = Vec::new();
    for request in requests.iter() {
        match request {
            RuntimeRequest::Launch(request) => {
                launched = Some(request.instance_id().as_str().to_owned());
            }
            RuntimeRequest::Destroy(request) => {
                destroyed.push(request.instance_id().as_str().to_owned());
            }
            _ => {}
        }
    }
    (launched.expect("a launch"), destroyed)
}

#[tokio::test]
async fn a_launch_cancelled_while_it_runs_leaves_no_sandbox() {
    let (launched, destroyed) = cancel_a_launch(serde_json::json!({})).await;
    assert_eq!(destroyed, [launched]);
}

/// It may be the repeat of a launch that was answered, whose sandbox is in use.
#[tokio::test]
async fn a_cancelled_launch_of_a_sandbox_the_caller_named_leaves_it() {
    let named = serde_json::json!({"instance_id": "22222222222222222222222222222222"});
    let (_, destroyed) = cancel_a_launch(named).await;
    assert!(destroyed.is_empty());
}
