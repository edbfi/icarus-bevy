//! Closed, axis-aligned boxes for the declared shared objects only.
//! The caller supplies validated whole-centimetre centres in declaration order.

use super::{DomainId, MOVE_WORLD_BOUND_CM, Position, SharedObjectBounds};
use crate::{
    config::PlayerBody, experimental::session_open::quantize_spawn_vector,
    spawn_placement::SpawnPoint,
};
use anyhow::{Result, ensure};

/// A player point, or the closed vertical drop of a pending correction.
/// Keep both heights intact. A midpoint and radius could round a gap away.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VerticalSpan {
    base: [f64; 3],
    top_z: f64,
    rounded: bool,
}

impl VerticalSpan {
    pub(crate) fn point(base: [f64; 3]) -> Self {
        Self {
            base,
            top_z: base[2],
            rounded: false,
        }
    }

    /// Another precision of a point the caller also supplies.
    pub(crate) fn rounded(base: [f64; 3]) -> Self {
        Self {
            rounded: true,
            ..Self::point(base)
        }
    }

    pub(crate) fn correction(stored: [f32; 3], target_z: f32) -> Self {
        Self {
            base: stored.map(f64::from),
            top_z: f64::from(target_z),
            rounded: false,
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
}

/// Exact whole-centimetre faces in actor coordinates. Expand the object
/// instead of translating a fractional player coordinate across a face.
#[derive(Clone, Copy)]
pub(crate) struct ClearanceFaces {
    low: [f64; 3],
    high: [f64; 3],
    open_top: bool,
    radius: i128,
}

// Exact wire hundredths and 32 more fractional bits. Scaling a widened f32
// takes at most 29 significant bits. Enclose finer values toward refusal.
// Even three squared world diameters fit in i128 (less than 2^124).
const HUNDREDTH: i128 = 1 << 32;
const CM: i128 = 100 * HUNDREDTH;

fn floor_units(v: f64) -> i128 {
    if f64::from(v as f32) == v {
        return (v * CM as f64).floor() as i128;
    }
    let hundredths = (v * 100.).round();
    if hundredths / 100. == v {
        return hundredths as i128 * HUNDREDTH;
    }
    (v.next_down() * CM as f64).next_down().floor() as i128
}

// Signed gaps on the low and high sides of each axis. A positive
// gap separates the player's vertical span from that face.
type Gaps = [[i128; 2]; 3];

fn offsets(gaps: Gaps) -> [i128; 3] {
    gaps.map(|[low, high]| high.max(0) - low.max(0))
}

pub(super) fn within_step(low: f64, high: f64, step: u32) -> bool {
    -floor_units(-high) - floor_units(low) <= i128::from(step) * CM
}

impl ClearanceFaces {
    pub(super) fn new(center: Position, half: [u32; 3], body: Option<PlayerBody>) -> Self {
        let mut low = [0.; 3];
        let mut high = [0.; 3];
        for axis in 0..3 {
            let origin = f64::from(center.0[axis]);
            let extent = f64::from(half[axis]);
            low[axis] = origin - extent;
            high[axis] = origin + extent;
        }
        if let Some(body) = body {
            for axis in 0..2 {
                low[axis] -= f64::from(body.half_width_cm);
                high[axis] += f64::from(body.half_width_cm);
            }
            low[2] -= f64::from(body.above_actor_cm);
            high[2] += f64::from(body.below_actor_cm);
        }
        Self {
            low,
            high,
            open_top: body.is_some(),
            radius: body
                .filter(|b| b.step_height_cm.is_some())
                .map_or(0, |b| i128::from(b.half_width_cm) * CM),
        }
    }

    pub(super) fn standing_z(&self) -> f64 {
        self.high[2]
    }

    fn beside(&self, span: VerticalSpan) -> bool {
        (0..2).any(|axis| span.base[axis] < self.low[axis] || span.base[axis] > self.high[axis])
    }

    pub(super) fn clears(&self, span: VerticalSpan) -> bool {
        self.clearance(span, false)
    }

    // Permission to escape an existing overlap needs proof of penetration.
    // A gap smaller than the grid must grant neither permission.
    pub(super) fn possibly_clear(&self, span: VerticalSpan) -> bool {
        self.clearance(span, true)
    }

    fn clearance(&self, span: VerticalSpan, outward: bool) -> bool {
        if self.beside(span)
            || span.top_z < self.low[2]
            || span.base[2] > self.high[2]
            || (self.open_top && span.base[2] == self.high[2])
        {
            return true;
        }
        if self.radius == 0 {
            return false;
        }
        let [x, y, z] = offsets(self.gaps(span, outward));
        x * x + y * y + z * z >= self.radius * self.radius
    }

    // Inset the expanded faces by the radius. This leaves the object
    // stretched vertically by the straight part of the capsule. Use the
    // nearer end of a correction drop for each face.
    fn gaps(&self, span: VerticalSpan, outward: bool) -> Gaps {
        let units = |v: f64| {
            if outward {
                -floor_units(-v)
            } else {
                floor_units(v)
            }
        };
        std::array::from_fn(|i| {
            [
                units(-span.upper(i)) + self.low[i] as i128 * CM + self.radius,
                units(span.base[i]) - self.high[i] as i128 * CM + self.radius,
            ]
        })
    }

    pub(super) fn supports(&self, span: VerticalSpan) -> bool {
        // A standing pawn can hover a few centimetres above its floor.
        // Reserve that gap only for moving a support. There is no trusted
        // grounded flag, so even a falling pawn can briefly hold the box.
        // A reserved correction drop alone is not a standing player. Rounding
        // can lift a point inside the box onto its top, so ask the original.
        const SUPPORT_GAP_CM: f64 = 3.;
        if !self.open_top || span.rounded || span.base[2] != span.top_z || self.beside(span) {
            return false;
        }
        if self.radius == 0 {
            // Compare the faces directly. A subtraction could round the gap.
            return span.base[2] >= self.high[2] && span.base[2] <= self.high[2] + SUPPORT_GAP_CM;
        }
        if !self.clears(span) {
            return false;
        }
        let [x, y, z] = offsets(self.gaps(span, false));
        let above = (z - SUPPORT_GAP_CM as i128 * CM).max(0);
        let horizontal = x * x + y * y;
        z > 0
            && horizontal < self.radius * self.radius
            && horizontal + above * above <= self.radius * self.radius
    }
}

/// Encoded tenths and hundredths can lose precision in f64. Raw openings and Bevy
/// positions are exact f32 values. A hundredth not exactly representable
/// in f32 is at least 1/25 of an f32 step away, well beyond f64 rounding.
fn player_coordinate(value: f64) -> (f64, f64) {
    if f64::from(value as f32) == value {
        (value, value)
    } else {
        (value.next_down(), value.next_up())
    }
}

impl ClearanceFaces {
    pub(super) fn clears_step(&self, start: [f64; 3], end: [f64; 3], height: f64) -> bool {
        let rise = |point| {
            self.clears(VerticalSpan {
                top_z: height,
                ..VerticalSpan::point(point)
            })
        };
        rise(start)
            && rise(end)
            && self.clears_path([start[0], start[1], height], [end[0], end[1], height])
    }

    /// A square body may touch only the top. A capsule can touch any face.
    pub(super) fn clears_path(&self, start: [f64; 3], end: [f64; 3]) -> bool {
        if self.open_top && start[2].min(end[2]) >= self.high[2] {
            return true;
        }
        let (a, b) = (VerticalSpan::point(start), VerticalSpan::point(end));
        if self.radius == 0 {
            return self.clears(a) && self.clears(b) && self.misses_box(start, end);
        }
        let r2 = self.radius * self.radius;
        self.misses_box(start, end)
            || Self::proves_distance(self.gaps(a, false), self.gaps(b, false), r2)
    }

    fn misses_box(&self, start: [f64; 3], end: [f64; 3]) -> bool {
        let mut enter = 0.0_f64;
        let mut leave = 1.0_f64;
        for axis in 0..3 {
            // Reflect both faces too. The actor can have unequal head and foot offsets.
            let (from, to, low, high) = if start[axis] <= end[axis] {
                (start[axis], end[axis], self.low[axis], self.high[axis])
            } else {
                (-start[axis], -end[axis], -self.high[axis], -self.low[axis])
            };
            // Compare exact faces first, preserving even tiny parallel gaps.
            // Square bodies check both ends first. A capsule may touch a face.
            if (from < low && to <= low) || (from >= high && to > high) {
                return true;
            }

            // Decoding tenths or hundredths into f64 can shift a path off a corner.
            // Raising both endpoints bounds the whole line above, so it
            // enters no later. Lowering both bounds it below for the exit.
            // Round the differences outwards too. Whole-centimetre faces
            // compare exactly with hundredths throughout the world bound.
            let (from_low, from_high) = player_coordinate(from);
            let (to_low, to_high) = player_coordinate(to);
            if from < low {
                enter = enter.max((low - from_high).next_down() / (to_high - from_high).next_up());
            }
            if to > high {
                leave = leave.min((high - from_low).next_up() / (to_low - from_low).next_down());
            }
            if enter > leave {
                return true;
            }
        }
        false
    }

    pub(super) fn rounds_corner(&self, start: [f64; 3], end: [f64; 3]) -> bool {
        let r2 = self.radius * self.radius;
        let mut horizontal_squared = 0;
        for i in 0..2 {
            let extent = -floor_units(-start[i].max(end[i])) - floor_units(start[i].min(end[i]));
            horizontal_squared += extent * extent;
        }
        if horizontal_squared > 4 * r2 {
            return false;
        }
        // Only side corners. Height cannot earn clearance under a beam or over a step.
        let [a, b] = [start, end].map(|p| {
            let mut gaps = self.gaps(VerticalSpan::point(p), false);
            gaps[2] = [0; 2];
            gaps
        });
        let clear = |gaps| {
            let [x, y, _] = offsets(gaps);
            x * x + y * y >= r2
        };
        // Try the exact 45° plane even when the contact is between samples.
        let diagonal = || {
            (0..2).any(|x| (0..2).any(|y| [a, b].iter().all(|p| p[0][x] + p[1][y] >= self.radius)))
        };
        // Full endpoints imply d² ≥ r² − chord²/4, enough up to √2 r.
        // The plane proof decides longer chords.
        clear(a)
            && clear(b)
            && (horizontal_squared <= 2 * r2 || diagonal() || Self::proves_distance(a, b, r2 / 2))
    }

    // Seek a separating plane at either end, then bisect toward the
    // smaller projection. For every offset d from the stretched box,
    // |d|² >= 2 n·d - |n|². The minimum projection onto n uses one face
    // per axis and varies linearly, so only the two endpoint proofs matter.
    fn proves_distance(start: Gaps, end: Gaps, distance_squared: i128) -> bool {
        let (mut a, mut b) = (start, end);
        for attempt in 0..=50 {
            let gaps = match attempt {
                0 => start,
                1 => end,
                // Also try an exact hundredth for tangencies between samples.
                50 => {
                    a.map(|axis| axis.map(|v| (v.max(0) + HUNDREDTH / 2) / HUNDREDTH * HUNDREDTH))
                }
                _ => std::array::from_fn(|i| std::array::from_fn(|j| a[i][j].midpoint(b[i][j]))),
            };
            let n = offsets(gaps);
            let norm_squared = n.iter().map(|v| v * v).sum::<i128>();
            if attempt < 2 && norm_squared < distance_squared {
                return false;
            }
            let required = distance_squared + norm_squared;
            let outside = |p: Gaps| {
                let mut dot = 0;
                for i in 0..3 {
                    dot += n[i].abs() * p[i][usize::from(n[i] > 0)];
                }
                2 * dot >= required
            };
            match (outside(start), outside(end)) {
                (true, true) => return true,
                (false, false) => return false,
                (true, false) => a = gaps,
                (false, true) => b = gaps,
            }
        }
        false
    }
}

/// Reach is a point segment, even when the actor has a body.
fn clears_player_path(
    shape: &SharedObjectBounds,
    center: Position,
    start: [f64; 3],
    end: [f64; 3],
) -> bool {
    ClearanceFaces::new(center, shape.half_extents_cm, None).clears_path(start, end)
}

pub(crate) struct ObjectMotion<'a> {
    pub id: DomainId,
    pub start: Position,
    pub player_cm: [f64; 3],
    pub occupants: &'a mut dyn Iterator<Item = VerticalSpan>,
}

pub(super) fn validate_box(
    i: usize,
    shape: &SharedObjectBounds,
    position: Position,
    body: Option<PlayerBody>,
) -> Result<ClearanceFaces> {
    for (axis, extent) in shape.half_extents_cm.into_iter().enumerate() {
        ensure!(
            extent > 0
                && f64::from(position.0[axis]).abs() + f64::from(extent) <= MOVE_WORLD_BOUND_CM,
            "network.shared_object_bounds[{i}].half_extents_cm[{axis}] empty or outside world"
        );
    }
    let faces = ClearanceFaces::new(position, shape.half_extents_cm, body);
    if body.is_some() {
        ensure!(
            (0..3).all(|axis| faces.low[axis] >= -MOVE_WORLD_BOUND_CM
                && faces.high[axis] <= MOVE_WORLD_BOUND_CM),
            "network.player_body expands network.shared_object_bounds[{i}] outside world"
        );
    }
    Ok(faces)
}

pub(crate) fn check_bounds(
    bounds: &[SharedObjectBounds],
    positions: &[Position],
    spawn_points: &[SpawnPoint],
    body: Option<PlayerBody>,
    motion: Option<ObjectMotion<'_>>,
) -> Result<()> {
    check_live_bounds(bounds, positions, spawn_points, body, motion, &[])
}

/// Open doors still reserve their volume for object placement and spawn.
/// Only the player's line to a movable object can pass through them.
pub(crate) fn check_live_bounds(
    bounds: &[SharedObjectBounds],
    positions: &[Position],
    spawn_points: &[SpawnPoint],
    body: Option<PlayerBody>,
    motion: Option<ObjectMotion<'_>>,
    open_doors: &[u64],
) -> Result<()> {
    if bounds.is_empty() {
        return Ok(());
    }
    ensure!(
        bounds.len() == positions.len(),
        "network.shared_object_bounds missing positions"
    );
    for (i, (shape, position)) in bounds.iter().zip(positions).enumerate() {
        validate_box(i, shape, *position, body)?;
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
        let reported = motion.player_cm;
        let projected = reported.map(|v| f64::from(v as f32));
        for (j, obstacle) in bounds.iter().enumerate() {
            if i != j && !open_doors.contains(&obstacle.id) {
                for point in [motion.start, positions[i]] {
                    let center = point.0.map(f64::from);
                    ensure!(
                        clears_player_path(obstacle, positions[j], center, reported)
                            && clears_player_path(obstacle, positions[j], center, projected),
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
    // opening packet encodes. Decoding tenths to f32 preserves their side
    // of an integral face throughout the world bound (error < 0.1 cm).
    // Capsule contact can miss every integral face. Check encoded tenths too.
    // Only the final layout persists between joins.
    for (j, point) in spawn_points.iter().enumerate() {
        let location = point.location();
        let packed = quantize_spawn_vector(location)?;
        for (i, (shape, center)) in bounds.iter().zip(positions).enumerate() {
            let faces = ClearanceFaces::new(*center, shape.half_extents_cm, body);
            ensure!(
                faces.clears(VerticalSpan::point(location.map(f64::from)))
                    && faces.clears(VerticalSpan::point(packed.decode().map(f64::from)))
                    && (faces.radius == 0
                        || faces.clears(VerticalSpan::point(packed.encoded_cm()))),
                "network.shared_object_bounds[{i}] blocks network.spawn.points[{j}]"
            );
        }
    }
    // Report a blocked spawn consistently even while a pawn occupies it.
    if let Some((i, motion)) = moved {
        let shape = &bounds[i];
        let start = ClearanceFaces::new(motion.start, shape.half_extents_cm, body);
        let end = ClearanceFaces::new(positions[i], shape.half_extents_cm, body);
        for location in motion.occupants {
            ensure!(
                !start.supports(location),
                "network.shared_object_bounds[{i}] supports a standing player"
            );
            // A host can place a box over a pawn. Let it move clear of
            // that overlap, even if it deepens first. Keep pending drops
            // and every other initially clear representation protected.
            let clear = if start.clears(location) {
                end.clears(location)
                    && !intersects(
                        motion.start,
                        positions[i],
                        shape.half_extents_cm,
                        Obstacle::Player(location, body),
                    )
            } else {
                location.base[2] == location.top_z
                    && !start.possibly_clear(location)
                    && end.clears(location)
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
            positions[i],
            bounds[i].half_extents_cm,
            Obstacle::Box(positions[j], bounds[j].half_extents_cm),
        ),
        "network.shared_object_bounds[{i}] contacts network.shared_object_bounds[{j}]"
    );
    Ok(())
}

enum Obstacle {
    Box(Position, [u32; 3]),
    Player(VerticalSpan, Option<PlayerBody>),
}

// Intersect the segment with the box expanded for the stationary obstacle.
// A moving top can approach the feet from below without penetrating them.
// With a square body, the caller has checked both ends. A side reached only
// at an end is then no contact, as in `ClearanceFaces::clears_path`.
fn intersects(start: Position, end: Position, half_extents: [u32; 3], obstacle: Obstacle) -> bool {
    let (span, faces) = match obstacle {
        Obstacle::Player(span, body) => (span, ClearanceFaces::new(start, half_extents, body)),
        Obstacle::Box(center, other) => (
            VerticalSpan::point(center.0.map(f64::from)),
            ClearanceFaces::new(
                start,
                std::array::from_fn(|i| half_extents[i] + other[i]),
                None,
            ),
        ),
    };
    if faces.radius != 0 {
        // Relative motion. Shift the gaps in opposite directions on the
        // two faces, keeping even sub-grid player coordinates enclosed.
        let from = faces.gaps(span, false);
        let to = std::array::from_fn(|i| {
            let travel = (end.0[i] as i128 - start.0[i] as i128) * CM;
            [from[i][0] + travel, from[i][1] - travel]
        });
        return !ClearanceFaces::proves_distance(from, to, faces.radius * faces.radius);
    }
    if faces.open_top && span.base[2] >= faces.high[2] + f64::from(end.0[2] - start.0[2]).max(0.) {
        return false;
    }
    let mut enter = 0.0_f64;
    let mut leave = 1.0_f64;
    for axis in 0..3 {
        let travel = f64::from(end.0[axis]) - f64::from(start.0[axis]);
        let low = span.base[axis] - faces.high[axis];
        let high = span.upper(axis) - faces.low[axis];
        if travel == 0.0 {
            if low > 0.0 || high < 0.0 {
                return false;
            }
            continue;
        }
        if faces.open_top {
            let (under, over) = (faces.low[axis], faces.high[axis]);
            if span.upper(axis) <= under.min(under + travel)
                || span.base[axis] >= over.max(over + travel)
            {
                return false;
            }
        }
        // The faces and travel are exact integers. Enclose the player's
        // decoded tenths or hundredths and the differences before division.
        let (low, high) = if matches!(obstacle, Obstacle::Player(..)) {
            (
                (player_coordinate(span.base[axis]).0 - faces.high[axis]).next_down(),
                (player_coordinate(span.upper(axis)).1 - faces.low[axis]).next_up(),
            )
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

    const BODY: PlayerBody = PlayerBody {
        half_width_cm: 1,
        below_actor_cm: 2,
        above_actor_cm: 3,
        step_height_cm: None,
    };

    #[test]
    fn asymmetric_body_can_land_and_walk_on_top_but_cannot_pass_through() {
        let faces = ClearanceFaces::new(Position([0.; 3]), [1; 3], Some(BODY));
        let top = [0., 0., 3.];
        for (a, b, clear) in [
            ([0., 0., 5.], top, true),
            (top, [3., 0., 3.], true),
            ([0., 0., -5.], top, false),
            ([0., 0., -5.], [0., 0., -4.], false),
            ([-3., 0., -4.01], [3., 0., -4.01], true),
            ([1., 0., 4.], [3., 0., 2.01], true),
            ([1., 0., 4.], [3., 0., 1.99], false),
            ([2., -3., 0.], [2., 3., 0.], false),
            ([2.01, -3., 0.], [2.01, 3., 0.], true),
        ] {
            assert_eq!(faces.clears_path(a, b), clear);
            assert_eq!(faces.clears_path(b, a), clear);
        }
        assert!(faces.clears(VerticalSpan::correction(top.map(|c| c as f32), 53.)));
        assert!(!faces.clears(VerticalSpan::correction([0., 0., -54.], -4.)));
    }

    const CAPSULE: PlayerBody = PlayerBody {
        half_width_cm: 34,
        below_actor_cm: 90,
        above_actor_cm: 90,
        step_height_cm: Some(65),
    };

    #[test]
    fn capsule_contact_at_each_precision() {
        for origin in [0., 65_536., 1_000_000.] {
            let faces = ClearanceFaces::new(Position([origin as f32; 3]), [1; 3], Some(CAPSULE));
            for (contact, axis, sign) in [
                ([35., 0., 0.], 0, 1.),
                ([-31., 17., 0.], 0, -1.),
                ([0., 0., -91.], 2, -1.),
                ([17., 0., -87.], 2, -1.),
                ([17., 0., 87.], 2, 1.),
            ] {
                for delta in [-0.01, 0., 0.01] {
                    let mut wire = contact.map(|v| origin + v);
                    wire[axis] += sign * delta;
                    let raw = wire.map(|v| v as f32);
                    let packed = quantize_spawn_vector(raw).unwrap();
                    for point in [
                        wire,
                        raw.map(f64::from),
                        packed.encoded_cm(),
                        packed.decode().map(f64::from),
                    ] {
                        // Both f32 at a million cm and opening tenths can
                        // round away a hundredth. Check each pose separately.
                        let clear = sign * (point[axis] - origin - contact[axis]) >= 0.;
                        assert_eq!(faces.clears(VerticalSpan::point(point)), clear, "{point:?}");
                        assert_eq!(faces.clears_path(point, point), clear, "{point:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn falling_past_a_rounded_edge_still_checks_the_shaft_and_head() {
        let faces = ClearanceFaces::new(Position([0., 0., 60.]), [40, 25, 60], Some(CAPSULE));
        for (start, end, clear) in [
            // Tangent at the midpoint (16² + 30² = 34²) and a 0.01 cm cut.
            ([41., 0., 214.], [71., 0., 198.], true),
            ([49.85, 0., 209.28], [56.3, 0., 205.84], true),
            ([41., 0., 213.99], [71., 0., 197.99], false),
            ([80., 0., 190.], [70., 0., 160.], false),
            // Fall around the corner and pass below the rounded head.
            ([70., 55., 184.], [68., 62., 168.], true),
            ([80., 0., 92.], [30., 0., 212.], false),
            ([80., 0., -70.], [70., 0., -100.], true),
            ([41., 0., -94.], [71., 0., -78.], true),
            ([41., 0., -93.99], [71., 0., -77.99], false),
            ([74., -50., 60.], [74., 50., 60.], true),
            ([73.99, -50., 60.], [73.99, 50., 60.], false),
            ([41., 63., 60.], [71., 47., 60.], true),
            ([41., 62.99, 60.], [71., 46.99, 60.], false),
        ] {
            assert_eq!(faces.clears_path(start, end), clear, "{start:?} to {end:?}");
            assert_eq!(faces.clears_path(end, start), clear, "{end:?} to {start:?}");
        }
    }

    fn moving(span: VerticalSpan, end: [f32; 3]) -> Result<()> {
        moving_with_body(span, end, BODY)
    }

    fn moving_with_body(span: VerticalSpan, end: [f32; 3], body: PlayerBody) -> Result<()> {
        let shape = SharedObjectBounds {
            id: 1,
            half_extents_cm: [1; 3],
        };
        check_bounds(
            &[shape],
            &[Position(end)],
            &[],
            Some(body),
            Some(ObjectMotion {
                id: DomainId(1),
                start: Position([0.; 3]),
                player_cm: [0., 0., 3.],
                occupants: &mut std::iter::once(span),
            }),
        )
    }

    #[test]
    fn moving_a_support_requires_stepping_off() {
        let away = [-8., 0., 0.];
        let feet = VerticalSpan::point([0., 0., 3.]);
        assert_eq!(
            moving(feet, away).unwrap_err().to_string(),
            "network.shared_object_bounds[0] supports a standing player"
        );
        moving(VerticalSpan::point([2.01, 0., 3.]), away).unwrap();
        moving(VerticalSpan::correction([0., 0., 3.], 53.), away).unwrap();
        // The bench meets the feet only as it arrives, edge to edge.
        // One step further and the top would have cut the body.
        let edge = VerticalSpan::point([3., 0., 2.]);
        moving(edge, [1., 0., -1.]).unwrap();
        assert!(moving(edge, [2., 0., -1.]).is_err());
        let above = VerticalSpan::point([0., 0., 7.]);
        moving(above, [0., 0., 4.]).unwrap();
        assert!(moving(above, [0., 0., 5.]).is_err());
        assert!(moving(VerticalSpan::point([0., 0., -5.]), [0., 0., -1.]).is_err());
    }

    #[test]
    fn a_floor_gap_still_reserves_the_supporting_box() {
        // The top is at 1 cm and the feet are 2 cm below the actor.
        let away = [-8., 0., 0.];
        let at = |z| VerticalSpan::point([0., 0., z]);
        for z in [5.15, 5.99, 6.] {
            for end in [away, [0., 0., -1.], [0., 0., 1.]] {
                assert_eq!(
                    moving(at(z), end).unwrap_err().to_string(),
                    "network.shared_object_bounds[0] supports a standing player"
                );
            }
        }
        moving(at(6.01), away).unwrap();
        // Falling beside the bench or reserving a future drop above it
        // does not hold the bench in place.
        for z in [5.15, 0., -5.] {
            moving(VerticalSpan::point([2.01, 0., z]), away).unwrap();
        }
        moving(VerticalSpan::correction([0., 0., 5.15], 55.15), away).unwrap();
    }

    #[test]
    fn a_box_cannot_move_through_a_rounded_base_or_out_from_under_it() {
        let body = CAPSULE;
        let faces = ClearanceFaces::new(Position([0.; 3]), [1; 3], Some(body));
        // 16² + 30² = 34² at Z = 87. Above support range, the
        // box can move away, but the sweep still cannot cut the foot.
        let through = [100., 0., 0.];
        // The inverse of a player's quarter turn is still a blocked sweep.
        assert!(
            moving_with_body(VerticalSpan::point([1., 35., 0.]), [-34., 34., 0.], body).is_err()
        );
        for (x, z, held) in [
            (17., 87., true),
            (17., 90., true),
            (17., 90.01, false),
            (31., 83., false),
        ] {
            let span = VerticalSpan::point([x, 0., z]);
            assert!(faces.clears(span));
            let error = moving_with_body(span, through, body).unwrap_err();
            let reason = if held {
                "supports a standing player"
            } else {
                "blocks a live player position"
            };
            assert!(error.to_string().contains(reason), "{error}");
        }
        // Move away from or along the leaning foot, side and head.
        for (at, end) in [
            ([31., 0., 83.], [-100., 0., 0.]),
            ([31., 0., 83.], [0., 100., 0.]),
            ([35., 40., 0.], [0., 80., 0.]),
            ([31., 40., -73.], [0., 80., 0.]),
            ([0., 40., -91.], [0., 80., 0.]),
            ([17., 0., 91.], [100., 0., 0.]),
            ([31., 0., 92.], [-8., 0., 0.]),
            ([35., 35., 91.], [-100., 0., 0.]),
            ([0., 0., -95.], [100., 0., 0.]),
        ] {
            moving_with_body(VerticalSpan::point(at), end, body).unwrap();
        }
        for at in [[34.99, 40., 0.], [31., 40., -72.99], [0., 40., -90.99]] {
            assert!(moving_with_body(VerticalSpan::point(at), [0., 80., 0.], body).is_err());
        }
        // Contact cannot grant an escape through the player. A genuine
        // initial penetration can, but never through a reserved drop.
        assert!(moving_with_body(VerticalSpan::point([31., 17., 0.]), through, body).is_err());
        moving_with_body(VerticalSpan::point([30.99, 17., 0.]), through, body).unwrap();
        let drop = VerticalSpan::correction([0., 40., -100.], 100.);
        assert!(moving_with_body(drop, [0., 80., 0.], body).is_err());
        assert!(!faces.supports(VerticalSpan::rounded([17., 0., 87.])));
        assert!(!faces.supports(VerticalSpan::correction([17., 0., 87.], 137.)));
        assert!(!faces.clears(VerticalSpan::point([17., 0., 86.99])));

        // The distances 16-e and 30+e straddle the grid. A refusal here
        // cannot grant permission to move through a pre-existing overlap.
        let shifted = ClearanceFaces::new(Position([-17., 0., -87.]), [1; 3], Some(body));
        let e = 2_f64.powi(-60);
        let tiny = VerticalSpan::point([-e, 0., e]);
        assert!(!shifted.clears(tiny));
        assert!(shifted.possibly_clear(tiny));
    }

    #[test]
    fn the_support_gap_is_not_rounded() {
        let faces = ClearanceFaces::new(Position([0., 0., -6.]), [1; 3], Some(BODY));
        assert!(faces.supports(VerticalSpan::point([0.; 3])));
        assert!(!faces.supports(VerticalSpan::point([0., 0., 2_f64.powi(-60)])));
    }

    #[test]
    fn an_existing_overlap_can_be_cleared_but_a_pending_drop_cannot_be_crossed() {
        let inside = VerticalSpan::point([1.99, 0., 0.]);
        let away = [-8., 0., 0.];
        assert!(moving(inside, [1., 0., 0.]).is_err());
        assert!(moving(VerticalSpan::correction([1.99, 0., 0.], 50.), away).is_err());
        moving(inside, away).unwrap();
        // An existing overlap may deepen on the way out.
        moving(inside, [8., 0., 0.]).unwrap();
    }

    #[test]
    fn a_point_rounded_onto_the_top_does_not_hold_an_overlapping_box() {
        let inside = VerticalSpan::point([0., 0., 2.96]);
        let rounded = VerticalSpan::rounded([0., 0., 3.]);
        let sweep = |end| {
            check_bounds(
                &[SharedObjectBounds {
                    id: 1,
                    half_extents_cm: [1; 3],
                }],
                &[Position(end)],
                &[],
                Some(BODY),
                Some(ObjectMotion {
                    id: DomainId(1),
                    start: Position([0.; 3]),
                    player_cm: [0.; 3],
                    occupants: &mut [inside, rounded].into_iter(),
                }),
            )
        };
        sweep([-8., 0., 0.]).unwrap();
        sweep([0., 0., -1.]).unwrap();
        // The rounded point clears the box, so nothing may rise through it.
        assert!(sweep([0., 0., 8.]).is_err());
    }

    #[test]
    fn escaping_a_projected_overlap_still_protects_the_reported_body() {
        let point = [1_000_002.01, 0., 0.];
        let projected = point.map(|v| f64::from(v as f32));
        assert_eq!(projected[0], 1_000_002.);
        let sweep = |x| {
            check_bounds(
                &[SharedObjectBounds {
                    id: 1,
                    half_extents_cm: [1; 3],
                }],
                &[Position([x, 0., 0.])],
                &[],
                Some(BODY),
                Some(ObjectMotion {
                    id: DomainId(1),
                    start: Position([1_000_000., 0., 0.]),
                    player_cm: point,
                    occupants: &mut [VerticalSpan::point(point), VerticalSpan::rounded(projected)]
                        .into_iter(),
                }),
            )
        };
        // Both destinations clear. Only the second crosses the report.
        sweep(999_992.).unwrap();
        assert!(sweep(1_000_008.).is_err());
    }

    #[test]
    fn a_body_does_not_widen_a_reach_line_or_the_gap_between_boxes() {
        let shapes = [1, 2].map(|id| SharedObjectBounds {
            id,
            half_extents_cm: [1; 3],
        });
        let from = [-10., 0., 0.];
        let reach = |y| {
            check_bounds(
                &shapes,
                &[Position([0., y, 0.]), Position([11., 0., 0.])],
                &[],
                Some(BODY),
                Some(ObjectMotion {
                    id: DomainId(2),
                    start: Position([10., 0., 0.]),
                    player_cm: from,
                    occupants: &mut std::iter::once(VerticalSpan::point(from)),
                }),
            )
        };
        reach(2.).unwrap();
        assert!(
            reach(1.)
                .unwrap_err()
                .to_string()
                .contains("blocks shared object reach")
        );
        check_bounds(
            &shapes,
            &[Position([0.; 3]), Position([3., 0., 0.])],
            &[],
            Some(BODY),
            None,
        )
        .unwrap();
    }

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
    fn player_path_includes_the_corner_before_hundredths_are_decoded() {
        let shape = SharedObjectBounds {
            id: 1,
            half_extents_cm: [1; 3],
        };
        // The exact line y = x + 32 touches (0, 32). Rounding 32.02
        // and 0.02 to f64 shifts the line just outside the corner.
        let center = Position([1., 31., 0.]);
        let start = [-3., 29., 0.];
        for (y, clear) in [(32.02, false), (32.03, true)] {
            let end = [0.02, y, 0.];
            // Expanding a more distant box puts its corner at the same point.
            let faces = ClearanceFaces::new(Position([2., 30., 0.]), [1; 3], Some(BODY));
            assert_eq!(faces.clears_path(start, end), clear);
            assert_eq!(faces.clears_path(end, start), clear);
            assert_eq!(clears_player_path(&shape, center, start, end), clear);
            assert_eq!(clears_player_path(&shape, center, end, start), clear);
        }
    }

    #[test]
    fn moving_box_corner_includes_exact_player_hundredths() {
        // At t = 193/200 the moving corner is (999.93, 1024.93).
        for (y, contact) in [(1024.93, true), (1024.94, false)] {
            let player = VerticalSpan::point([999.93, y, 0.]);
            let a = Position([999., 1022., 0.]);
            let b = Position([1001., 1024., 0.]);
            for (start, end) in [(a, b), (b, a)] {
                let shift = |p: Position| Position([p.0[0] + 1., p.0[1] - 1., 0.]);
                assert_eq!(
                    intersects(
                        shift(start),
                        shift(end),
                        [1; 3],
                        Obstacle::Player(player, Some(BODY))
                    ),
                    contact
                );
                assert_eq!(
                    intersects(start, end, [1; 3], Obstacle::Player(player, None)),
                    contact
                );
            }
        }
        // The moving corner is tangent halfway along at offsets (16,30).
        // Adding the travel to the player in f64 would lose the tiny cut.
        let tiny = 2_f64.powi(-60);
        for (x, contact) in [(-tiny, true), (0., false), (tiny, false)] {
            let player = VerticalSpan::point([x, 0., 0.]);
            let a = Position([-2., -39., 0.]);
            let b = Position([-32., -23., 0.]);
            for (start, end) in [(a, b), (b, a)] {
                assert_eq!(
                    intersects(start, end, [1; 3], Obstacle::Player(player, Some(CAPSULE))),
                    contact
                );
            }
        }
        // A raw f32 opening needs no decoding margin. The corner leaves
        // Y at 1/32, just before it reaches the player's X coordinate.
        let opening = VerticalSpan::point([2.0_f64.powi(-29), 262_144.031_25, 0.]);
        let a = Position([-2., 262_145., 0.]);
        let b = Position([30., 262_146., 0.]);
        for (start, end) in [(a, b), (b, a)] {
            assert!(!intersects(
                start,
                end,
                [1; 3],
                Obstacle::Player(opening, None)
            ));
        }
    }

    #[test]
    fn pickup_checks_reported_and_simulation_paths() {
        let bounds = [1, 2].map(|id| SharedObjectBounds {
            id,
            half_extents_cm: [1; 3],
        });
        let pickup = |x| {
            check_bounds(
                &bounds,
                &[
                    Position([1_000_001., 0., 0.]),
                    Position([999_999., -10., 0.]),
                ],
                &[],
                None,
                Some(ObjectMotion {
                    id: DomainId(2),
                    start: Position([1_000_000., -10., 0.]),
                    player_cm: [x, 10., 0.],
                    occupants: &mut std::iter::empty(),
                }),
            )
        };
        assert_eq!(
            pickup(999_999.99).unwrap_err().to_string(),
            "network.shared_object_bounds[0] blocks shared object reach"
        );
        pickup(999_999.95).unwrap();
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
                None,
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
                Position([18., 10., 0.]),
                [12, 8, 7],
                Obstacle::Player(VerticalSpan::point([-0.98, y, 0.]), None),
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
        let pickup = |x, y| {
            check_bounds(
                &bounds,
                &[Position([1., -1., 0.]), Position([-3., -6., 0.])],
                &[],
                None,
                Some(ObjectMotion {
                    id: DomainId(2),
                    start: Position([-2., -6., 0.]),
                    player_cm: [x, y, 0.],
                    occupants: &mut std::iter::empty(),
                }),
            )
        };
        // The pickup line y = 3x touches the bench at (0, 0).
        // At x = 0.22 only the reported path touches.
        for (x, y) in [(0.26, 0.78), (0.22, 0.66)] {
            assert_eq!(
                pickup(x, y).unwrap_err().to_string(),
                "network.shared_object_bounds[0] blocks shared object reach"
            );
            pickup(x, y + 0.01).unwrap();
        }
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
                None,
                Some(ObjectMotion {
                    id: DomainId(2),
                    start: Position([-5., 0., 0.]),
                    player_cm: [x, 0., 0.],
                    occupants: &mut std::iter::empty(),
                }),
            )
            .is_ok()
        };
        // Raw reach distinguishes even points that project to one f32.
        // The complete pickup also requires the projected path to clear.
        let raw = |x| clears_player_path(&bounds[0], Position([0.; 3]), [-5., 0., 0.], [x, 0., 0.]);
        assert!(raw(-1.0 - 1e-8));
        assert!(!raw(-1.0));
        assert!(!raw(-1.0 + 1e-8));
        assert!(clear(-1.01));
        assert!(!clear(-1.0 - 1e-8));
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
                None,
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
