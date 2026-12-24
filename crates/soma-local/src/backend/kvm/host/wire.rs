//! The bounded JSON a client and its resident machine host exchange.
//!
//! Nothing here is a portable observation. The host reports the facts it established and the
//! client builds the observation from them together with the request it already holds, so the
//! evidence a caller reads is still assembled on the side that was asked for it, timed by that
//! side's own clock.

pub(super) mod exchange;
mod refusal;

pub(super) use exchange::{Answer, Call};
pub(super) use refusal::Refusal;

use crate::backend::kvm::lifecycle::is_shared_tier;
use serde::{Deserialize, Serialize};
use soma::{
    EffectiveNetwork, GenerationId, InstanceId, MachineShape, OperationId, PreparationClass,
};
use std::path::PathBuf;

use crate::backend::kvm::lifecycle::LaunchTuning;

/// The largest line either side will read, so neither can spend the other's memory.
///
/// Output crosses as a JSON array of numbers, which costs up to four characters for a byte: three
/// digits and a comma. So this is four times the most output one command may keep, and a mebibyte
/// for what stands around it. A smaller limit loses the answer of a command that ran, and with it
/// the machine.
pub(super) const MAX_LINE_BYTES: u64 = 4 * soma::ExecutionLimits::MAX_OUTPUT_BYTES + (1 << 20);

/// Generation and shape facts an identity-free host consumes before request traffic begins.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PrewarmWire {
    pub(super) reference: String,
    pub(super) generation_id: GenerationId,
    pub(super) manifest: Vec<u8>,
    pub(super) memory_mib: u64,
    /// What this Generation's guest read from its head on earlier launches, so this host can make
    /// those pages resident before it parks and counts as prepared.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) warm: Vec<HeadSpanWire>,
}

/// The first message after the verified descriptor handoff.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum InitialWire {
    /// Restore one identity-free machine, then wait for its later launch assignment.
    Prewarm(PrewarmWire),
    /// Launch immediately through the on-demand path.
    Launch(Box<LaunchWire>),
}

/// Proof that a child completed identity-free restore before it entered the available pool.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PrewarmReady {
    Prepared,
    Refused,
}

/// Everything the host needs to build the one machine it will ever hold.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "wire schema carries independent optional launch booleans"
)]
pub(super) struct LaunchWire {
    /// Address the child binds only after it receives the complete launch capability.
    pub(super) socket: PathBuf,
    /// The durable volume this Instance binds, when its Generation declares one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) volume: Option<soma::VolumeAttachment>,
    /// Published checkpoint operation for this Instance, carried only for restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) checkpoint: Option<OperationId>,
    /// Source Instance of a fork. Same-Instance restores omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) fork_source: Option<InstanceId>,
    /// The stamp the parent's admission verified the root's content under, sent only with a
    /// checkpoint so a restore can attest the root. Without it the child hashes the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) root_stamp: Option<String>,
    pub(super) operation_id: OperationId,
    pub(super) instance_id: InstanceId,
    /// The image reference the client resolved.
    ///
    /// The host finds its own prepared entry from this rather than being handed a store path, so
    /// what it launches is what a prepared entry claims rather than bytes the client named.
    pub(super) reference: String,
    /// Identity of the manifest whose verified files cross on the launch channel.
    pub(super) generation_id: GenerationId,
    /// Canonical ready manifest bytes already admitted by the parent.
    pub(super) manifest: Vec<u8>,
    pub(super) shape: MachineShape,
    /// The parent saw too many launches in flight for this one to run the warm command.
    ///
    /// It is written only when set, so a host that predates it still reads every launch that
    /// warms, and read as unset when absent, so a parent that predates it still warms.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) skip_warm: bool,
    /// The machine must hold a network whose egress can be opened after launch.
    ///
    /// It is written only when set, so a host that predates it still reads every ordinary launch.
    /// A host that predates it reads a frame carrying it as an unknown field and refuses the
    /// launch, which is the refusal this machine wants: a launch that would be served without
    /// the gate must not run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) windowed: bool,
    /// The decrypted Suspension this launch resumes (ADR 0034).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) resume: Option<PathBuf>,
    /// Opt-in writeback mode for the ephemeral private overlay disk only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) ephemeral_writeback: bool,
    /// Opt-in transparent hugepages (`MADV_HUGEPAGE`) for guest RAM on dedicated compute VMs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) huge_pages: bool,
    /// CPU scheduling tier (`"shared"`, `"dedicated"`, or `"eco"`).
    ///
    /// Written only for a tier other than the default, as `windowed` is: a host that predates it
    /// refuses the frame, and this host refuses the `dedicated_cpu` an older parent writes.
    #[serde(default, skip_serializing_if = "is_shared_tier")]
    pub(super) cpu_tier: soma::CpuTier,
    /// Disable the host's idle shutdown ceiling for always-on sandboxes (ADR 0079).
    ///
    /// Written only when set, as `windowed` is: a host that predates it refuses the frame, so a
    /// machine asked to stay is never held by a host that would reap it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) keep_alive: bool,
}

