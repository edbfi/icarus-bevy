//! Public foundation objects on an authored player store. The snapshot owns
//! positions. The pinned declaration owns the wire identities and permissions.
mod bounds;
mod door;
pub(crate) use bounds::{
    ClearanceFaces, ObjectMotion, VerticalSpan, check_bounds, check_live_bounds,
};
pub(crate) use door::checked_toggle;

use anyhow::{Context, Result, ensure};
use bevy::{
    ecs::entity_disabling::DefaultQueryFilters,
    prelude::{App, Entity, Resource, World},
};
use sha2::{Digest, Sha256};

use super::{BoundNetwork, NetworkConfig};
use crate::{
    config::{SharedObjectBounds, SharedObjectConfig},
    experimental::{
        packet_lab::PACKET_HANDLER_BITS,
        peer_lab::MOVE_WORLD_BOUND_CM,
        sequencing::max_single_bunch_size_bits,
        session_open::{PathSegment, map_level_chain},
    },
    native_player_runtime::{MovableObject, SharedObjectMove},
    native_replication::{self, path_part},
    replication::{NetActor, NetParameters, NetSchedule, ReplicationPlugin},
    session_replication::{NetArchetype, SessionReplication, SessionReplicationPlugin},
    simulation::{DomainId, EntityRecord, PlayerEpoch, Position, SharedObjectLayout, capture},
};

// A door without a box is display-only. A bounded door needs a
// reachable, acknowledged pawn, including when a saved player returns.
fn validate_usable_doors(
    network: &NetworkConfig,
    lab: Option<&crate::experimental::peer_lab::PeerLab>,
) -> Result<()> {
    if network.shared_object_bounds.is_empty()
        || !network
            .shared_objects
            .iter()
            .any(|object| object.door.is_some())
    {
        return Ok(());
    }
    ensure!(
        network.authoritative_movement
            && lab.is_none_or(|lab| lab.has_authoritative_movement())
            && network.player_body.is_some()
            && !network.spawn.points.is_empty(),
        "a bounded door requires authoritative_movement, player_body and configured spawn points"
    );
    // A crossing can be in flight when the door closes. The next rejected
    // walk needs a way to return the client to the accepted side.
    ensure!(
        network.refused_walk_correction,
        "a bounded door requires network.refused_walk_correction"
    );
    // Disabling new saves does not discard pre-existing return positions.
    ensure!(
        !network.checkpoint_pawn_before_identity || network.checkpoint_location_correction,
        "a bounded door with early pawns requires network.checkpoint_location_correction"
    );
    ensure!(
        network.server_frozen_movement_release
            && network.connected_player_records
            && lab.is_none_or(|lab| lab.frozen_movement_release_delay().is_some()),
        "a bounded door requires server_frozen_movement_release and connected_player_records"
    );
    Ok(())
}

