//! Closed, axis-aligned boxes for the declared shared objects only.
//! The caller supplies validated whole-centimetre centres in declaration order.

use super::{DomainId, MOVE_WORLD_BOUND_CM, Position, SharedObjectBounds};
use anyhow::{Result, ensure};

pub(crate) fn check_bounds(
    bounds: &[SharedObjectBounds],
    positions: &[Position],
    moved_from: Option<(DomainId, Position)>,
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
    if let Some((id, start)) = moved_from {
        let Some(i) = bounds.iter().position(|shape| shape.id == id.0) else {
            // A host-managed object moved. No declared box changed position.
            return Ok(());
        };
        for j in 0..bounds.len() {
            if i != j {
                check_pair(bounds, positions, i, j, start)?;
            }
        }
    } else {
        for (i, &position) in positions.iter().enumerate() {
            for j in 0..i {
                check_pair(bounds, positions, i, j, position)?;
            }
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
    // Sweep the centre of i against j expanded by i's half extents.
    // Intersect the three time intervals with the closed segment [0, 1].
    // All coordinates and differences are exact whole centimetres in f64.
    let mut enter = 0.0_f64;
    let mut leave = 1.0_f64;
    for axis in 0..3 {
        let radius =
            f64::from(bounds[i].half_extents_cm[axis]) + f64::from(bounds[j].half_extents_cm[axis]);
        let offset = f64::from(start.0[axis]) - f64::from(positions[j].0[axis]);
        let travel = f64::from(positions[i].0[axis]) - f64::from(start.0[axis]);
        if travel == 0.0 {
            if offset.abs() > radius {
                return Ok(());
            }
            continue;
        }
        let a = (-radius - offset) / travel;
        let b = (radius - offset) / travel;
        enter = enter.max(a.min(b));
        leave = leave.min(a.max(b));
        if enter > leave {
            return Ok(());
        }
    }
    anyhow::bail!("network.shared_object_bounds[{i}] contacts network.shared_object_bounds[{j}]")
}

#[cfg(test)]
mod tests {
    use super::*;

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
                Some((DomainId(2), Position(a))),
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
