//! Keeping the checkpoint index in step with the host's checkpoint store.
//!
//! The index lives in memory, so a restart empties it, and a checkpoint can leave the host by a
//! road that does not pass through the runner: the loopback listener's discard, or a destroy that
//! discards what its sandbox published. Without these two passes a restarted runner answered
//! `404` for a checkpoint the host still held unless the caller restated its sandbox and digest,
//! and an entry whose checkpoint was gone stayed for the life of the process.
//!
//! Both read the store through `SandboxFacade::checkpoints`, which reads the files a capture
//! published and asks no machine's host, so neither waits behind a running command. A facade
//! that cannot list answers `Unsupported`, which is a list that could not be read and never an
//! empty one: nothing is read back from it and nothing indexed through it is dropped.

use std::collections::{HashMap, HashSet};

use soma::{GenerationId, InstanceId};
use soma_local::{CheckpointFailure, CheckpointReceipt};

use crate::runner::ids::SandboxId;

use super::{super::Runner, RetainedCheckpoint};

impl Runner {
    /// Reads back the checkpoints of the sandboxes a recovery just adopted.
    ///
    /// Each is recorded under the tenant and placement the registry holds for its sandbox,
    /// which is the tenant label and the ledger's project. A sandbox whose checkpoints could
    /// not be listed is left out, and logged unless the facade lists none at all: its
    /// checkpoints stay reachable to a caller that names the sandbox and the state digest, as
    /// every checkpoint was before this pass.
    ///
    /// A checkpoint whose sandbox was destroyed before the restart is not found here, because
    /// the host lists sandboxes and not checkpoints, and stays reachable the same way.
    pub(in crate::runner::service) async fn recover_checkpoints(&self, adopted: &[SandboxId]) {
        let instances: Vec<(SandboxId, InstanceId)> = adopted
            .iter()
            .filter_map(|id| Some((id.clone(), id.instance_id()?)))
            .collect();
        if instances.is_empty() {
            return;
        }
        let asked: Vec<InstanceId> = instances
            .iter()
            .map(|(_, instance)| instance.clone())
            .collect();
        let Some(mut published) = self.published(asked).await else {
            eprintln!("soma-api: runner could not read back its sandboxes' checkpoints");
            return;
        };
        self.keep_tenants(&instances).await;
        for (id, instance) in instances {
            let (Some(receipts), Some(owner)) =
                (published.remove(&instance), self.sandboxes.owner_of(&id))
            else {
                continue;
            };
            for receipt in receipts {
                let Ok(state_digest) = GenerationId::new(receipt.state_digest.clone()) else {
                    continue;
                };
                self.checkpoints.adopt(RetainedCheckpoint {
                    tenant_id: owner.tenant_id.clone(),
                    project_id: owner.project_id.clone(),
                    scope_id: owner.scope_id.clone(),
                    instance_id: instance.clone(),
                    checkpoint_id: receipt.checkpoint_id,
                    state_digest,
                    image: self.sandboxes.image_of(&id),
                });
            }
        }
    }

    /// Keeps the tenant of each of `instances` beside its checkpoints, for those an earlier build
    /// captured.
    async fn keep_tenants(&self, instances: &[(SandboxId, InstanceId)]) {
        let tenants: HashMap<InstanceId, String> = instances
            .iter()
            .filter_map(|(id, instance)| {
                let owner = self.sandboxes.owner_of(id)?;
                Some((instance.clone(), owner.tenant_id))
            })
            .collect();
        let _busy = self
            .backend
            .call(move |facade| {
                facade.record_checkpoint_tenants(&|instance| tenants.get(instance).cloned());
            })
            .await;
    }

    /// Drops every indexed checkpoint the host no longer holds.
    ///
    /// The entries are read first and the host second, so a checkpoint captured while this runs
    /// is either not among the entries checked or is in the host's list. An entry is dropped
    /// only when its sandbox's list was read and lacks its id, and only if it is still the
    /// entry that was checked; a sandbox whose list could not be read keeps its entries.
    pub async fn prune_checkpoints(&self) {
        let held = self.checkpoints.held();
        if held.is_empty() {
            return;
        }
        let asked: HashSet<InstanceId> =
            held.iter().map(|entry| entry.instance_id.clone()).collect();
        let Some(published) = self.published(asked.into_iter().collect()).await else {
            return;
        };
        for entry in held {
            let gone = published.get(&entry.instance_id).is_some_and(|receipts| {
                receipts
                    .iter()
                    .all(|receipt| receipt.checkpoint_id != entry.checkpoint_id)
            });
            if gone {
                self.checkpoints.forget(&entry);
            }
        }
    }

    /// What the host's store holds for each of `instances` whose list could be read, on one
    /// facade. `None` when no facade could be leased.
    async fn published(
        &self,
        instances: Vec<InstanceId>,
    ) -> Option<HashMap<InstanceId, Vec<CheckpointReceipt>>> {
        let listed = self
            .backend
            .call(move |facade| {
                let mut listed = HashMap::new();
                for instance in instances {
                    match facade.checkpoints(&instance) {
                        Ok(receipts) => {
                            listed.insert(instance, receipts);
                        }
                        // A facade with no listing has none to read on any pass.
                        Err(CheckpointFailure::Unsupported) => {}
                        Err(failure) => eprintln!(
                            "soma-api: runner could not list the checkpoints of {}: {failure:?}",
                            instance.as_str()
                        ),
                    }
                }
                listed
            })
            .await;
        listed.ok().map(|(listed, _)| listed)
    }
}
