//! EXPERIMENTAL, both default off: a player's accepted move location saved
//! into their checkpoint (`network.checkpoint_saved_locations`) and a
//! returning player's early pawn moved to its stored location by a movement
//! correction (`network.checkpoint_location_correction`).
//!
//! Saving takes the session location F-1128 already accepted (no base, a
//! movement mode, finite, inside the world bound, within the session travel
//! budget), requires walks to clear the live declared boxes,
//! checks the return against the live boxes again at save and retry,
//! and commits through the ordinary checkpoint edit rules
//! ([`save_location_batch`]): at a staged authored leave just
//! before its cut-off, on an orderly authenticated control close, lab-wide
//! every [`LOCATION_SAVE_INTERVAL`], and when the network owner is torn down.
//! The original persists the owner's reported position at save (F-1135).
//!
//! A session saves only while its live pawn's position descends from the
//! stored one: its checkpoint was new at this join, or the stored location
//! matched where the pawn opened (or the gated pawn opened at it), or a
//! relocation to it was applied. A returning session whose stored location
//! was left unapplied, whose relocation is pending, failed or was refused
//! never saves, so that location survives for the next join; each such save
//! is counted `withheld`.
//!
//! Relocation answers the newest client move after the checkpoint is bound
//! with one unreliable field-30 correction carrying that move's timestamp, the
//! stored location raised by the saved-location clearance (F-1139), zero
//! velocity and mode Falling, and nothing else, as the original's placement
//! correction (F-1134, F-1132; layout F-1204). While it is pending no move is
//! acknowledged as good, stored or speed-checked. A world move near the target
//! applies it only if both paths from the target to the reported and
//! simulation positions clear all declared boxes. A bounded number of lost
//! corrections or a bounded time gives it up,
//! counted, leaving the pawn where its client reports it. The
//! frozen-movement release waits for it, at most [`RELOCATION_RELEASE_HOLD`]
//! past its due time (F-1134: correction first, unfreeze after). Unqualified
//! with a stock client.
use super::super::character_move::{
    MOVEMENT_MODE_FALLING, MOVEMENT_MODE_NONE, MOVEMENT_MODE_WALKING, MoveCorrection,
    PACKED_MOVEMENT_MODE_GROUND_BIT, compose_move_correction_block, is_packed_movement_mode,
    move_response_codec,
};
use super::super::session_open::quantize_spawn_vector;
use super::*;
use crate::native_player_runtime::{
    LocationSave, LocationSaveOutcome, SharedObjectMove, retry_location_batch, save_location_batch,
};
use crate::network::shared_objects::{MoveView, VerticalSpan};
use crate::spawn_placement::saved_location_target;

/// Lab-wide interval between authored periodic location saves. A timeout or
/// ineligible close leaves the last checkpointed location in place.
pub const LOCATION_SAVE_INTERVAL: Duration = Duration::from_secs(10);
/// Shortest interval between two corrections of one relocation: room for
/// the client's answer to the previous one to arrive. Authored.
pub const RELOCATION_RESEND_INTERVAL: Duration = Duration::from_secs(1);
/// Corrections one relocation sends before it gives up. Authored.
pub const MAX_RELOCATION_CORRECTIONS: u8 = 5;
/// Longest a relocation stays pending after its checkpoint is bound,
/// whether or not moves arrive. Authored.
pub const RELOCATION_TIMEOUT: Duration = Duration::from_secs(30);
/// How close a client move must be to the target to apply the relocation:
/// the 50 cm clearance plus about 0.7 s of free fall. Authored.
pub const RELOCATION_TOLERANCE_CM: f64 = 300.0;
/// Longest the frozen-movement release waits, past its due time, for a
/// pending relocation. Authored.
pub const RELOCATION_RELEASE_HOLD: Duration = Duration::from_secs(5);

/// Saved checkpoint locations ([`PeerLab::enable_checkpoint_saved_locations`]);
/// counts only, never locations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SavedLocationCounts {
    /// Checkpoint edits that stored a new session location.
    pub saved: u64,
    /// Of those, the ones taken for a staged authored leave before its cut-off.
    pub saved_at_leave: u64,
    /// Save passes in which the registry refused an eligible session's save
    /// (no activated attachment, a leave already cut off, a failed checkpoint
    /// writer, obstructed return, invalid edit or failed world preflight).
    /// The player's committed checkpoint is unchanged.
    /// A pass is a periodic run, an orderly control close, a leave cut-off or
    /// the teardown flush, so one session can add several.
    pub refused: u64,
    /// Save passes in which an eligible session's save was never offered
    /// because its pawn's position does not descend from the stored location
    /// (left unapplied, a relocation pending, failed or refused); the stored
    /// one is kept. Counted per pass, not per session.
    pub withheld: u64,
}

/// Live relocations ([`PeerLab::enable_checkpoint_location_correction`]);
/// counts only, never locations or timestamps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CheckpointRelocationCounts {
    /// Returning players whose stored location differed from their opened
    /// pawn and was within the placement bound.
    pub started: u64,
    /// Corrections sent unreliable, first sends and resends.
    pub corrections_sent: u64,
    /// Held back by drainable transport pressure until ACK/NAK progress.
    pub corrections_deferred: u64,
    /// Composition or framing refusals that cannot drain (each gives the
    /// relocation up).
    pub correction_errors: u64,
    /// A client move within [`RELOCATION_TOLERANCE_CM`] of the target
    /// cleared the declared boxes after a correction and before the deadline.
    pub applied: u64,
    /// Given up (attempts, time or an error); also counted in
    /// `checkpoint_locations_unapplied`.
    pub failed: u64,
    /// World moves withheld while a correction was pending.
    pub moves_held: u64,
    /// Held moves within tolerance that failed the landing clearance check.
    pub landings_blocked: u64,
    /// Relocations pending now.
    pub pending: usize,
    /// Frozen-movement releases due now but held for a pending relocation.
    pub releases_held: usize,
}

/// One session's pending relocation; fixed size, dropped with the session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Relocation {
    /// Reserve the original landing point even when the target is mid-air.
    stored: [f32; 3],
    /// The stored location raised by the saved-location clearance (F-1139).
    pub(super) target: [f32; 3],
    /// When the checkpoint was bound and the relocation became pending.
    pub(super) since: Instant,
    /// A client move arrived since then, or since the last correction.
    pub(super) due: bool,
    /// Corrections sent so far.
    pub(super) sent: u8,
    pub(super) last_sent_at: Option<Instant>,
}

impl Relocation {
    pub(super) fn pending(stored: [f32; 3], target: [f32; 3], since: Instant) -> Self {
        Self {
            stored,
            target,
            since,
            due: false,
            sent: 0,
            last_sent_at: None,
        }
    }

    /// Receive runs before the retry pass. Both must enforce the same deadline.
    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= RELOCATION_TIMEOUT
    }

    /// Whether a frozen-movement release due at `due_at` is still held.
    fn holds_release(due_at: Option<Instant>, now: Instant) -> bool {
        due_at.is_some_and(|due| now < due + RELOCATION_RELEASE_HOLD)
    }
}

/// Whether `entry`'s frozen-movement release, due at `due_at`, waits for its
/// pending relocation at `now` (always false without one).
pub(super) fn release_held(entry: &PeerEntry, now: Instant) -> bool {
    entry.pawn_moves.relocation.is_some()
        && Relocation::holds_release(entry.frozen_release.due_at, now)
}

/// Borrow the live layout only for the current receive or reservation pass.
/// A lab with pinned bounds cannot establish clearance without its world.
#[derive(Clone, Copy)]
pub(super) struct MovePolicy<'w> {
    pub(super) share_slack: bool,
    pub(super) correct_refused: bool,
    bounds_required: bool,
    world: Option<&'w bevy::prelude::World>,
    /// Override the live boxes for a location save, object move or door closure.
    view: Option<MoveView<'w>>,
}

impl MovePolicy<'_> {
    pub(super) fn may_correct(self, entry: &PeerEntry) -> bool {
        use super::super::pawn_open::character_state_handle as h;
        if entry.admission.state != ClientLoginState::Joined
            || !entry.profiles.finalised
            || entry.character_slot.is_none_or(|slot| slot < 0)
            || entry.character_slot != entry.profiles.character_slot
            || entry.leave_started()
            || entry.pending_pawn_restore.is_some()
        {
            return false;
        }
        // The cached projection can lag both death and a leave requested
        // directly through the registry.
        if let Some(epoch) = entry.checkpoint_epoch {
            return eligible_checkpoint(entry).is_some()
                && entry.auth_identity.is_some()
                && self
                    .world
                    .and_then(|w| w.get_resource::<PlayerRegistry>())
                    .is_some_and(|registry| {
                        registry.is_activated(epoch)
                            && !registry.is_leaving(epoch)
                            && registry
                                .projection(epoch)
                                .is_some_and(|p| p.checkpoint.vitals.health > 0)
                    });
        }
        entry.pawn_character_state.as_ref().is_some_and(|state| {
            matches!(state.get(&h::HEALTH), Some(RepValue::Int(1..)))
                && matches!(
                    state.get(&h::CURRENT_ALIVE_STATE),
                    None | Some(RepValue::Enum(0))
                )
        })
    }

    pub(super) fn walk_correction(
        self,
        entry: &PeerEntry,
        timestamp: f32,
        now: Instant,
    ) -> Option<MoveCorrection> {
        let moves = &entry.pawn_moves;
        let (location, mode) = match moves.location {
            Some((p, _)) => (p.map(|v| v as f32), moves.accepted_mode),
            None => (entry.placement?.location, None),
        };
        // Check the exact floats field 30 will carry, against the layout at send.
        let point = location.map(f64::from);
        check_move_location(None, point, now).ok()?;
        // A client can report a mode that a correction cannot carry.
        (mode.is_none_or(is_packed_movement_mode)
            && self.may_correct(entry)
            && self.clears(&[VerticalSpan::point(point)]))
        .then_some(MoveCorrection {
            timestamp,
            location,
            velocity: [0.; 3],
            rotation: None,
            base: None,
            bone: None,
            mode,
            base_relative: false,
            root_motion: None,
        })
    }

    fn clears(self, spans: &[VerticalSpan]) -> bool {
        !self.bounds_required
            || self.world.is_some_and(|world| {
                crate::network::shared_objects::clears_player_spans(world, spans, self.view)
            })
    }

    /// None means there is no representable correction target.
    fn clears_drop(self, stored: [f32; 3]) -> Option<bool> {
        saved_location_target(stored)
            .map(|target| self.clears(&[VerticalSpan::correction(stored, target[2])]))
    }

    pub(super) fn clears_opening(self, point: [f32; 3]) -> bool {
        !self.bounds_required
            || quantize_spawn_vector(point).is_ok_and(|packed| {
                let capsule = self
                    .world
                    .and_then(crate::simulation::shared_object_declaration)
                    .and_then(|layout| layout.body?.step_height_cm)
                    .is_some();
                let points = [
                    point.map(f64::from),
                    packed.decode().map(f64::from),
                    packed.encoded_cm(),
                ];
                self.clears(&points.map(VerticalSpan::point)[..if capsule { 3 } else { 2 }])
            })
    }

    #[cfg(test)]
    fn clears_walk(
        self,
        previous: Option<[f64; 3]>,
        opening: Option<Placement>,
        end: [f64; 3],
    ) -> bool {
        self.clears_move(previous, opening, end, MOVEMENT_MODE_WALKING)
    }

    /// Check the reported segment and the segment the simulation sees.
    /// Default openings anchor collision even though they grant no reach
    /// and do not start the speed check.
    pub(super) fn clears_move(
        self,
        previous: Option<[f64; 3]>,
        opening: Option<Placement>,
        end: [f64; 3],
        mode: u8,
    ) -> bool {
        if !self.bounds_required {
            return true;
        }
        let Some(world) = self.world else {
            return false;
        };
        let projected = |point: [f64; 3]| point.map(|v| f64::from(v as f32));
        use crate::network::shared_objects::{Detour, clears_player_paths};
        let detour = match mode & !PACKED_MOVEMENT_MODE_GROUND_BIT {
            MOVEMENT_MODE_WALKING => Detour::Step,
            MOVEMENT_MODE_FALLING => Detour::Drop,
            _ => Detour::None,
        };
        if let Some(start) = previous {
            return clears_player_paths(
                world,
                &[(start, end), (projected(start), projected(end))],
                detour,
            );
        }
        let Some(point) = opening.map(|p| p.location) else {
            return false;
        };
        let Ok(packed) = quantize_spawn_vector(point) else {
            return false;
        };
        // The raw distance anchor, encoded tenths and decoded f32 start
        // can each give a different path across a corner.
        let raw = point.map(f64::from);
        let encoded = packed.encoded_cm();
        let decoded = packed.decode().map(f64::from);
        let live_end = projected(end);
        clears_player_paths(
            world,
            &[
                (encoded, end),
                (encoded, live_end),
                (decoded, end),
                (decoded, live_end),
                (raw, end),
                (raw, live_end),
            ],
            detour,
        )
    }
}

