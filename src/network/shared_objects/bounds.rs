//! Closed, axis-aligned boxes for the declared shared objects only.
//! The caller supplies validated whole-centimetre centres in declaration order.

use super::{DomainId, MOVE_WORLD_BOUND_CM, Position, SharedObjectBounds};
use crate::{experimental::session_open::quantize_spawn_vector, spawn_placement::SpawnPoint};
use anyhow::{Result, ensure};

/// A player point, or the closed vertical drop of a pending correction.
/// Keep both heights intact. A midpoint and radius could round a gap away.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VerticalSpan {
    base: [f64; 3],
    top_z: f64,
}

impl VerticalSpan {
    pub(crate) fn point(base: [f64; 3]) -> Self {
        Self {
            base,
            top_z: base[2],
        }
    }

    pub(crate) fn correction(stored: [f32; 3], target_z: f32) -> Self {
        Self {
            base: stored.map(f64::from),
            top_z: f64::from(target_z),
        }
    }

    pub(super) fn in_world(self) -> bool {
        self.base.iter().all(|v| v.abs() <= MOVE_WORLD_BOUND_CM)
            && self.base[2] <= self.top_z
            && self.top_z <= MOVE_WORLD_BOUND_CM
    }

    fn upper(self, axis: usize) -> f64 {
        if axis == 2 {
            self.top_z
        } else {
            self.base[axis]
        }
    }

    pub(super) fn clears(self, shape: &SharedObjectBounds, center: Position) -> bool {
        (0..3).any(|axis| {
            // Compare with exact whole-centimetre faces. Subtracting the
            // centre first could round a narrow gap into an overlap.
            let origin = f64::from(center.0[axis]);
            let extent = f64::from(shape.half_extents_cm[axis]);
            self.upper(axis) < origin - extent || self.base[axis] > origin + extent
        })
    }
}

/// A player's walk or reach between validated points against one closed box.
/// Both endpoints and the intervening segment must clear.
pub(super) fn clears_player_path(
    shape: &SharedObjectBounds,
    center: Position,
    start: [f64; 3],
    end: [f64; 3],
) -> bool {
    if !VerticalSpan::point(start).clears(shape, center)
        || !VerticalSpan::point(end).clears(shape, center)
    {
        return false;
    }
    let mut enter = 0.0_f64;
    let mut leave = 1.0_f64;
    for axis in 0..3 {
        // Reflect decreasing coordinates so all distances below are positive
        // or zero and the parameter still runs from start to end.
        let origin = f64::from(center.0[axis]);
        let (from, to, origin) = if start[axis] <= end[axis] {
            (start[axis], end[axis], origin)
        } else {
            (-start[axis], -end[axis], -origin)
        };
        let extent = f64::from(shape.half_extents_cm[axis]);
        let low = origin - extent;
        let high = origin + extent;
        // Compare exact faces first, preserving even tiny parallel gaps.
        // A slab touched only at an endpoint is safe: both points clear.
        if (from < low && to <= low) || (from >= high && to > high) {
            return true;
        }

        // Both the distance to a face and the travel can round. Bound the
        // entry time down and exit time up to keep corner contacts closed.
        let travel = to - from;
        if from < low {
            enter = enter.max((low - from).next_down() / travel.next_up());
        }
        if to > high {
            leave = leave.min((high - from).next_up() / travel.next_down());
        }
        if enter > leave {
            return true;
        }
    }
    false
}

pub(crate) struct ObjectMotion<'a> {
    pub id: DomainId,
    pub start: Position,
    pub player_cm: [f64; 3],
    pub occupants: &'a mut dyn Iterator<Item = VerticalSpan>,
}

pub(super) fn validate_box(i: usize, shape: &SharedObjectBounds, position: Position) -> Result<()> {
    for (axis, extent) in shape.half_extents_cm.into_iter().enumerate() {
        ensure!(
            extent > 0
                && f64::from(position.0[axis]).abs() + f64::from(extent) <= MOVE_WORLD_BOUND_CM,
            "network.shared_object_bounds[{i}].half_extents_cm[{axis}] empty or outside world"
        );
    }
    Ok(())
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
        validate_box(i, shape, *position)?;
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
                        clears_player_path(
                            obstacle,
                            positions[j],
                            point.0.map(f64::from),
                            motion.player_cm
                        ),
                        "network.shared_object_bounds[{j}] blocks shared object reach"
                    );
                }
            }
        }
        Some((i, motion))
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
                VerticalSpan::point(location.map(f64::from)).clears(shape, *center)
                    && VerticalSpan::point(packed.map(f64::from)).clears(shape, *center),
                "network.shared_object_bounds[{i}] blocks network.spawn.points[{j}]"
            );
        }
    }
    // Report a blocked spawn consistently even while a pawn occupies it.
    if let Some((i, motion)) = moved {
        let shape = &bounds[i];
        let end = positions[i].0.map(f64::from);
        for location in motion.occupants {
            // A straight move can exit an existing overlap only once.
            // A pending drop starts clear by construction and must stay clear.
            let clear = if location.clears(shape, motion.start) {
                !intersects(motion.start, end, shape.half_extents_cm, location, [0; 3])
            } else {
                location.base[2] == location.top_z && location.clears(shape, positions[i])
            };
            ensure!(
                clear,
                "network.shared_object_bounds[{i}] blocks a live player position"
            );
        }
    }
    Ok(())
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
            VerticalSpan::point(positions[j].0.map(f64::from)),
            bounds[j].half_extents_cm,
        ),
        "network.shared_object_bounds[{i}] contacts network.shared_object_bounds[{j}]"
    );
    Ok(())
}

