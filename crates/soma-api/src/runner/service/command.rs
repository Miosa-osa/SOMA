use std::{sync::Arc, time::Instant};

use soma::{CommandContext, DirectCommand, ExecuteMachineRequest, ExecutionLimits, ManagedFailure};

use crate::{
    admission::TurnUse,
    failure::managed_error,
    runner::{
        backend::Backend,
        ids::SandboxId,
        journal::{Entry, EntryKind},
        keys::Principal,
        public_wire::PlatformError,
        sandboxes::Owner,
    },
    wire::operation_id,
};

mod answer;

use answer::executed_answer;
pub(super) use answer::{Ran, ran};

use super::{
    Runner, RunnerResponse, Timing, detached, entry, exec_contract, millis, outcome,
    params::ExecParams, refused_sandbox, routing::Route, shell, with_journal,
};

/// A command that passed every check and now holds its sandbox's lifecycle slot.
pub(super) struct Prepared {
    pub(super) id: SandboxId,
    pub(super) owner: Owner,
    pub(super) request: ExecuteMachineRequest,
    /// The backend the command runs on: one that holds its sandbox's and its tenant's place.
    pub(super) backend: Backend,
}

impl Runner {
    pub(super) async fn exec(
        &self,
        principal: &Principal,
        raw_id: &str,
        body: &[u8],
        timing: &mut Timing,
    ) -> RunnerResponse {
        let id = match self.addressed(raw_id) {
            Ok(id) => id,
            Err(response) => {
                return refused_sandbox(*response, EntryKind::Exec, principal);
            }
        };
        // A sandbox whose create answered before it was up is waited for here, before the command
        // is built: the command may not be admitted against a machine that does not exist yet.
        let waited = match self.wait_for_launch(&id, principal).await {
            Ok(waited) => waited,
            Err(response) => {
                let status = response.status;
                return with_journal(
                    *response,
                    Some(command_entry(principal, &id, None, status, None)),
                );
            }
        };
        timing.wait = waited;
        let Prepared {
            id,
            owner,
            request,
            backend,
        } = match self.prepare_command(principal, &id, body) {
            Ok(prepared) => prepared,
            Err(response) => return *response,
        };
        // Kept to the end of this future, which ends early when the client goes away: a command
        // that still waits for its sandbox then never runs.
        let request_is_here = Arc::new(());
        let backend = backend.asked_by(&request_is_here);
        let request = request.asked_by(backend.caller().cloned());
        let started = Instant::now();
        let (sandboxes, slot) = (Arc::clone(&self.sandboxes), id.clone());
        // A command that has started and the release of its slot run to their end even if this
        // request is dropped (see [`detached`]).
        let work = async move {
            let outcome = backend.call(move |facade| facade.execute(request)).await;
            sandboxes.release(&slot);
            let call = outcome.as_ref().ok().map(|(_, call)| *call);
            let (response, exit_code) = executed_answer(outcome, started);
            (response, exit_code, call)
        };
        let journal = self.journal.clone();
        let mut unread = command_entry(principal, &id, Some(&owner), 0, None);
        let orphaned = move |(response, exit_code, _): (RunnerResponse, Option<i32>, _)| {
            unread.status = response.status;
            unread.exit_code = exit_code;
            unread.ms = millis(started.elapsed());
            journal.record(unread);
        };
        let Some((response, exit_code, call)) = detached::finish(work, orphaned).await else {
            self.sandboxes.release(&id);
            let entry = command_entry(principal, &id, Some(&owner), 429, None);
            return with_journal(RunnerResponse::runtime_busy(), Some(entry));
        };
        if let Some(call) = call {
            timing.call = call;
        }
        let status = response.status;
        with_journal(
            response,
            Some(command_entry(
                principal,
                &id,
                Some(&owner),
                status,
                exit_code,
            )),
        )
    }