/// A world move can apply a pending relocation after a correction is sent
/// and before the deadline. The reported location must pass the world checks
/// and be within [`RELOCATION_TOLERANCE_CM`] of the target. Both paths
/// from the target to the reply must clear the declared boxes.
/// F-1128's bounds resume there. Other pending moves are held without storing
/// them or checking the speed of the jump to the target.
pub(super) fn relocating_move(
    state: &mut PawnMoves,
    stats: &mut PeerLabStats,
    location: [f64; 3],
    now: Instant,
    policy: MovePolicy<'_>,
) {
    let Some(relocation) = state.relocation else {
        return;
    };
    let distance = location
        .iter()
        .zip(relocation.target.map(f64::from))
        .map(|(from, to)| (to - from) * (to - from))
        .sum::<f64>()
        .sqrt();
    if relocation.sent > 0
        && !relocation.expired(now)
        && check_move_location(None, location, now).is_ok()
        && distance <= RELOCATION_TOLERANCE_CM
    {
        // The correction teleports to the target. The reply can already
        // include movement away from it, including part of a fall.
        if !policy.clears_move(
            Some(relocation.target.map(f64::from)),
            None,
            location,
            // A reply gets no detour, whatever mode it reports.
            MOVEMENT_MODE_NONE,
        ) {
            bump(&mut stats.checkpoint_relocation.landings_blocked);
            bump(&mut stats.checkpoint_relocation.moves_held);
            return;
        }
        state.relocation = None;
        // The pawn reached the correction tolerance, possibly still falling.
        state.saves_location = true;
        state.location = Some((location, now));
        state.remaining_slack_cm = None;
        state.counts.positions_accepted = state.counts.positions_accepted.saturating_add(1);
        bump(&mut stats.pawn_move_positions_accepted);
        bump(&mut stats.checkpoint_relocation.applied);
    } else {
        bump(&mut stats.checkpoint_relocation.moves_held);
    }
}

/// What one session offers a save pass.
enum Offer {
    /// Not eligible: unauthenticated, not joined or activated, or no
    /// accepted location yet.
    Nothing,
    /// Eligible, but its pawn's position does not descend from the stored
    /// location (`PawnMoves::saves_location`): counted `withheld`.
    Withheld,
    Save(LocationSave),
}

/// Authenticated, joined session with an active checkpoint and matching slot.
pub(super) fn eligible_checkpoint(entry: &PeerEntry) -> Option<(u64, i32)> {
    if !(entry.auth_accepted
        && entry.auth_request.is_some()
        && entry.admission.state == ClientLoginState::Joined
        && entry.checkpoint_active)
    {
        return None;
    }
    let slot = entry.profiles.character_slot?;
    if entry.character_slot != Some(slot) {
        return None;
    }
    Some((entry.checkpoint_epoch?, slot))
}

fn eligible_location(entry: &PeerEntry) -> Option<(u64, [f64; 3], i32)> {
    let (epoch, slot) = eligible_checkpoint(entry)?;
    Some((epoch, entry.pawn_moves.location?.0, slot))
}

/// The save one session offers, withheld unless its pawn's position descends
/// from the stored location, never while a relocation is pending.
fn location_save(entry: &PeerEntry) -> Offer {
    if entry.held_for_departure() {
        return Offer::Nothing;
    }
    let save = (|| {
        let (epoch, location_cm, slot) = eligible_location(entry)?;
        let identity = entry.auth_identity?;
        Some(LocationSave {
            key: PlayerKey::new(identity, slot).ok()?,
            epoch,
            location_cm,
        })
    })();
    match save {
        None => Offer::Nothing,
        Some(_) if !entry.pawn_moves.saves_location || entry.pawn_moves.relocation.is_some() => {
            Offer::Withheld
        }
        Some(save) => Offer::Save(save),
    }
}

/// One offer from a session whose transport has already been removed.
pub(super) struct ClosedLocation {
    pub(super) request_id: u64,
    expires_at: u64,
    offer: Offer,
}

impl ClosedLocation {
    pub(super) fn from_peer(entry: &PeerEntry) -> Option<Self> {
        if entry
            .controller_leave
            .as_ref()
            .is_some_and(controller_leave::Operation::blocks_close_location)
        {
            return None;
        }
        let offer = location_save(entry);
        if matches!(offer, Offer::Nothing) {
            return None;
        }
        Some(Self {
            request_id: entry.auth_request?,
            expires_at: entry.auth_ticket_expires_at?,
            offer,
        })
    }

    pub(super) fn epoch(&self) -> Option<u64> {
        match self.offer {
            Offer::Save(save) => Some(save.epoch),
            _ => None,
        }
    }
}

