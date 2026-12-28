//! Claiming one bundle, and replaying that exact claim after an uncertain delivery.
//!
//! A claim is identified by the Instance and Launch operation it names, so a peer that lost
//! its reply, or was disconnected before it arrived, replays the same operation and receives
//! the same bundle, the same launch values, the same unspent activation challenge, and another
//! copy of the same TAP descriptor.
//! A replay that changes any bound field is a mismatch rather than a second lease, and a
//! replay from another peer identity is refused, so one operation can never hold two network
//! identities.
//! A bundle a previous process assigned to the same claim, or one this process could neither hand
//! over nor release, is given back before another is taken: the claim is asked again only when no
//! reply named that bundle, and its TAP is gone.

use std::{
    fs::File,
    io::Read,
    os::fd::{AsFd, OwnedFd},
};

use crate::{
    Assigned, AssignmentRecord, Broker, BundleId, Error, InstanceId, NetworkIntent, OperationId,
    PeerIdentity, Reply, Step, bundle::AssignFailure, error_code, release, release_sterile,
    send_tap,
};

use std::time::{Duration, Instant};

mod earlier;

use super::{Maps, Owned, State};
use earlier::settle_earlier;

/// How long a claim waits for an earlier copy of itself before it is refused as in flight.
const CLAIM_PATIENCE: Duration = Duration::from_secs(5);

/// The identities one claim binds: Instance, Launch operation, vsock CID, and admitted intent.
pub(super) type ClaimRequest<'a> = (InstanceId, OperationId, u32, &'a NetworkIntent);

