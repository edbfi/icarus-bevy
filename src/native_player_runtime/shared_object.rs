//! Server-authored placement of a shared foundation object. An exclusive
//! operation like an inventory transfer, with no inbound RPC dispatch.

use anyhow::{Context, Result, ensure};
use bevy::prelude::{Component, With, Without, World};

use super::{PlayerKey, PlayerRegistry, reconcile_consumption_runtime};
use crate::{
    experimental::peer_lab::{MOVE_WORLD_BOUND_CM, PeerLab},
    persistence::SnapshotStore,
    simulation::{DomainId, PlayerEpoch, Position, capture},
};

/// Explicit server opt-in. The server must attach this again to the
/// intended domain ID after loading. Only the position is persistent.
#[derive(Component)]
pub struct MovableObject;

/// Trusted server input for one immediate move in the current session.
/// Both positions are whole centimetres. The caller chooses an allowed
/// placement and must check terrain and clearance independently.
#[derive(Clone, Copy)]
pub struct SharedObjectMove {
    pub player_id: u64,
    pub object: DomainId,
    pub expected: Position,
    pub destination: Position,
}

/// Move one opted-in object within reach of an active player. Use at an
/// exclusive simulation boundary before replication. Success changes the
/// live position only. Durability requires a later successful save.
pub fn move_shared_object(
    world: &mut World,
    key: PlayerKey,
    epoch: u64,
    request: &SharedObjectMove,
) -> Result<()> {
    reconcile_consumption_runtime(world)?;
    crate::network::reconcile_player_authority(world)?;
    let registry = world
        .get_resource::<PlayerRegistry>()
        .context("missing player registry")?;
    ensure!(
        !registry.writer_failed
            && registry.private_leave_proof.is_none()
            && !registry.leaves.contains_key(&key)
            && registry
                .attachments
                .get(&epoch)
                .is_some_and(|held| held.key == key && held.activated && held.pending.is_none())
            && registry
                .projection(epoch)
                .is_some_and(|player| player.player_id == request.player_id
                    && player.checkpoint.vitals.health > 0),
        "shared object move requires an active player"
    );
    let location = world
        .get_resource::<PeerLab>()
        .and_then(|lab| lab.interaction_location(key, epoch))
        .context("shared object move requires a live player location")?;
    ensure!(
        request.expected != request.destination,
        "unchanged shared object position"
    );
    for position in [request.expected, request.destination] {
        let point = position.0.map(f64::from);
        ensure!(
            point
                .iter()
                .all(|v| v.abs() <= MOVE_WORLD_BOUND_CM && v.fract() == 0.0),
            "invalid shared object position"
        );
        // Authored reach for both lifting and placing the object.
        const REACH_CM: f64 = 200.0;
        let distance_squared = point
            .into_iter()
            .zip(location)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f64>();
        ensure!(
            distance_squared <= REACH_CM * REACH_CM,
            "shared object out of reach"
        );
    }

    // Capture rejects incomplete entities and duplicate IDs. Check that the
    // generation with the new position still fits before changing live state.
    let mut generation = capture(world)?;
    type Movable = (With<MovableObject>, Without<PlayerEpoch>);
    let mut objects = world.query_filtered::<(&DomainId, &mut Position), Movable>();
    let (_, mut position) = objects
        .iter_mut(world)
        .find(|(id, _)| **id == request.object)
        .context("missing movable object")?;
    ensure!(
        *position == request.expected,
        "shared object position changed"
    );
    let record = generation
        .entities
        .iter_mut()
        .find(|record| record.id == request.object)
        .context("missing shared object in snapshot")?;
    record.position = request.destination;
    SnapshotStore::preflight(&generation)?;
    *position = request.destination;
    Ok(())
}
