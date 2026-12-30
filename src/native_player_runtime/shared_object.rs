//! Server-authored placement of a shared foundation object. An exclusive
//! operation like an inventory transfer, with no inbound RPC dispatch.

use anyhow::{Context, Result, ensure};
use bevy::prelude::{Component, Entity, With, Without, World};

use super::{PlayerKey, PlayerRegistry, reconcile_consumption_runtime};
use crate::{
    experimental::peer_lab::{MOVE_WORLD_BOUND_CM, PeerLab},
    simulation::{DomainId, PlayerEpoch, Position, capture},
};

/// Explicit server opt-in. The server must attach this again to the
/// intended domain ID after loading. Only the position is persistent.
#[derive(Component)]
pub struct MovableObject;

/// Trusted server input for one immediate move in the current session.
/// Both positions are whole centimetres. The caller chooses an allowed
/// placement. For declared boxes the server checks the object's path
/// and the player's reach to both centres against other declared boxes.
/// From checkpoint reservation or an earlier committed opening, the path
/// must clear each pawn's opening or last accepted position and the full
/// vertical drop from any pending correction target to its saved point.
/// The destination must also preserve connected players' checkpoint returns.
/// A box already overlapping a player must clear them by the destination.
/// Pending drops and initially clear positions require a clear sweep.
/// With a configured body, step off before moving a box underfoot. This
/// includes a gap of up to 3 cm between the feet and the supporting box.
/// The caller still checks terrain and obstacles outside these declarations.
#[derive(Clone, Copy)]
pub struct SharedObjectMove {
    pub player_id: u64,
    pub object: DomainId,
    pub expected: Position,
    pub destination: Position,
}

/// Move one opted-in object within reach of an active player. Use at an
/// exclusive simulation boundary before replication. The pawn must have
/// opened at a configured or saved position. Success changes the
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
            && matches!(
                registry.active_player(key, epoch, request.player_id),
                Ok(Some(player)) if player.checkpoint.vitals.health > 0
            ),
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
    let mut objects = world.query_filtered::<(Entity, &DomainId), Movable>();
    let (entity, _) = objects
        .iter(world)
        .find(|(_, id)| **id == request.object)
        .context("shared object is missing or not movable")?;
    let record = generation
        .entities
        .iter_mut()
        .find(|record| record.id == request.object)
        .context("missing shared object in snapshot")?;
    ensure!(
        record.position == request.expected,
        "shared object position changed"
    );
    record.position = request.destination;
    let lab = world
        .get_resource::<PeerLab>()
        .context("missing peer lab")?;
    crate::simulation::validate_shared_positions(
        world,
        &generation,
        Some(crate::network::shared_objects::ObjectMotion {
            id: request.object,
            start: request.expected,
            player_cm: location,
            occupants: &mut lab.occupied_spans(),
        }),
    )?;
    crate::network::shared_objects::check_player_returns(world, lab, request)?;
    super::preflight_live(
        &mut generation,
        &world.resource::<PlayerRegistry>().attachments,
    )?;
    *world
        .get_mut::<Position>(entity)
        .context("missing shared object position")? = request.destination;
    Ok(())
}
