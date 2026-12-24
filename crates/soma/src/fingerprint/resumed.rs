//! The fingerprint of a launch that resumes a Suspension, and whether a recorded one is it.

use super::{CanonicalHash, launch, names_launch};
use crate::{InstanceId, MachineName, MachineShape, RequestFingerprint, WorkloadIdentity};

/// The fingerprint of a launch that resumes a Suspension (ADR 0105).
///
/// Derived only for a resume, so a launch that resumes nothing keeps the fingerprint it had. A
/// resume of one Suspension is then never answered with the machine another one, or a plain
/// launch, produced under the same operation and Instance.
pub(crate) fn resume(launch: &RequestFingerprint, suspension_id: &str) -> RequestFingerprint {
    let mut encoder = CanonicalHash::new(b"soma.managed-resume.v1");
    encoder.field(b"launch", launch.as_str().as_bytes());
    encoder.field(b"suspension", suspension_id.as_bytes());
    encoder.finish()
}

/// Whether `recorded` is a launch of this machine that resumed `suspension_id`, whichever launch
/// options it named.
pub(crate) fn names_resume(
    recorded: &RequestFingerprint,
    (workload, instance_id, machine_name, shape): (
        &WorkloadIdentity,
        &InstanceId,
        Option<&MachineName>,
        &MachineShape,
    ),
    suspension_id: &str,
) -> bool {
    [(false, false), (false, true), (true, false), (true, true)]
        .into_iter()
        .any(|(windowed, eco_cpu)| {
            let launch = launch(
                workload,
                instance_id,
                machine_name,
                shape,
                windowed,
                eco_cpu,
            );
            names_launch(recorded, &resume(&launch, suspension_id))
        })
}
