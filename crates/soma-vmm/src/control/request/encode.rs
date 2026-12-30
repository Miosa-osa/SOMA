//! Control request encodings for execute, launch, prepare, and claim packets.

use crate::{Execute, Generation, Launch};

use super::super::field::{hex, tagged};
use super::Request;

pub(super) fn encode_request(request: &Request) -> String {
    match request {
        Request::Attest => "attest".to_owned(),
        Request::Prepare(generation) => encode_generation("prepare", generation),
        Request::Capture(generation) => encode_generation("capture", generation),
        Request::Claim {
            launch,
            has_network,
        } => encode_claim(launch, *has_network),
        Request::Launch(launch) => match launch.generation().devices().volume_capacity() {
            Some(capacity) => encode_launch(&format!("launch_volume {capacity}"), launch),
            None => encode_launch("launch", launch),
        },
        Request::Recover(launch, digest) => {
            let verb = launch.generation().devices().volume_capacity().map_or_else(
                || "recover".to_owned(),
                |capacity| format!("recover_volume {capacity}"),
            );
            encode_launch(&format!("{verb} {}", hex(digest)), launch)
        }
        Request::Fork(launch, digest, source) => {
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
        Request::AttestArtifact(record) => super::decode::attestation::encode(record),
        Request::Execute(execute) => encode_execute(execute),
        Request::ExecuteStreaming(execute) => encode_execute_in("execute_stream", execute),
        Request::Output(window) => format!(
            "output {} {} {} {}",
            hex(window.operation_id().as_bytes()),
            window.stream().token(),
            window.offset(),
            window.length(),
        ),
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        Request::Pty(request) => format!(
            "pty {} {} {}",
            hex(request.operation_id().as_bytes()),
            hex(request.instance_id().as_bytes()),
            hex(&serde_json::to_vec(request.operation()).expect("terminal operation serializes")),
        ),
        Request::File(instance) => format!("file {}", hex(instance.as_bytes())),
        Request::Pause(instance) => format!("pause {}", hex(instance.as_bytes())),
        Request::Resume(instance) => format!("resume {}", hex(instance.as_bytes())),
        Request::Memory(instance, None) => format!("memory {}", hex(instance.as_bytes())),
        Request::Memory(instance, Some(bytes)) => {
            format!("memory {} {bytes}", hex(instance.as_bytes()))
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        Request::Checkpoint(source, flush_millis) => format!(
            "checkpoint {} {} {} {} {} {}",
            hex(&source.instance_id),
            hex(&source.candidate_id),
            hex(source.root_digest.as_bytes()),
            source.contract.version(),
            u8::from(source.has_overlay) | (u8::from(source.has_volume) << 1),
            flush_millis.map_or("-".to_owned(), |millis| millis.to_string()),
        ),
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        Request::Workspace { instance, attach } => {
            let verb = if *attach {
                "workspace_attach"
            } else {
                "workspace_detach"
            };
            format!("{verb} {}", hex(instance.as_bytes()))
        }
        Request::AttachExtraVolume {
            instance,
            slot,
            read_only,
        } => format!(
            "extra_volume_attach {} {slot} {}",
            hex(instance.as_bytes()),
            u8::from(*read_only),
        ),
        Request::DetachExtraVolume { instance, slot } => {
            format!("extra_volume_detach {} {slot}", hex(instance.as_bytes()))
        }
        Request::Stop(stop) => format!(
            "stop {} {}",
            hex(stop.operation_id().as_bytes()),
            hex(stop.instance_id().as_bytes())
        ),
        Request::Seal => "seal".to_owned(),
        Request::Shutdown(status) => format!("shutdown {status}"),
    }
}

pub(super) fn encode_launch(verb: &str, launch: &Launch) -> String {
    let machine = launch.generation().machine();
    let devices = launch.generation().devices();
    let mut text = format!(
        "{verb} {} {} {} {} {} {} {} {} {}",
        hex(launch.operation_id().as_bytes()),
        hex(launch.instance_id().as_bytes()),
        hex(launch.generation().id().as_bytes()),
        machine.vcpus().get(),
        machine.memory().get(),
        machine.writable_disk().get(),
        machine.contract().get(),
        u8::from(devices.writable_disk()),
        u8::from(devices.network()),
    );
    // A machine with no resizable region encodes exactly as every earlier launch did.
    if let Some(hotplug) = machine.hotplug() {
        text.push(' ');
        text.push_str(&hotplug.get().to_string());
    }
    let tuning = u8::from(launch.ephemeral_writeback()) | (u8::from(launch.huge_pages()) << 1);
    if tuning != 0 {
        text.push_str(" tuning=");
        text.push_str(&tuning.to_string());
    }
    if devices.extra_volumes() > 0 {
        text.push_str(" extra_volumes=");
        text.push_str(&devices.extra_volumes().to_string());
    }
    text
}

/// Encodes one identity-free Generation for prewarmed sterile restore inside the jail.
///
/// Deliberately carries no operation or instance identity so a parked worker can never observe
/// tenant state before claim.
pub(super) fn encode_generation(verb: &str, generation: &Generation) -> String {
    let machine = generation.machine();
    let devices = generation.devices();
    let verb = devices.volume_capacity().map_or_else(
        || verb.to_owned(),
        |capacity| format!("{verb}_volume {capacity}"),
    );
    let mut text = format!(
        "{verb} {} {} {} {} {} {} {}",
        hex(generation.id().as_bytes()),
        machine.vcpus().get(),
        machine.memory().get(),
        machine.writable_disk().get(),
        machine.contract().get(),
        u8::from(devices.writable_disk()),
        u8::from(devices.network()),
    );
    if let Some(hotplug) = machine.hotplug() {
        text.push(' ');
        text.push_str(&hotplug.get().to_string());
    }
    if devices.extra_volumes() > 0 {
        text.push_str(" extra_volumes=");
        text.push_str(&devices.extra_volumes().to_string());
    }
    text
}

pub(super) fn encode_claim(launch: &Launch, has_network: bool) -> String {
    let verb = match (launch.generation().devices().volume_capacity(), has_network) {
        (None, false) => "claim".to_owned(),
        (None, true) => "claim_net".to_owned(),
        (Some(capacity), false) => format!("claim_volume {capacity}"),
        (Some(capacity), true) => format!("claim_volume_net {capacity}"),
    };
    encode_launch(&verb, launch)
}

pub(super) fn encode_execute(execute: &Execute) -> String {
    // The plain form writes an argument as bare hexadecimal, so an empty one would vanish between
    // two spaces and the guest would run another command.
    let empty_argument = execute
        .arguments()
        .iter()
        .any(|argument| argument.as_bytes().is_empty());
    if empty_argument || !execute.context().is_empty() {
        return encode_execute_in("execute_in", execute);
    }
    let limits = execute.limits();
    let mut text = format!(
        "execute {} {} {} {} {}",
        hex(execute.operation_id().as_bytes()),
        hex(execute.instance_id().as_bytes()),
        limits.timeout().get(),
        limits.output().get(),
        hex(execute.program().as_bytes()),
    );
    for argument in execute.arguments() {
        text.push(' ');
        text.push_str(&hex(argument.as_bytes()));
    }
    text
}

/// A command with a context or an empty argument, in a form of its own.
///
/// A worker built before contexts existed knows only `execute`, so it refuses this word and the
/// command never runs without the environment the caller asked for, or without an argument. The
/// plain form above is untouched, so an older worker keeps serving every other command.
///
/// Layout: operation, instance, timeout, output, program, argument count and arguments,
/// environment count and name/value pairs, working directory, user, standard input. Every byte
/// string is `x`-prefixed hexadecimal, and an absent directory or user is `-`.
pub(super) fn encode_execute_in(word: &str, execute: &Execute) -> String {
    let limits = execute.limits();
    let context = execute.context();
    let mut text = format!(
        "{word} {} {} {} {} {} {}",
        hex(execute.operation_id().as_bytes()),
        hex(execute.instance_id().as_bytes()),
        limits.timeout().get(),
        limits.output().get(),
        tagged(execute.program().as_bytes()),
        execute.arguments().len(),
    );
    for argument in execute.arguments() {
        text.push(' ');
        text.push_str(&tagged(argument.as_bytes()));
    }
    text.push(' ');
    text.push_str(&context.environment.len().to_string());
    for (name, value) in &context.environment {
        text.push(' ');
        text.push_str(&tagged(name));
        text.push(' ');
        text.push_str(&tagged(value));
    }
    for optional in [&context.working_directory, &context.user] {
        text.push(' ');
        match optional {
            Some(bytes) => text.push_str(&tagged(bytes)),
            None => text.push('-'),
        }
    }
    text.push(' ');
    text.push_str(&tagged(&context.stdin));
    text
}
