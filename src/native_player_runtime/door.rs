//! Exclusive fixed-step authority. Only the current world and the player's
//! accepted position can authorize a door press (F-1747, F-1748).
use super::{PlayerKey, PlayerRegistry, reconcile_consumption_runtime};
use crate::{
    experimental::peer_lab::{DoorPress, DoorRefusal, PeerLab},
    network::{
        reconcile_authored_clock, reconcile_player_authority, shared_objects::checked_toggle,
    },
    persistence::SnapshotStore,
    simulation::{DomainId, DoorState, SimulationSet, capture},
};

use bevy::prelude::{App, Fixed, FixedUpdate, IntoScheduleConfigs, Local, Time, World};
use std::{
    cell::OnceCell,
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

const COOLDOWN: Duration = Duration::from_millis(350);

const SAVE_INTERVAL: Duration = Duration::from_secs(3);

/// A door-only write is prompt for the first change. Subsequent changes
/// coalesce or ride along with earlier saves. A crash before completion
/// can lose changes since the last durable generation.
#[derive(Default)]
pub(super) struct DoorSaves {
    pub(super) pending: Option<Arc<()>>,
    pub(super) committed_at: Option<Instant>,
    failed_at: Option<Instant>,
    recovery_requested: bool,
}

impl DoorSaves {
    fn writable(&mut self) -> bool {
        if self.failed_at.is_some() {
            self.recovery_requested = true;
            return false;
        }
        true
    }

    pub(super) fn changed(&mut self) {
        self.pending = Some(Arc::new(()));
    }

    pub(super) fn due(&self, now: Instant) -> bool {
        if let Some(failed) = self.failed_at {
            return (self.recovery_requested || self.pending.is_some())
                && now.saturating_duration_since(failed)
                    >= super::leave::CHECKPOINT_RETRY_INTERVAL;
        }
        self.pending.is_some()
            && self
                .committed_at
                .is_none_or(|last| now.saturating_duration_since(last) >= SAVE_INTERVAL)
    }

    /// Every completion reflects writer health, including an ordinary
    /// autosave. Only a write containing a change starts the spacing timer.
    pub(super) fn complete(&mut self, included: Option<Arc<()>>, success: bool, now: Instant) {
        if !success {
            self.failed_at = Some(now);
            return;
        }
        self.failed_at = None;
        self.recovery_requested = false;
        if let Some(token) = included {
            self.committed_at = Some(now);
            if self
                .pending
                .as_ref()
                .is_some_and(|latest| Arc::ptr_eq(latest, &token))
            {
                self.pending = None;
            }
        }
    }
}

#[derive(Default)]
struct Cooldowns {
    players: BTreeMap<PlayerKey, Duration>,
    doors: BTreeMap<DomainId, Duration>,
}

pub(crate) fn install_door_use(app: &mut App) {
    app.add_systems(FixedUpdate, apply_presses.in_set(SimulationSet::Gameplay));
}

fn apply_presses(world: &mut World, mut cooldowns: Local<Cooldowns>) {
    let Some(mut lab) = world.get_resource_mut::<PeerLab>() else {
        return;
    };
    let presses = lab.take_door_presses();
    if presses.is_empty() {
        return;
    }
    if reconcile_authored_clock(world).is_err()
        || reconcile_consumption_runtime(world).is_err()
        || reconcile_player_authority(world).is_err()
    {
        if let Some(mut lab) = world.get_resource_mut::<PeerLab>() {
            for press in presses {
                lab.record_door_press(press.epoch, Err(DoorRefusal::Unavailable));
            }
        }
        return;
    }
    let now = world.resource::<Time<Fixed>>().elapsed();
    cooldowns.players.retain(|_, until| *until > now);
    cooldowns.doors.retain(|_, until| *until > now);
    let storage = OnceCell::new();
    for press in presses {
        let until = now.saturating_add(COOLDOWN);
        let result = if cooldowns.players.contains_key(&press.key)
            || cooldowns.doors.contains_key(&press.door)
        {
            Err(DoorRefusal::Cooldown)
        } else {
            // A refused attempt can still require a full capture. Limit
            // that work without locking out other players on this door.
            cooldowns.players.insert(press.key, until);
            toggle(world, press, &storage)
        };
        if result.is_ok() {
            cooldowns.doors.insert(press.door, until);
        }
        world
            .resource_mut::<PeerLab>()
            .record_door_press(press.epoch, result);
    }
}

impl PlayerRegistry {
    /// Include early reservations and detached locations still waiting to
    /// be committed. A door must not strand a player after a restart.
    pub(crate) fn door_return_points(&self) -> impl Iterator<Item = [f64; 3]> + '_ {
        self.snapshot
            .records
            .iter()
            .chain(self.attachments.values().filter_map(|a| a.pending.as_ref()))
            .map(|r| r.checkpoint.location_cm)
            .chain(self.deferred_close_locations.values().map(|(_, p)| *p))
    }
}

