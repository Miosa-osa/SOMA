use crate::{Execute, Generation, InstanceId, Launch, Stop};

use super::{ControlError, field::hex, window::OutputWindow};

mod decode;
mod encode;

use decode::{decode_execute, decode_generation, decode_launch, decode_output, decode_stop};
use encode::{encode_claim, encode_execute, encode_execute_in, encode_generation, encode_launch};

/// The largest control packet a worker accepts.
///
/// One `SOCK_SEQPACKET` datagram carries one request, so the bound is also the worker's
/// receive buffer: a longer packet is refused rather than silently truncated. Sized to hold
/// the hex encoding of any guest command up to `soma_guest::MAX_BODY_SIZE` (~64 KiB raw ->
/// ~131 KiB hex plus framing).
pub const MAX_REQUEST_BYTES: usize = 144 * 1024;

/// One request packet a supervisor sends to a jailed worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// Observe containment again and reply with the attestation.
    ///
    /// The observation needs the startup-only syscalls that enumerate the root, so this
    /// request is admitted before [`Request::Seal`] and is a seccomp kill after it.
    Attest,
    /// Restore one identity-free Generation inside the jail and park its paused VM before claim.
    Prepare(Generation),
    /// Boot the source machine of this Generation from its kernel, and write its snapshot into the
    /// state, memory, console, and, with a writable disk, overlay files attached, in that order.
    ///
    /// Only a worker that was handed a kernel serves it, and that worker serves nothing else.
    Capture(Generation),
    /// Claim a parked sterile VM for one Instance, attaching descriptors passed via `SCM_RIGHTS`.
    Claim {
        launch: Launch,
        has_network: bool,
    },
    Launch(Launch),
    /// Recover a stopped Instance against the authoritative checkpoint digest.
    Recover(Launch, [u8; 32]),
    /// Fork from the named checkpoint source into the launch's new Instance.
    Fork(Launch, [u8; 32], InstanceId),
    /// The broker's record of one immutable restore input; an older worker rejects only this.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    AttestArtifact(decode::attestation::Record),
    Execute(Execute),
    /// Run one command and send each output chunk back as it arrives, then the final reply.
    ///
    /// This is the one request that gets more than one reply: any number of
    /// [`Reply::Chunk`](super::Reply::Chunk) packets, then exactly one `executed` or `failure`.
    /// It is a word of its own, so a worker that predates it refuses the packet and sends one
    /// `rejected` reply, which the supervisor reads as the command having never run.
    ExecuteStreaming(Execute),
    /// Read one bounded window of a completed command's output.
    ///
    /// A reply packet cannot carry sixteen mebibytes, so the output an Execute produced stays
    /// in the worker's own operation receipt and the supervisor reads it back one window at a
    /// time. Nothing is recomputed: the windows come out of the receipt the Execute already
    /// returned, so a supervisor that reads it twice reads the same bytes.
    Output(OutputWindow),
    /// Perform one bounded terminal exchange against the live guest session.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Pty(super::PtyRequest),
    /// Run one filesystem operation over the attached private socket.
    File(InstanceId),
    Stop(Stop),
    /// Pause the matching machine and keep its state resident.
    Pause(InstanceId),
    /// Resume the exact resident machine.
    Resume(InstanceId),
    /// Ask the memory device to plug this many bytes in total, or with `None` read its level.
    ///
    /// A worker that predates it refuses the word, which the supervisor reads as a machine that
    /// cannot resize its memory.
    Memory(InstanceId, Option<u64>),
    /// Capture the matching resident machine into file descriptors carried by this packet, giving
    /// its guest this many milliseconds to write its files first, if any.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Checkpoint(crate::sandbox::CheckpointSource, Option<u32>),
    /// Detach the declared workspace, or attach one backed by the supplied file descriptor.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Workspace {
        instance: InstanceId,
        attach: bool,
    },
    /// Narrow the seccomp filter to its steady-state phase.
    Seal,
    /// Leave with this exit status.
    Shutdown(i32),
}