impl LaunchWire {
    /// Writes the tuning of a launch into its frame.
    ///
    /// Every option is named here and read back by [`Self::tuning`], so one that a launch was
    /// admitted with cannot be left behind on the way to the host that builds the machine.
    pub(super) const fn carry(&mut self, tuning: LaunchTuning) {
        let LaunchTuning {
            ephemeral_writeback,
            huge_pages,
            cpu_tier,
            keep_alive,
            // Decided by the process that admitted the launch.
            require_prepared: _,
        } = tuning;
        self.ephemeral_writeback = ephemeral_writeback;
        self.huge_pages = huge_pages;
        self.cpu_tier = cpu_tier;
        self.keep_alive = keep_alive;
    }

    /// The tuning the frame carries, for the host that builds the machine.
    pub(super) const fn tuning(&self) -> LaunchTuning {
        LaunchTuning {
            ephemeral_writeback: self.ephemeral_writeback,
            huge_pages: self.huge_pages,
            cpu_tier: self.cpu_tier,
            keep_alive: self.keep_alive,
            // Decided by the process that admitted the launch.
            require_prepared: false,
        }
    }
}

/// What a launch established, whichever side performed it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::backend::kvm) struct Launched {
    pub(in crate::backend::kvm) preparation: PreparationClass,
    pub(in crate::backend::kvm) memory_mib: u64,
    /// The capacity of the private block backend whose agreement with the captured device
    /// state was checked before the guest could reach Ready.
    pub(in crate::backend::kvm) storage_mib: u64,
    /// The vCPU count the machine was actually built with.
    pub(in crate::backend::kvm) vcpus: u16,
    pub(in crate::backend::kvm) network: EffectiveNetwork,
    /// When the machine existed, in nanoseconds after its launch was admitted.
    pub(in crate::backend::kvm) at_ns: u64,
    /// Whether the host left the API unit's control group, when a live subtree is configured.
    ///
    /// Absent from the line when none is, so a host built before this field still reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::backend::kvm) live_cgroup: Option<LiveCgroup>,
    /// The head ranges the guest read on its way to Ready, in the order it read them.
    ///
    /// Absent from the line when there are none, so a host built before this field still reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::backend::kvm) head_reads: Vec<HeadSpanWire>,
}

/// One head range, as it crosses between processes.
///
/// Carried apart from [`soma_kvm::head_reads::HeadSpan`] because the engine crate takes no serde
/// dependency for it; the conversion is total and losing nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(in crate::backend::kvm) struct HeadSpanWire {
    pub(in crate::backend::kvm) offset: u64,
    pub(in crate::backend::kvm) len: u64,
}

impl From<soma_kvm::head_reads::HeadSpan> for HeadSpanWire {
    fn from(span: soma_kvm::head_reads::HeadSpan) -> Self {
        Self {
            offset: span.offset,
            len: span.len,
        }
    }
}

impl From<HeadSpanWire> for soma_kvm::head_reads::HeadSpan {
    fn from(span: HeadSpanWire) -> Self {
        Self {
            offset: span.offset,
            len: span.len,
        }
    }
}

/// What a claimed host reports about leaving its unit's control group.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(in crate::backend::kvm) struct LiveCgroup {
    /// The host is in its own leaf, so it survives a stop of the API unit.
    pub(in crate::backend::kvm) joined: bool,
    /// The leaf is accounted for memory and pids, under the subtree root's limit.
    pub(in crate::backend::kvm) accounted: bool,
}

/// The one line a host writes to its standard output before it stops using it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Ready {
    Launched(Launched),
    Refused(Refusal),
}

#[cfg(test)]
mod context_tests;
