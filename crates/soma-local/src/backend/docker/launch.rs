use soma::{
    BackendFailure, BackendFailureKind, BackendKind, DigestBinding, EffectiveShape, IsolationClass,
    LaunchObservation, LaunchRequest, LaunchTimes, Observation, ObservationUnavailable,
    PreparationClass,
};

use super::super::{launch_mark::launch_mark, launch_refusal};
use super::DockerBackend;
use super::command::{CONTROL_OUTPUT_LIMIT, CONTROL_TIMEOUT, command, command_owned};
use super::container::{LAUNCH_LABEL, Maker, container_name, maker, remove};
use super::network::{effective_network, network_mode};
use super::resolve::DockerPreparedWorkload;

/// The container's init: it holds the container open, and on `docker stop` passes the request to
/// every process and exits with zero once all of them have ended.
const INIT_SCRIPT: &str = r#"
trap 'trap "" TERM
    kill -TERM -1 2>/dev/null
    while set -- /proc/[0-9]*; [ "$#" -gt 1 ]; do sleep 0.05 2>/dev/null || sleep 1; done
    exit 0' TERM
while :; do sleep 3600 & wait "$!"; done
"#;

/// The CPU shares of an eco container: half of Docker's default of 1024 (ADR 0092).
///
/// Docker gives every container the same shares whatever its `--cpus`, so half the default is
/// half the share of any other container on a contended host, and nothing on an idle one.
const ECO_CPU_SHARES: &str = "512";

/// What one `docker create` is built from.
struct Create<'a> {
    name: &'a str,
    instance: &'a str,
    mark: &'a str,
    vcpus: u16,
    memory_mib: u64,
    eco_cpu: bool,
    network_mode: &'a str,
    image: &'a str,
}

/// The arguments of the `docker create` for one launch.
///
/// A launch of any tier but eco is created exactly as before the tier existed. The dedicated
/// tier changes nothing here: a container's `--cpus` is already a hard limit with no burst.
fn create_arguments(create: &Create<'_>) -> Vec<String> {
    let mut args = vec![
        "create".to_owned(),
        // The image is the one resolution inspected, by its immutable identity.
        "--pull".to_owned(),
        "never".to_owned(),
        "--name".to_owned(),
        create.name.to_owned(),
        "--label".to_owned(),
        format!("com.miosa.soma.instance={}", create.instance),
        "--label".to_owned(),
        format!("{LAUNCH_LABEL}={}", create.mark),
        "--cpus".to_owned(),
        create.vcpus.to_string(),
        "--memory".to_owned(),
        format!("{}m", create.memory_mib),
    ];
    if create.eco_cpu {
        args.extend(["--cpu-shares".to_owned(), ECO_CPU_SHARES.to_owned()]);
    }
    args.extend(
        [
            "--pids-limit",
            "256",
            "--read-only",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,size=64m",
            "--network",
            create.network_mode,
            "--entrypoint",
            "/bin/sh",
            create.image,
            "-c",
            INIT_SCRIPT,
        ]
        .map(str::to_owned),
    );
    args
}

