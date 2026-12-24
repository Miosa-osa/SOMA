use sha2::{Digest, Sha256};

use crate::{
    DirectCommand, ExecutionLimits, InstanceId, MachineName, MachineShape, OciImage,
    RequestFingerprint, WorkloadIdentity,
};

pub(crate) fn source(image: &OciImage) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.oci-source.v1");
    encoder.field(b"image", image.as_str().as_bytes());
    encoder.finish()
}

pub(crate) fn run(
    workload: &WorkloadIdentity,
    instance_id: &InstanceId,
    machine_name: Option<&MachineName>,
    shape: &MachineShape,
    command: &DirectCommand,
    limits: &ExecutionLimits,
) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.run-request.v2");
    workload_fields(&mut encoder, workload);
    encoder.field(b"instance_id", instance_id.as_str().as_bytes());
    machine_name_field(&mut encoder, machine_name);
    shape_fields(&mut encoder, shape);
    command_fields(&mut encoder, command);
    encoder.u64(b"timeout_ms", limits.timeout_ms());
    encoder.u64(b"max_output_bytes", limits.max_output_bytes());
    encoder.finish()
}

pub(crate) fn launch(
    workload: &WorkloadIdentity,
    instance_id: &InstanceId,
    machine_name: Option<&MachineName>,
    shape: &MachineShape,
    windowed: bool,
    eco_cpu: bool,
) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-launch.v2");
    workload_fields(&mut encoder, workload);
    encoder.field(b"instance_id", instance_id.as_str().as_bytes());
    machine_name_field(&mut encoder, machine_name);
    shape_fields(&mut encoder, shape);
    // Added to the digest only when set, so every launch fingerprint taken before windowed
    // egress existed, and every launch that does not ask for it, is unchanged. A replay of a
    // windowed launch as a plain one (or the reverse) is a different request.
    if windowed {
        encoder.field(b"windowed_egress", b"1");
    }
    // The eco CPU tier joins the digest the same way (ADR 0101), so a create replayed with the
    // tier added or removed is a different request and is refused, never answered as the launch
    // that ran. The dedicated tier is left out: launches recorded before this field carry no
    // tier, and a stopped workspace restarts only under the fingerprint it first launched with.
    if eco_cpu {
        encoder.field(b"cpu_tier", b"eco");
    }
    encoder.finish()
}

/// The fingerprint of a launch that asked the host to keep its machine (ADR 0102).
///
/// Derived only for a launch that sets the option, so every fingerprint recorded before the
/// option existed, and every launch without it, is unchanged. A replay that adds or drops the
/// option is then a different request and is never answered as the launch that ran.
pub(crate) fn kept_alive(launch: &RequestFingerprint) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-kept-alive.v1");
    encoder.field(b"launch", launch.as_str().as_bytes());
    encoder.finish()
}

/// Whether `recorded` is the launch `launch` names, asked to be kept alive or not.
///
/// A stopped machine starts again, and a checkpoint is restored, under the launch it was
/// allocated as; whether that launch or this one asked to be kept alive does not change which
/// launch it is.
pub(crate) fn names_launch(recorded: &RequestFingerprint, launch: &RequestFingerprint) -> bool {
    recorded == launch || recorded == &kept_alive(launch)
}

pub(crate) fn workspace(launch: &RequestFingerprint, volume_id: &[u8; 16]) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-workspace.v1");
    encoder.field(b"launch", launch.as_str().as_bytes());
    encoder.field(b"volume", volume_id);
    encoder.finish()
}

pub(crate) fn restore(
    launch: &RequestFingerprint,
    checkpoint: &crate::OperationId,
) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-restore.v1");
    encoder.field(b"launch", launch.as_str().as_bytes());
    encoder.field(b"checkpoint", checkpoint.as_str().as_bytes());
    encoder.finish()
}

pub(crate) fn fork(
    launch: &RequestFingerprint,
    checkpoint: &crate::OperationId,
    source: &InstanceId,
) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-fork.v1");
    encoder.field(b"launch", launch.as_str().as_bytes());
    encoder.field(b"source", source.as_str().as_bytes());
    encoder.field(b"checkpoint", checkpoint.as_str().as_bytes());
    encoder.finish()
}

pub(crate) fn execute(
    workload: &WorkloadIdentity,
    instance_id: &InstanceId,
    command: &DirectCommand,
    limits: &ExecutionLimits,
) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-execute.v1");
    workload_fields(&mut encoder, workload);
    encoder.field(b"instance_id", instance_id.as_str().as_bytes());
    command_fields(&mut encoder, command);
    encoder.u64(b"timeout_ms", limits.timeout_ms());
    encoder.u64(b"max_output_bytes", limits.max_output_bytes());
    encoder.finish()
}

pub(crate) fn stop(workload: &WorkloadIdentity, instance_id: &InstanceId) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-stop.v1");
    workload_fields(&mut encoder, workload);
    encoder.field(b"instance_id", instance_id.as_str().as_bytes());
    encoder.finish()
}