impl PeerLab {
    pub(super) fn move_policy<'w>(
        &self,
        world: Option<&'w bevy::prelude::World>,
    ) -> MovePolicy<'w> {
        MovePolicy {
            correct_refused: self.refused_walk_correction,
            share_slack: self.authoritative_movement
                || self.checkpoint_saved_locations
                || self.remote_player_pawns,
            bounds_required: self.spawn_points_pinned,
            world,
            view: None,
        }
    }

    pub(super) fn clears_correction(
        &self,
        policy: MovePolicy<'_>,
        stored: [f32; 3],
        opening: Placement,
    ) -> bool {
        // The reply can apply the correction while the pawn is still falling.
        // Check the full drop now, before normal movement resumes.
        !self.checkpoint_location_correction
            || stored == opening.location
            // Existing saves without a target still admit at the opening.
            || policy.clears_drop(stored).unwrap_or(true)
    }

    /// A closed pawn no longer protects its position from a moving object.
    /// Recheck both the report and the simulation point, then the actual
    /// opening or correction the next join would use.
    fn clears_location_save(&self, world: &bevy::prelude::World, point: [f64; 3]) -> bool {
        let policy = MovePolicy {
            view: Some(MoveView::Saving),
            ..self.move_policy(Some(world))
        };
        if !policy.bounds_required {
            return crate::simulation::shared_object_declaration(world)
                .is_none_or(|layout| layout.bounds.is_empty());
        }
        let stored = point.map(|v| v as f32);
        if !policy.clears(&[point, stored.map(f64::from)].map(VerticalSpan::point)) {
            return false;
        }
        self.clears_checkpoint_return(policy, stored)
    }

    pub(super) fn clears_checkpoint_return(
        &self,
        policy: MovePolicy<'_>,
        stored: [f32; 3],
    ) -> bool {
        if !self.checkpoint_early_pawn {
            return policy.clears_opening(stored);
        }

        // Without correction a differing point stays unapplied. Keep it only
        // if identity-first entry or a later correction can restore it. With
        // correction enabled the actual drop must work.
        if (!self.checkpoint_location_correction && policy.clears_opening(stored))
            || policy.clears_drop(stored).unwrap_or(false)
        {
            return true;
        }
        // Otherwise every opening must match. A restart resets the
        // round-robin cursor and other players may join first. A blocked
        // opening stops any return through it whatever is saved, so it
        // cannot favor an older position.
        if self.spawn.point_count() == 0 {
            return self.default_spawn_location() == Some(stored);
        }
        self.spawn
            .configured_placements()
            .all(|opening| opening.location == stored)
    }

    /// The saved opening and the correction drop. A route the current modes
    /// never use counts as clear.
    fn clears_return_routes(&self, policy: MovePolicy<'_>, stored: [f32; 3]) -> [bool; 2] {
        [
            self.checkpoint_location_correction || policy.clears_opening(stored),
            !self.checkpoint_early_pawn || policy.clears_drop(stored).unwrap_or(false),
        ]
    }

    /// Only the destination persists. Allow crossing unused return paths,
    /// and let players move boxes clear of already obstructed legacy saves.
    pub(crate) fn preserves_player_returns(
        &self,
        world: &bevy::prelude::World,
        request: &SharedObjectMove,
    ) -> bool {
        let Some(registry) = world.get_resource::<PlayerRegistry>() else {
            return false;
        };
        let policy = self.move_policy(Some(world));
        let view = |at_destination, alone| MovePolicy {
            view: Some(MoveView::Motion {
                request,
                at_destination,
                alone,
            }),
            ..policy
        };
        let after = view(true, false);
        // The return must still work after the move. If other boxes block
        // it, the moved box must not newly obstruct either route, or
        // clearing them would no longer restore it.
        let preserves = |stored| {
            self.clears_checkpoint_return(after, stored)
                || self
                    .clears_return_routes(view(true, true), stored)
                    .into_iter()
                    .zip(self.clears_return_routes(view(false, true), stored))
                    .all(|(after, before)| after || !before)
        };
        // check_bounds protects configured points. An early pawn also
        // depends on the default when no points were configured.
        if self.checkpoint_early_pawn && self.spawn.point_count() == 0 {
            let Some(default) = self.default_spawn_location() else {
                return false;
            };
            // Two boxes can press on one body, so judge the moved box alone.
            if !view(true, true).clears_opening(default)
                && view(false, true).clears_opening(default)
            {
                return false;
            }
        }
        policy.bounds_required
            && self
                .peers
                .values()
                .filter_map(|entry| entry.checkpoint_epoch)
                .all(|epoch| {
                    // The peer's cached projection can predate a save. The registry
                    // also sees reservations that have yet to activate.
                    registry.projection(epoch).is_some_and(|projection| {
                        let stored = projection.checkpoint.location_cm.map(|v| v as f32);
                        preserves(stored)
                    })
                })
    }

    pub(crate) fn door_returns_clear(
        &self,
        world: &bevy::prelude::World,
        faces: &crate::network::shared_objects::ClearanceFaces,
    ) -> bool {
        let Some(registry) = world.get_resource::<PlayerRegistry>() else {
            return false;
        };
        let view = |alone| MovePolicy {
            view: Some(MoveView::Closing { faces, alone }),
            ..self.move_policy(Some(world))
        };
        let door = view(true);
        let after = view(false);
        // Most returns are nowhere near this door. Recheck the whole
        // layout only when closing would obstruct a possible route.
        let clear = |point: [f64; 3]| {
            let stored = point.map(|v| v as f32);
            // As at admission, a historical position above the correction
            // ceiling has no drop. Its opening must still be safe.
            if self.checkpoint_early_pawn && saved_location_target(stored).is_none() {
                return door.clears_opening(stored);
            }
            self.clears_return_routes(door, stored) == [true, true]
                || self.clears_checkpoint_return(after, stored)
        };
        door.bounds_required
            && (!self.checkpoint_early_pawn
                || self.spawn.point_count() != 0
                || self
                    .default_spawn_location()
                    .is_some_and(|point| door.clears_opening(point)))
            // A placed early pawn without a reservation has no record
            // yet. Preserve the opening and return required at reservation.
            && (!self.checkpoint_early_pawn || self.peers.values()
                .filter(|entry| entry.checkpoint_epoch.is_none())
                .filter_map(|entry| entry.placement)
                .all(|p| door.clears_opening(p.location) && clear(p.location.map(f64::from))))
            && registry.door_return_points().all(clear)
            && self
                .closed_locations
                .iter()
                .all(|closed| match closed.offer {
                    Offer::Save(save) => clear(save.location_cm),
                    _ => true,
                })
    }

    fn save_player_locations(
        &self,
        world: &mut bevy::prelude::World,
        saves: &[LocationSave],
        close_count: usize,
    ) -> Result<Vec<LocationSaveOutcome>> {
        save_location_batch(world, saves, close_count, |world, point| {
            self.clears_location_save(world, point)
        })
    }

    /// The caller has just reconciled authentication. Require a completed
    /// join and an accepted move eligible for checkpoint capture, including
    /// any required correction. Never fall back to a spawn or stored pose.
    pub(crate) fn interaction_location(&self, key: PlayerKey, epoch: u64) -> Option<[f64; 3]> {
        if !self.authoritative_movement {
            return None;
        }
        let entry = self
            .peers
            .values()
            .find(|peer| peer.checkpoint_epoch == Some(epoch))?;
        // Only configured and saved openings limit the first move's
        // distance. Clearance alone cannot establish reach.
        entry.pawn_moves.placement?;
        let Offer::Save(save) = location_save(entry) else {
            return None;
        };
        (save.key == key && self.remote_ready(entry)).then_some(save.location_cm)
    }

    /// Reserve the resolved opening, encoded tenths and decoded f32 point
    /// until the first accepted move, then its position even if unsaved.
    /// Protect the vertical drop from the raised target while pending.
    /// Neither a correction target nor a staged leave grants interaction rights.
    pub(crate) fn occupied_spans(&self) -> impl Iterator<Item = VerticalSpan> + '_ {
        self.peers
            .values()
            // An early pawn can walk before identification. Protect it
            // from the committed opening, without granting reach or saving.
            .filter(|entry| entry.checkpoint_epoch.is_some() || self.checkpoint_early_pawn)
            .flat_map(|entry| {
                let moves = &entry.pawn_moves;
                let opening = entry.placement.filter(|_| moves.location.is_none());
                // Reserve the encoded point even before the pawn opens.
                // Rounding to tenths can put it on a face the raw point clears.
                let packed = opening.and_then(|p| quantize_spawn_vector(p.location).ok());
                let at = moves
                    .location
                    .map(|(at, _)| at)
                    .or_else(|| opening.map(|p| p.location.map(f64::from)));
                let decoded = packed
                    .map(|p| p.decode().map(f64::from))
                    .filter(|&p| Some(p) != at);
                let encoded = packed
                    .map(|p| p.encoded_cm())
                    .filter(|&p| Some(p) != at && Some(p) != decoded);
                // At large coordinates a hundredth can disappear when the
                // accepted position becomes a Bevy transform on a box face.
                let live = moves.location.and_then(|(point, _)| {
                    let projected = point.map(|v| f64::from(v as f32));
                    (projected != point).then_some(projected)
                });
                let pending = moves
                    .relocation
                    .map(|r| VerticalSpan::correction(r.stored, r.target[2]));
                let rounded = decoded.into_iter().chain(encoded).chain(live);
                at.into_iter()
                    .map(VerticalSpan::point)
                    .chain(rounded.map(VerticalSpan::rounded))
                    .chain(pending)
            })
    }

    /// Apply accepted session locations to live server-owned Bevy entities.
    ///
    /// Epochs are allocated by this lab and are never reused while
    /// an attachment is live. Entities carry no `DomainId`, so this session
    /// state is excluded from native snapshot capture. A failed or detached
    /// session removes its entity on the next poll.
    pub(super) fn bridge_authoritative_movement(&mut self, world: &mut bevy::prelude::World) {
        if !self.authoritative_movement {
            return;
        }
        let mut live = std::collections::BTreeMap::new();
        for entry in self.peers.values() {
            if let Some((epoch, location, _)) = eligible_location(entry) {
                live.insert(epoch, location.map(|component| component as f32));
            }
        }

        let mut entities = std::collections::BTreeMap::new();
        {
            let mut query = world.query::<(
                bevy::prelude::Entity,
                &crate::simulation::PlayerEpoch,
                &crate::simulation::Position,
            )>();
            for (entity, epoch, position) in query.iter(world) {
                entities.insert(epoch.0, (entity, position.0));
            }
        }

        for (epoch, location) in &live {
            if let Some((entity, current)) = entities.get(epoch) {
                if current != location {
                    world
                        .entity_mut(*entity)
                        .insert(crate::simulation::Position(*location));
                }
            } else {
                world.spawn((
                    crate::simulation::PlayerEpoch(*epoch),
                    crate::simulation::Position(*location),
                ));
            }
        }
        for (epoch, (entity, _)) in entities {
            if !live.contains_key(&epoch) {
                world.despawn(entity);
            }
        }
    }

    /// EXPERIMENTAL, default off (`network.checkpoint_saved_locations`). Save
    /// each activated player's last accepted move location (F-1128) as their
    /// checkpoint's location: before a staged authored leave's cut-off,
    /// on an orderly authenticated control close, every
    /// [`LOCATION_SAVE_INTERVAL`] and at teardown
    /// ([`Self::bridge_saved_locations`]), only while the pawn's position
    /// descends from the stored one (module docs). Requires player
    /// checkpoints and pawn move acknowledgements, before peers; the private
    /// leave proof refuses it. Session behaviour only: no player input,
    /// digest or schema changes.
    pub fn enable_checkpoint_saved_locations(&mut self) -> Result<()> {
        ensure!(
            self.peers.is_empty() && self.peak_peers == 0,
            "saved checkpoint locations must precede peers"
        );
        ensure!(
            self.private_leave_proof.is_none(),
            "the private leave proof refuses saved checkpoint locations"
        );
        ensure!(
            self.checkpoint_initial_vitals.is_some(),
            "saved checkpoint locations require player checkpoints"
        );
        ensure!(
            self.pawn_move_acks,
            "saved checkpoint locations require pawn move acknowledgements"
        );
        self.checkpoint_saved_locations = true;
        Ok(())
    }

    /// Whether accepted move locations are saved into checkpoints.
    pub fn has_checkpoint_saved_locations(&self) -> bool {
        self.checkpoint_saved_locations
    }

    /// EXPERIMENTAL, default off (`network.checkpoint_location_correction`).
    /// With the early checkpoint pawn, a returning player whose stored
    /// location differs from where the pawn opened is moved there by a
    /// movement correction (module docs) instead of being counted in
    /// `checkpoint_locations_unapplied`. Requires the early pawn and pawn move
    /// acknowledgements, before peers; the private leave proof refuses it.
    pub fn enable_checkpoint_location_correction(&mut self) -> Result<()> {
        ensure!(
            self.peers.is_empty() && self.peak_peers == 0,
            "checkpoint location correction must precede peers"
        );
        // Named before the early pawn, which the proof also refuses.
        ensure!(
            self.private_leave_proof.is_none(),
            "the private leave proof refuses checkpoint location correction"
        );
        ensure!(
            self.checkpoint_early_pawn,
            "checkpoint location correction requires the early checkpoint pawn"
        );
        ensure!(
            self.pawn_move_acks,
            "checkpoint location correction requires pawn move acknowledgements"
        );
        self.checkpoint_location_correction = true;
        Ok(())
    }

    /// Whether a returning early pawn is moved by a correction.
    pub fn has_checkpoint_location_correction(&self) -> bool {
        self.checkpoint_location_correction
    }

    /// One saved-location pass at an exclusive world boundary, after the
    /// poll and before the authored leave bridge, so a leave staged in this
    /// poll is cut off with the location it carries. No-op when off.
    pub fn bridge_saved_locations(&mut self, world: &mut bevy::prelude::World) {
        self.save_locations(world, Instant::now(), false);
    }

    /// Commit every session's latest location now (teardown).
    pub(crate) fn flush_saved_locations(&mut self, world: &mut bevy::prelude::World) {
        self.save_locations(world, Instant::now(), true);
    }

    /// Collect at most one save per eligible session: every session when the
    /// periodic interval has passed (or `flush`), otherwise only orderly closed
    /// sessions and those with a staged leave not yet cut off. The leave
    /// bridge that follows in the same poll either cuts that leave off or,
    /// refused, drops it (`bridge_controller_leaves`), so one staged leave
    /// gets one such save; only the periodic pass repeats.
    pub(super) fn save_locations(
        &mut self,
        world: &mut bevy::prelude::World,
        now: Instant,
        flush: bool,
    ) {
        if !self.checkpoint_saved_locations || self.checkpoint_initial_vitals.is_none() {
            return;
        }
        if crate::network::authored_clock_runtime_health(world).is_err()
            || crate::native_player_runtime::consumption_runtime_health(world).is_err()
        {
            self.closed_locations.clear();
            return;
        }
        if self.authored_controller_leave.is_some()
            && let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>()
        {
            self.prepare_controller_leaves(&mut registry, now);
        }
        let leaving = |entry: &PeerEntry| {
            entry
                .controller_leave
                .as_ref()
                .is_some_and(controller_leave::Operation::awaiting_cutoff)
        };
        let periodic = flush
            || self
                .last_location_save_at
                .is_none_or(|at| now.saturating_duration_since(at) >= LOCATION_SAVE_INTERVAL);
        // Nothing due: no registry work at all on this pass.
        if !periodic && self.closed_locations.is_empty() && !self.peers.values().any(leaving) {
            return;
        }
        let closed_locations = {
            let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() else {
                self.closed_locations.clear();
                return;
            };
            // Drain auth outcomes before detaching unowned epochs. Retain the
            // remaining offers' attachments only through this transaction.
            self.poll_authentication();
            let closed_locations = std::mem::take(&mut self.closed_locations);
            self.reconcile_player_attachments(
                &mut registry,
                closed_locations.iter().filter_map(ClosedLocation::epoch),
            );
            closed_locations
        };
        if periodic {
            self.last_location_save_at = Some(now);
            let (saved, refused) = retry_location_batch(world, |world, point| {
                self.clears_location_save(world, point)
            });
            let counts = &mut self.stats.checkpoint_saved_locations;
            counts.saved = counts.saved.saturating_add(saved);
            counts.refused = counts.refused.saturating_add(refused);
        }
        let mut addresses: Vec<_> = self.peers.keys().copied().collect();
        addresses.sort_unstable();
        let mut saves = Vec::new();
        let mut at_leave = Vec::new();
        let counts = &mut self.stats.checkpoint_saved_locations;
        if !closed_locations.is_empty()
            && self
                .authenticator
                .as_ref()
                .is_some_and(AuthClient::is_available)
            && let Ok(now) = std::time::UNIX_EPOCH.elapsed()
        {
            for closed in &closed_locations {
                if now.as_secs() >= closed.expires_at {
                    continue;
                }
                match closed.offer {
                    Offer::Nothing => {}
                    Offer::Withheld => bump(&mut counts.withheld),
                    Offer::Save(save) => {
                        saves.push(save);
                        at_leave.push(false);
                    }
                }
            }
        }
        let close_saves = saves.len();
        for address in addresses {
            let entry = &self.peers[&address];
            let leaving = leaving(entry);
            if !(periodic || leaving) {
                continue;
            }
            match location_save(entry) {
                Offer::Nothing => {}
                Offer::Withheld => bump(&mut counts.withheld),
                Offer::Save(save) => {
                    saves.push(save);
                    at_leave.push(leaving);
                }
            }
        }
        let outcomes =
            (!saves.is_empty()).then(|| self.save_player_locations(world, &saves, close_saves));
        if !closed_locations.is_empty() {
            let mut registry = world.resource_mut::<PlayerRegistry>();
            for epoch in closed_locations.iter().filter_map(ClosedLocation::epoch) {
                registry.detach(epoch);
            }
        }
        let Some(outcomes) = outcomes else { return };
        let counts = &mut self.stats.checkpoint_saved_locations;
        match outcomes {
            Ok(outcomes) => {
                // A periodic pass may already have copied the final location
                // into memory while the durable snapshot still predates it.
                let close_needs_write = outcomes
                    .iter()
                    .take(close_saves)
                    .any(|outcome| *outcome != LocationSaveOutcome::Refused);
                for (outcome, leaving) in outcomes.into_iter().zip(at_leave) {
                    match outcome {
                        LocationSaveOutcome::Saved => {
                            bump(&mut counts.saved);
                            if leaving {
                                bump(&mut counts.saved_at_leave);
                            }
                        }
                        LocationSaveOutcome::Unchanged => {}
                        LocationSaveOutcome::Refused | LocationSaveOutcome::Blocked => {
                            bump(&mut counts.refused)
                        }
                    }
                }
                if close_needs_write {
                    world
                        .resource_mut::<PlayerRegistry>()
                        .request_orderly_close_save();
                }
            }
            Err(_) => {
                counts.refused = counts.refused.saturating_add(saves.len() as u64);
            }
        }
    }

    /// At the early pawn's reservation, a returning player's stored location
    /// `stored` differs from where the pawn opened: start its relocation, or
    /// count it unapplied (option off, or a target outside the bound).
    pub(super) fn start_relocation(
        &mut self,
        stored: [f32; 3],
        now: Instant,
    ) -> Option<Relocation> {
        let target = self
            .checkpoint_location_correction
            .then(|| saved_location_target(stored))
            .flatten();
        match target {
            Some(target) => {
                bump(&mut self.stats.checkpoint_relocation.started);
                Some(Relocation::pending(stored, target, now))
            }
            None => {
                bump(&mut self.stats.checkpoint_locations_unapplied);
                None
            }
        }
    }

    /// The relocation part of the move response pass ([`Self::retry_pawn_move_responses`]):
    /// sessions due a correction under the acknowledgement's own preconditions
    /// (a new move, the pawn channel open and settled, no transport deferral,
    /// [`MOVE_ACK_INTERVAL`] since the last acknowledgement) and
    /// [`RELOCATION_RESEND_INTERVAL`] since the last correction; and sessions
    /// whose relocation ran out of time or attempts.
    pub(super) fn retry_relocations(&mut self, channel: u32, now: Instant) {
        if !self.checkpoint_location_correction {
            return;
        }
        let mut corrections = Vec::new();
        let mut exhausted = Vec::new();
        for (address, entry) in &self.peers {
            if entry.held_for_departure() {
                continue;
            }
            let moves = &entry.pawn_moves;
            let Some(relocation) = moves.relocation else {
                continue;
            };
            if relocation.expired(now) {
                exhausted.push(*address);
                continue;
            }
            let ready = relocation.due
                && !moves.deferred
                && relocation.last_sent_at.is_none_or(|at| {
                    now.saturating_duration_since(at) >= RELOCATION_RESEND_INTERVAL
                })
                && moves
                    .last_ack_at
                    .is_none_or(|at| now.saturating_duration_since(at) >= MOVE_ACK_INTERVAL)
                && entry.controller_startup_pawn_guid.is_some()
                && entry.peer.has_actor_channel(channel)
                && !entry.peer.actor_channel_closing(channel)
                && entry.peer.actor_channel_settled(channel);
            if !ready {
                continue;
            }
            // The last correction had a full interval and the client's newest
            // move is still away from the target.
            if relocation.sent >= MAX_RELOCATION_CORRECTIONS {
                exhausted.push(*address);
            } else {
                corrections.push(*address);
            }
        }
        for address in exhausted {
            self.fail_relocation(address);
        }
        for address in corrections {
            self.send_relocation_correction(address, now);
        }
    }

    /// Give a pending relocation up: counted, the pawn left where its
    /// client reports it, ordinary acknowledgements and bounds resume from
    /// the next move (a move held while pending was never checked, so it is
    /// never acknowledged as good), and the session never saves its location.
    fn fail_relocation(&mut self, address: SocketAddrV4) {
        let Some(entry) = self.peers.get_mut(&address) else {
            return;
        };
        let Some(relocation) = entry.pawn_moves.relocation.take() else {
            return;
        };
        entry.pawn_moves.unacked = false;
        bump(&mut self.stats.checkpoint_relocation.failed);
        bump(&mut self.stats.checkpoint_locations_unapplied);
        bevy::log::warn!(
            "connection {:?}: pawn relocation given up after {} correction(s); the pawn stays where its client reports it",
            entry.connection_id,
            relocation.sent
        );
    }

    /// One correction for `address`'s pending relocation, answering its
    /// newest move: unreliable and alone in its block, as acknowledgements.
    fn send_relocation_correction(&mut self, address: SocketAddrV4, now: Instant) {
        let Some((plan, channel, _)) = &self.pawn_open else {
            return;
        };
        let (channel, engine) = (*channel, plan.engine_net_version);
        let Some(entry) = self.peers.get_mut(&address) else {
            return;
        };
        let (Some(timestamp), Some(relocation)) = (
            entry.pawn_moves.latest_timestamp,
            entry.pawn_moves.relocation,
        ) else {
            return;
        };
        let correction = MoveCorrection {
            timestamp,
            location: relocation.target,
            velocity: [0.0; 3],
            rotation: None,
            base: None,
            bone: None,
            mode: Some(MOVEMENT_MODE_FALLING),
            base_relative: false,
            root_motion: None,
        };
        let codec = move_response_codec(engine, entry.peer.connection_byte_order());
        let sent = compose_move_correction_block(&correction, &codec)
            .and_then(|payload| entry.peer.actor_update_datagrams(channel, payload));
        match sent {
            Ok(datagrams) => {
                let moves = &mut entry.pawn_moves;
                if let Some(pending) = &mut moves.relocation {
                    pending.sent = pending.sent.saturating_add(1);
                    pending.due = false;
                    pending.last_sent_at = Some(now);
                }
                // The correction answered the newest move.
                moves.unacked = false;
                moves.last_correction_at = Some(now);
                bump(&mut self.stats.checkpoint_relocation.corrections_sent);
                entry.ack_pending = false;
                for (datagram, _) in &datagrams {
                    self.send(datagram, address);
                }
            }
            Err(error) => {
                if transport_capacity_can_drain(entry, &error, channel) {
                    entry.pawn_moves.deferred = true;
                    bump(&mut self.stats.checkpoint_relocation.corrections_deferred);
                } else {
                    bump(&mut self.stats.checkpoint_relocation.correction_errors);
                    let failed = entry.peer.is_failed();
                    self.fail_relocation(address);
                    if failed {
                        self.remove_peer(address);
                        bump(&mut self.stats.peers_failed);
                    }
                }
            }
        }
    }

    /// The relocation counts with their live gauges.
    pub(super) fn relocation_counts(&self) -> CheckpointRelocationCounts {
        let now = Instant::now();
        let mut counts = self.stats.checkpoint_relocation;
        for entry in self.peers.values() {
            if entry.pawn_moves.relocation.is_some() {
                counts.pending += 1;
                let release = &entry.frozen_release;
                counts.releases_held += usize::from(
                    release.idle()
                        && release.due_at.is_some_and(|due| due <= now)
                        && release_held(entry, now),
                );
            }
        }
        counts
    }
}

