//! The fingerprint of a launch that resumes a Suspension, and what a recorded one names whichever
//! launch options it was sent with.

use super::{CanonicalHash, launch, names_launch, workspace};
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

/// What a record holds of the machine a launch was for, apart from the launch options.
type Machine<'a> = (
    &'a WorkloadIdentity,
    &'a InstanceId,
    Option<&'a MachineName>,
    &'a MachineShape,
);

/// Whether `recorded` is a launch of this machine that resumed `suspension_id`, whichever launch
/// options it named.
pub(crate) fn names_resume(
    recorded: &RequestFingerprint,
    machine: Machine<'_>,
    suspension_id: &str,
) -> bool {
    names_any(recorded, machine, |launch| resume(launch, suspension_id))
}

/// Whether `recorded` is a launch of this machine on the present disk of `volume_id`, whichever
/// launch options it named. A restore of a checkpoint is recorded as another request.
pub(crate) fn names_workspace(
    recorded: &RequestFingerprint,
    machine: Machine<'_>,
    volume_id: &[u8; 16],
) -> bool {
    names_any(recorded, machine, |launch| workspace(launch, volume_id))
}

fn names_any(
    recorded: &RequestFingerprint,
    (workload, instance_id, machine_name, shape): Machine<'_>,
    joined: impl Fn(&RequestFingerprint) -> RequestFingerprint,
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
            names_launch(recorded, &joined(&launch))
        })
}