    /// The checks every command passes, shared by exec and exec/stream. A refusal comes back
    /// as the finished, journaled answer.
    ///
    /// The sandbox is addressed by the caller rather than from a raw id, because a caller has to
    /// wait for a launch its sandbox is still in before the command may be built.
    pub(super) fn prepare_command(
        &self,
        principal: &Principal,
        id: &SandboxId,
        body: &[u8],
    ) -> Result<Prepared, Box<RunnerResponse>> {
        let refuse = |response: RunnerResponse, owner: Option<&Owner>| {
            let status = response.status;
            Box::new(with_journal(
                response,
                Some(command_entry(principal, id, owner, status, None)),
            ))
        };
        let params = ExecParams::parse(body)
            .map_err(|error| refuse(RunnerResponse::platform(&error), None))?;
        let owner = self
            .sandboxes
            .begin_command(id, principal)
            .map_err(|unavailable| refuse(outcome::command_refusal(&unavailable), None))?;
        let request = match execute_request(id, &params, self.config.shell_free_exec) {
            Ok(request) => request,
            Err(error) => {
                self.sandboxes.release(id);
                return Err(refuse(RunnerResponse::platform(&error), Some(&owner)));
            }
        };
        // A command holds a facade for as long as it runs, so it takes its tenant's place
        // before one is leased, and gives its slot back when the tenant has none left.
        let unaddressed =
            || Box::new(RunnerResponse::platform(&PlatformError::sandbox_not_found()));
        let admitted = id
            .instance_id()
            .ok_or_else(unaddressed)
            .and_then(|instance| {
                self.has_read(principal, Route::Exec(id.as_str()))?;
                self.admitted(principal, &instance, TurnUse::Work)
            });
        let backend = match admitted {
            Ok(backend) => backend,
            Err(refused) => {
                self.sandboxes.release(id);
                return Err(refuse(*refused, Some(&owner)));
            }
        };
        Ok(Prepared {
            id: id.clone(),
            owner,
            request,
            backend,
        })
    }
}

/// The journal entry of one command (contract C4 kind `exec`).
pub(super) fn command_entry(
    principal: &Principal,
    id: &SandboxId,
    owner: Option<&Owner>,
    status: u16,
    exit_code: Option<i32>,
) -> Entry {
    let mut entry = entry(
        EntryKind::Exec,
        principal,
        owner.and_then(|owner| owner.project_id.clone()),
        Some(id),
        status,
    );
    entry.exit_code = exit_code;
    entry
}

/// One command line as the guest's shell is given it, admitted by the machine's exec contract.
#[cfg(test)]
pub(super) fn exec_command(
    text: &str,
    shell_free_exec: bool,
    timeout_millis: u64,
) -> Result<DirectCommand, PlatformError> {
    exec_command_in(
        text,
        shell_free_exec,
        timeout_millis,
        &CommandContext::default(),
    )
}

/// Builds one runner command, sending a line above 4096 bytes on stdin when stdin is empty.
pub(super) fn exec_command_in(
    text: &str,
    shell_free_exec: bool,
    timeout_millis: u64,
    context: &CommandContext,
) -> Result<DirectCommand, PlatformError> {
    let wrapped_context;
    let (line, effective_context) = if shell::should_wrap_via_stdin(text, context) {
        wrapped_context = shell::context_with_script_stdin(context, text).ok_or_else(|| {
            PlatformError::invalid_param("command", "the command is not one this runner can send")
        })?;
        (shell::LONG_LINE_READER, &wrapped_context)
    } else {
        (text, context)
    };
    // Without the `--` a shell reads a line that begins with `-` or `+` as options of its own.
    let (program, arguments) = (shell::SHELL, [shell::flag(shell_free_exec), "--", line]);
    exec_contract::admit_in(program, &arguments, timeout_millis, effective_context)
        .map_err(exec_contract::Refusal::error)?;
    let unbuildable =
        || PlatformError::invalid_param("command", "the command is not one this runner can send");
    DirectCommand::new(program, arguments)
        .map_err(|_| unbuildable())?
        .with_context(effective_context.clone())
        .map_err(|_| unbuildable())
}

/// The request one exec carries to the facade.
fn execute_request(
    id: &SandboxId,
    params: &ExecParams,
    shell_free_exec: bool,
) -> Result<ExecuteMachineRequest, PlatformError> {
    let command = exec_command_in(
        &params.command,
        shell_free_exec,
        params.timeout_ms,
        &params.context,
    )?;
    command_request(id, command, params.timeout_ms)
}

/// The request one already-built command carries to the facade.
///
/// A create-and-run builds its command while it parses the create body, so this is the second
/// half of the same construction rather than a second way to build one.
pub(super) fn command_request(
    id: &SandboxId,
    command: DirectCommand,
    timeout_ms: u64,
) -> Result<ExecuteMachineRequest, PlatformError> {
    let limits = ExecutionLimits::new(timeout_ms, ExecutionLimits::DEFAULT_MAX_OUTPUT_BYTES)
        .map_err(|_| PlatformError::invalid_timeout())?;
    let unbuildable = || PlatformError::invalid_param("command", "the command could not be built");
    let operation = operation_id(None).map_err(|_| unbuildable())?;
    let instance = id.instance_id().ok_or_else(unbuildable)?;
    Ok(ExecuteMachineRequest::new(
        operation, instance, command, limits,
    ))
}

/// The stable code of a facade failure, for logs and the destroy answer's details.
pub(super) fn failure_code(failure: &ManagedFailure) -> &'static str {
    managed_error(failure).body().code
}
