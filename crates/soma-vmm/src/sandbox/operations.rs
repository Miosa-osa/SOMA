//! The two bounded operations a live session answers once it is Ready.
//!
//! They are apart from the session's own lifecycle because they are the only methods a caller
//! repeats: reaching Ready and shutting down each happen once and decide whether the sandbox
//! exists, while these run against a sandbox that already does.
//!
//! Both share one rule, which is the reason they are written the same way. An operation that did
//! not certainly produce its own answer poisons the session, because the reply to a request that
//! timed out arrives on the same channel as the next request's, and attributing one operation's
//! answer to another is the single outcome neither may have.

use std::time::Duration;

use soma_guest::{GuestCommand, TerminalStatus};

use super::memory::{MemoryError, MemoryLevel};
use super::session::{BOOT_DEADLINE, FILE_CEILING, PTY_CEILING, Request, Response};
use super::{Completed, Session, SessionError};

impl Session {
    /// Pauses guest execution and keeps the machine resident. Replaying a completed pause succeeds.
    ///
    /// # Errors
    ///
    /// Returns the session failure if the worker cannot confirm a complete pause.
    pub fn pause(&mut self) -> Result<(), SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        self.settle()?;
        self.requests
            .send(Request::Pause)
            .map_err(|_| self.poison(SessionError::Gone))?;
        match self.await_response(BOOT_DEADLINE) {
            Ok(Response::Paused) => Ok(()),
            Ok(Response::Failed(error)) | Err(error) => Err(self.poison(error)),
            Ok(_) => Err(self.poison(SessionError::Pause)),
        }
    }

    /// Resumes the same guest and retains its authenticated session.
    ///
    /// # Errors
    ///
    /// Returns the session failure if the worker cannot confirm that the guest resumed.
    pub fn resume(&mut self) -> Result<(), SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        self.settle()?;
        self.requests
            .send(Request::Resume)
            .map_err(|_| self.poison(SessionError::Gone))?;
        match self.await_response(BOOT_DEADLINE) {
            Ok(Response::Resumed) => Ok(()),
            Ok(Response::Failed(error)) | Err(error) => Err(self.poison(error)),
            Ok(_) => Err(self.poison(SessionError::Resume)),
        }
    }

    /// Runs one bounded command and returns its typed result.
    ///
    /// # Errors
    ///
    /// Returns the terminal session failure when the guest is gone, the exchange times out, the
    /// reply is invalid, or an earlier uncertain operation already poisoned this session.
    /// [`SessionError::GuestAgentOutdated`], [`SessionError::CommandRefused`] and
    /// [`SessionError::GuestPaused`] are refusals of a command that started nothing, and leave the
    /// session usable.
    pub fn execute(
        &mut self,
        command: GuestCommand,
        deadline: Duration,
    ) -> Result<Completed, SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        self.settle()?;
        self.requests
            .send(Request::Execute(command))
            .map_err(|_| self.poison(SessionError::Gone))?;
        match self.await_response(deadline) {
            Ok(Response::Executed(completed)) => unless_refused(*completed, false),
            // Refused before anything was sent, so the answer is certain and the session stays.
            Ok(Response::ExecuteRefused) => Err(SessionError::GuestAgentOutdated),
            Ok(Response::GuestPaused) => Err(SessionError::GuestPaused),
            // Every other outcome leaves the answer uncertain, so the session ends carrying the
            // reason: a reported failure, an unexpected reply, or no reply at all.
            Ok(Response::Failed(error)) | Err(error) => Err(self.poison(error)),
            Ok(_) => Err(self.poison(SessionError::Execute)),
        }
    }

    /// Runs one bounded command like [`Self::execute`], and calls `on_output` with each
    /// authenticated chunk while the command is still running.
    ///
    /// `deadline` bounds the whole command, not the gap between two chunks, so a command that
    /// prints forever is still ended. The callback runs on the calling thread between two
    /// receives and must not block.
    ///
    /// # Errors
    ///
    /// Returns the terminal session failure under the conditions [`Self::execute`] does.
    pub fn execute_streaming(
        &mut self,
        command: GuestCommand,
        deadline: Duration,
        mut on_output: impl FnMut(soma_guest::OutputSource, &[u8]),
    ) -> Result<Completed, SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        self.settle()?;
        self.requests
            .send(Request::ExecuteStreaming(command))
            .map_err(|_| self.poison(SessionError::Gone))?;
        let end = std::time::Instant::now() + deadline;
        let mut printed = false;
        loop {
            let remaining = end.saturating_duration_since(std::time::Instant::now());
            match self.await_response(remaining) {
                Ok(Response::Output(source, bytes)) => {
                    printed = true;
                    on_output(source, &bytes);
                }
                Ok(Response::Executed(completed)) => return unless_refused(*completed, printed),
                Ok(Response::ExecuteRefused) => return Err(SessionError::GuestAgentOutdated),
                Ok(Response::GuestPaused) => return Err(SessionError::GuestPaused),
                Ok(Response::Failed(error)) | Err(error) => return Err(self.poison(error)),
                Ok(_) => return Err(self.poison(SessionError::Execute)),
            }
        }
    }

    /// Performs one bounded filesystem operation and returns the guest's answer.
    ///
    /// A filesystem operation is bounded by the session's own file deadline rather than the
    /// command ceiling: it runs no program, so the time a command may take says nothing about it.
    ///
    /// # Errors
    ///
    /// Returns the terminal session failure when the guest is gone, the exchange times out, the
    /// reply is invalid, or an earlier uncertain operation already poisoned this session.
    pub fn file(
        &mut self,
        operation: soma::FileOperation,
    ) -> Result<soma::FileAnswer, SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        self.settle()?;
        self.requests
            .send(Request::File(operation))
            .map_err(|_| self.poison(SessionError::Gone))?;
        match self.await_response(FILE_CEILING) {
            Ok(Response::FileAnswered(answer)) => Ok(*answer),
            Ok(Response::GuestPaused) => Err(SessionError::GuestPaused),
            // Every other outcome leaves the answer uncertain, and an uncertain filesystem answer
            // is one a caller must not attribute to the request it made, so the session ends.
            Ok(Response::Failed(error)) | Err(error) => Err(self.poison(error)),
            Ok(_) => Err(self.poison(SessionError::File)),
        }
    }

    /// Performs one bounded terminal operation and returns the guest's answer.
    ///
    /// The session state a terminal has lives entirely in the guest, so this method holds nothing
    /// between calls; a second process asking for the next read reaches the same open terminal
    /// because the guest still has it, not because anything here remembered.
    ///
    /// # Errors
    ///
    /// Returns the terminal session failure when the guest is gone, the exchange times out, the
    /// reply is invalid, or an earlier uncertain operation already poisoned this session.
    pub fn pty(&mut self, operation: soma::PtyOperation) -> Result<soma::PtyAnswer, SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        self.settle()?;
        self.requests
            .send(Request::Pty(operation))
            .map_err(|_| self.poison(SessionError::Gone))?;
        match self.await_response(PTY_CEILING) {
            Ok(Response::PtyAnswered(answer)) => Ok(*answer),
            Ok(Response::GuestPaused) => Err(SessionError::GuestPaused),
            // An uncertain terminal answer is one a caller must not attribute to the request it
            // made: the next read would otherwise carry the previous one's output.
            Ok(Response::Failed(error)) | Err(error) => Err(self.poison(error)),
            Ok(_) => Err(self.poison(SessionError::Pty)),
        }
    }

    /// States how much memory should be plugged on top of the boot memory, and reads the level.
    ///
    /// The level returned is the device's, taken right after the request: the guest plugs in the
    /// background, so the plugged number is read again with [`Self::memory`] until it settles.
    ///
    /// # Errors
    ///
    /// Returns the [`MemoryError`] the device refused with, or ends the session as every other
    /// operation does when the exchange is uncertain.
    pub fn set_requested_memory(
        &mut self,
        bytes: u64,
    ) -> Result<Result<MemoryLevel, MemoryError>, SessionError> {
        self.memory_exchange(Request::SetRequestedMemory(bytes))
    }

    /// Reads how much memory is requested and plugged.
    ///
    /// # Errors
    ///
    /// Returns the [`MemoryError`] the device refused with, or ends the session as every other
    /// operation does when the exchange is uncertain.
    pub fn memory(&mut self) -> Result<Result<MemoryLevel, MemoryError>, SessionError> {
        self.memory_exchange(Request::GetMemory)
    }

    fn memory_exchange(
        &mut self,
        request: Request,
    ) -> Result<Result<MemoryLevel, MemoryError>, SessionError> {
        if self.poisoned {
            return Err(SessionError::Poisoned);
        }
        self.settle()?;
        self.requests
            .send(request)
            .map_err(|_| self.poison(SessionError::Gone))?;
        match self.await_response(MEMORY_CEILING) {
            Ok(Response::Memory(outcome)) => Ok(outcome),
            Ok(Response::GuestPaused) => Err(SessionError::GuestPaused),
            Ok(Response::Failed(error)) | Err(error) => Err(self.poison(error)),
            Ok(_) => Err(self.poison(SessionError::Execute)),
        }
    }
}

/// Reads the agent's refusal of an invocation as [`SessionError::CommandRefused`].
///
/// The guest is hostile and may send that after starting something. What it gains is what a
/// workload has anyway: a process of its own in its own guest, as a detached one is, and a caller
/// told about its own command by its own guest. The terminal report ended the exchange, so no
/// later answer can be taken for this one. A refusal that follows output contradicts itself and is
/// left as an agent failure, which ends the sandbox.
fn unless_refused(completed: Completed, printed: bool) -> Result<Completed, SessionError> {
    let refused = completed.status
        == TerminalStatus::AgentFailed(TerminalStatus::AGENT_REFUSED_INVOCATION)
        && !printed
        && completed.stdout.is_empty()
        && completed.stderr.is_empty();
    if refused {
        Err(SessionError::CommandRefused)
    } else {
        Ok(completed)
    }
}

/// How long one memory request or read has to answer: a flag write and a counter read.
const MEMORY_CEILING: Duration = Duration::from_secs(5);