impl Request {
    /// Encodes one supervisor request into its bounded textual packet.
    ///
    /// # Panics
    ///
    /// Panics only if the typed terminal operation cannot be serialized by `serde_json`.
    /// Every field in that closed contract is serializable, so this indicates a programming
    /// error introduced alongside a future contract change rather than hostile input.
    #[must_use]
    pub fn encode(&self) -> String {
        match self {
            Self::Attest => "attest".to_owned(),
            Self::Prepare(generation) => encode_generation("prepare", generation),
            Self::Capture(generation) => encode_generation("capture", generation),
            Self::Claim {
                launch,
                has_network,
            } => encode_claim(launch, *has_network),
            Self::Launch(launch) => match launch.generation().devices().volume_capacity() {
                Some(capacity) => encode_launch(&format!("launch_volume {capacity}"), launch),
                None => encode_launch("launch", launch),
            },
            Self::Recover(launch, digest) => {
                let verb = launch.generation().devices().volume_capacity().map_or_else(
                    || "recover".to_owned(),
                    |capacity| format!("recover_volume {capacity}"),
                );
                encode_launch(&format!("{verb} {}", hex(digest)), launch)
            }
            Self::Fork(launch, digest, source) => {
                let verb = launch.generation().devices().volume_capacity().map_or_else(
                    || "fork".to_owned(),
                    |capacity| format!("fork_volume {capacity}"),
                );
                encode_launch(
                    &format!("{verb} {} {}", hex(source.as_bytes()), hex(digest)),
                    launch,
                )
            }
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::AttestArtifact(record) => decode::attestation::encode(record),
            Self::Execute(execute) => encode_execute(execute),
            Self::ExecuteStreaming(execute) => encode_execute_in("execute_stream", execute),
            Self::Output(window) => format!(
                "output {} {} {} {}",
                hex(window.operation_id().as_bytes()),
                window.stream().token(),
                window.offset(),
                window.length(),
            ),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Pty(request) => format!(
                "pty {} {} {}",
                hex(request.operation_id().as_bytes()),
                hex(request.instance_id().as_bytes()),
                hex(&serde_json::to_vec(request.operation())
                    .expect("terminal operation serializes")),
            ),
            Self::File(instance) => format!("file {}", hex(instance.as_bytes())),
            Self::Pause(instance) => format!("pause {}", hex(instance.as_bytes())),
            Self::Resume(instance) => format!("resume {}", hex(instance.as_bytes())),
            Self::Memory(instance, None) => format!("memory {}", hex(instance.as_bytes())),
            Self::Memory(instance, Some(bytes)) => {
                format!("memory {} {bytes}", hex(instance.as_bytes()))
            }
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Checkpoint(source, flush_millis) => format!(
                "checkpoint {} {} {} {} {} {}",
                hex(&source.instance_id),
                hex(&source.candidate_id),
                hex(source.root_digest.as_bytes()),
                source.contract.version(),
                u8::from(source.has_overlay) | (u8::from(source.has_volume) << 1),
                flush_millis.map_or("-".to_owned(), |millis| millis.to_string()),
            ),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Workspace { instance, attach } => {
                let verb = if *attach {
                    "workspace_attach"
                } else {
                    "workspace_detach"
                };
                format!("{verb} {}", hex(instance.as_bytes()))
            }
            Self::Stop(stop) => format!(
                "stop {} {}",
                hex(stop.operation_id().as_bytes()),
                hex(stop.instance_id().as_bytes())
            ),
            Self::Seal => "seal".to_owned(),
            Self::Shutdown(status) => format!("shutdown {status}"),
        }
    }

