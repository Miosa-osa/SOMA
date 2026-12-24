//! Claiming the bundle a lease holds, and giving back one no machine can use.

use soma::BackendFailureKind;
use soma_guest::LaunchNetwork;
use soma_netd::{
    BrokerClient, ClientError, InstanceId, NetworkIntent, OperationId, Reply, Request,
};
use soma_vmm::sandbox::PendingActivation;

use super::{
    super::{super::identity::LaunchIdentity, kind_for},
    Lease,
};

/// The longest each step of a repeated claim waits. The broker itself waits five seconds for an
/// earlier copy of a claim that it is still building.
const REPLAY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

impl Lease {
    /// Claims one bundle from the broker listening at `socket`.
    pub(in crate::backend::kvm::network) fn claim(
        socket: &std::path::Path,
        intent: &NetworkIntent,
        identity: LaunchIdentity,
    ) -> Result<Self, BackendFailureKind> {
        let connection = BrokerClient::connect(socket).map_err(kind_for)?;
        let instance =
            InstanceId::new(identity.instance).map_err(|_| BackendFailureKind::WorkloadRejected)?;
        let request = Request::Claim {
            instance,
            operation: OperationId::new(identity.operation)
                .map_err(|_| BackendFailureKind::WorkloadRejected)?,
            vsock_cid: identity.guest_cid,
            intent: intent.clone(),
        };
        let (connection, (reply, descriptor)) = match connection.call(&request) {
            // The broker may hold a bundle for this claim that no reply named. It answers the
            // same claim with the same bundle, or gives that one back first if it restarted since,
            // so it is asked once more. One that does not answer that either keeps it.
            Err(ClientError::Protocol) => {
                drop(connection);
                BrokerClient::connect_within(socket, REPLAY_PATIENCE)
                    .and_then(|again| again.call(&request).map(|answer| (again, answer)))
                    .map_err(|_| BackendFailureKind::Unavailable)?
            }
            answer => (connection, answer.map_err(kind_for)?),
        };
        let Reply::Claimed {
            bundle,
            generation,
            launch,
            activation,
        } = reply
        else {
            return Err(BackendFailureKind::Unavailable);
        };
        // A claim no machine can use is given back here: no `Lease` exists yet to do it.
        let (Some(tap), Some(launch)) = (descriptor, decode_launch(&launch)) else {
            let _asked = connection.call(&Request::Release { bundle, generation });
            return Err(BackendFailureKind::Unavailable);
        };
        Ok(Self {
            socket: socket.to_path_buf(),
            connection,
            instance,
            bundle,
            generation,
            launch,
            activation: PendingActivation {
                challenge: activation,
                generation: generation.get(),
                intent: intent.digest().0,
            },
            tap: Some(std::fs::File::from(tap)),
            released: false,
            asked: false,
            settled: std::sync::Arc::default(),
        })
    }
}

/// Rebuilds the launch-page network values from the exact bytes the broker replied with.
pub(super) fn decode_launch(bytes: &[u8; 35]) -> Option<LaunchNetwork> {
    LaunchNetwork::from_bytes(bytes).ok()
}

#[cfg(test)]
mod tests;
