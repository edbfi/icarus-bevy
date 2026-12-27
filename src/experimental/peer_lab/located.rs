//! EXPERIMENTAL, both default off: a player's accepted move location saved
//! into their checkpoint (`network.checkpoint_saved_locations`) and a
//! returning player's early pawn moved to its stored location by a movement
//! correction (`network.checkpoint_location_correction`).
//!
//! Saving takes the session location F-1128 already accepted (no base, a
//! movement mode, finite, inside the world bound, within the speed bound of
//! the previous one), requires walks to clear the live declared boxes,
//! and commits the result through the registry's ordinary checkpoint
//! edit rules ([`save_player_locations`]): at a staged authored leave just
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
    MOVEMENT_MODE_FALLING, MoveCorrection, compose_move_correction_block, move_response_codec,
};
use super::super::session_open::quantize_spawn_vector;
use super::*;
use crate::native_player_runtime::{LocationSave, LocationSaveOutcome, save_player_locations};
use crate::network::shared_objects::VerticalSpan;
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
    /// writer, an invalid edit or a failed world preflight); nothing changed.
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
    bounds_required: bool,
    world: Option<&'w bevy::prelude::World>,
}

impl MovePolicy<'_> {
    fn clears(self, spans: &[VerticalSpan]) -> bool {
        !self.bounds_required
            || self.world.is_some_and(|world| {
                crate::network::shared_objects::clears_player_spans(world, spans)
            })
    }

    pub(super) fn clears_opening(self, point: [f32; 3]) -> bool {
        !self.bounds_required
            || quantize_spawn_vector(point).is_ok_and(|packed| {
                self.clears(
                    &[point.map(f64::from), packed.decode().map(f64::from)]
                        .map(VerticalSpan::point),
                )
            })
    }

    /// Check the reported segment and the segment the simulation sees.
    /// Default openings anchor collision even though they grant no reach
    /// and do not start the speed check.
    pub(super) fn clears_move(
        self,
        previous: Option<[f64; 3]>,
        opening: Option<Placement>,
        end: [f64; 3],
    ) -> bool {
        if !self.bounds_required {
            return true;
        }
        let Some(world) = self.world else {
            return false;
        };
        let projected = |point: [f64; 3]| point.map(|v| f64::from(v as f32));
        use crate::network::shared_objects::clears_player_paths;
        if let Some(start) = previous {
            return clears_player_paths(world, &[(start, end), (projected(start), projected(end))]);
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
        if !policy.clears_move(Some(relocation.target.map(f64::from)), None, location) {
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
fn eligible_checkpoint(entry: &PeerEntry) -> Option<(u64, i32)> {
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
            .is_some_and(|leave| !leave.awaiting_cutoff())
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
            share_slack: self.authoritative_movement
                || self.checkpoint_saved_locations
                || self.remote_player_pawns,
            bounds_required: self.spawn_points_pinned,
            world,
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
            || saved_location_target(stored)
                .is_none_or(|target| policy.clears(&[VerticalSpan::correction(stored, target[2])]))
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
                at.into_iter()
                    .chain(decoded)
                    .chain(encoded)
                    .chain(live)
                    .map(VerticalSpan::point)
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
            let (saved, refused) = crate::native_player_runtime::retry_close_locations(world);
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
        let outcomes = (!saves.is_empty()).then(|| save_player_locations(world, &saves));
        if !closed_locations.is_empty() {
            let mut registry = world.resource_mut::<PlayerRegistry>();
            if close_saves != 0
                && let Some(Err(error)) = &outcomes
                && error.is::<crate::simulation::IncompleteDomainEntity>()
            {
                registry.defer_close_locations(&saves[..close_saves]);
            }
            for epoch in closed_locations.iter().filter_map(ClosedLocation::epoch) {
                registry.detach(epoch);
            }
        }
        let Some(outcomes) = outcomes else { return };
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
                        LocationSaveOutcome::Refused => bump(&mut counts.refused),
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

    /// The relocation part of the move response pass ([`Self::retry_pawn_move_acks`]):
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
