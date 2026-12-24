//! Build or claim a jailed worker's machine, and prime per-Instance machine hosts.

use soma_vmm::sandbox::Session;

use crate::{LocalFailure, LocalFailureKind};

use super::{
    Anchors, BackendFailure, BackendFailureKind, Egress, Held, Jailed, JailedLaunching, KvmBackend,
    Launching, NetworkLaunch, OperationId, PreparationClass, Started, claim, generation_bytes,
};
use crate::backend::kvm::{host, jailed::PrimedJailed, prepared};

impl KvmBackend {
    /// Opens one machine host and restores its identity-free machine before accepting a request.
    ///
    /// On a jailed host, the restored VM lives inside its own attested sterile jail holding only
    /// read-only Generation artifacts, `/dev/kvm`, and the control socket; zero tenant overlay,
    /// volume, network endpoint, or identity crosses into the jail before claim.
    pub(in crate::backend::kvm) fn primed_machine_host(
        prepared: &prepared::PreparedGeneration,
        memory_mib: u64,
        warm: &[host::HeadSpanWire],
    ) -> Result<Self, LocalFailure> {
        let mut backend = Self::with_role(host::Role::MachineHost)?;
        let recipe = claim::recipe_for(prepared, memory_mib)
            .ok_or_else(|| LocalFailure::new(LocalFailureKind::BackendUnavailable))?;
        let key = recipe.key().clone();
        if let Some(anchors) = backend.jail.as_ref() {
            let primed = PrimedJailed::prepare(anchors, prepared, memory_mib)
                .map_err(|_| LocalFailure::new(LocalFailureKind::BackendUnavailable))?;
            backend.primed_jailed = Some((key, primed));
            return Ok(backend);
        }
        let spec = recipe
            .spec()
            .ok_or_else(|| LocalFailure::new(LocalFailureKind::BackendUnavailable))?;
        let session = Session::prepare(spec)
            .map_err(|_| LocalFailure::new(LocalFailureKind::BackendUnavailable))?;
        let overlay = claim::prepared_overlay(prepared)
            .map_err(|_| LocalFailure::new(LocalFailureKind::BackendUnavailable))?;
        // A head is a fresh inode: its pages are shared with the Generation's template but not
        // resident in it, so a guest's first read of it faults every page it touches in from the
        // device. Reading them here, synchronously and before this host counts as prepared, is
        // what makes that fault free and stops a claim racing a read still in flight.
        if let Some(head) = overlay.as_ref() {
            let spans: Vec<soma_kvm::head_reads::HeadSpan> =
                warm.iter().copied().map(Into::into).collect();
            if !spans.is_empty() {
                // An unwarmed head is not a failure: the guest faults the pages itself, which is
                // what happens today.
                let _ignored = soma_kvm::head_reads::warm(head, &spans);
            }
        }
        backend.primed = Some((key, session, overlay));
        Ok(backend)
    }

    pub(super) fn build_in_a_jail(
        &mut self,
        operation: &OperationId,
        launching: Launching<'_>,
        egress: &mut Egress,
        anchors: &Anchors,
    ) -> Result<Started, BackendFailure> {
        let Launching {
            instance,
            prepared,
            identity,
            vcpus,
            memory_mib,
            storage_mib,
            network,
            secrets,
            volume,
            checkpoint,
            // Never set here: a resume claims nothing and is refused in a jail.
            resume: _,
            tuning,
        } = launching;
        if !secrets.is_empty() {
            return Err(self.fail(operation, BackendFailureKind::Unsupported));
        }
        let network = match (network.attachment, network.activation) {
            (None, None) => None,
            (Some(attachment), Some(pending)) if attachment.mac == network.launch.mac() => Some((
                attachment.tap,
                NetworkLaunch {
                    launch: network.launch,
                    pending,
                    operation: identity.operation,
                    vnet_hdr: attachment.vnet_hdr,
                    egress,
                },
            )),
            _ => return Err(self.fail(operation, BackendFailureKind::Unsupported)),
        };
        // Only a Generation with a captured machine can be restored from descriptors; a cold
        // boot would need the kernel and initramfs this descriptor table has no roles for.
        if claim::snapshot(prepared).is_none() {
            return Err(self.fail(operation, BackendFailureKind::Unsupported));
        }
        let generation_bytes =
            generation_bytes(&prepared.id).map_err(|kind| self.fail(operation, kind))?;
        let restoring_in_place = checkpoint.is_some_and(|(source, _)| source == instance);
        self.ownership
            .register_jailed(instance, operation, identity, restoring_in_place)
            .map_err(|kind| self.fail(operation, kind))?;
        let launched = self.clocks.elapsed_ns(operation);
        let jailed_launching = JailedLaunching {
            operation,
            prepared,
            instance,
            instance_bytes: identity.instance,
            generation_bytes,
            vcpus,
            memory_mib,
            disk_mib: storage_mib,
            checkpoint,
            volume: volume.as_ref(),
            tuning,
        };
        let claimed = if checkpoint.is_none() && !tuning.huge_pages {
            let expected = claim::recipe_for(prepared, memory_mib).map(|r| r.key().clone());
            match self.primed_jailed.take() {
                Some((key, primed)) if expected.as_ref() == Some(&key) => Some(primed),
                // Mismatched primed jail is dropped immediately so its jail is reconciled.
                _ => None,
            }
        } else {
            self.primed_jailed = None;
            None
        };
        let (preparation, result) = match claimed {
            Some(primed) => (
                PreparationClass::PreparedWorker,
                primed.claim(anchors, &jailed_launching, network),
            ),
            // Refused before a jail is built (ADR 0090); the arm below withdraws the Instance.
            None if tuning.require_prepared => (
                PreparationClass::OnDemand,
                Err(crate::backend::kvm::lifecycle::LaunchTuning::unprepared(
                    checkpoint.is_some() || tuning.huge_pages,
                )),
            ),
            None => (
                PreparationClass::OnDemand,
                Jailed::launch(anchors, &jailed_launching, network),
            ),
        };
        match result {
            Ok(jailed) => Ok(Started {
                preparation,
                held: Held::Jailed(Box::new(jailed)),
                launched,
                // A jailed machine has no private head of its own to warm.
                head_reads: Vec::new(),
            }),
            Err(kind) => {
                // A launch that never produced a machine leaves no Instance owned by this Host.
                self.ownership.withdraw(instance);
                Err(BackendFailure::new(kind, self.clocks.elapsed_ns(operation)))
            }
        }
    }
}