#[cfg(test)]
mod return_clearance {
    use super::*;
    use crate::{
        config::{ServerConfig, SharedObjectBounds},
        experimental::{
            character_move::MoveFields,
            release::{ReleasePin, network_checksum},
            rep_layout::{VectorPacking, quantize_vector},
        },
        native_player_inventory::{
            CompiledPlayerInventoryRecipe, PlayerInventoryMode,
            transfer_staging_tests::{checkpoint, key},
        },
        native_player_runtime::activate_player,
        native_players::{PlayerContext, PlayerInputs},
        network::{self, PreparedPlayers},
        persistence::SnapshotStore,
        simulation::{DomainId, Position, WorldSnapshot, build_app, capture},
        spawn_placement::SpawnPoint,
        steam_service::TestBackend,
    };
    use bevy::prelude::{App, World};
    use sha2::{Digest, Sha256};

    #[derive(PartialEq, Eq)]
    pub(super) enum Mode {
        IdentityFirst,
        EarlyUncorrected,
        EarlyCorrection,
        Unbounded,
    }

    // Install live collision state on both boots without opening a socket.
    fn start(
        config: &ServerConfig,
        players: &PreparedPlayers,
        state: &WorldSnapshot,
    ) -> (App, PeerLab) {
        let network = &config.network;
        let mut app = build_app(config, state).unwrap();
        network::shared_objects::install_for_test(&mut app, network);
        let mut lab = PeerLab::prepare(PeerLabConfig::default()).unwrap();
        lab.checkpoint_initial_vitals = Some(players.initial_vitals);
        lab.pawn_move_acks = network.pawn_move_acks;
        lab.enable_checkpoint_saved_locations().unwrap();
        lab.spawn = SpawnResolver::new(&network.spawn).unwrap();
        if !network.shared_object_bounds.is_empty() {
            lab.pin_spawn_points(&network.spawn).unwrap();
        }
        if network.checkpoint_pawn_before_identity {
            lab.enable_checkpoint_early_pawn().unwrap();
        }
        if network.checkpoint_location_correction {
            lab.enable_checkpoint_location_correction().unwrap();
        }
        (app, lab)
    }

