//! Closed, axis-aligned boxes for the declared shared objects only.
//! The caller supplies validated whole-centimetre centres in declaration order.

use super::{DomainId, MOVE_WORLD_BOUND_CM, Position, SharedObjectBounds};
use crate::{experimental::session_open::quantize_spawn_vector, spawn_placement::SpawnPoint};
use anyhow::{Result, ensure};

pub(crate) struct ObjectMotion<'a> {
    pub id: DomainId,
    pub start: Position,
    pub player_cm: [f64; 3],
    pub occupants: &'a mut dyn Iterator<Item = [f64; 3]>,
}

pub(crate) fn check_bounds(
    bounds: &[SharedObjectBounds],
    positions: &[Position],
    spawn_points: &[SpawnPoint],
    motion: Option<ObjectMotion<'_>>,
) -> Result<()> {
    if bounds.is_empty() {
        return Ok(());
    }
    ensure!(
        bounds.len() == positions.len(),
        "network.shared_object_bounds missing positions"
    );
    for (i, (shape, position)) in bounds.iter().zip(positions).enumerate() {
        for (axis, extent) in shape.half_extents_cm.into_iter().enumerate() {
            ensure!(
                extent > 0
                    && f64::from(position.0[axis]).abs() + f64::from(extent) <= MOVE_WORLD_BOUND_CM,
                "network.shared_object_bounds[{i}].half_extents_cm[{axis}] empty or outside world"
            );
        }
    }

    // Capture already checked the starting layout. Only the moving box can
    // cause new contact. On load and capture check every unordered pair.
    let moved = if let Some(motion) = motion {
        let Some(i) = bounds.iter().position(|shape| shape.id == motion.id.0) else {
            // A host-managed object moved. No declared box changed position.
            return Ok(());
        };
        for j in 0..bounds.len() {
            if i != j {
                check_pair(bounds, positions, i, j, motion.start)?;
            }
        }
        // The swept object can clear an obstacle that still blocks the
        // player's straight reach to its pickup or placement point.
        for (j, obstacle) in bounds.iter().enumerate() {
            if i != j {
                for point in [motion.start, positions[i]] {
                    ensure!(
                        !intersects(point, motion.player_cm, [0; 3], positions[j], obstacle),
                        "network.shared_object_bounds[{j}] blocks shared object reach"
                    );
                }
            }
        }
        Some((i, motion.occupants))
    } else {
        for (i, &position) in positions.iter().enumerate() {
            for j in 0..i {
                check_pair(bounds, positions, i, j, position)?;
            }
        }
        None
    };
    // Keep every configured opening available, including the point the
    // opening packet encodes. Only the final layout persists between joins.
    for (j, point) in spawn_points.iter().enumerate() {
        let location = point.location();
        let packed = quantize_spawn_vector(location)?.decode();
        for (i, (shape, center)) in bounds.iter().zip(positions).enumerate() {
            ensure!(
                clears_point(shape, *center, location.map(f64::from))
                    && clears_point(shape, *center, packed.map(f64::from)),
                "network.shared_object_bounds[{i}] blocks network.spawn.points[{j}]"
            );
        }
    }
    // Report a blocked spawn consistently even while a pawn occupies it.
    // A player may already be inside the box. Allow moving it clear.
    if let Some((i, occupants)) = moved {
        for location in occupants {
            ensure!(
                clears_point(&bounds[i], positions[i], location),
                "network.shared_object_bounds[{i}] blocks a live player position"
            );
        }
    }
    Ok(())
}

fn clears_point(shape: &SharedObjectBounds, center: Position, point: [f64; 3]) -> bool {
    (0..3).any(|axis| {
        (point[axis] - f64::from(center.0[axis])).abs() > f64::from(shape.half_extents_cm[axis])
    })
}

fn check_pair(
    bounds: &[SharedObjectBounds],
    positions: &[Position],
    i: usize,
    j: usize,
    start: Position,
) -> Result<()> {
    ensure!(
        !intersects(
            start,
            positions[i].0.map(f64::from),
            bounds[i].half_extents_cm,
            positions[j],
            &bounds[j],
        ),
        "network.shared_object_bounds[{i}] contacts network.shared_object_bounds[{j}]"
    );
    Ok(())
}

// Intersect the closed segment [0, 1] with the obstacle expanded by the
// moving box's half extents. For reach, use the unexpanded obstacle and
// the player's accepted coordinates at their original precision.
fn intersects(
    start: Position,
    end: [f64; 3],
    half_extents: [u32; 3],
    center: Position,
    obstacle: &SharedObjectBounds,
) -> bool {
    let mut enter = 0.0_f64;
    let mut leave = 1.0_f64;
    for axis in 0..3 {
        let radius = f64::from(half_extents[axis]) + f64::from(obstacle.half_extents_cm[axis]);
        let offset = f64::from(start.0[axis]) - f64::from(center.0[axis]);
        let travel = end[axis] - f64::from(start.0[axis]);
        if travel == 0.0 {
            if offset.abs() > radius {
                return false;
            }
            continue;
        }
        let a = (-radius - offset) / travel;
        let b = (radius - offset) / travel;
        enter = enter.max(a.min(b));
        leave = leave.min(a.max(b));
        if enter > leave {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reach_preserves_fractional_clearance_and_blocks_face_contact() {
        let bounds = [1, 2].map(|id| SharedObjectBounds {
            id,
            half_extents_cm: [1; 3],
        });
        let clear = |x| {
            check_bounds(
                &bounds,
                &[Position([0.; 3]), Position([-4., 0., 0.])],
                &[],
                Some(ObjectMotion {
                    id: DomainId(2),
                    start: Position([-5., 0., 0.]),
                    player_cm: [x, 0., 0.],
                    occupants: &mut std::iter::empty(),
                }),
            )
            .is_ok()
        };
        // These player coordinates would round to the same f32.
        assert!(clear(-1.0 - 1e-8));
        assert!(!clear(-1.0));
        assert!(!clear(-1.0 + 1e-8));
    }

    #[test]
    fn swept_boxes_need_clearance_on_at_least_one_axis_at_every_instant() {
        let bounds = [1, 2].map(|id| SharedObjectBounds {
            id,
            half_extents_cm: [1, 2, 3],
        });
        let clear = |a, b| {
            check_bounds(
                &bounds,
                &[Position([0.; 3]), Position(b)],
                &[],
                Some(ObjectMotion {
                    id: DomainId(2),
                    start: Position(a),
                    player_cm: a.map(f64::from),
                    occupants: &mut std::iter::empty(),
                }),
            )
            .is_ok()
        };
        // At x = -2 the segment just grazes y = 4. Raising the path
        // clears the corner, even though its enclosing box overlaps.
        for (start, end, expected) in [
            ([-8., -2., 0.], [4., 10., 0.], false),
            ([-8., -1., 0.], [4., 11., 0.], true),
            ([2., 4., -20.], [2., 4., 20.], false),
            ([2., 5., -20.], [2., 5., 20.], true),
            ([-10., 0., 6.], [10., 0., 6.], false),
            ([-10., 0., 7.], [10., 0., 7.], true),
        ] {
            assert_eq!(clear(start, end), expected);
            assert_eq!(clear(end, start), expected);
        }
    }
}
