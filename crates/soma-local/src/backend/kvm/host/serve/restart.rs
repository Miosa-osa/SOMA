//! What a host does once its machine ended by itself: release it, and start it again when the
//! guest asked for that (SOMA#258).

use std::path::{Path, PathBuf};

use soma::{BackendFailureKind, InstanceId};
use soma_generation::generation_manifest::PersistenceBinding;

use super::super::{Launched, jail_record, wire::LaunchWire};
use crate::backend::kvm::{
    KvmBackend,
    lifecycle::{Force, LaunchExtras, workspace::Workspace},
    prepared::PreparedGeneration,
    runtime::SOCKET_VARIABLE,
    scratch_volume,
};

/// Starts the machine again, with the workspace it had when its guest restarted it, and says
/// whether it did.
pub(super) type Restart<'a> = &'a mut dyn FnMut(&mut KvmBackend, Workspace) -> bool;

/// Whether a machine launched by `request` is started again when its guest restarts it.
///
/// A restart boots the Generation with a new root disk. A machine that was restored, forked or
/// resumed was given a saved one, and would come back without it as if nothing had happened, so
/// its host ends instead and the machine reads as lost (ADR 0090).
pub(super) fn may_start_again(request: &LaunchWire) -> bool {
    let first = request.checkpoint.is_none() && request.resume.is_none();
    if !first {
        eprintln!("soma: a restarted guest is not started again, its saved disk would be lost");
    }
    first
}

/// Releases the machine that ended, and answers whether a restart started it again.
///
/// What the machine held on this host is released either way. A restart starts it again only
/// over a release that proved every jail the record names gone, and only as a machine whose jail
/// is written down: otherwise this host leaves, and the record it leaves is what the jails are
/// reclaimed from.
pub(super) fn machine_ended(
    backend: &mut KvmBackend,
    socket: &Path,
    instance: &InstanceId,
    restart: Option<Restart<'_>>,
) -> bool {
    let Some(restart) = restart else {
        let _ignored = jail_record::release(backend, instance, Force::Immediately, socket);
        return false;
    };
    // What this process saw of a guest it held itself, so the next machine starts without it.
    let _taken = soma_vmm::sandbox::guest_end::take_observed();
    // The release forgets the machine, and with it what its workspace is.
    let workspace = backend.current_workspace(instance);
    if jail_record::release(backend, instance, Force::ToStartAgain, socket).is_err() {
        scratch_volume::remove(instance);
        return false;
    }
    if !restart(backend, workspace) {
        scratch_volume::remove(instance);
        jail_record::note_left(socket);
        return false;
    }
    if jail_record::note(socket, backend, instance).is_ok() {
        return true;
    }
    let _ignored = jail_record::release(backend, instance, Force::Immediately, socket);
    false
}

/// Generates a fresh 32-hex operation identity for a guest-triggered relaunch.
///
/// The host daemon records each launch under its operation identity and refuses a second launch
/// reusing the terminated one (`InstanceError::Terminated`), so an in-place reboot must carry a
/// new operation identity of its own.
fn fresh_operation_id() -> Result<soma::OperationId, BackendFailureKind> {
    use std::fmt::Write as _;

    let bytes = crate::backend::kvm::identity::fresh16();
    let hex = bytes
        .iter()
        .fold(String::with_capacity(32), |mut out, byte| {
            let _ignored = write!(out, "{byte:02x}");
            out
        });
    soma::OperationId::new(hex).map_err(|_| BackendFailureKind::Unavailable)
}

/// Starts the same Instance again after the guest restarted it: a fresh boot of the same
/// Generation with the same shape and the workspace it had, never the checkpoint or suspension it
/// may first have come from, which would undo everything since.
///
/// # Errors
///
/// Returns why nothing was started, which includes a workspace that is not confirmed.
pub(super) fn relaunch(
    backend: &mut KvmBackend,
    request: &LaunchWire,
    prepared: &PreparedGeneration,
    workspace: Workspace,
) -> Result<Launched, BackendFailureKind> {
    let socket = std::env::var_os(SOCKET_VARIABLE).map(PathBuf::from);
    let extras = extras(
        request,
        &prepared.manifest.persistence,
        workspace,
        socket.as_deref(),
    )
    .inspect_err(|kind| {
        eprintln!(
            "soma: a restarted guest is not started again, its workspace is refused: {kind:?}"
        );
    })?;
    let operation = fresh_operation_id()?;
    backend.begin_operation(&operation);
    backend
        .launch_resident(
            &operation,
            &request.instance_id,
            prepared,
            &request.shape,
            extras,
        )
        .map_err(|failure| failure.kind())
}