    pub(super) fn setup(
        mode: Mode,
        center: [i32; 3],
        spawn_z: f64,
        bags: bool,
    ) -> (ServerConfig, PreparedPlayers, App, PeerLab) {
        setup_at(mode, center, bags, &[[0., 0., spawn_z]])
    }

    pub(super) fn setup_at(
        mode: Mode,
        center: [i32; 3],
        bags: bool,
        openings: &[[f64; 3]],
    ) -> (ServerConfig, PreparedPlayers, App, PeerLab) {
        setup_layout(mode, &[center], bags, openings, None)
    }

    fn setup_layout(
        mode: Mode,
        centers: &[[i32; 3]],
        bags: bool,
        openings: &[[f64; 3]],
        body: Option<crate::config::PlayerBody>,
    ) -> (ServerConfig, PreparedPlayers, App, PeerLab) {
        let mut config: ServerConfig = toml::from_str(
            r#"
            [network]
            release_profile = "authored.toml"
            authored_gameplay = "authored.json"
            installed_row_catalog = true
            pawn_move_acks = true
            checkpoint_saved_locations = true
            [network.authored_world]
            seed = 1
            seed_initialised = true
            flod_tile_count = 0
            [network.player_persistence]
            prospect_id = "workshop"
            map_url = "/Authored/Workshop"
            prospect_row = "Workshop"
            difficulty = 1
            [[network.shared_objects]]
            id = 21
            position_cm = [0, 0, 0]
            archetype = "Default__Bench"
            package = "/Authored/Bench"
            checksum = 17
            movable = true
            "#,
        )
        .unwrap();
        let network = &mut config.network;
        network.player_body = body;
        let bench = network.shared_objects.remove(0);
        for (id, &position_cm) in (bench.id..).zip(centers) {
            network
                .shared_objects
                .push(crate::config::SharedObjectConfig {
                    id,
                    position_cm,
                    ..bench.clone()
                });
            if mode != Mode::Unbounded {
                network.shared_object_bounds.push(SharedObjectBounds {
                    id,
                    half_extents_cm: [10; 3],
                });
            }
        }
        for &[x, y, z] in openings {
            network.spawn.points.push(SpawnPoint { x, y, z, yaw: None });
        }
        if bags {
            network.player_inventory = Some("bag.json".into());
        }
        if matches!(mode, Mode::EarlyCorrection | Mode::EarlyUncorrected) {
            network.checkpoint_pawn_before_identity = true;
            network.checkpoint_location_correction = mode == Mode::EarlyCorrection;
        }
        let mut context = PlayerContext::new(
            "workshop".encode_utf16().collect(),
            "/Authored/Workshop".into(),
            PlayerInputs {
                authored_gameplay: [1; 32],
                spawn: Sha256::digest(serde_json::to_vec(&network.spawn).unwrap()).into(),
                authored_world: network::shared_objects::world_digest(network).unwrap(),
                declaration: [2; 32],
                initial_values: [3; 32],
            },
            vec!["Player".into()],
        )
        .unwrap();
        context.requires_shared_objects = true;
        let players = PreparedPlayers {
            context,
            initial_vitals: checkpoint().vitals,
            inventory: bags.then(|| {
                CompiledPlayerInventoryRecipe::parse(
                    r#"{"format":1,"items":[{"key":"token","stack_limit":10}],
                    "inventories":[{"key":"bag","initial_slots":1,
                      "slot_rules":[{"allowed_items":["token"]}],"overflow_limit":0,
                      "force_add_when_zero":false}],
                    "starter":[{"inventory":"bag","requested_slot":0,"item":"token","count":1}]}"#,
                )
                .unwrap()
            }),
            inventory_mode: PlayerInventoryMode::LocalV1,
            release: ReleasePin {
                app_id: 2089300,
                build_id: 7,
                project_version: "authored".into(),
                network_checksum: network_checksum("authored"),
            },
        };
        let state = network::fresh_configured_snapshot(Some(&players), network).unwrap();
        let (mut app, lab) = start(&config, &players, &state);
        let opening = lab.spawn.peek(None, [0.; 3]).placement;
        let initial = PlayerCheckpoint {
            location_cm: opening.location.map(f64::from),
            vitals: players.initial_vitals,
        };
        for epoch in 1..=2 {
            app.world_mut()
                .resource_mut::<PlayerRegistry>()
                .reserve(key(epoch), epoch, initial)
                .unwrap();
            activate_player(app.world_mut(), epoch).unwrap();
        }
        (config, players, app, lab)
    }

    pub(super) fn walk(lab: &PeerLab, world: &World, epoch: u64, point: [f64; 3]) -> LocationSave {
        let fields = MoveFields {
            timestamp: 1.,
            acceleration: quantize_vector([0.; 3], VectorPacking::NetQuantize10).unwrap(),
            location: quantize_vector(point.map(|v| v as f32), VectorPacking::NetQuantize100)
                .unwrap(),
            rotation: Default::default(),
            flags: None,
        };
        let location_cm = fields.location_cm();
        assert_eq!(location_cm, point, "walk must survive movement packing");
        let opening = lab.spawn.peek(None, [0.; 3]).placement;
        let now = Instant::now();
        let start = opening.location.map(f64::from);
        check_move_location(Some((start, now)), location_cm, now).unwrap();
        let policy = lab.move_policy(Some(world));
        assert!(policy.clears_opening(opening.location));
        assert!(policy.clears_walk(None, Some(opening), location_cm));
        LocationSave {
            key: key(epoch),
            epoch,
            location_cm,
        }
    }

    fn can_return(lab: &PeerLab, world: &World, stored: [f32; 3]) -> bool {
        let policy = lab.move_policy(Some(world));
        if lab.has_checkpoint_early_pawn() {
            let opening = lab.spawn.peek(None, [0.; 3]).placement;
            assert!(policy.clears_opening(opening.location));
            lab.clears_correction(policy, stored, opening)
        } else {
            policy.clears_opening(stored)
        }
    }

    pub(super) fn reopened(
        world: &mut World,
        config: &ServerConfig,
        players: &PreparedPlayers,
    ) -> (WorldSnapshot, [bool; 2]) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SnapshotStore::open(dir.path()).unwrap();
        store.save(&capture(world).unwrap()).unwrap();
        drop(store);
        let store = SnapshotStore::open_existing(dir.path()).unwrap();
        let mut state = store.load_current().unwrap().snapshot;
        network::open_player_snapshot(&mut state, Some(players)).unwrap();
        let (mut restarted, lab) = start(config, players, &state);
        let world = restarted.world_mut();
        let registry = world.resource::<PlayerRegistry>();
        let returns = [1, 2].map(|id| {
            let stored = registry.stored_location(key(id)).unwrap();
            can_return(&lab, world, stored)
        });
        (capture(world).unwrap(), returns)
    }

    pub(super) fn expect_second_update(expected: &mut WorldSnapshot, clear: [f64; 3]) {
        let second = &mut expected.native_players.as_mut().unwrap().records[1];
        assert_eq!(second.key, key(2));
        second.checkpoint.location_cm = clear;
        second.revision += 1;
    }

    fn check_pair(mode: Mode, center: [i32; 3], blocked: [f64; 3], clear: [f64; 3]) {
        let (config, players, mut app, lab) = setup(mode, center, blocked[2].round(), false);
        let world = app.world_mut();
        let mut expected = capture(world).unwrap();
        expect_second_update(&mut expected, clear);
        let batch = [walk(&lab, world, 1, blocked), walk(&lab, world, 2, clear)];
        assert!(!can_return(&lab, world, blocked.map(|v| v as f32)));
        assert!(can_return(&lab, world, clear.map(|v| v as f32)));
        let outcomes = lab.save_player_locations(world, &batch, 0).unwrap();
        let (restored, returns) = reopened(world, &config, &players);
        let expected_outcomes = vec![LocationSaveOutcome::Blocked, LocationSaveOutcome::Saved];
        assert_eq!((outcomes, returns), (expected_outcomes, [true; 2]));
        assert_eq!(restored, expected);
        assert_eq!(
            lab.save_player_locations(world, &batch, 0).unwrap(),
            [LocationSaveOutcome::Blocked, LocationSaveOutcome::Unchanged]
        );
        assert_eq!(capture(world).unwrap(), expected);
    }

    #[test]
    fn rounded_opening_must_clear_the_face_after_a_clear_walk() {
        // Both walks from zero stop short of x=100, even as f32. Only
        // the first pawn would open on the face after packing to tenths.
        let opening = |x| quantize_spawn_vector([x, 0., 0.]).unwrap().decode()[0];
        assert_eq!(opening(99.96), 100.);
        assert!(opening(99.94) < 100.);
        check_pair(
            Mode::IdentityFirst,
            [110, 0, 0],
            [99.96, 0., 0.],
            [99.94, 0., 0.],
        );
    }

    #[test]
    fn correction_drop_must_clear_a_ceiling_between_clear_endpoints() {
        // The entire walk is at z=0. Only the drop from z=50 at x=100
        // crosses the box, which occupies heights 15 through 35.
        check_pair(
            Mode::EarlyCorrection,
            [100, 0, 25],
            [100., 0., 0.],
            [89., 0., 0.],
        );
    }

    #[test]
    fn contact_at_the_raised_target_counts_but_a_gap_does_not() {
        check_pair(
            Mode::EarlyCorrection,
            [100, 0, 60],
            [100., 0., 0.],
            [100., 0., -1.],
        );
    }

    #[test]
    fn raising_a_single_precision_position_can_round_onto_the_ceiling() {
        // The 50 cm raise crosses a power of two. At f64 precision both
        // targets miss the face, but the first f32 sum rounds up to it.
        let blocked = [100., 0., 262_094.98];
        let clear = [100., 0., 262_094.96];
        let height = |p: [f64; 3]| saved_location_target(p.map(|v| v as f32)).unwrap()[2];
        assert_eq!(height(blocked), 262_145.);
        assert!(height(clear) < 262_145.);
        check_pair(Mode::EarlyCorrection, [100, 0, 262_155], blocked, clear);
    }

    #[test]
    fn without_bounds_existing_location_saves_still_round_trip() {
        let z = MOVE_WORLD_BOUND_CM;
        let (config, players, mut app, lab) = setup(Mode::Unbounded, [110, 0, z as i32], z, false);
        let world = app.world_mut();
        let batch = [
            walk(&lab, world, 1, [99.96, 0., z]),
            walk(&lab, world, 2, [110., 0., z]),
        ];
        assert_eq!(
            lab.save_player_locations(world, &batch, 0).unwrap(),
            [LocationSaveOutcome::Saved; 2]
        );
        let (restored, returns) = reopened(world, &config, &players);
        assert_eq!(returns, [true; 2]);
        let records = restored.native_players.unwrap();
        for save in batch {
            let record = records.projection(save.key).unwrap();
            assert_eq!(record.checkpoint.location_cm, save.location_cm);
            assert_eq!(record.revision, 2);
        }
    }

    // Authored standing body for these controls: 34 cm to either side,
    // 90 cm above and below the actor. The bench extends 10 cm each way.
    mod body_clearance {
        use super::*;
        use crate::{network::shared_objects, simulation::validate_shared_positions};

        fn scene(center: [i32; 3]) -> (ServerConfig, PreparedPlayers, App, PeerLab) {
            body_scene(Mode::IdentityFirst, center)
        }

        fn body_scene(
            mode: Mode,
            center: [i32; 3],
        ) -> (ServerConfig, PreparedPlayers, App, PeerLab) {
            setup_layout(mode, &[center], false, &[[0.; 3]], Some(BODY))
        }

        const BODY: crate::config::PlayerBody = crate::config::PlayerBody {
            half_width_cm: 34,
            below_actor_cm: 90,
            above_actor_cm: 90,
            step_height_cm: None,
        };

        const STEPPING: crate::config::PlayerBody = crate::config::PlayerBody {
            step_height_cm: Some(65),
            ..BODY
        };

        fn step_scene(
            mode: Mode,
            center: [i32; 3],
        ) -> (ServerConfig, PreparedPlayers, App, PeerLab) {
            setup_layout(mode, &[center], false, &[[0.; 3]], Some(STEPPING))
        }

        // The opening puts the feet at Z = -90.
        #[test]
        fn step_up_and_down_include_the_limit() {
            let results = [20, 65].map(|rise| {
                let (_, _, app, lab) = step_scene(Mode::IdentityFirst, [50, 0, rise - 100]);
                let policy = lab.move_policy(Some(app.world()));
                let opening = lab.spawn.peek(None, [0.; 3]).placement;
                let top = [50., 0., f64::from(rise)];
                let up = policy.clears_walk(None, Some(opening), top);
                let down = policy.clears_walk(Some(top), None, [100., 0., 0.]);
                (up, down)
            });
            assert_eq!(results, [(true, true); 2]);
        }

        #[test]
        fn side_corner_checks_both_ends_and_limits_horizontal_travel() {
            for origin in [0, 1_000_000] {
                let center = [origin - 10, origin - 10, 0];
                let o = f64::from(origin);
                let (_, _, app, lab) = setup_layout(
                    Mode::IdentityFirst,
                    &[center],
                    false,
                    &[[o, o + 34., 0.]],
                    Some(STEPPING),
                );
                let policy = lab.move_policy(Some(app.world()));
                let mut opening = lab.spawn.peek(None, [0.; 3]).placement;
                let side = [o, o + 34., 0.];
                let across = [o - 44., o + 25., 0.];
                for (start, end, clear) in [
                    // Minimum horizontal distance at the quarter turn is r/√2.
                    (side, [o + 34., o - 0.01, 0.], false),
                    (side, [o + 34., o, 0.], true),
                    (side, [o + 34., o + 0.01, 0.], true),
                    (side, [o + 34.02, o - 0.02, 0.], true),
                    (side, [o + 33.99, o, 0.], false),
                    // A point on the circle at Y = 30.005 rounded inward.
                    (side, [o + 15.99, o + 30., 0.], false),
                    (side, [o + 34., o, 20.], true),
                    (side, [o + 34., o, -20.], true),
                    (side, [o + 34., o, 49.], true),
                    (side, [o + 34., o, -2000.], true),
                    // A 68 cm chord over the end of the box is at the limit.
                    (across, [o + 23.99, o + 25., 0.], true),
                    (across, [o + 24., o + 25., 0.], true),
                    (across, [o + 24.01, o + 25., 0.], false),
                ] {
                    opening.location = start.map(|v| v as f32);
                    for mode in [MOVEMENT_MODE_WALKING, MOVEMENT_MODE_FALLING] {
                        assert_eq!(
                            policy.clears_move(Some(start), None, end, mode),
                            clear,
                            "{start:?} {end:?}"
                        );
                        assert_eq!(
                            policy.clears_move(None, Some(opening), end, mode),
                            clear,
                            "opening {start:?} {end:?}"
                        );
                    }
                    assert!(!policy.clears_move(Some(start), None, end, MOVEMENT_MODE_NONE));
                }
                // The raw chord is short enough. Encoding the opening in
                // tenths puts its start too far from the reported end.
                opening.location = [(o - 44.18) as f32, (o + 25.) as f32, 0.];
                let end = [o + 23.81, o + 25., 0.];
                assert!(policy.clears_walk(Some(opening.location.map(f64::from)), None, end));
                assert!(!policy.clears_walk(None, Some(opening), end));
            }
        }

        #[test]
        fn step_cannot_scale_a_taller_box_or_stop_inside_a_low_one() {
            for (rise, end) in [
                (66, [50., 0., 66.]),
                (100, [100., 0., 0.]),
                (20, [50., 0., 0.]),
            ] {
                let (_, _, app, lab) = step_scene(Mode::IdentityFirst, [50, 0, rise - 100]);
                let policy = lab.move_policy(Some(app.world()));
                assert!(!policy.clears_walk(Some([0.; 3]), None, end));
            }
            // Adding 65 to this negative f32 would round the excess away.
            let (_, _, app, lab) = step_scene(Mode::IdentityFirst, [50, 0, -35]);
            let start = [0., 0., -f64::from(f32::from_bits(1))];
            assert!(!lab.move_policy(Some(app.world())).clears_walk(
                Some(start),
                None,
                [50., 0., 65.]
            ));
        }

        #[test]
        fn a_lost_fall_can_end_in_a_walk_on_the_floor() {
            // The top is 100 cm up, above the step limit in one direction.
            let (_, _, app, lab) = step_scene(Mode::IdentityFirst, [50, 0, 0]);
            let policy = lab.move_policy(Some(app.world()));
            let (top, floor) = ([50., 0., 100.], [130., 0., 0.]);
            assert!(policy.clears_walk(Some(top), None, floor));
            assert!(!policy.clears_walk(Some(floor), None, top));
        }

        #[test]
        fn step_between_reports_needs_headroom_over_the_bench() {
            // The head is at 90 on the floor and 110 over the bench.
            for (second, clear) in [
                ([50, 0, 119], false),
                ([50, 0, 120], true),
                ([50, 0, 121], true),
                ([80, 0, -35], true),
                ([80, 0, -34], false),
            ] {
                let boxes = [[50, 0, -80], second];
                let (_, _, app, lab) = setup_layout(
                    Mode::IdentityFirst,
                    &boxes,
                    false,
                    &[[0.; 3]],
                    Some(STEPPING),
                );
                let policy = lab.move_policy(Some(app.world()));
                assert_eq!(
                    policy.clears_walk(Some([0.; 3]), None, [130., 0., 0.]),
                    clear,
                    "{second:?}"
                );
            }
        }

        #[test]
        fn a_step_must_clear_both_vertical_legs() {
            // A spherical body clears the rear box both at Z=0 and at
            // the crossing height of 65, but clips its side mid-rise.
            let sphere = crate::config::PlayerBody {
                half_width_cm: 65,
                below_actor_cm: 65,
                above_actor_cm: 65,
                ..STEPPING
            };
            for (x, clear) in [(-74, false), (-75, true)] {
                let (_, _, app, lab) = setup_layout(
                    Mode::IdentityFirst,
                    &[[90, 0, -10], [x, 0, 32]],
                    false,
                    &[[0.; 3]],
                    Some(sphere),
                );
                let policy = lab.move_policy(Some(app.world()));
                let (a, b) = ([0.; 3], [180., 0., 0.]);
                assert_eq!(policy.clears_walk(Some(a), None, b), clear);
                assert_eq!(policy.clears_walk(Some(b), None, a), clear);
            }
        }

        #[test]
        fn only_walks_can_take_the_raised_route() {
            let (_, _, app, lab) = step_scene(Mode::IdentityFirst, [50, 0, -80]);
            let policy = lab.move_policy(Some(app.world()));
            let across = [100., 0., 0.];
            for (mode, clear) in [(1, true), (9, true), (3, false), (17, false)] {
                assert_eq!(policy.clears_move(Some([0.; 3]), None, across, mode), clear);
                // This graze of the square top clears the rounded foot directly.
                assert!(policy.clears_move(Some([0., 0., 14.]), None, [12., 0., 26.], mode));
            }
            // A fall cannot climb onto the bench.
            let top = [50., 0., 20.];
            assert!(policy.clears_move(Some([0.; 3]), None, top, 1));
            assert!(!policy.clears_move(Some([0.; 3]), None, top, 3));
            let (_, _, old, lab) = scene([50, 0, -80]);
            assert!(
                !lab.move_policy(Some(old.world()))
                    .clears_walk(Some([0.; 3]), None, across)
            );
            assert!(!lab.move_policy(Some(old.world())).clears_walk(
                Some([0., 0., 14.]),
                None,
                [12., 0., 26.]
            ));

            let now = Instant::now();
            let mut stats = PeerLabStats::default();
            // Replies cannot take a raised route, a drop or a side corner.
            for (center, stored, landing, clear) in [
                ([50, 0, -80], [0., 0., -50.], across, false),
                ([50, 0, -80], [0., 0., -30.], across, false),
                ([44, 10, 0], [0., 0., -50.], [34., -34., 0.], false),
                ([0, 0, -102], [26.01, 0., -4.], [26.01, 0., -4.], true),
            ] {
                let (_, _, app, lab) = step_scene(Mode::EarlyCorrection, center);
                let target = saved_location_target(stored).unwrap();
                let mut moves = PawnMoves {
                    relocation: Some(Relocation {
                        sent: 1,
                        ..Relocation::pending(stored, target, now)
                    }),
                    ..Default::default()
                };
                relocating_move(
                    &mut moves,
                    &mut stats,
                    landing,
                    now,
                    lab.move_policy(Some(app.world())),
                );
                assert_eq!(moves.location.is_some(), clear);
                assert_eq!(moves.relocation.is_none(), clear);
            }
            assert_eq!(stats.checkpoint_relocation.landings_blocked, 3);
        }

        #[test]
        fn step_off_an_edge_or_corner_then_reach_the_floor() {
            let (_, _, app, lab) = step_scene(Mode::IdentityFirst, [0, 0, -102]);
            let policy = lab.move_policy(Some(app.world()));
            // Start 2 cm above the top. After lowering 4 cm the base centre
            // is 32 cm above it, offset by 16 cm or by 10 cm on both axes.
            let results = [
                ([26., 0., -4.], [60., 0., -20.]),
                ([20., 20., -4.], [60., 60., -20.]),
            ]
            .map(|(edge, floor)| {
                let first = policy.clears_walk(Some([0.; 3]), None, edge);
                let next =
                    policy.clears_walk(Some(if first { edge } else { [0.; 3] }), None, floor);
                (first, next)
            });
            assert_eq!(results, [(true, true); 2]);
        }

        fn check_edge_save(mode: Mode) {
            let (config, players, mut app, lab) = step_scene(mode, [0, 0, -102]);
            let world = app.world_mut();
            let edge = [26., 0., -4.];
            let mut expected = capture(world).unwrap();
            expect_second_update(&mut expected, edge);
            // Isolate save preflight from walk acceptance. At X = 26 the
            // base touches at Z = -6 (16² + 30² = 34²). Go just inside.
            let offer = |epoch, location_cm| LocationSave {
                key: key(epoch),
                epoch,
                location_cm,
            };
            let batch = [offer(1, [26., 0., -6.01]), offer(2, edge)];
            let outcomes = lab.save_player_locations(world, &batch, 0).unwrap();
            let (restored, returns) = reopened(world, &config, &players);
            assert_eq!(
                outcomes,
                [LocationSaveOutcome::Blocked, LocationSaveOutcome::Saved]
            );
            assert_eq!(returns, [true; 2]);
            assert_eq!(restored, expected);
        }

        #[test]
        fn step_edge_save_reopens_at_the_lowered_pose() {
            check_edge_save(Mode::IdentityFirst);
        }

        #[test]
        fn step_edge_save_allows_the_correction_drop() {
            check_edge_save(Mode::EarlyCorrection);
        }

        #[test]
        fn step_edge_save_must_clear_the_encoded_opening_too() {
            let (mut config, _, mut app, lab) = setup_layout(
                Mode::IdentityFirst,
                &[[699_990, 0, 699_934]],
                false,
                &[[700_000., 0., 700_036.]],
                Some(STEPPING),
            );
            let world = app.world_mut();
            let point = [700_003.60, 0., 700_033.84];
            let stored = point.map(|v| v as f32);
            let packed = quantize_spawn_vector(stored).unwrap();
            // Both f32 poses clear. The encoded base cuts the edge:
            // 3.6² + 33.8² = 1155.4, just below the squared radius of 1156.
            assert_eq!(packed.decode(), stored);
            assert_eq!(packed.encoded_cm(), [700_003.6, 0., 700_033.8]);
            let save = walk(&lab, world, 1, point);
            let before = capture(world).unwrap();
            assert_eq!(
                lab.save_player_locations(world, &[save], 0).unwrap(),
                [LocationSaveOutcome::Blocked]
            );
            assert_eq!(capture(world).unwrap(), before);
            assert!(!lab.move_policy(Some(world)).clears_opening(stored));
            let point = &mut config.network.spawn.points[0];
            point.x = f64::from(stored[0]);
            point.z = f64::from(stored[2]);
            assert!(
                shared_objects::validate(&config.network)
                    .unwrap_err()
                    .to_string()
                    .contains("blocks network.spawn.points[0]")
            );
        }

        #[test]
        fn a_walk_cannot_clip_the_bench_between_clear_endpoints() {
            let (_, _, app, lab) = scene([50, 44, 0]);
            let policy = lab.move_policy(Some(app.world()));
            let opening = lab.spawn.peek(None, [0.; 3]).placement;
            assert!(policy.clears_opening(opening.location));
            assert!(policy.clears_opening([100., 0., 0.]));
            assert!(!policy.clears_walk(None, Some(opening), [100., 0., 0.]));
        }

        #[test]
        fn a_walk_with_one_centimetre_to_spare_can_be_saved() {
            let (_, _, mut app, lab) = scene([50, 45, 0]);
            let world = app.world_mut();
            let save = walk(&lab, world, 1, [100., 0., 0.]);
            assert_eq!(
                lab.save_player_locations(world, &[save], 0).unwrap(),
                [LocationSaveOutcome::Saved]
            );
        }

        #[test]
        fn feet_can_rest_on_the_top_face() {
            let (config, players, mut app, lab) = scene([0, 0, -100]);
            let world = app.world_mut();
            let save = walk(&lab, world, 1, [5., 0., 0.]);
            assert_eq!(
                lab.save_player_locations(world, &[save], 0).unwrap(),
                [LocationSaveOutcome::Saved]
            );
            let (_, returns) = reopened(world, &config, &players);
            assert_eq!(returns, [true; 2]);
        }

        #[test]
        fn a_small_floor_gap_allows_walking_but_lowering_the_actor_can_block_a_save() {
            let (_, _, mut app, lab) = scene([0, 0, -102]);
            let world = app.world_mut();
            // The feet clear the top by 2 cm. Lowering the actor by 50 cm
            // cannot change the standing clearance used for walks or returns.
            let save = walk(&lab, world, 1, [5., 0., 0.]);
            let lowered = [5., 0., -50.];
            assert!(!lab.move_policy(Some(world)).clears_walk(
                Some(save.location_cm),
                None,
                lowered
            ));
            assert!(!lab.clears_location_save(world, lowered));
            assert_eq!(
                lab.save_player_locations(world, &[save], 0).unwrap(),
                [LocationSaveOutcome::Saved]
            );
        }

        #[test]
        fn a_saved_walk_needs_headroom_for_the_correction() {
            // Both walks fit. Raising the first actor by 50 cm puts its
            // head at 140 cm, one centimetre inside the underside.
            let (_, _, mut app, lab) = body_scene(Mode::EarlyCorrection, [100, 0, 149]);
            let world = app.world_mut();
            let saves = [
                walk(&lab, world, 1, [100., 0., 0.]),
                walk(&lab, world, 2, [55., 0., 0.]),
            ];
            let outcomes = lab.save_player_locations(world, &saves, 0).unwrap();
            assert_eq!(
                outcomes,
                [LocationSaveOutcome::Blocked, LocationSaveOutcome::Saved]
            );
            assert_eq!(
                world.resource::<PlayerRegistry>().stored_location(key(1)),
                Some([0.; 3])
            );
        }

        #[test]
        fn a_spawn_needs_room_beside_the_bench() {
            let (mut config, ..) = scene([100, 0, 0]);
            config.network.spawn.points[0].x = 57.;
            let error = shared_objects::validate(&config.network).unwrap_err();
            assert!(error.to_string().contains("blocks network.spawn.points[0]"));
        }

        #[test]
        fn a_bench_moved_while_offline_blocks_only_the_overlapping_return() {
            let (config, players, mut app, lab) = scene([200, 0, 0]);
            let world = app.world_mut();
            let save = walk(&lab, world, 1, [100., 0., 0.]);
            assert_eq!(
                lab.save_player_locations(world, &[save], 0).unwrap(),
                [LocationSaveOutcome::Saved]
            );
            // Stage a saved layout directly, without a connected player's reservation.
            let bench = shared_objects::resolve(world, &config.network).unwrap()[0].0;
            world.entity_mut(bench).insert(Position([100., 43., 0.]));
            let before = capture(world).unwrap();
            let (after, returns) = reopened(world, &config, &players);
            assert_eq!(after, before);
            assert_eq!(returns, [false, true]);
        }

        #[test]
        fn a_moving_bench_must_clear_the_body_along_the_whole_path() {
            let (_, _, mut app, lab) = scene([143, 100, 0]);
            let world = app.world_mut();
            let player_cm = walk(&lab, world, 1, [100., 0., 0.]).location_cm;
            let mut candidate = capture(world).unwrap();
            let start = candidate.entities[0].position;
            // The nearest X face stays 33 cm from the player's centre.
            let sweep = |y| {
                candidate.entities[0].position = Position([143., y, 0.]);
                let motion = shared_objects::ObjectMotion {
                    id: DomainId(21),
                    start,
                    player_cm,
                    occupants: &mut std::iter::once(VerticalSpan::point(player_cm)),
                };
                validate_shared_positions(world, &candidate, Some(motion))
            };
            let [clear, touch, stop, cross] = [45., 44., 0., -100.].map(sweep);
            clear.unwrap();
            let errors = [touch, stop, cross].map(|result| result.err().map(|e| e.to_string()));
            let reason = "network.shared_object_bounds[0] blocks a live player position";
            assert_eq!(errors.each_ref().map(Option::as_deref), [Some(reason); 3]);
        }
    }

    pub(super) fn queue_closes(lab: &mut PeerLab, saves: [LocationSave; 2]) -> TestBackend {
        let (auth, backend) = AuthClient::test_bridge(2);
        lab.authenticator = Some(auth);
        for save in saves {
            lab.closed_locations.push(ClosedLocation {
                request_id: save.epoch,
                expires_at: u64::MAX,
                offer: Offer::Save(save),
            });
        }
        backend
    }

    #[test]
    fn blocked_closes_detach_and_still_request_a_write() {
        // The box can block the walks at close or before a deferred retry.
        for deferred in [false, true] {
            let x = if deferred { 200 } else { 100 };
            let (config, _, mut app, mut lab) = setup(Mode::EarlyCorrection, [x, 0, 25], 0., true);
            let world = app.world_mut();
            let batch = [
                walk(&lab, world, 1, [100., 0., 0.]),
                walk(&lab, world, 2, [110., 0., 0.]),
            ];
            let _backend = queue_closes(&mut lab, batch);
            let mut now = Instant::now();
            if deferred {
                let incomplete = world.spawn(DomainId(999)).id();
                lab.save_locations(world, now, false);
                world.despawn(incomplete);
                let object = network::shared_objects::resolve(world, &config.network).unwrap()[0].0;
                world.entity_mut(object).insert(Position([100., 0., 25.]));
                now += LOCATION_SAVE_INTERVAL;
            }
            for save in batch {
                assert!(!can_return(&lab, world, save.location_cm.map(|v| v as f32)));
            }
            let before = capture(world).unwrap();
            lab.save_locations(world, now, false);
            assert_eq!(
                lab.stats.checkpoint_saved_locations,
                SavedLocationCounts {
                    refused: if deferred { 4 } else { 2 },
                    ..Default::default()
                }
            );
            let mut registry = world.resource_mut::<PlayerRegistry>();
            assert!(registry.active_epochs().is_empty());
            // Only the walk is dropped. The players' other changes still
            // need the prompt write an orderly close gets.
            assert!(registry.checkpoint_save_needed(now));
            assert_eq!(capture(world).unwrap(), before);
            // Nothing is left for a later pass to retry or count.
            let counts = lab.stats.checkpoint_saved_locations;
            lab.flush_saved_locations(world);
            assert_eq!(lab.stats.checkpoint_saved_locations, counts);
        }
    }

    #[test]
    fn deferred_close_rechecks_the_current_box_after_detaching() {
        let (config, players, mut app, mut lab) =
            setup(Mode::EarlyCorrection, [200, 0, 25], 0., true);
        let world = app.world_mut();
        let mut expected = capture(world).unwrap();
        let clear = [89., 0., 0.];
        let batch = [
            walk(&lab, world, 1, [100., 0., 0.]),
            walk(&lab, world, 2, clear),
        ];
        let returns = |lab: &PeerLab, world: &World| {
            batch.map(|save| can_return(lab, world, save.location_cm.map(|v| v as f32)))
        };
        assert_eq!(returns(&lab, world), [true; 2]);
        let _backend = queue_closes(&mut lab, batch);
        let incomplete = world.spawn(DomainId(999)).id();
        let now = Instant::now();
        lab.save_locations(world, now, false);
        assert_eq!(lab.stats.checkpoint_saved_locations.refused, 2);
        assert!(
            world
                .resource::<PlayerRegistry>()
                .active_epochs()
                .is_empty()
        );
        assert!(
            !world
                .resource_mut::<PlayerRegistry>()
                .checkpoint_save_needed(now)
        );
        world.despawn(incomplete);
        assert_eq!(capture(world).unwrap(), expected);

        // The close offers were both safe. Before retry a movable object
        // enters only the first player's future correction path.
        let objects = network::shared_objects::resolve(world, &config.network).unwrap();
        let moved = Position([100., 0., 25.]);
        world.entity_mut(objects[0].0).insert(moved);
        assert_eq!(returns(&lab, world), [false, true]);
        expected.entities[0].position = moved;
        expect_second_update(&mut expected, clear);
        let retry = now + LOCATION_SAVE_INTERVAL;
        lab.save_locations(world, retry, false);
        let counts = SavedLocationCounts {
            saved: 1,
            refused: 3,
            ..Default::default()
        };
        assert_eq!(lab.stats.checkpoint_saved_locations, counts);
        assert!(
            world
                .resource_mut::<PlayerRegistry>()
                .checkpoint_save_needed(retry)
        );
        lab.flush_saved_locations(world);
        assert_eq!(lab.stats.checkpoint_saved_locations, counts);
        assert_eq!(reopened(world, &config, &players), (expected, [true; 2]));
    }
}