pub(crate) fn validate(network: &NetworkConfig) -> Result<()> {
    let objects = &network.shared_objects;
    let bounds = &network.shared_object_bounds;
    if let Some(body) = network.player_body {
        ensure!(
            !bounds.is_empty(),
            "network.player_body requires network.shared_object_bounds"
        );
        for (field, size) in [
            ("half_width_cm", body.half_width_cm),
            ("below_actor_cm", body.below_actor_cm),
            ("above_actor_cm", body.above_actor_cm),
        ] {
            ensure!(
                size > 0 && f64::from(size) <= MOVE_WORLD_BOUND_CM,
                "network.player_body.{field} must be positive and within the world bound"
            );
        }
        if let Some(step) = body.step_height_cm {
            ensure!(
                step > 0 && step <= body.below_actor_cm,
                "network.player_body.step_height_cm must be positive and at most below_actor_cm"
            );
            ensure!(
                body.half_width_cm <= body.below_actor_cm,
                "network.player_body.half_width_cm must be at most below_actor_cm when step_height_cm is set"
            );
            ensure!(
                body.half_width_cm <= body.above_actor_cm,
                "network.player_body.above_actor_cm must be at least half_width_cm when step_height_cm is set"
            );
        }
    }
    ensure!(
        bounds.is_empty() || bounds.iter().map(|b| b.id).eq(objects.iter().map(|o| o.id)),
        "network.shared_object_bounds must match every network.shared_objects ID in order"
    );
    if objects.is_empty() {
        return Ok(());
    }
    ensure!(
        network.player_persistence.is_some(),
        "network.shared_objects requires player persistence"
    );
    ensure!(
        objects.len() <= 32,
        "network.shared_objects exceeds 32 objects"
    );
    validate_usable_doors(network, None)?;
    let mut previous = 0;
    let mut identities = std::collections::BTreeMap::new();
    for (index, object) in objects.iter().enumerate() {
        ensure!(
            object.id > previous,
            "network.shared_objects[{index}].id must be positive and strictly increasing"
        );
        previous = object.id;
        ensure!(
            object
                .position_cm
                .iter()
                .all(|&v| f64::from(v).abs() <= MOVE_WORLD_BOUND_CM),
            "network.shared_objects[{index}].position_cm outside world"
        );
        if let Some(door) = &object.door {
            ensure!(
                matches!(door.yaw_degrees, 0 | 90 | 180 | 270),
                "network.shared_objects[{index}] door yaw_degrees must be 0, 90, 180 or 270"
            );
            if let Some(shape) = bounds.get(index) {
                let [x, y, _] = shape.half_extents_cm;
                ensure!(
                    if matches!(door.yaw_degrees, 0 | 180) {
                        x < y
                    } else {
                        y < x
                    },
                    "network.shared_objects[{index}] door yaw must face along the thinner horizontal box axis"
                );
            }
            ensure!(
                !object.movable
                    && object.archetype.is_empty()
                    && object.package.is_empty()
                    && object.checksum == 0,
                "network.shared_objects[{index}] door must be fixed and use release identities"
            );
            ensure!(
                [&door.item, &door.interactable, &door.interaction]
                    .iter()
                    .all(|row| !row.is_empty()
                        && row.len() <= native_replication::MAX_STRING_BYTES
                        && !row.contains(char::is_control)),
                "network.shared_objects[{index}] invalid door row name"
            );
            continue;
        }
        ensure!(
            object.archetype.len() <= native_replication::MAX_STRING_BYTES
                && path_part(&object.archetype),
            "network.shared_objects[{index}].archetype invalid"
        );
        ensure!(
            object.package.len() <= native_replication::MAX_STRING_BYTES
                && object.package.starts_with('/')
                && object.package.split('/').skip(1).all(path_part),
            "network.shared_objects[{index}].package invalid"
        );
        ensure!(
            object.checksum != 0
                && identities
                    .insert((&object.package, &object.archetype), object.checksum)
                    .is_none_or(|value| value == object.checksum),
            "network.shared_objects[{index}].checksum invalid or inconsistent"
        );
    }
    if !bounds.is_empty() {
        network.spawn.validate()?;
        let positions: Vec<_> = objects
            .iter()
            .map(|object| record(object).position)
            .collect();
        check_bounds(
            bounds,
            &positions,
            &network.spawn.points,
            network.player_body,
            None,
        )?;
        // A fresh player can retain this spawn as a checkpoint. Preserve
        // the full return drop even when a different opening is used later.
        if network.checkpoint_pawn_before_identity {
            for (i, object) in objects.iter().enumerate() {
                if object.door.is_none() {
                    continue;
                }
                let faces = ClearanceFaces::new(
                    positions[i],
                    bounds[i].half_extents_cm,
                    network.player_body,
                );
                for (j, point) in network.spawn.points.iter().enumerate() {
                    let stored = point.location();
                    let Some(target) = crate::spawn_placement::saved_location_target(stored) else {
                        // As at admission, no representable target means no drop.
                        continue;
                    };
                    ensure!(
                        faces.clears(VerticalSpan::correction(stored, target[2])),
                        "network.shared_object_bounds[{i}] blocks the correction drop for network.spawn.points[{j}]"
                    );
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn world_digest(network: &NetworkConfig) -> Result<[u8; 32]> {
    // Row names select wire identities and may be corrected between
    // releases. Preserve the door kind, position and facing. Non-door
    // declarations keep their original byte representation.
    let mut objects = std::borrow::Cow::Borrowed(network.shared_objects.as_slice());
    if objects.iter().any(|object| object.door.is_some()) {
        for door in objects.to_mut().iter_mut().filter_map(|o| o.door.as_mut()) {
            door.item.clear();
            door.interactable.clear();
            door.interaction.clear();
        }
    }
    // Preserve the exact input bytes of every pre-existing player store.
    let bytes = if let Some(body) = network.player_body {
        serde_json::to_vec(&(
            if body.step_height_cm.is_some() {
                "authored_player_body_v2"
            } else {
                "authored_player_body_v1"
            },
            &network.authored_world,
            &objects,
            &network.shared_object_bounds,
            body,
        ))?
    } else if !network.shared_object_bounds.is_empty() {
        serde_json::to_vec(&(
            &network.authored_world,
            &objects,
            &network.shared_object_bounds,
        ))?
    } else if network.shared_objects.is_empty() {
        serde_json::to_vec(&network.authored_world)?
    } else {
        serde_json::to_vec(&(&network.authored_world, &objects))?
    };
    Ok(Sha256::digest(bytes).into())
}

pub(crate) fn validate_context(
    context: Option<&crate::native_players::PlayerContext>,
    network: &NetworkConfig,
) -> Result<()> {
    // Hosts without shared objects may bind their own world inputs.
    if network.shared_objects.is_empty()
        && network.shared_object_bounds.is_empty()
        && network.player_body.is_none()
        && !context.is_some_and(|players| players.requires_shared_objects)
    {
        return Ok(());
    }
    validate(network)?;
    let players = context.context("shared objects require a player store")?;
    ensure!(
        players.authored_world_digest() == world_digest(network)?,
        "shared object declaration differs from the player store (check network.player_body too)"
    );
    ensure!(
        network.shared_object_bounds.is_empty()
            || players.spawn_digest() == super::spawn_digest(network)?,
        "network.spawn differs from the player store"
    );
    Ok(())
}

pub(crate) fn record(object: &SharedObjectConfig) -> EntityRecord {
    EntityRecord {
        door: object
            .door
            .as_ref()
            .map(|_| crate::simulation::DoorState::Closed),
        id: DomainId(object.id),
        position: Position(object.position_cm.map(|v| v as f32)),
    }
}

fn door_row(rows: &[String], name: &str, sentinel: usize, table: &str, id: u64) -> Result<usize> {
    ensure!(rows.len() <= sentinel, "{table} exceeds the door row width");
    rows.iter()
        .position(|row| row == name)
        .with_context(|| format!("door {id} has no matching row in {table}"))
}

pub(super) fn prepare_doors(
    network: &NetworkConfig,
    profile: Option<&crate::experimental::release::ReleaseProfile>,
    mut tables: Option<&mut crate::data_pak::DataTables>,
    session: &mut SessionReplication,
) -> Result<()> {
    use crate::experimental::door::{DoorPlan, DoorRows};
    let [interactable, interaction] = super::installed_catalog::DOOR_TABLES;
    for object in &network.shared_objects {
        let Some(names) = &object.door else { continue };
        let profile = profile.context("shared door requires release section [door]")?;
        ensure!(
            profile.door.is_some(),
            "shared door requires release section [door]"
        );
        let tables = tables.as_deref_mut().context("missing door row catalog")?;
        ensure!(
            tables.has_table(interactable) && tables.has_table(interaction),
            "door row tables missing, run the installer again with install-official-data"
        );
        let mut row = |table: &str, name: &str, sentinel: usize| -> Result<usize> {
            door_row(
                tables.validated_rows(table)?,
                name,
                sentinel,
                table,
                object.id,
            )
        };
        let rows = DoorRows {
            item: u16::try_from(row(
                super::ITEMS_STATIC_TABLE,
                &names.item,
                usize::from(u16::MAX),
            )?)?,
            interactable: u8::try_from(row(
                interactable,
                &names.interactable,
                usize::from(u8::MAX),
            )?)?,
            interaction: u8::try_from(row(interaction, &names.interaction, usize::from(u8::MAX))?)?,
        };
        let seed = record(object);
        let plan = DoorPlan::new(
            profile,
            object.id,
            seed.position.0,
            &session.level,
            rows,
            names.yaw_degrees,
        )?;
        session.doors.insert(seed.id, plan);
    }
    Ok(())
}

fn archetype(object: &SharedObjectConfig, session: &SessionReplication) -> NetArchetype {
    if let Some(plan) = session.doors.get(&DomainId(object.id)) {
        return NetArchetype {
            archetype: plan.open.archetype.clone(),
            replicate_movement: false,
        };
    }
    NetArchetype {
        archetype: vec![
            PathSegment::new(&object.archetype, object.checksum, false),
            PathSegment::new(&object.package, 0, false),
        ],
        replicate_movement: true,
    }
}

/// The transport splits actor data but sends the export in one piece.
/// Check offline too, before a fresh store pins an unusable declaration.
fn validate_exports(
    objects: &[SharedObjectConfig],
    session: &SessionReplication,
    packet_bytes: u32,
) -> Result<()> {
    let budget = max_single_bunch_size_bits(packet_bytes, PACKET_HANDLER_BITS)?;
    for (index, object) in objects.iter().enumerate() {
        let seed = record(object);
        if let Some(door) = session.doors.get(&seed.id) {
            ensure!(
                door.export_bits(session.first_channel)? <= budget,
                "network.shared_objects[{index}] door export exceeds packet budget"
            );
            continue;
        }
        let path = archetype(object, session);
        let bits = native_replication::validate_open(
            seed.id,
            seed.position.0,
            None,
            &path,
            None,
            session,
        )?;
        // A live packed u32 GUID can need five bytes instead of one.
        let growth = (path.archetype.len() + session.level.len()) * 4 * 8;
        ensure!(
            bits + growth <= budget,
            "network.shared_objects[{index}] shared object export exceeds packet budget"
        );
    }
    Ok(())
}

pub(super) fn validate_session(bound: &mut BoundNetwork, network: &NetworkConfig) -> Result<()> {
    let session = bound
        .authored_session
        .as_mut()
        .context("missing shared object session")?;
    let lab = &bound.lab;
    validate_usable_doors(network, Some(lab))?;
    let release = bound
        .release
        .as_ref()
        .context("missing shared object release")?;
    let admission = lab
        .config()
        .admission
        .as_ref()
        .context("missing shared object admission")?;
    ensure!(
        bound.declaration.is_none()
            && lab.config().local_network_version == Some(release.network_checksum)
            && session.level == map_level_chain(super::session_map_url(network, admission))?,
        "shared object session binding changed"
    );
    session.first_channel = lab
        .reserved_session_channels()
        .into_iter()
        .max()
        .and_then(|last| last.checked_add(1))
        .context("missing shared object channel range")?;
    ensure!(
        session
            .first_channel
            .checked_add(bound.shared_objects.len() as u32)
            .is_some_and(|end| end <= lab.config().packet.packet.limits.max_channels),
        "insufficient shared object channels"
    );
    validate_exports(
        &bound.shared_objects,
        session,
        lab.config().packet.packet.limits.max_packet_bytes,
    )?;
    let paths: Vec<_> = bound
        .shared_objects
        .iter()
        .map(|object| archetype(object, session))
        .collect();
    lab.validate_static_paths(
        paths.iter().map(|path| path.archetype.as_slice()).chain(
            session
                .doors
                .values()
                .flat_map(|door| door.open.subobjects.iter().map(|sub| sub.class.as_slice())),
        ),
        bound.saved_managers.iter().map(|(_, plan)| plan),
    )?;
    if !bound.shared_object_bounds.is_empty() {
        bound.lab.pin_spawn_points(&network.spawn)?;
    }
    Ok(())
}

pub(crate) fn validate_position(
    i: usize,
    object: &SharedObjectConfig,
    position: Position,
) -> Result<()> {
    ensure!(
        position
            .0
            .iter()
            .all(|&value| f64::from(value).abs() <= MOVE_WORLD_BOUND_CM && value.fract() == 0.)
            && (object.movable || position == record(object).position),
        "network.shared_objects[{i}] invalid saved position"
    );
    Ok(())
}

/// Check every declared object before publishing any transient components.
/// Other foundation records remain private.
pub(crate) fn resolve(
    world: &mut World,
    network: &NetworkConfig,
) -> Result<Vec<(Entity, Position)>> {
    let objects = &network.shared_objects;
    let bounds = &network.shared_object_bounds;
    let mut matches = vec![None; objects.len()];
    for entity in world.iter_entities() {
        let Some(id) = entity.get::<DomainId>() else {
            continue;
        };
        let Ok(i) = objects.binary_search_by_key(&id.0, |item| item.id) else {
            continue;
        };
        let position = *entity
            .get::<Position>()
            .context("missing shared object position")?;
        ensure!(
            !entity.contains::<PlayerEpoch>() && matches[i].is_none(),
            "network.shared_objects[{i}] duplicate or player-owned"
        );
        ensure!(
            entity.contains::<crate::simulation::DoorState>() == objects[i].door.is_some(),
            "network.shared_objects[{i}] door state differs from declaration"
        );
        validate_position(i, &objects[i], position)?;
        matches[i] = Some((entity.id(), position));
    }
    let mut active = world.query::<&DomainId>();
    let resolved = matches
        .into_iter()
        .enumerate()
        .map(|(i, entry)| {
            entry
                .filter(|(entity, _)| active.get(world, *entity).is_ok())
                .with_context(|| format!("network.shared_objects[{i}] missing or disabled"))
        })
        .collect::<Result<Vec<_>>>()?;
    if !bounds.is_empty() {
        let positions: Vec<_> = resolved.iter().map(|&(_, position)| position).collect();
        check_bounds(
            bounds,
            &positions,
            &network.spawn.points,
            network.player_body,
            None,
        )?;
    }
    Ok(resolved)
}

pub(super) struct Bindings {
    session: SessionReplication,
    objects: Vec<(Entity, DomainId, NetArchetype, bool)>,
}

pub(super) fn prepare(
    app: &mut App,
    bound: &BoundNetwork,
    network: &NetworkConfig,
) -> Result<Bindings> {
    ensure!(
        !app.is_plugin_added::<ReplicationPlugin>()
            && !app.is_plugin_added::<SessionReplicationPlugin>(),
        "shared object replication plugins conflict"
    );
    let world = app.world_mut();
    native_replication::ensure_uninstalled(world)?;
    let snapshot = capture(world)?;
    let players = snapshot
        .native_players
        .as_ref()
        .context("shared objects require a player store")?;
    ensure!(
        bound.player_context.as_ref() == Some(players.context())
            && players.context().authored_world_digest() == world_digest(network)?,
        "shared object world binding changed"
    );
    let session = bound
        .authored_session
        .as_ref()
        .context("missing shared object session")?;
    let resolved = resolve(world, network)?;
    let mut objects = Vec::new();
    for (config, (entity, position)) in bound.shared_objects.iter().zip(resolved) {
        let id = DomainId(config.id);
        let path = archetype(config, session);
        ensure!(
            !world.entity(entity).contains::<MovableObject>()
                && !world.entity(entity).contains::<NetSchedule>(),
            "shared object components conflict"
        );
        native_replication::validate_open(id, position.0, None, &path, None, session)?;
        objects.push((entity, id, path, config.movable));
    }
    Ok(Bindings {
        session: session.clone(),
        objects,
    })
}

#[derive(Resource)]
struct ActiveObjects(Vec<Entity>);

/// Run after the path and configured openings have cleared check_bounds.
pub(crate) fn check_player_returns(
    world: &World,
    lab: &crate::experimental::peer_lab::PeerLab,
    request: &SharedObjectMove,
) -> Result<()> {
    let layout = crate::simulation::shared_object_declaration(world)
        .context("missing shared object declaration")?;
    let Some(i) = layout
        .bounds
        .iter()
        .position(|shape| shape.id == request.object.0)
    else {
        return Ok(());
    };
    // A missing binding is not evidence that a return was already blocked.
    ensure!(
        all_live_boxes(world, layout, |_, _| true),
        "shared object move requires a live layout"
    );
    ensure!(
        lab.preserves_player_returns(world, request),
        "network.shared_object_bounds[{i}] blocks a player return"
    );
    Ok(())
}

/// Which boxes protect a player position or return path.
#[derive(Clone, Copy)]
pub(crate) enum MoveView<'a> {
    /// A player walking through an open doorway must still have a safe
    /// return if the door has closed by the next login.
    Saving,
    Closing {
        faces: &'a ClearanceFaces,
        alone: bool,
    },
    Motion {
        request: &'a SharedObjectMove,
        at_destination: bool,
        /// Ignore every other box.
        alone: bool,
    },
}

/// Called only for a session requiring bounds. A movable object may have
/// changed position since the player last left the world.
pub(crate) fn clears_player_spans(
    world: &World,
    spans: &[VerticalSpan],
    view: Option<MoveView<'_>>,
) -> bool {
    let Some(layout) = crate::simulation::shared_object_declaration(world) else {
        return false;
    };
    clears_declared_objects(world, layout, spans, view)
}

/// What a player with a capsule may try when a box blocks the
/// straight path between two reports.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Detour {
    None,
    /// Round a side corner or cross at the starting height, then drop.
    Drop,
    /// Also rise by at most the step height, cross and descend.
    Step,
}

/// Every representation of a walk must clear the same live boxes.
pub(crate) fn clears_player_paths(
    world: &World,
    paths: &[([f64; 3], [f64; 3])],
    detour: Detour,
) -> bool {
    let Some(layout) = crate::simulation::shared_object_declaration(world) else {
        return false;
    };
    clears_declared_paths(world, layout, paths, detour)
}

fn clears_declared_objects(
    world: &World,
    layout: SharedObjectLayout<'_>,
    spans: &[VerticalSpan],
    view: Option<MoveView<'_>>,
) -> bool {
    if spans.is_empty() || !spans.iter().all(|span| span.in_world()) {
        return false;
    }
    if let Some(MoveView::Closing { faces, alone }) = view {
        if !spans.iter().all(|&span| faces.clears(span)) {
            return false;
        }
        if alone {
            return true;
        }
    }
    all_declared_boxes(
        world,
        layout,
        matches!(view, Some(MoveView::Saving)),
        |shape, mut faces| {
            if let Some(MoveView::Motion {
                request,
                at_destination,
                alone,
            }) = view
            {
                if request.object.0 == shape.id {
                    // Only a proven old obstruction may remain blocked.
                    if !at_destination {
                        return spans.iter().all(|&span| faces.possibly_clear(span));
                    }
                    faces = bounds::ClearanceFaces::new(
                        request.destination,
                        shape.half_extents_cm,
                        layout.body,
                    );
                } else if alone {
                    return true;
                }
            }
            spans.iter().all(|&span| faces.clears(span))
        },
    )
}

fn clears_declared_paths(
    world: &World,
    layout: SharedObjectLayout<'_>,
    paths: &[([f64; 3], [f64; 3])],
    detour: Detour,
) -> bool {
    if paths.is_empty()
        || paths.iter().any(|&(start, end)| {
            !VerticalSpan::point(start).in_world() || !VerticalSpan::point(end).in_world()
        })
    {
        return false;
    }
    let step = layout
        .body
        .and_then(|b| b.step_height_cm)
        .filter(|_| detour != Detour::None);
    // Horizontal corner clearance holds at every height of a step or drop.
    let corner = |faces: bounds::ClearanceFaces| {
        step.is_some() && paths.iter().all(|&(a, b)| faces.rounds_corner(a, b))
    };
    let mut obstruction: Option<f64> = None;
    if !all_live_boxes(world, layout, |_, faces| {
        if paths.iter().all(|&(a, b)| faces.clears_path(a, b)) || corner(faces) {
            return true;
        }
        let top = faces.standing_z();
        obstruction = Some(obstruction.map_or(top, |z| z.max(top)));
        step.is_some()
    }) {
        return false;
    }
    let Some(mut height) = obstruction else {
        return true;
    };
    let Some(limit) = step else {
        return false;
    };
    let crosses = |level: Option<f64>| {
        all_live_boxes(world, layout, |_, faces| {
            paths
                .iter()
                .all(|&(a, b)| faces.clears_step(a, b, level.unwrap_or(a[2])))
                || corner(faces)
        })
    };
    // With no descent, the drop route repeats the blocked straight path.
    let descends = paths.iter().any(|(a, b)| b[2] < a[2]);
    if descends && paths.iter().all(|(a, b)| b[2] <= a[2]) && crosses(None) {
        return true;
    }
    // One level for all boxes and all representations. This pass checks
    // both vertical legs and headroom even over a skipped step.
    let mut low = MOVE_WORLD_BOUND_CM;
    for (a, b) in paths {
        low = low.min(a[2]).min(b[2]);
        height = height.max(a[2]).max(b[2]);
    }
    detour == Detour::Step && bounds::within_step(low, height, limit) && crosses(Some(height))
}

fn all_live_boxes(
    world: &World,
    layout: SharedObjectLayout<'_>,
    clear: impl FnMut(&SharedObjectBounds, bounds::ClearanceFaces) -> bool,
) -> bool {
    all_declared_boxes(world, layout, false, clear)
}

fn all_declared_boxes(
    world: &World,
    layout: SharedObjectLayout<'_>,
    include_open: bool,
    mut clear: impl FnMut(&SharedObjectBounds, bounds::ClearanceFaces) -> bool,
) -> bool {
    let SharedObjectLayout {
        objects,
        bounds: shapes,
        body,
    } = layout;
    let (Some(active), Some(filters)) = (
        world.get_resource::<ActiveObjects>(),
        world.get_resource::<DefaultQueryFilters>(),
    ) else {
        return false;
    };
    if shapes.is_empty() || shapes.len() != objects.len() || shapes.len() != active.0.len() {
        return false;
    }
    active.0.iter().enumerate().all(|(i, &entity)| {
        let Ok(live) = world.get_entity(entity) else {
            return false;
        };
        let Some(&position) = live.get::<Position>() else {
            return false;
        };
        let object = &objects[i];
        let shape = &shapes[i];
        let id = DomainId(object.id);
        let state = live.get::<crate::simulation::DoorState>();
        let open = state.is_some_and(|s| *s != crate::simulation::DoorState::Closed);
        shape.id == object.id
            && state.is_some() == object.door.is_some()
            && live.get::<DomainId>() == Some(&id)
            && live.get::<NetActor>().is_some_and(|actor| actor.id == id)
            && live.contains::<MovableObject>() == object.movable
            && !live.contains::<PlayerEpoch>()
            && !filters.disabling_ids().any(|id| live.contains_id(id))
            && validate_position(i, object, position).is_ok()
            && bounds::validate_box(i, shape, position, body)
                .is_ok_and(|faces| (open && !include_open) || clear(shape, faces))
    })
}

impl Bindings {
    pub(super) fn install(self, app: &mut App) {
        if !self.session.doors.is_empty() {
            crate::native_player_runtime::install_door_use(app);
        }
        let mut active = Vec::new();
        for (entity, id, path, movable) in self.objects {
            // These bounded, public objects are shared by all viewers. The
            // session bridge's viewer does not yet follow a moving pawn.
            let params = NetParameters {
                net_cull_distance_squared: (4. * MOVE_WORLD_BOUND_CM as f32).powi(2),
                ..Default::default()
            };
            let mut object = app.world_mut().entity_mut(entity);
            object.insert((NetActor { id, params }, path));
            if movable {
                object.insert(MovableObject);
            }
            active.push(entity);
        }
        app.add_plugins((ReplicationPlugin::default(), SessionReplicationPlugin))
            .insert_resource(self.session)
            .insert_resource(ActiveObjects(active));
    }
}

pub(super) fn teardown(world: &mut World) {
    if let Some(active) = world.remove_resource::<ActiveObjects>() {
        world.remove_resource::<SessionReplication>();
        for entity in active.0 {
            if let Ok(mut object) = world.get_entity_mut(entity) {
                object.remove::<(NetActor, NetSchedule, NetArchetype, MovableObject)>();
            }
        }
    }
}

/// Install the normal live object bindings without a listener or host.
#[cfg(test)]
pub(crate) fn install_for_test(app: &mut App, network: &NetworkConfig) {
    let map = &network.player_persistence.as_ref().unwrap().map_url;
    let level = map_level_chain(map).unwrap();
    let resolved = resolve(app.world_mut(), network).unwrap();
    let session = SessionReplication::new(level, 17, 8, [0.; 3]).unwrap();
    let objects = network
        .shared_objects
        .iter()
        .zip(resolved)
        .map(|(object, (entity, _))| {
            let id = DomainId(object.id);
            (entity, id, archetype(object, &session), object.movable)
        })
        .collect();
    Bindings { session, objects }.install(app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::entity_disabling::Disabled;

    fn network() -> NetworkConfig {
        toml::from_str(
            r#"
            [player_persistence]
            prospect_id = "workshop"
            map_url = "/Authored/Workshop"
            prospect_row = "Workshop"
            difficulty = 1
            [[shared_objects]]
            id = 21
            position_cm = [0, 40, 100]
            archetype = "Default__Bench"
            package = "/Authored/Bench"
            checksum = 17
        "#,
        )
        .unwrap()
    }

    #[test]
    fn door_table_allows_the_last_index_before_none() {
        for sentinel in [usize::from(u8::MAX), usize::from(u16::MAX)] {
            let mut rows = vec![String::new(); sentinel];
            rows[sentinel - 1] = "Last".into();
            assert_eq!(
                door_row(&rows, "Last", sentinel, "table", 42).unwrap(),
                sentinel - 1
            );
            rows.push("TooMany".into());
            assert!(door_row(&rows, "Last", sentinel, "table", 42).is_err());
        }
    }

    #[test]
    fn door_facing_and_bounded_use_requirements() {
        let mut network = network();
        network.shared_objects[0] = toml::from_str(
            r#"
            id = 21
            position_cm = [0, 40, 100]
            door = {item="AuthoredRation", interactable="Latch", interaction="Swing"}
        "#,
        )
        .unwrap();
        assert_eq!(
            network.shared_objects[0].door.as_ref().unwrap().yaw_degrees,
            0
        );
        for yaw in [45, 360, 0, 90, 180, 270] {
            network.shared_objects[0].door.as_mut().unwrap().yaw_degrees = yaw;
            assert_eq!(validate(&network).is_ok(), yaw < 360 && yaw % 90 == 0);
        }
        network.shared_object_bounds.push(SharedObjectBounds {
            id: 21,
            half_extents_cm: [70, 4, 90],
        });
        assert!(validate(&network).is_err());
        network.authoritative_movement = true;
        network.refused_walk_correction = true;
        assert!(validate(&network).is_err());
        network.player_body = Some(crate::config::PlayerBody {
            half_width_cm: 15,
            below_actor_cm: 60,
            above_actor_cm: 60,
            step_height_cm: None,
        });
        assert!(validate(&network).is_err());
        network
            .spawn
            .points
            .push(crate::spawn_placement::SpawnPoint {
                x: 0.,
                y: -50.,
                z: 100.,
                yaw: None,
            });
        validate(&network).unwrap();
        network.shared_objects[0].door.as_mut().unwrap().yaw_degrees = 0;
        assert!(validate(&network).is_err());
    }

    #[test]
    fn object_declaration_round_trips_without_changing_existing_inputs() {
        let mut network = network();
        validate(&network).unwrap();
        let previous: [u8; 32] = Sha256::digest(
            serde_json::to_vec(&(&network.authored_world, &network.shared_objects)).unwrap(),
        )
        .into();
        assert_eq!(world_digest(&network).unwrap(), previous);
        assert!(
            !toml::to_string(&network)
                .unwrap()
                .contains("shared_object_bounds")
        );
        assert!(!network.shared_objects[0].movable);
        network.shared_objects[0].movable = true;
        let written = toml::to_string(&network).unwrap();
        assert_eq!(
            toml::from_str::<NetworkConfig>(&written)
                .unwrap()
                .shared_objects,
            network.shared_objects
        );
        network.shared_objects.clear();
        let old: [u8; 32] =
            Sha256::digest(serde_json::to_vec(&network.authored_world).unwrap()).into();
        assert_eq!(world_digest(&network).unwrap(), old);
        assert!(
            !toml::to_string(&network)
                .unwrap()
                .contains("shared_objects")
        );
    }

    #[test]
    fn body_requires_positive_dimensions_and_room_for_the_expanded_faces() {
        let mut network = network();
        let body = crate::config::PlayerBody {
            half_width_cm: 34,
            below_actor_cm: 90,
            above_actor_cm: 90,
            step_height_cm: None,
        };
        network.player_body = Some(body);
        assert!(
            validate(&network)
                .unwrap_err()
                .to_string()
                .contains("requires network.shared_object_bounds")
        );
        network.shared_object_bounds.push(SharedObjectBounds {
            id: 21,
            half_extents_cm: [5, 6, 7],
        });
        validate(&network).unwrap();
        let written = toml::to_string(&network).unwrap();
        for (width, above, height, reason) in [
            (34, 90, 0, "step_height_cm"),
            (34, 90, 91, "step_height_cm"),
            (91, 91, 65, "half_width_cm"),
            (34, 33, 65, "above_actor_cm"),
        ] {
            network.player_body = Some(crate::config::PlayerBody {
                half_width_cm: width,
                above_actor_cm: above,
                step_height_cm: Some(height),
                ..body
            });
            let err = validate(&network).unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("network.player_body.{reason}"))
            );
        }
        network.player_body = Some(body);
        assert_eq!(
            toml::from_str::<NetworkConfig>(&written)
                .unwrap()
                .player_body,
            Some(body)
        );
        for invalid in [
            "",
            "half_width_cm = -1",
            "half_width_cm = 1.5",
            "half_width_cm = 34\nother = 3",
        ] {
            assert!(
                toml::from_str::<NetworkConfig>(&written.replace("half_width_cm = 34", invalid))
                    .is_err()
            );
        }
        for bad in [0, u32::MAX] {
            for invalid in [
                crate::config::PlayerBody {
                    half_width_cm: bad,
                    ..body
                },
                crate::config::PlayerBody {
                    below_actor_cm: bad,
                    ..body
                },
                crate::config::PlayerBody {
                    above_actor_cm: bad,
                    ..body
                },
            ] {
                network.player_body = Some(invalid);
                assert!(
                    validate(&network)
                        .unwrap_err()
                        .to_string()
                        .contains("network.player_body.")
                );
            }
        }
        network.player_body = Some(body);
        let limit = MOVE_WORLD_BOUND_CM as i32;
        for (axis, at) in [
            (0, limit - 39),
            (1, -limit + 40),
            (2, limit - 97),
            (2, -limit + 97),
        ] {
            let mut center = [0; 3];
            center[axis] = at;
            network.shared_objects[0].position_cm = center;
            validate(&network).unwrap();
            network.shared_objects[0].position_cm[axis] += at.signum();
            assert!(
                validate(&network)
                    .unwrap_err()
                    .to_string()
                    .contains("network.player_body")
            );
        }
    }

    #[test]
    fn shared_bounds_require_all_ids_and_clearance_in_the_world() {
        let mut network = network();
        let shape = SharedObjectBounds {
            id: 21,
            half_extents_cm: [5, 6, 7],
        };
        network.shared_object_bounds.push(shape);
        validate(&network).unwrap();
        // Pinned before player bodies were added, including the original
        // serialization of the ordered object and bounds declarations.
        assert_eq!(
            world_digest(&network).unwrap(),
            [
                53, 165, 187, 250, 180, 200, 102, 199, 81, 106, 77, 253, 17, 34, 170, 209, 54, 15,
                208, 216, 51, 243, 176, 244, 184, 126, 84, 96, 91, 54, 33, 58,
            ]
        );
        assert!(!toml::to_string(&network).unwrap().contains("player_body"));
        // Stores with a body depend on these bytes too.
        network.player_body = Some(crate::config::PlayerBody {
            half_width_cm: 34,
            below_actor_cm: 90,
            above_actor_cm: 91,
            step_height_cm: None,
        });
        assert_eq!(
            world_digest(&network).unwrap(),
            [
                65, 85, 25, 40, 2, 229, 154, 1, 99, 128, 200, 74, 223, 44, 18, 220, 81, 152, 120,
                143, 57, 141, 20, 197, 249, 231, 5, 16, 254, 62, 141, 185
            ]
        );
        network.player_body.as_mut().unwrap().step_height_cm = Some(65);
        assert_eq!(
            world_digest(&network).unwrap(),
            [
                151, 81, 132, 56, 243, 120, 178, 19, 140, 137, 55, 99, 61, 194, 129, 191, 42, 86,
                149, 107, 209, 2, 212, 188, 115, 34, 56, 122, 28, 177, 118, 148
            ]
        );
        network.player_body = None;
        for size in [0, u32::MAX] {
            network.shared_object_bounds[0].half_extents_cm[1] = size;
            assert!(validate(&network).is_err());
        }
        network.shared_object_bounds[0] = shape;
        network.shared_objects.push(SharedObjectConfig {
            id: 22,
            position_cm: [10, 40, 100],
            ..network.shared_objects[0].clone()
        });
        assert!(validate(&network).is_err());
        network
            .shared_object_bounds
            .push(SharedObjectBounds { id: 22, ..shape });
        assert!(validate(&network).is_err()); // touching
        network.shared_objects[1].position_cm[0] += 1;
        validate(&network).unwrap();
        network.shared_object_bounds.reverse();
        assert!(validate(&network).is_err());
        network.shared_objects.clear();
        assert!(validate(&network).is_err());
    }

    #[test]
    fn reject_ambiguous_or_out_of_bounds_object_declarations() {
        let mut network = network();
        let bench = network.shared_objects[0].clone();
        for invalid in [
            SharedObjectConfig {
                id: 0,
                ..bench.clone()
            },
            SharedObjectConfig {
                checksum: 0,
                ..bench.clone()
            },
            SharedObjectConfig {
                package: "/Other/../Bench".into(),
                ..bench.clone()
            },
            SharedObjectConfig {
                position_cm: [0, i32::MIN, 0],
                ..bench.clone()
            },
        ] {
            network.shared_objects = vec![invalid];
            assert!(validate(&network).is_err());
        }
        network.shared_objects = vec![bench.clone(), bench.clone()];
        assert!(validate(&network).is_err());
        network.shared_objects[1].id += 1;
        validate(&network).unwrap();
        network.shared_objects[1].checksum += 1;
        assert!(validate(&network).is_err());
        network.shared_objects = (1..=33)
            .map(|id| SharedObjectConfig {
                id,
                ..bench.clone()
            })
            .collect();
        assert!(validate(&network).is_err());
        network.shared_objects.pop();
        validate(&network).unwrap();
        network.player_persistence = None;
        assert!(validate(&network).is_err());
    }

    #[test]
    fn landing_checks_the_live_box_and_requires_its_bound_entity() {
        let mut network = network();
        let objects = &mut network.shared_objects;
        objects[0].movable = true;
        let seed = record(&objects[0]);
        let shapes = [SharedObjectBounds {
            id: seed.id.0,
            half_extents_cm: [5; 3],
        }];
        let mut world = World::new();
        let actor = NetActor {
            id: seed.id,
            params: NetParameters::default(),
        };
        let entity = world
            .spawn((seed.id, seed.position, actor, MovableObject))
            .id();
        world.insert_resource(ActiveObjects(vec![entity]));
        let clear = |world: &World, x| {
            clears_declared_objects(
                world,
                SharedObjectLayout {
                    objects,
                    bounds: &shapes,
                    body: None,
                },
                &[[50., 40., 100.], [x, 40., 100.]].map(VerticalSpan::point),
                None,
            )
        };
        assert!(clear(&world, 15.));
        world.entity_mut(entity).insert(Position([10., 40., 100.]));
        assert!(!clear(&world, 15.));
        assert!(clear(&world, 15. + 1e-8));
        world.entity_mut(entity).insert(Disabled);
        assert!(!clear(&world, 50.));
        world.despawn(entity);
        assert!(!clear(&world, 50.));
    }

    fn walking_world(objects: &[SharedObjectConfig]) -> World {
        let mut world = World::new();
        let entities = objects
            .iter()
            .map(|object| {
                let seed = record(object);
                let actor = NetActor {
                    id: seed.id,
                    params: NetParameters::default(),
                };
                world.spawn((seed.id, seed.position, actor)).id()
            })
            .collect::<Vec<_>>();
        world.insert_resource(ActiveObjects(entities));
        world
    }

    #[test]
    fn rounding_a_corner_still_checks_the_step_and_headroom() {
        let clear = |boxes: &[([i32; 3], [u32; 3])], a, b, [step, drop]: [bool; 2]| {
            let bench = network().shared_objects.remove(0);
            let mut objects = Vec::new();
            let mut bounds = Vec::new();
            for (id, &(position_cm, half_extents_cm)) in (21..).zip(boxes) {
                objects.push(SharedObjectConfig {
                    id,
                    position_cm,
                    ..bench.clone()
                });
                bounds.push(SharedObjectBounds {
                    id,
                    half_extents_cm,
                });
            }
            let world = walking_world(&objects);
            let layout = SharedObjectLayout {
                objects: &objects,
                bounds: &bounds,
                body: Some(crate::config::PlayerBody {
                    half_width_cm: 34,
                    below_actor_cm: 90,
                    above_actor_cm: 90,
                    step_height_cm: Some(65),
                }),
            };
            for (mode, expected) in [(Detour::Step, step), (Detour::Drop, drop)] {
                assert_eq!(
                    clears_declared_paths(&world, layout, &[(a, b)], mode),
                    expected,
                    "{boxes:?} {a:?} {b:?} step={}",
                    mode == Detour::Step
                );
            }
        };
        // Full 3D endpoint distances alone would permit both vertical cuts.
        clear(
            &[([-10, 0, -16], [10; 3])],
            [34., 0., 0.],
            [30., 0., 66.],
            [false; 2],
        );
        clear(
            &[([0, 0, 82], [1, 10, 1])],
            [-25., 0., 0.],
            [25., 0., 0.],
            [false; 2],
        );
        let wall = |y| ([0, y, 0], [1, 10, 10]);
        clear(&[wall(0)], [-36., 0., 0.], [36., 0., 0.], [false; 2]);
        clear(
            &[wall(-20), wall(20)],
            [-34., 0., 0.],
            [34., 0., 0.],
            [false; 2],
        );
        for (y, expected) in [(34, false), (35, true)] {
            clear(
                &[wall(-y), wall(y)],
                [-26., 0., 0.],
                [26., 0., 0.],
                [expected; 2],
            );
        }
        // Opposite corners exactly √2 radii apart allow a quarter turn.
        clear(
            &[([-10, -10, 0], [10; 3]), ([44, 44, 0], [10; 3])],
            [0., 34., 0.],
            [34., 0., 0.],
            [true; 2],
        );
        // A 20 cm step under the crossing, a tall corner to the side.
        let step = ([0, 0, -80], [1, 10, 10]);
        let (a, b) = ([-34., 0., 0.], [34., 0., 0.]);
        clear(&[step, wall(35)], a, b, [true, false]);
        // Only horizontal travel counts toward the diameter limit.
        clear(&[step, wall(35)], a, [34., 0., 1.], [true, false]);
        clear(&[step, wall(35)], a, [34.01, 0., 1.], [false; 2]);
        // The straight path clears these beams. The raised route must
        // clear the crossing and both vertical legs.
        for beam in [
            ([0, 0, 119], [1, 10, 10]),
            ([0, 34, 105], [1, 10, 10]),
            ([-34, 35, 105], [1, 10, 10]),
        ] {
            clear(&[step, beam], a, b, [false; 2]);
        }

        // Step up on the first report around a tall box.
        let tall = ([-40, 40, 0], [40, 40, 200]);
        for (rise, walks) in [(45, true), (65, true), (66, false)] {
            let bench = ([186, 0, rise - 95], [150, 300, 5]);
            let (a, b) = ([0., -34., 0.], [8.26, -32.99, f64::from(rise)]);
            clear(&[tall, bench], a, b, [walks, false]);
            clear(&[bench, tall], b, a, [true; 2]);
        }

        // A drop can round a corner too. A hundredth beyond the
        // quarter turn takes the chord just inside the distance limit.
        let low = ([-1, 35, -80], [1, 1, 10]);
        let a = [0., 34., 20.];
        let corner = ([-10, -10, 0], [10; 3]);
        clear(&[low, corner], a, [34., 0., 0.], [true; 2]);
        clear(&[low, corner], a, [34., -0.01, 0.], [false; 2]);
    }

    #[test]
    fn walking_checks_every_path_against_every_live_box() {
        let mut objects = network().shared_objects;
        objects.push(SharedObjectConfig {
            id: 22,
            position_cm: [20, 40, 100],
            movable: true,
            ..objects[0].clone()
        });
        let mut shapes = [21, 22].map(|id| SharedObjectBounds {
            id,
            half_extents_cm: [5; 3],
        });
        shapes[0].half_extents_cm[0] = 8;
        let mut world = walking_world(&objects);
        let cart = world.resource::<ActiveObjects>().0[1];
        world.entity_mut(cart).insert(MovableObject);
        // Only the cart moves. At its destination the wider stationary
        // bench would cover the return point if it moved there too.
        let motion = SharedObjectMove {
            player_id: 1,
            object: DomainId(22),
            expected: Position([20., 40., 100.]),
            destination: Position([30., 40., 100.]),
        };
        let layout = SharedObjectLayout {
            objects: &objects,
            bounds: &shapes,
            body: None,
        };
        assert!(clears_declared_objects(
            &world,
            layout,
            &[VerticalSpan::point([23., 40., 100.])],
            Some(MoveView::Motion {
                request: &motion,
                at_destination: true,
                alone: false,
            }),
        ));
        let clear = |world: &World, paths: &[([f64; 3], [f64; 3])]| {
            clears_declared_paths(world, layout, paths, Detour::Step)
        };
        let walk = |x| ([x, 30., 100.], [x, 50., 100.]);
        let gap = walk(35. + 1e-8);
        let face = walk(35.);
        assert!(clear(&world, &[gap, face]));
        assert!(!clear(&world, &[walk(0.)]));
        assert!(!clear(&world, &[walk(20.)]));
        world.entity_mut(cart).insert(motion.destination);
        assert!(clear(&world, &[walk(20.), gap]));
        assert!(!clear(&world, &[gap, face]));
        assert!(!clear(&world, &[]));
        assert!(clear(&world, &[walk(MOVE_WORLD_BOUND_CM)]));
        for x in [f64::NAN, f64::INFINITY, -MOVE_WORLD_BOUND_CM - 1.] {
            let invalid = [x, 30., 100.];
            assert!(!clear(&world, &[gap, (invalid, gap.1)]));
            assert!(!clear(&world, &[gap, (gap.0, invalid)]));
        }
        assert!(!clears_player_paths(&world, &[gap], Detour::Step)); // no pinned declaration
        world.entity_mut(cart).remove::<Position>();
        assert!(!clear(&world, &[gap]));
        world.resource_mut::<ActiveObjects>().0.pop();
        assert!(!clear(&world, &[gap]));
    }

    #[test]
    fn shared_positions_must_be_unique_live_foundation_records() {
        let mut network = network();
        let mut world = World::new();
        let seed = record(&network.shared_objects[0]);
        let entity = world.spawn((seed.id, seed.position)).id();
        assert_eq!(
            resolve(&mut world, &network).unwrap(),
            [(entity, seed.position)]
        );
        world.entity_mut(entity).insert(Disabled);
        assert!(resolve(&mut world, &network).is_err());
        world
            .entity_mut(entity)
            .remove::<Disabled>()
            .insert(PlayerEpoch(1));
        assert!(resolve(&mut world, &network).is_err());
        world.entity_mut(entity).remove::<PlayerEpoch>();
        let duplicate = world.spawn((seed.id, seed.position, Disabled)).id();
        assert!(resolve(&mut world, &network).is_err());
        world.despawn(duplicate);
        let moved = Position([0., 44., 100.]);
        world.entity_mut(entity).insert(moved);
        assert!(resolve(&mut world, &network).is_err());
        network.shared_objects[0].movable = true;
        assert_eq!(resolve(&mut world, &network).unwrap(), [(entity, moved)]);
        for x in [0.25, f32::NAN, MOVE_WORLD_BOUND_CM as f32 + 1.] {
            world.entity_mut(entity).insert(Position([x, 44., 100.]));
            assert!(resolve(&mut world, &network).is_err());
        }
    }
}
