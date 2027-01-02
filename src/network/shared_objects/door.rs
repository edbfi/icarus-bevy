//! Geometry for stationary doors. Only the server's declared boxes and
//! accepted player positions participate. A hit supplies no coordinates.
use super::{ActiveObjects, all_live_boxes, bounds::ClearanceFaces};
use crate::{
    experimental::peer_lab::{DoorRefusal, PeerLab},
    simulation::{DomainId, DoorState, Position, SharedObjectLayout, shared_object_declaration},
};

use bevy::prelude::{Entity, World};

fn direction(yaw: u16, [x, y, _]: [f64; 3]) -> Option<DoorState> {
    let side = match yaw {
        0 => x,
        90 => y,
        180 => -x,
        270 => -y,
        _ => return None,
    };
    Some(if side < 0. {
        DoorState::OpenA
    } else {
        DoorState::OpenB
    })
}

fn reachable(
    player: [f64; 3],
    center: [f64; 3],
    half: [u32; 3],
    obstacles: &[ClearanceFaces],
) -> Result<(), DoorRefusal> {
    const REACH_CM: f64 = 200.;
    // Rounding can cross both a corner and the reach boundary. Require
    // the same route to work for the accepted report and the live pose.
    let poses = [player, player.map(|v| f64::from(v as f32))];
    let nearest = poses.map(|pose| {
        std::array::from_fn(|i| {
            let extent = f64::from(half[i]);
            pose[i].clamp(center[i] - extent, center[i] + extent)
        })
    });
    let mut reason = DoorRefusal::TooFar;
    for points in [nearest, [center; 2]] {
        if poses.into_iter().zip(points).all(|(from, to)| {
            from.into_iter()
                .zip(to)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f64>()
                <= REACH_CM * REACH_CM
        }) {
            if poses
                .into_iter()
                .zip(points)
                .all(|(from, to)| obstacles.iter().all(|other| other.clears_path(from, to)))
            {
                return Ok(());
            }
            reason = DoorRefusal::Obstructed;
        }
    }
    Err(reason)
}

/// Check the whole live binding even when the target is currently open.
pub(crate) fn checked_toggle(
    world: &World,
    lab: &PeerLab,
    door: DomainId,
    player: [f64; 3],
) -> Result<(Entity, DoorState), DoorRefusal> {
    use DoorRefusal::{BlocksReturn, Occupied, Supporting, Unavailable};
    let layout = shared_object_declaration(world).ok_or(Unavailable)?;
    let body = layout.body.ok_or(Unavailable)?;
    let i = layout
        .bounds
        .binary_search_by_key(&door.0, |shape| shape.id)
        .ok()
        .ok_or(Unavailable)?;
    // A sight ray tests unexpanded boxes. This walk also checks each
    // declaration against its live entity, including every open door.
    let mut obstacles = Vec::new();
    let sight = SharedObjectLayout {
        body: None,
        ..layout
    };
    if !all_live_boxes(world, sight, |shape, faces| {
        if shape.id != door.0 {
            obstacles.push(faces);
        }
        true
    }) {
        return Err(Unavailable);
    }
    let config = layout.objects[i].door.as_ref().ok_or(Unavailable)?;
    let entity = world.resource::<ActiveObjects>().0[i];
    let state = *world.get::<DoorState>(entity).ok_or(Unavailable)?;
    let position = *world.get::<Position>(entity).ok_or(Unavailable)?;
    let center = position.0.map(f64::from);
    let half = layout.bounds[i].half_extents_cm;
    reachable(player, center, half, &obstacles)?;
    let faces = ClearanceFaces::new(position, half, Some(body));
    let next = if state == DoorState::Closed {
        if lab
            .occupied_spans()
            .any(|s| !s.in_world() || faces.supports(s))
        {
            return Err(Supporting);
        }
        direction(
            config.yaw_degrees,
            std::array::from_fn(|i| player[i] - center[i]),
        )
        .ok_or(Unavailable)?
    } else {
        if lab
            .occupied_spans()
            .any(|s| !s.in_world() || !faces.clears(s))
        {
            return Err(Occupied);
        }
        if !lab.door_returns_clear(world, &faces) {
            return Err(BlocksReturn);
        }
        DoorState::Closed
    };
    Ok((entity, next))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn door_sight_requires_the_projected_line_too() {
        let wall = ClearanceFaces::new(Position([50., 999990., 0.]), [10, 10, 100], None);
        let player = [100., 1000000.01, 0.];
        assert_eq!(
            reachable(player, [0., 1000000., 0.], [4, 70, 90], &[wall]),
            Err(DoorRefusal::Obstructed)
        );
    }
    #[test]
    fn door_side_and_sight_near_the_frame() {
        for (yaw, positive) in [
            (0, [1., 0., 0.]),
            (90, [0., 1., 0.]),
            (180, [-1., 0., 0.]),
            (270, [0., -1., 0.]),
        ] {
            assert_eq!(direction(yaw, positive), Some(DoorState::OpenB));
            assert_eq!(direction(yaw, positive.map(|v| -v)), Some(DoorState::OpenA));
        }
        let center = [0.; 3];
        let half = [4, 70, 90];
        assert_eq!(
            reachable([205., 0., 0.], center, half, &[]),
            Err(DoorRefusal::TooFar)
        );
        let player = [204., 70., 0.];
        reachable(player, center, half, &[]).unwrap();
        let wall = ClearanceFaces::new(Position([50., 0., 0.]), [10, 100, 100], None);
        assert_eq!(
            reachable(player, center, half, &[wall]),
            Err(DoorRefusal::Obstructed)
        );
        let post = ClearanceFaces::new(Position([50., 70., 0.]), [10, 3, 100], None);
        reachable([100., 70., 0.], center, half, &[post]).unwrap();
    }
}