pub(super) fn claim(
    state: &State,
    connection: &OwnedFd,
    peer: PeerIdentity,
    request: ClaimRequest<'_>,
) -> Reply {
    let (instance, operation, vsock_cid, intent) = request;
    let identity = (instance, operation);
    // A replay of a claim already assigned is answered below from what it holds; only a claim
    // that would reserve a new host port is stopped here.
    if !intent.publications().is_empty() && !state.maps().operations.contains_key(&identity) {
        let admitted = state
            .recovered()
            .admit_publishing(state.broker.ledger(), &state.reserve);
        if let Err(error) = admitted {
            eprintln!("soma-netd: claim refused: it publishes a port: {error}");
            return Reply::Failed(error_code(&error));
        }
    }
    {
        let mut maps = state.maps();
        // A second copy of a claim still being built must not take a second bundle. It waits
        // for the first to be owned, and is then answered by the replay path, or for it to be
        // abandoned, and then builds its own.
        let patience = Instant::now() + CLAIM_PATIENCE;
        loop {
            if maps.operations.contains_key(&identity) {
                return replay(&maps, connection, peer, request);
            }
            if maps.pending.insert(identity) {
                break;
            }
            let Some(left) = patience.checked_duration_since(Instant::now()) else {
                return Reply::Failed(error_code(&Error::InvalidState("claim in flight")));
            };
            maps = state
                .settled
                .wait_timeout(maps, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
    let abandon = |state: &State| state.abandon(identity);
    if let Err(error) = settle_earlier(state, peer, request) {
        eprintln!("soma-netd: claim refused: an earlier bundle of it is not given back: {error}");
        abandon(state);
        return Reply::Failed(error_code(&error));
    }
    // After the earlier bundle, which is given back whatever profile the claim names.
    if let Err(error) = state.broker.admits(instance, peer.uid(), intent) {
        eprintln!(
            "soma-netd: claim refused: {error}; the host's SOMA_NETD_UPLINK, SOMA_NETD_RESOLVERS, SOMA_NETD_HOST_ADDRESSES and SOMA_NETD_PROTECTED_RANGES must name what --uplink, --resolver, --host-address and --protected-range do, in the same order"
        );
        abandon(state);
        return Reply::Failed(error_code(&error));
    }
    let bundle = match state.take_bundle() {
        Some(bundle) => bundle,
        None => match fresh_id(&state.broker).and_then(|id| state.broker.prepare(id)) {
            Ok(bundle) => bundle,
            Err(error) => {
                eprintln!("soma-netd: claim refused: no bundle could be prepared: {error}");
                abandon(state);
                return Reply::Failed(error_code(&error));
            }
        },
    };
    let assigned =
        match state
            .broker
            .assign(bundle, instance, operation, intent, (vsock_cid, peer.uid()))
        {
            Ok(assigned) => assigned,
            Err(AssignFailure { bundle, error }) => {
                eprintln!(
                    "soma-netd: claim refused: bundle {} could not be assigned: {error}",
                    bundle.id().short_hex()
                );
                let slot = (bundle.id(), bundle.generation());
                let held = (bundle.leases().guest.index(), bundle.zone());
                let evidence = release_sterile(&state.broker, *bundle, Vec::new());
                state.refuse(identity, slot, held, &evidence);
                return Reply::Failed(error_code(&error));
            }
        };
    hand_over(state, connection, peer, assigned)
}

/// Gives the peer its new bundle, or takes the bundle back when it cannot be delivered.
pub(super) fn hand_over(
    state: &State,
    connection: &OwnedFd,
    peer: PeerIdentity,
    assigned: Assigned,
) -> Reply {
    let record = assigned.record();
    let slot = (record.bundle, record.generation);
    // The descriptor's header names the bundle, so from then on the peer can ask for its release.
    // Such a release waits until the assignment is owned or taken back.
    state.maps().busy.insert(slot);
    match deliver_descriptor(connection, &assigned) {
        Ok(reply) => {
            state.own(Owned {
                peer: peer.uid(),
                assigned,
            });
            reply
        }
        Err(error) => {
            eprintln!("soma-netd: claim refused: the frame path could not be delivered: {error}");
            let record = assigned.record();
            let identity = (record.instance, record.operation);
            let held = (record.lease_index, record.zone);
            let evidence = release(&state.broker, assigned);
            state.refuse(identity, slot, held, &evidence);
            state.settle(slot);
            Reply::Failed(error_code(&error))
        }
    }
}

/// Whether `peer` may replay the claim `owner` made and `record` names.
fn replays(
    record: &AssignmentRecord,
    owner: u32,
    peer: PeerIdentity,
    (vsock_cid, intent): (u32, &NetworkIntent),
) -> Result<(), Error> {
    if owner != peer.uid() {
        return Err(Error::Unauthorized("assignment owner"));
    }
    if record.vsock_cid != vsock_cid || record.intent_digest != intent.digest() {
        return Err(Error::ReplayMismatch);
    }
    Ok(())
}

/// Answers a claim whose Instance and operation this broker already assigned.
fn replay(
    maps: &Maps,
    connection: &OwnedFd,
    peer: PeerIdentity,
    request: ClaimRequest<'_>,
) -> Reply {
    let (instance, operation, vsock_cid, intent) = request;
    let Some(key) = maps.operations.get(&(instance, operation)).copied() else {
        return Reply::Failed(error_code(&Error::NotAssigned));
    };
    let Some(owned) = maps.assigned.get(&key) else {
        return Reply::Failed(error_code(&Error::NotAssigned));
    };
    let allowed = replays(
        owned.assigned.record(),
        owned.peer,
        peer,
        (vsock_cid, intent),
    );
    match allowed.and_then(|()| deliver_descriptor(connection, &owned.assigned)) {
        Ok(reply) => reply,
        Err(error) => Reply::Failed(error_code(&error)),
    }
}

/// Transfers the TAP descriptor and builds the exact reply that names it.
fn deliver_descriptor(connection: &OwnedFd, assigned: &Assigned) -> Result<Reply, Error> {
    let record = assigned.record();
    let header = crate::TransferHeader {
        bundle: record.bundle,
        generation: record.generation,
        intent: record.intent_digest,
    };
    let activation = assigned
        .activation_challenge()
        .cloned()
        .ok_or(Error::InvalidState("activation"))?;
    send_tap(connection.as_fd(), &header, assigned.bundle().tap().as_fd())?;
    Ok(Reply::Claimed {
        bundle: record.bundle,
        generation: record.generation,
        launch: launch_bytes(assigned),
        activation,
    })
}

fn launch_bytes(assigned: &Assigned) -> [u8; 35] {
    let launch = assigned.launch();
    let mut out = [0; 35];
    out[..4].copy_from_slice(&launch.vsock_cid().to_be_bytes());
    out[4..8].copy_from_slice(&launch.generation().to_be_bytes());
    out[8..14].copy_from_slice(&launch.mac());
    out[14..18].copy_from_slice(&launch.address());
    out[18] = launch.prefix_length();
    out[19..23].copy_from_slice(&launch.gateway());
    out[23..27].copy_from_slice(&launch.resolver());
    out[27..35].copy_from_slice(&launch.time_sample_nanos().to_be_bytes());
    out
}

/// A random bundle identity whose short name nothing this broker knows already carries.
///
/// Kernel objects are named by the first four bytes alone. An identity that shared them with
/// a pinned bundle, an unfinished one or any ledger record would let a replayed release of the older bundle
/// name the newer one's objects, so such an identity is drawn again.
pub(super) fn fresh_id(broker: &Broker) -> Result<BundleId, Error> {
    for _ in 0..8 {
        let mut bytes = [0; 16];
        File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut bytes))
            .map_err(|error| Error::io(Step::OpenTun, &error))?;
        let id = BundleId::new(bytes)?;
        let short = id.short_hex();
        if !broker.namespace_dir().join(&short).exists()
            && !broker.owes_rollback(&short)
            && !broker.ledger().names_short(&short)?
        {
            return Ok(id);
        }
    }
    Err(Error::InvalidState("bundle identity"))
}
