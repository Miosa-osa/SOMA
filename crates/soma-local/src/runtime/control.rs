//! Resize, workspace, pause, egress, stop and release calls on a running machine.

use super::LocalRuntime;
use soma::{
    DestroyMachineRequest, MachineDestroy, MachineStop, ManagedFailure, StopMachineRequest,
};

impl LocalRuntime {
    /// Changes the CPU and memory of a hosted Machine live, and reports what actually changed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ResizeFailure`] when the Machine cannot be reached.
    pub fn resize_machine(
        &self,
        instance: &soma::InstanceId,
        request: crate::ResizeRequest,
    ) -> Result<crate::ResizeOutcome, crate::ResizeFailure> {
        self.resizer(false).resize(instance, request)
    }

    /// What the automatic sizing reads and changes hosted Machines with.
    ///
    /// Nothing it asks counts as use of a Machine, so one that only it addresses still reaches the
    /// idle ceiling of its host.
    #[must_use]
    pub fn automatic_resizer(&self) -> crate::Resizer {
        self.resizer(true)
    }

    fn resizer(&self, automatic: bool) -> crate::Resizer {
        crate::Resizer {
            backend: self.backend_kind,
            directory: self.host_directory.clone(),
            automatic,
        }
    }

    /// Runs a workspace attach or detach transaction on the running Instance's owner.
    ///
    /// # Errors
    ///
    /// Refuses unavailable hosting, an unsupported guest, an active mount holder or an
    /// uncertain handoff.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub fn change_workspace(
        &self,
        instance: &soma::InstanceId,
        request: &soma_hostd::Request,
    ) -> Result<soma_hostd::Reply, soma::BackendFailureKind> {
        let directory = self
            .host_directory
            .as_deref()
            .ok_or(soma::BackendFailureKind::Unsupported)?;
        crate::backend::change_workspace(directory, instance, request)
    }

    /// Live-attaches one portable extra data volume (`VolumeKind::Data`, slots `0..4`) on the
    /// running Instance's owner.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ExtraVolumeFailure`] on unavailable hosting, paused guest, slot conflict,
    /// guest refusal, or host daemon refusal.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub fn attach_extra_volume(
        &self,
        instance: &soma::InstanceId,
        request: &soma_hostd::DataVolumeStageRequest,
    ) -> Result<crate::ExtraVolumeSuccess, crate::ExtraVolumeFailure> {
        let directory = self
            .host_directory
            .as_deref()
            .ok_or(crate::ExtraVolumeFailure::Unavailable)?;
        crate::backend::attach_extra_volume(directory, instance, request)
    }

    /// Live-detaches one portable extra data volume (`VolumeKind::Data`, slots `0..4`) from the
    /// running Instance's owner.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ExtraVolumeFailure`] when the guest mount is busy, the sandbox is absent
    /// or paused, or the host daemon refuses the detach.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub fn detach_extra_volume(
        &self,
        instance: &soma::InstanceId,
        request: &soma_hostd::DataVolumeSlotRequest,
    ) -> Result<crate::ExtraVolumeSuccess, crate::ExtraVolumeFailure> {
        let directory = self
            .host_directory
            .as_deref()
            .ok_or(crate::ExtraVolumeFailure::Unavailable)?;
        crate::backend::detach_extra_volume(directory, instance, request)
    }

    /// Pauses a hosted Machine after receiving confirmation from its owner.
    ///
    /// # Errors
    ///
    /// Returns the typed failure when the owner cannot confirm pause.
    pub fn pause_machine(&self, instance: &soma::InstanceId) -> Result<(), crate::PauseFailure> {
        let directory = self
            .host_directory
            .as_deref()
            .ok_or(crate::PauseFailure::Unavailable)?;
        crate::pause::pause_machine(directory, instance)
    }

    /// Resumes a hosted Machine after receiving confirmation from its owner.
    ///
    /// # Errors
    ///
    /// Returns the typed failure when the owner cannot confirm resume.
    pub fn resume_machine(&self, instance: &soma::InstanceId) -> Result<(), crate::ResumeFailure> {
        let directory = self
            .host_directory
            .as_deref()
            .ok_or(crate::ResumeFailure::Unavailable)?;
        crate::pause::resume_machine(directory, instance)
    }

    /// Opens or closes the egress of a hosted Machine that was launched windowed.
    ///
    /// An open lasts until it is closed, and for at most fifteen minutes: the process hosting the
    /// Machine denies the egress again by itself when that time has passed, whether or not this
    /// caller, or any caller, is still there. A close is answered while the Machine runs a
    /// command. An open is not: it waits for the command, and one whose caller stopped waiting is
    /// not performed. A Machine hosted by a process started before this build has neither
    /// property, and a close for it waits behind its command.
    ///
    /// # Errors
    ///
    /// Returns [`crate::EgressSetFailure`]; anything other than an outcome means the egress may
    /// not be what was asked for.
    pub fn set_egress_machine(
        &self,
        instance: &soma::InstanceId,
        request: crate::EgressSetRequest,
    ) -> Result<crate::EgressSetOutcome, crate::EgressSetFailure> {
        let directory = self
            .host_directory
            .as_deref()
            .ok_or(crate::EgressSetFailure::Unavailable)?;
        crate::egress::set_egress_machine(directory, instance, request)
    }

    /// Whether a Machine this runtime hosts can hold an egress bundle that
    /// [`Self::set_egress_machine`] changes.
    ///
    /// Only the KVM backend launches a windowed Machine, and only one hosted outside this
    /// process is reached by that call. Where this is `false` no egress window can be open, and
    /// `set_egress_machine` confirms nothing for any Instance.
    #[must_use]
    pub fn holds_egress_windows(&self) -> bool {
        cfg!(all(target_os = "linux", target_arch = "x86_64"))
            && self.backend_kind == soma::BackendKind::LinuxKvm
            && self.host_directory.is_some()
    }

    /// Makes every stop, destroy and suspension of this runtime give up, with the durable store's
    /// `Conflict`, when another operation still holds the Machine once it has waited `wait`.
    ///
    /// A runtime lent from a bounded pool sets this, so a stop behind a long command gives the
    /// runtime back instead of keeping it for the whole command. A request that gave up may be
    /// sent again; see [`soma::Engine::bound_termination_wait`] for what it left behind.
    pub const fn bound_termination_wait(&mut self, wait: std::time::Duration) {
        self.engine.bound_termination_wait(wait);
    }

    /// Gracefully attempts to stop and release one managed Machine.
    ///
    /// A command the Machine is running finishes first.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure.
    pub fn stop_machine(
        &mut self,
        request: StopMachineRequest,
    ) -> Result<MachineStop, ManagedFailure> {
        self.engine.stop_machine(request)
    }

    /// Force-destroys and releases one managed Machine.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure.
    ///
    /// The Machine is released by force: neither a command it is running nor the guest's flush is
    /// waited for. An Instance with published checkpoints is then recorded as stopped and not as
    /// destroyed, so they stay restorable and forkable until they are discarded. That is decided
    /// once the machine is gone, because a capture can publish until then, and no published
    /// checkpoint is discarded here.
    ///
    /// When the checkpoints cannot be listed, the store is answered as unavailable and the request
    /// can be sent again. Nothing was stopped or destroyed when they could not be listed before
    /// the release; when they could not be listed after it, the Instance is recorded as stopped.
    pub fn destroy_machine(
        &mut self,
        request: DestroyMachineRequest,
    ) -> Result<MachineDestroy, ManagedFailure> {
        let instance = request.instance_id().clone();
        let hosted = self.host_directory.is_some();
        let destroyed = super::publication::destroy_unless_published(
            &mut self.engine,
            hosted.then_some(self.state_root.as_path()),
            request,
            || super::published::has_published_checkpoints(hosted, &instance),
        )?;
        if let Err(failure) = self.finish_checkpoint_discards(&instance) {
            eprintln!(
                "soma: a discarded checkpoint of destroyed {} was not removed: {failure:?}",
                instance.as_str()
            );
        }
        Ok(destroyed)
    }

    /// Whether the end of one Machine was begun and nobody is finishing it.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure when the store cannot be read.
    pub fn termination_interrupted(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<bool, ManagedFailure> {
        self.engine.termination_interrupted(instance)
    }

    /// Whether the store has any record of one Machine, whatever its phase.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure when the store cannot be read.
    pub fn has_record(&mut self, instance: &soma::InstanceId) -> Result<bool, ManagedFailure> {
        self.engine.has_record(instance)
    }

    /// Whether the store's record of one Machine still tells of a machine, which is not asked.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure when the store cannot be read.
    pub fn holds_machine(&mut self, instance: &soma::InstanceId) -> Result<bool, ManagedFailure> {
        self.engine.holds_machine(instance)
    }

    /// Counts the durable records and names the ones that reached a terminal phase.
    ///
    /// The records of paused sandboxes that are kept on permanent disk are brought in step first,
    /// because this is what a service asks regularly.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure when the store cannot be read.
    pub fn terminal_census(&mut self) -> Result<soma::TerminalCensus, ManagedFailure> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if self.backend_kind == soma::BackendKind::LinuxKvm {
            super::kept::settle(&self.state_root);
        }
        self.engine.terminal_census()
    }

    /// Releases the durable record of one Machine that reached a terminal phase.
    ///
    /// # Errors
    ///
    /// Returns the facade's typed managed failure.
    pub fn release_machine(
        &mut self,
        instance: &soma::InstanceId,
    ) -> Result<soma::MachineRelease, ManagedFailure> {
        let importing = self.host_directory.as_ref().map(|_| &*self.state_root);
        let _settled = super::publication::settle(importing, instance)?;
        self.engine.release_machine(instance)
    }
}