    /// Parses one request packet.
    ///
    /// # Errors
    ///
    /// Returns the [`ControlError`] naming the first field the packet does not satisfy; every
    /// value is checked by the contract constructor it feeds, so a decoded request is always
    /// one the Machine may be asked to perform.
    pub fn decode(text: &str) -> Result<Self, ControlError> {
        if text.len() > MAX_REQUEST_BYTES {
            return Err(ControlError::TooLong);
        }
        let mut tokens = text.split_whitespace();
        match tokens.next().unwrap_or_default() {
            "attest" => decode::end(tokens).map(|()| Self::Attest),
            verb @ ("prepare" | "prepare_volume") => {
                let capacity = if verb == "prepare_volume" {
                    Some(decode::volume_capacity(tokens.next())?)
                } else {
                    None
                };
                decode_generation(&mut tokens, capacity).map(Self::Prepare)
            }
            "capture" => decode_generation(&mut tokens, None).map(Self::Capture),
            "capture_volume" => {
                let capacity = decode::volume_capacity(tokens.next())?;
                decode_generation(&mut tokens, Some(capacity)).map(Self::Capture)
            }
            verb @ ("claim" | "claim_net" | "claim_volume" | "claim_volume_net") => {
                let has_volume = matches!(verb, "claim_volume" | "claim_volume_net");
                let has_network = matches!(verb, "claim_net" | "claim_volume_net");
                let capacity = if has_volume {
                    Some(decode::volume_capacity(tokens.next())?)
                } else {
                    None
                };
                let launch = decode_launch(&mut tokens, capacity)?;
                if has_network && !launch.generation().devices().network() {
                    return Err(ControlError::InvalidValue("declared network"));
                }
                Ok(Self::Claim {
                    launch,
                    has_network,
                })
            }
            "seal" => decode::end(tokens).map(|()| Self::Seal),
            "shutdown" => decode::decode_shutdown(&mut tokens),
            "launch" => decode_launch(&mut tokens, None).map(Self::Launch),
            "launch_volume" => {
                let capacity = decode::volume_capacity(tokens.next())?;
                decode_launch(&mut tokens, Some(capacity)).map(Self::Launch)
            }
            verb @ ("recover" | "recover_volume") => {
                let capacity = if verb == "recover_volume" {
                    Some(decode::volume_capacity(tokens.next())?)
                } else {
                    None
                };
                let digest = super::field::identifier(tokens.next(), "checkpoint digest")?;
                decode_launch(&mut tokens, capacity).map(|launch| Self::Recover(launch, digest))
            }
            verb @ ("fork" | "fork_volume") => {
                let capacity = if verb == "fork_volume" {
                    Some(decode::volume_capacity(tokens.next())?)
                } else {
                    None
                };
                let source = super::field::identifier(tokens.next(), "checkpoint source")?;
                let source = InstanceId::new(source)
                    .map_err(|_| ControlError::InvalidValue("checkpoint source"))?;
                let digest = super::field::identifier(tokens.next(), "checkpoint digest")?;
                decode_launch(&mut tokens, capacity)
                    .map(|launch| Self::Fork(launch, digest, source))
            }
            "artifact_attestation" => decode::attestation::decode(tokens),
            "output" => decode_output(&mut tokens),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            "pty" => decode::decode_pty(&mut tokens),
            "execute" => decode_execute(&mut tokens),
            "execute_in" => decode::decode_execute_in(&mut tokens).map(Self::Execute),
            "execute_stream" => decode::decode_execute_in(&mut tokens).map(Self::ExecuteStreaming),
            "stop" => decode_stop(&mut tokens),
            "pause" => decode::decode_instance(&mut tokens).map(Self::Pause),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            verb @ ("workspace_attach" | "workspace_detach") => {
                decode::decode_instance(&mut tokens).map(|instance| Self::Workspace {
                    instance,
                    attach: verb == "workspace_attach",
                })
            }
            "file" => decode::decode_instance(&mut tokens).map(Self::File),
            "resume" => decode::decode_instance(&mut tokens).map(Self::Resume),
            "memory" => decode::decode_memory(&mut tokens),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            "checkpoint" => decode::decode_checkpoint(&mut tokens),
            _ => Err(ControlError::UnknownRequest),
        }
    }
}

#[cfg(test)]
mod tests;