impl DockerBackend {
    pub(in crate::backend) fn launch(
        &mut self,
        request: &LaunchRequest<'_, Box<dyn std::any::Any + Send>>,
    ) -> Result<LaunchObservation, BackendFailure> {
        let operation = request.operation_id();
        let admitted = self.clocks.elapsed_ns(operation);
        self.unstarted.insert(request.instance_id().clone(), None);
        if let Some(kind) = launch_refusal::refusal(request) {
            return Err(self.failure(operation, kind));
        }
        let prepared = request
            .prepared()
            .downcast_ref::<DockerPreparedWorkload>()
            .ok_or_else(|| self.failure(operation, BackendFailureKind::WorkloadRejected))?;
        if prepared.identity != *request.workload() {
            return Err(self.failure(operation, BackendFailureKind::WorkloadRejected));
        }
        let name = container_name(request.instance_id());
        let network_mode = network_mode(request.shape().capabilities().network_policy())
            .ok_or_else(|| self.failure(operation, BackendFailureKind::Unsupported))?;
        let mark = launch_mark();
        let args = create_arguments(&Create {
            name: &name,
            instance: request.instance_id().as_str(),
            mark: &mark,
            vcpus: request.shape().vcpu_count(),
            memory_mib: request.shape().memory_mib(),
            eco_cpu: request.cpu_tier().is_eco(),
            network_mode,
            image: &prepared.image,
        });
        if crate::interrupt::raised() {
            return Err(self.failure(operation, BackendFailureKind::Unavailable));
        }
        self.unstarted
            .insert(request.instance_id().clone(), Some(mark.clone()));
        let created = command_owned(&args, CONTROL_TIMEOUT, CONTROL_OUTPUT_LIMIT);
        if !created.succeeded() {
            let kind = if maker(&name, &mark) == Maker::Another {
                BackendFailureKind::ResourceConflict
            } else {
                BackendFailureKind::GuestFailure
            };
            return Err(self.failure(operation, kind));
        }
        let started = command(&["start", &name], CONTROL_TIMEOUT);
        if !started.succeeded() {
            let _ = remove(&name);
            return Err(self.failure(operation, BackendFailureKind::GuestFailure));
        }
        self.unstarted.remove(request.instance_id());
        let launched = self.clocks.elapsed_ns(operation);
        let ready = self.clocks.elapsed_ns(operation);
        let shape = EffectiveShape::new(
            Observation::Observed(request.shape().vcpu_count()),
            Observation::Observed(request.shape().memory_mib()),
            Observation::Unavailable(ObservationUnavailable::NotVerified),
        )
        .map_err(|_| self.failure(operation, BackendFailureKind::IsolationFailure))?;
        Ok(LaunchObservation::new(
            operation.clone(),
            request.instance_id().clone(),
            request.workload().clone(),
            BackendKind::DockerContainer,
            IsolationClass::LinuxContainer,
            PreparationClass::OnDemand,
            DigestBinding::ObservedOnly,
            shape,
            effective_network(network_mode),
            LaunchTimes::new(admitted, launched, ready),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::{any::Any, path::Path};

    use soma::{
        BackendFailureKind, InstanceId, LaunchRequest, MachineShape, OciDigest, OciPlatform,
        OperationId, VolumeAttachment, WorkloadIdentity,
    };

    use super::super::{DockerBackend, OperationClocks};
    use super::{Create, create_arguments};

    /// Each was launched as an ordinary container and answered as ready.
    #[test]
    fn a_launch_that_asks_for_what_a_container_cannot_have_is_refused_before_one_is_created() {
        let operation = OperationId::new("01".repeat(16)).expect("operation");
        let instance = InstanceId::new("0123456789abcdef0123456789abcdef").expect("instance");
        let workload = WorkloadIdentity::new(
            OciDigest::parse(format!("sha256:{}", "0".repeat(64))).expect("digest"),
            OciPlatform::new("linux", "amd64", None).expect("platform"),
            None,
        );
        let shape = MachineShape::new(1, 512, 1024).expect("shape");
        // No launch can use this one, so a request that is not refused first is refused for it,
        // and no daemon is ever asked.
        let prepared: Box<dyn Any + Send> = Box::new(());
        let plain = || LaunchRequest::new(&operation, &instance, &workload, &prepared, &shape);
        let volume = VolumeAttachment::new([5; 16], "/volume.img");
        let mut backend = DockerBackend {
            clocks: OperationClocks::new(),
            unstarted: std::collections::BTreeMap::new(),
        };
        let mut refused = |request| backend.launch(&request).expect_err("refused").kind();

        for request in [
            plain().with_volume(Some(&volume)),
            plain().with_windowed(true),
            plain().with_resume(Some(Path::new("/opened"))),
        ] {
            assert_eq!(refused(request), BackendFailureKind::Unsupported);
        }
        assert_eq!(refused(plain()), BackendFailureKind::WorkloadRejected);
        assert_eq!(
            refused(plain().with_windowed(true).with_require_prepared(true)),
            BackendFailureKind::PreparedNotOffered
        );
    }

    fn create(eco_cpu: bool) -> Vec<String> {
        create_arguments(&Create {
            name: "soma-one",
            instance: "0123456789abcdef0123456789abcdef",
            mark: "1-1",
            vcpus: 2,
            memory_mib: 512,
            eco_cpu,
            network_mode: "none",
            image: "sha256:feed",
        })
    }

    #[test]
    fn an_eco_container_is_created_with_half_the_default_cpu_shares_and_no_other_is_changed() {
        let shared = create(false);
        assert!(
            !shared.iter().any(|argument| argument == "--cpu-shares"),
            "a launch of another tier is created as before the tier existed: {shared:?}"
        );
        let eco = create(true);
        let at = eco
            .iter()
            .position(|argument| argument == "--cpu-shares")
            .expect("an eco launch states its shares");
        assert_eq!(eco[at + 1], "512");
        // The option sits among the options, before the image and the command it runs.
        let image = eco.iter().position(|a| a == "sha256:feed").expect("image");
        assert!(at < image);
        let mut without = eco.clone();
        without.drain(at..at + 2);
        assert_eq!(without, shared, "and the tier changes nothing else");
        assert_eq!(&shared[9..13], ["--cpus", "2", "--memory", "512m"]);
    }
}