#[cfg(test)]
mod location_save_policy {
    use super::return_clearance::{
        Mode, expect_second_update, queue_closes, reopened, setup, setup_at, walk,
    };
    use super::*;
    use crate::{
        native_player_runtime::{
            LocationSaveOutcome::{Blocked, Refused, Saved},
            MovableObject,
        },
        network::shared_objects,
        simulation::{DomainId, Position, capture},
    };

    #[test]
    fn a_new_walk_must_allow_the_required_raise_within_the_world() {
        let z = MOVE_WORLD_BOUND_CM - 50.;
        let (config, players, mut app, lab) = setup(Mode::EarlyCorrection, [100, 0, 0], z, false);
        let world = app.world_mut();
        let mut expected = capture(world).unwrap();
        let above = [1., 0., z + 2.];
        let at_limit = [1., 0., z];
        let target = |p: [f64; 3]| saved_location_target(p.map(|v| v as f32));
        assert!(target(above).is_none());
        assert_eq!(f64::from(target(at_limit).unwrap()[2]), MOVE_WORLD_BOUND_CM);
        let saves = [walk(&lab, world, 1, above), walk(&lab, world, 2, at_limit)];
        let results = lab.save_player_locations(world, &saves, 0).unwrap();
        expect_second_update(&mut expected, at_limit);
        assert_eq!(results, [Blocked, Saved]);
        assert_eq!(reopened(world, &config, &players), (expected, [true; 2]));
    }