/// What the machine is started again with: the workspace it has now, never the volume `request`
/// names, and no saved disk.
fn extras(
    request: &LaunchWire,
    persistence: &PersistenceBinding,
    workspace: Workspace,
    socket: Option<&Path>,
) -> Result<LaunchExtras<'static>, BackendFailureKind> {
    let volume = if persistence.enabled {
        Some(workspace.attachment(&request.instance_id, persistence.size_class_gib, socket)?)
    } else {
        None
    };
    Ok(LaunchExtras {
        volume,
        windowed: request.windowed,
        checkpoint: None,
        resume: None,
        tuning: request.tuning(),
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use soma::{BackendFailureKind, InstanceId, VolumeAttachment};
    use soma_jail::ControlSocket;

    use super::{KvmBackend, PersistenceBinding, Workspace, extras, machine_ended, scratch_volume};
    use crate::backend::kvm::{
        Role,
        held::Held,
        host::tests::launch_wire,
        jailed::Jailed,
        lifecycle::{Live, workspace::restart_tests::attach},
        runtime::tests::host::Host,
    };

    /// The launch may name a volume the machine no longer has, or none though it has one.
    #[test]
    fn a_restart_takes_the_volume_of_the_store_and_not_of_the_first_launch() {
        let host = Host::serve();
        let mut request = launch_wire(true);
        let (owned, path) = attach(host.socket(), &request.instance_id);
        let persistence = PersistenceBinding {
            enabled: true,
            size_class_gib: 1,
            ..Default::default()
        };
        let another = VolumeAttachment::new([9; 16], "/volumes/nine");

        for named in [None, Some(another)] {
            request.volume = named;
            let start = |workspace| extras(&request, &persistence, workspace, Some(host.socket()));

            let volume = start(Workspace::Durable).expect("confirmed").volume;
            let volume = volume.expect("a volume");
            assert_eq!(&volume.id, owned.volume.as_bytes());
            assert_eq!(volume.path, path);
            assert_eq!(
                start(Workspace::Detached).err(),
                Some(BackendFailureKind::ResourceConflict)
            );
        }
    }

    /// A restart reads the scratch disk the machine had, not a new one.
    #[test]
    fn a_restart_is_given_the_scratch_disk_as_the_guest_left_it() {
        let directory = tempfile::tempdir().expect("directory");
        let instance = InstanceId::new("c7".repeat(16)).expect("instance");
        let disk = scratch_volume::current(&instance).expect("name").path;
        std::fs::create_dir_all(disk.parent().expect("parent")).expect("scratch directory");
        for started in [true, false] {
            std::fs::write(&disk, b"saved").expect("scratch disk");
            let (supervisor, _far) = ControlSocket::pair().expect("pair");
            let mut backend = KvmBackend::owned_as(Role::MachineHost, None, Some("off".as_ref()))
                .expect("a backend that registers nothing");
            let held = Held::Jailed(Box::new(Jailed::for_test(supervisor)));
            backend.live = Some(Live::for_test(&instance, held));
            let mut asked = None;
            let mut restart = |backend: &mut KvmBackend, workspace: Workspace| {
                assert!(backend.live.is_none(), "the old machine is released first");
                let named = workspace.attachment(&instance, 1, None).expect("a disk");
                asked = Some((workspace, std::fs::read(named.path).expect("read")));
                started
            };
            let socket = directory.path().join("host.sock");

            let again = machine_ended(&mut backend, &socket, &instance, Some(&mut restart));

            assert_eq!(again, started);
            assert_eq!(asked, Some((Workspace::Scratch, b"saved".to_vec())));
            assert_eq!(
                Path::new(&disk).exists(),
                started,
                "a refused one is removed"
            );
        }
        scratch_volume::remove(&instance);
    }

    #[test]
    fn each_relaunch_operation_id_is_fresh_hex() {
        let first = super::fresh_operation_id().expect("first");
        let second = super::fresh_operation_id().expect("second");
        assert_eq!(first.as_str().len(), 32);
        assert_eq!(second.as_str().len(), 32);
        assert_ne!(first, second);
    }
}