// Intersect the closed segment [0, 1] with the obstacle expanded by the
// moving box's half extents. The box moves against a static box, a player
// point or a pending drop. Keep player coordinates in f64.
fn intersects(
    start: Position,
    end: [f64; 3],
    half_extents: [u32; 3],
    obstacle: VerticalSpan,
    obstacle_half_extents: [u32; 3],
) -> bool {
    let mut enter = 0.0_f64;
    let mut leave = 1.0_f64;
    for axis in 0..3 {
        let radius = f64::from(half_extents[axis]) + f64::from(obstacle_half_extents[axis]);
        let origin = f64::from(start.0[axis]);
        let travel = end[axis] - origin;
        let low = obstacle.base[axis] - (origin + radius);
        let high = obstacle.upper(axis) - (origin - radius);
        if travel == 0.0 {
            if low > 0.0 || high < 0.0 {
                return false;
            }
            continue;
        }
        // For a player span, the moving faces and travel are exact integers
        // but the two differences can round in opposite directions at a
        // corner. Bound them outwards before division (also for negative travel).
        let (low, high) = if obstacle_half_extents == [0; 3] {
            (low.next_down(), high.next_up())
        } else {
            (low, high)
        };
        let a = low / travel;
        let b = high / travel;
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
    fn player_path_keeps_fractional_corner_contacts_closed() {
        let shape = SharedObjectBounds {
            id: 1,
            half_extents_cm: [1; 3],
        };
        let center = Position([4., 8., 0.]);
        let above = 9.0_f64.next_up();
        // Both endpoints satisfy y = 3x exactly in f64. Naive division puts
        // X entry one representable step after Y exit at the corner (3, 9).
        for (start, end, clear) in [
            ([0.03, 0.09, 0.], [3.59, 10.77, 0.], false),
            ([0.03, 0.10, 0.], [3.59, 10.78, 0.], true),
            ([4., 8., -2.], [4., 8., 2.], false),
            ([3., 9., -2.], [3., 9., 2.], false),
            ([3., above, -2.], [3., above, 2.], true),
        ] {
            assert_eq!(clears_player_path(&shape, center, start, end), clear);
            assert_eq!(clears_player_path(&shape, center, end, start), clear);
        }
    }

    #[test]
    fn player_path_requires_both_endpoints_clear() {
        let shape = SharedObjectBounds {
            id: 1,
            half_extents_cm: [1; 3],
        };
        let center = Position([1., 0., 0.]);
        let clear = |a, b| clears_player_path(&shape, center, [a, 0., 0.], [b, 0., 0.]);
        assert!(!clear(0., 3.));
        assert!(!clear(1., -1.));
        assert!(!clear(-1e-17, 3.));
        assert!(!clear(0., 2.));
        assert!(!clear(1., 1.));
        assert!(!clear(-1., 0.));
        assert!(clear(-1., -1.));
    }

    #[test]
    fn projected_player_path_can_touch_between_clear_endpoints() {
        let shape = SharedObjectBounds {
            id: 1,
            half_extents_cm: [1; 3],
        };
        let center = Position([1_000_001., 0., 0.]);
        let clear = |x| clears_player_path(&shape, center, [x, -2., 0.], [x, 2., 0.]);
        let x = 999_999.99;
        assert!(clear(x));
        assert!(!clear(f64::from(x as f32)));
    }

    #[test]
    fn moving_box_checks_player_points_along_the_path() {
        let shape = SharedObjectBounds {
            id: 1,
            half_extents_cm: [1, 2, 3],
        };
        let clear = |point| {
            check_bounds(
                std::slice::from_ref(&shape),
                &[Position([10., 0., 0.])],
                &[],
                Some(ObjectMotion {
                    id: DomainId(1),
                    start: Position([-1., 0., 0.]),
                    player_cm: [-1., 0., 0.],
                    occupants: &mut std::iter::once(VerticalSpan::point(point)),
                }),
            )
            .is_ok()
        };
        assert!(!clear([4., 2., 3.]));
        assert!(clear([4., 2. + 1e-8, 3.]));

        // The leading face starts at zero. Subtracting the centre would
        // round the second point onto that face and exempt it as well.
        assert!(clear([0., 0., 0.]));
        assert!(clear([-1., 0., 0.]));
        assert!(!clear([1e-17, 0., 0.]));

        // X exit and Y entry coincide exactly. Independent rounding can
        // put the exit just before entry and miss this corner contact.
        let grazes = |y| {
            intersects(
                Position([9., -17., 0.]),
                [18., 10., 0.],
                [12, 8, 7],
                VerticalSpan::point([-0.98, y, 0.]),
                [0; 3],
            )
        };
        assert!(grazes(-2.94));
        assert!(!grazes(-2.94 + 1e-8));
    }

    #[test]
    fn fractional_player_reach_cannot_graze_a_bench_corner() {
        let bounds = [1, 2].map(|id| SharedObjectBounds {
            id,
            half_extents_cm: [1; 3],
        });
        let pickup = |y| {
            check_bounds(
                &bounds,
                &[Position([1., -1., 0.]), Position([-3., -6., 0.])],
                &[],
                Some(ObjectMotion {
                    id: DomainId(2),
                    start: Position([-2., -6., 0.]),
                    player_cm: [0.26, y, 0.],
                    occupants: &mut std::iter::empty(),
                }),
            )
        };
        // The pickup line y = 3x touches the bench at (0, 0).
        assert_eq!(
            pickup(0.78).unwrap_err().to_string(),
            "network.shared_object_bounds[0] blocks shared object reach"
        );
        pickup(0.79).unwrap();
    }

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