    #[test]
    fn an_uncorrected_walk_must_leave_a_way_to_restore_the_position() {
        // The underside is at z=1. Both walks pass below it and both
        // correction drops cross it. Only the first opening rounds onto it.
        let (mut config, players, mut app, lab) =
            setup(Mode::EarlyUncorrected, [100, 0, 11], 0., false);
        let world = app.world_mut();
        let mut expected = capture(world).unwrap();
        let blocked = [100., 0., 0.96];
        let clear = [100., 0., 0.94];
        let saves = [walk(&lab, world, 1, blocked), walk(&lab, world, 2, clear)];
        let policy = lab.move_policy(Some(world));
        for (save, opens) in saves.iter().zip([false, true]) {
            let stored = save.location_cm.map(|v| v as f32);
            assert_eq!(policy.clears_opening(stored), opens);
            assert_eq!(policy.clears_drop(stored), Some(false));
        }
        let outcomes = lab.save_player_locations(world, &saves, 0).unwrap();
        expect_second_update(&mut expected, clear);
        config.network.checkpoint_pawn_before_identity = false;
        let (restored, openings) = reopened(world, &config, &players);
        assert_eq!((outcomes, openings), (vec![Blocked, Saved], [true; 2]));
        assert_eq!(restored, expected);
    }