#[cfg(test)]
impl PlayerRegistry {
    pub(crate) fn fail_door_save(&mut self, now: Instant) {
        self.door_saves.complete(None, false, now);
    }
}

fn toggle(
    world: &mut World,
    press: DoorPress,
    storage: &OnceCell<Result<(), DoorRefusal>>,
) -> Result<(), DoorRefusal> {
    use DoorRefusal::{PlayerState, Storage, Unavailable};
    let registry = world.get_resource::<PlayerRegistry>().ok_or(Unavailable)?;
    let player = registry.projection(press.epoch).ok_or(PlayerState)?;
    if registry.private_leave_proof.is_some()
        || player.checkpoint.vitals.health <= 0
        || registry
            .active_player(press.key, press.epoch, player.player_id)
            .map_err(|_| PlayerState)?
            .is_none()
    {
        return Err(PlayerState);
    }
    let lab = world.get_resource::<PeerLab>().ok_or(Unavailable)?;
    let position = lab
        .interaction_location(press.key, press.epoch)
        .ok_or(PlayerState)?;
    let (entity, next) = checked_toggle(world, lab, press.door, position)?;
    if registry.writer_failed {
        return Err(Storage);
    }
    // Geometry sees all previous toggles. In this exclusive step only
    // door states change, which preserves both the set of declared IDs
    // and the byte count ("closed", "open_a", "open_b"). One candidate
    // therefore checks the size and validity of every such combination.
    (*storage.get_or_init(|| {
        let mut candidate = capture(world).map_err(|_| Storage)?;
        candidate.tick = candidate.tick.checked_add(1).ok_or(Storage)?;
        SnapshotStore::preflight_live_edit(&candidate).map_err(|_| Storage)
    }))?;
    // Only a use that would otherwise succeed can request a recovery write.
    if !world.resource_mut::<PlayerRegistry>().door_saves.writable() {
        return Err(Storage);
    }
    *world.get_mut::<DoorState>(entity).ok_or(Unavailable)? = next;
    world
        .resource_mut::<PeerLab>()
        .discard_unsent_door_update(press.door);
    world.resource_mut::<PlayerRegistry>().door_saves.changed();
    Ok(())
}

#[cfg(test)]
#[test]
fn door_recovery_waits_after_each_failure_without_spacing_the_first_change() {
    let now = Instant::now();
    let retry = now + Duration::from_secs(5);
    let mut saves = DoorSaves::default();
    saves.complete(None, false, now);
    assert!(!saves.due(retry));
    assert!(!saves.writable());
    assert!(!saves.due(retry - Duration::from_nanos(1)));
    assert!(saves.due(retry));
    saves.complete(None, false, retry);
    assert!(!saves.due(retry));
    let recovered = retry + Duration::from_secs(5);
    assert!(saves.due(recovered));
    saves.complete(None, true, recovered);
    assert!(saves.writable());
    assert!(!saves.due(recovered));
    saves.changed();
    assert!(saves.due(recovered));
}
