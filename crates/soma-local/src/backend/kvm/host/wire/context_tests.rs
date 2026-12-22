use super::Call;
use crate::backend::kvm::evidence::WireContext;

#[test]
fn a_context_crosses_the_host_channel_as_its_own_call() {
    let context = WireContext {
        environment: vec![(b"A".to_vec(), b"1".to_vec())],
        working_directory: Some(b"/work".to_vec()),
        user: None,
        stdin: b"in".to_vec(),
    };
    let call = Call::ExecuteInContext {
        instance_id: soma::InstanceId::new("22222222222222222222222222222222").expect("id"),
        program: b"/bin/true".to_vec(),
        arguments: Vec::new(),
        timeout_ms: 1_000,
        max_output_bytes: 1_024,
        context: context.clone(),
    };
    let line = serde_json::to_string(&call).expect("encodes");
    assert!(line.contains("execute_in_context"));
    match serde_json::from_str::<Call>(&line).expect("decodes") {
        Call::ExecuteInContext { context: got, .. } => assert!(got == context),
        _ => panic!("the call changed variant on the way"),
    }
}

/// A host built before contexts existed names no such variant, so it refuses the line
/// instead of running the command without the environment the caller asked for. This is the
/// property the separate variant exists to keep: the plain `Execute` shape never gains a
/// field an old host would ignore.
#[test]
fn the_plain_execute_call_carries_no_context_field() {
    let call = Call::Execute {
        instance_id: soma::InstanceId::new("22222222222222222222222222222222").expect("id"),
        program: b"/bin/true".to_vec(),
        arguments: Vec::new(),
        timeout_ms: 1_000,
        max_output_bytes: 1_024,
    };
    let line = serde_json::to_string(&call).expect("encodes");
    assert!(!line.contains("context") && !line.contains("environment"));
}