    #[test]
    fn a_single_usable_route_suffices_when_it_matches_the_mode() {
        for (mode, center, x) in [
            (Mode::IdentityFirst, [100, 0, 25], 100.),
            (Mode::EarlyUncorrected, [100, 0, 25], 100.),
            (Mode::EarlyUncorrected, [110, 0, 0], 99.96),
            (Mode::EarlyCorrection, [110, 0, 0], 99.96),
        ] {
            let (_, _, mut app, lab) = setup(mode, center, 0., false);
            let world = app.world_mut();
            let save = walk(&lab, world, 1, [x, 0., 0.]);
            assert_eq!(
                lab.save_player_locations(world, &[save], 0).unwrap(),
                [Saved]
            );
        }
    }

    #[test]
    fn matching_one_opening_skips_the_drop_only_if_all_openings_match() {
        let points = [[0.; 3], [50., 0., 0.]];
        for (n, expected) in [(1, Saved), (2, Blocked)] {
            let (_, _, mut app, lab) =
                setup_at(Mode::EarlyCorrection, [0, 0, 25], false, &points[..n]);
            let world = app.world_mut();
            let away = walk(&lab, world, 1, [50., 0., 0.]);
            assert_eq!(
                lab.save_player_locations(world, &[away], 0).unwrap(),
                [Saved]
            );
            let home = walk(&lab, world, 1, points[0]);
            assert!(lab.move_policy(Some(world)).clears_walk(
                Some(away.location_cm),
                None,
                home.location_cm
            ));
            let before = capture(world).unwrap();
            assert_eq!(
                lab.save_player_locations(world, &[home], 0).unwrap(),
                [expected]
            );
            if expected == Blocked {
                assert_eq!(capture(world).unwrap(), before);
            }
        }
    }

    #[test]
    fn a_blocked_opening_does_not_stop_saves_that_can_return_once_it_clears() {
        // Nobody can return through a covered opening, whatever is saved.
        // Keeping the older position would only lose progress.
        let points = [[0.; 3], [50., 0., 0.]];
        let (config, players, mut app, lab) =
            setup_at(Mode::EarlyCorrection, [200, 0, 0], false, &points);
        let world = app.world_mut();
        let object = shared_objects::resolve(world, &config.network).unwrap()[0].0;
        world.entity_mut(object).insert(Position([50., 0., 0.]));
        let saves = [
            walk(&lab, world, 1, [20., 0., 0.]),
            walk(&lab, world, 2, [30., 0., 0.]),
        ];
        assert_eq!(
            lab.save_player_locations(world, &saves, 0).unwrap(),
            [Saved; 2]
        );
        world.entity_mut(object).insert(Position([200., 0., 0.]));
        let expected = capture(world).unwrap();
        assert_eq!(reopened(world, &config, &players), (expected, [true; 2]));
    }

    #[test]
    fn a_rejected_first_offer_still_consumes_its_key_for_the_batch() {
        let (_, _, mut app, lab) = setup(Mode::IdentityFirst, [110, 0, 0], 0., false);
        let world = app.world_mut();
        let before = capture(world).unwrap();
        let blocked = walk(&lab, world, 1, [99.96, 0., 0.]);
        let clear = walk(&lab, world, 1, [99.94, 0., 0.]);
        assert_eq!(
            lab.save_player_locations(world, &[blocked, clear], 0)
                .unwrap(),
            [Blocked, Refused]
        );
        assert_eq!(capture(world).unwrap(), before);
        assert_eq!(
            lab.save_player_locations(world, &[clear], 0).unwrap(),
            [Saved]
        );
    }

    #[test]
    fn a_missing_live_binding_refuses_a_previously_clear_save() {
        let (config, _, mut app, mut lab) = setup(Mode::IdentityFirst, [110, 0, 0], 0., false);
        let world = app.world_mut();
        let clear = walk(&lab, world, 1, [89., 0., 0.]);
        let before = capture(world).unwrap();
        // A lab that never pinned the bounds cannot check them either.
        lab.spawn_points_pinned = false;
        assert_eq!(
            lab.save_player_locations(world, &[clear], 0).unwrap(),
            [Blocked]
        );
        lab.spawn_points_pinned = true;
        let object = shared_objects::resolve(world, &config.network).unwrap()[0].0;
        world.entity_mut(object).remove::<MovableObject>();
        assert_eq!(
            lab.save_player_locations(world, &[clear], 0).unwrap(),
            [Blocked]
        );
        assert_eq!(capture(world).unwrap(), before);
    }

    #[test]
    fn a_blocked_close_is_written_after_any_failed_batch() {
        let (_, _, mut app, mut lab) = setup(Mode::EarlyCorrection, [100, 0, 25], 0., true);
        let world = app.world_mut();
        let batch = [
            walk(&lab, world, 1, [100., 0., 0.]),
            walk(&lab, world, 2, [89., 0., 0.]),
        ];
        let _backend = queue_closes(&mut lab, batch);
        // A duplicate ID fails the snapshot without deferring any close.
        let duplicate = world.spawn((DomainId(21), Position([500., 0., 0.]))).id();
        let now = Instant::now();
        lab.save_locations(world, now, false);
        world.despawn(duplicate);
        assert_eq!(lab.stats.checkpoint_saved_locations.refused, 2);
        assert!(
            world
                .resource_mut::<PlayerRegistry>()
                .checkpoint_save_needed(now)
        );
    }

    #[test]
    fn another_incomplete_capture_cannot_revive_a_refused_close() {
        for blocked_at_close in [true, false] {
            let (config, players, mut app, mut lab) =
                setup(Mode::EarlyCorrection, [200, 0, 25], 0., true);
            let world = app.world_mut();
            let mut expected = capture(world).unwrap();
            let clear = [89., 0., 0.];
            let batch = [
                walk(&lab, world, 1, [100., 0., 0.]),
                walk(&lab, world, 2, clear),
            ];
            let _backend = queue_closes(&mut lab, batch);
            let object = shared_objects::resolve(world, &config.network).unwrap()[0].0;
            let incomplete = world.spawn(DomainId(999)).id();
            let mut now = Instant::now();
            if !blocked_at_close {
                lab.save_locations(world, now, false);
                now += LOCATION_SAVE_INTERVAL;
            }
            world.entity_mut(object).insert(Position([100., 0., 25.]));
            lab.save_locations(world, now, false);
            let refusals = if blocked_at_close { 2 } else { 4 };
            assert_eq!(lab.stats.checkpoint_saved_locations.refused, refusals);
            let mut registry = world.resource_mut::<PlayerRegistry>();
            assert!(registry.active_epochs().is_empty());
            // No later location pass speaks for the blocked player.
            assert!(registry.checkpoint_save_needed(now));

            world.despawn(incomplete);
            world.entity_mut(object).insert(Position([200., 0., 25.]));
            assert_eq!(capture(world).unwrap(), expected);
            lab.save_locations(world, now + LOCATION_SAVE_INTERVAL, false);
            expect_second_update(&mut expected, clear);
            assert_eq!(capture(world).unwrap(), expected);
            assert_eq!(lab.stats.checkpoint_saved_locations.saved, 1);
            assert_eq!(lab.stats.checkpoint_saved_locations.refused, refusals);
            assert!(
                world
                    .resource::<PlayerRegistry>()
                    .active_epochs()
                    .is_empty()
            );
            assert_eq!(reopened(world, &config, &players), (expected, [true; 2]));
        }
    }
}