pub(crate) fn inspect(workload: &WorkloadIdentity, instance_id: &InstanceId) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-inspect.v1");
    workload_fields(&mut encoder, workload);
    encoder.field(b"instance_id", instance_id.as_str().as_bytes());
    encoder.finish()
}

pub(crate) fn destroy(workload: &WorkloadIdentity, instance_id: &InstanceId) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-destroy.v1");
    workload_fields(&mut encoder, workload);
    encoder.field(b"instance_id", instance_id.as_str().as_bytes());
    encoder.finish()
}

pub(crate) fn suspend(workload: &WorkloadIdentity, instance_id: &InstanceId) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-suspend.v1");
    workload_fields(&mut encoder, workload);
    encoder.field(b"instance_id", instance_id.as_str().as_bytes());
    encoder.finish()
}

pub(crate) fn bytes(value: &[u8]) -> String {
    digest_bytes(value).as_str().to_owned()
}

pub(crate) fn digest_bytes(value: &[u8]) -> RequestFingerprint {
    RequestFingerprint::from_digest(Sha256::digest(value).into())
}

fn workload_fields(encoder: &mut CanonicalHash, workload: &WorkloadIdentity) {
    encoder.optional_field(
        b"index_digest",
        workload
            .index_digest()
            .map(|digest| digest.as_str().as_bytes()),
    );
    encoder.field(
        b"manifest_digest",
        workload.manifest_digest().as_str().as_bytes(),
    );
    encoder.field(
        b"operating_system",
        workload.platform().operating_system().as_bytes(),
    );
    encoder.field(
        b"architecture",
        workload.platform().architecture().as_bytes(),
    );
    encoder.optional_field(b"variant", workload.platform().variant().map(str::as_bytes));
    encoder.optional_field(
        b"generation_id",
        workload
            .generation_id()
            .map(|value| value.as_str().as_bytes()),
    );
}

// The network half of a run fingerprint lives beside this file. It is the part that grows: one
// policy field added without a matching field here would make two different requests fingerprint
// alike, so it is worth being able to read the network encoding on its own.
use network::network_fields;

mod network;
mod resumed;
pub(crate) use resumed::{names_resume, names_workspace, resume};

fn shape_fields(encoder: &mut CanonicalHash, shape: &MachineShape) {
    encoder.u64(b"vcpu_count", u64::from(shape.vcpu_count()));
    encoder.u64(b"memory_mib", shape.memory_mib());
    encoder.u64(b"storage_mib", shape.storage_mib());
    network_fields(encoder, shape.capabilities().network_policy());
}

fn machine_name_field(encoder: &mut CanonicalHash, machine_name: Option<&MachineName>) {
    encoder.optional_field(
        b"machine_name",
        machine_name.map(|name| name.as_str().as_bytes()),
    );
}

fn command_fields(encoder: &mut CanonicalHash, command: &DirectCommand) {
    encoder.field(b"executable", command.executable().as_bytes());
    encoder.u64(
        b"argument_count",
        u64::try_from(command.arguments().len()).expect("validated argument count fits u64"),
    );
    for argument in command.arguments() {
        encoder.field(b"argument", argument.as_bytes());
    }
    // A context is added to the digest only when there is one, so every fingerprint taken
    // before contexts existed, and every command that still has none, is unchanged.
    let context = command.context();
    if !context.is_empty() {
        encoder.u64(
            b"environment_count",
            u64::try_from(context.environment().len()).expect("validated count fits u64"),
        );
        for (name, value) in context.environment() {
            encoder.field(b"environment_name", name.as_bytes());
            encoder.field(b"environment_value", value.as_bytes());
        }
        encoder.optional_field(
            b"working_directory",
            context.working_directory().map(str::as_bytes),
        );
        encoder.optional_field(b"user", context.user().map(str::as_bytes));
        encoder.field(b"stdin", context.stdin());
    }
}

struct CanonicalHash(Sha256);

impl CanonicalHash {
    fn new(domain: &[u8]) -> Self {
        let mut hash = Sha256::new();
        hash.update(domain.len().to_be_bytes());
        hash.update(domain);
        Self(hash)
    }

    fn field(&mut self, name: &[u8], value: &[u8]) {
        self.0.update(name.len().to_be_bytes());
        self.0.update(name);
        self.0.update(value.len().to_be_bytes());
        self.0.update(value);
    }

    fn optional_field(&mut self, name: &[u8], value: Option<&[u8]>) {
        match value {
            Some(value) => {
                self.field(name, &[1]);
                self.field(name, value);
            }
            None => self.field(name, &[0]),
        }
    }

    fn u64(&mut self, name: &[u8], value: u64) {
        self.field(name, &value.to_be_bytes());
    }

    fn finish(self) -> RequestFingerprint {
        RequestFingerprint::from_digest(self.0.finalize().into())
    }
}

#[cfg(test)]
mod context_tests;
#[cfg(test)]
mod network_tests;
