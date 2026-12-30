//! In-memory checkpoint authority, retained independently of network peers.
use crate::native_players::{
    MAX_PLAYERS_PER_ACCOUNT, PlayerCheckpoint, PlayerContext, PlayerError, PlayerKey,
    PlayerProjection, PlayerRecord, PlayerSnapshot,
};
use bevy::prelude::{Res, Resource, World};
use std::collections::BTreeMap;

mod leave;
mod shared_object;
pub use leave::{
    CheckpointWriter, DurableLeaveReceipt, LeaveFailure, LeavePhase, LeaveStatus, PlayerLeaveCounts,
};
pub use shared_object::{MovableObject, SharedObjectMove, move_shared_object};

#[derive(Clone)]
struct Attachment {
    key: PlayerKey,
    pending: Option<PlayerRecord>,
    is_new: bool,
    activated: bool,
    // Controller leaves keep one possible continuation. Only the frozen
    // checkpoint is visible to projections, edits and the snapshot writer.
    resume: Option<PlayerRecord>,
    departing: bool,
}
#[derive(Resource)]
pub struct PlayerRegistry {
    snapshot: PlayerSnapshot,
    capture_identity: std::sync::Arc<()>,
    inventory: Option<crate::native_player_inventory::PlayerInventorySnapshot>,
    activation_requests: std::collections::BTreeSet<u64>,
    attachments: BTreeMap<u64, Attachment>,
    max_live: usize,
    epoch_high_water: u64,
    leaves: BTreeMap<PlayerKey, leave::LeaveOperation>,
    writer_failed: bool,
    // At most one validated edit per stored player. An orderly close ends
    // the attachment even if another entity prevents generation capture.
    deferred_close_locations: BTreeMap<PlayerKey, (PlayerRecord, [f64; 3])>,
    orderly_close_save: Option<std::sync::Arc<()>>,
    close_write_failed_at: Option<std::time::Instant>,
    checkpoint_capture_refused_at: Option<std::time::Instant>,
    leave_counts: PlayerLeaveCounts,
    private_leave_proof: Option<crate::leave_runtime_proof::PrivateLeaveProof>,
}
impl std::fmt::Debug for PlayerRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlayerRegistry")
            .field("records", &self.snapshot.len())
            .field("attachments", &self.attachments.len())
            .finish()
    }
}
impl PlayerRegistry {
    pub fn new(
        mut snapshot: PlayerSnapshot,
        expected: &PlayerContext,
        max_live: usize,
    ) -> Result<Self, PlayerError> {
        snapshot.validate()?;
        if snapshot.context() != expected {
            return Err(PlayerError::InvalidContext);
        }
        if !(1..=64).contains(&max_live) {
            return Err(PlayerError::Limit);
        }
        snapshot.records.sort_unstable_by_key(|record| record.key);
        Ok(Self {
            snapshot,
            capture_identity: std::sync::Arc::new(()),
            inventory: None,
            activation_requests: Default::default(),
            attachments: BTreeMap::new(),
            max_live,
            epoch_high_water: 0,
            leaves: BTreeMap::new(),
            writer_failed: false,
            deferred_close_locations: BTreeMap::new(),
            orderly_close_save: None,
            close_write_failed_at: None,
            checkpoint_capture_refused_at: None,
            leave_counts: PlayerLeaveCounts::default(),
            private_leave_proof: None,
        })
    }
    pub fn snapshot(&self) -> PlayerSnapshot {
        self.snapshot.clone()
    }

    /// Read the committed return point without attaching a session or
    /// superseding a deferred save from the previous connection.
    pub(crate) fn stored_location(&self, key: PlayerKey) -> Option<[f32; 3]> {
        self.snapshot
            .projection(key)
            .map(|p| p.checkpoint.location_cm.map(|v| v as f32))
    }

    pub fn new_with_inventory(
        snapshot: PlayerSnapshot,
        expected: &PlayerContext,
        max_live: usize,
        inventory: Option<crate::native_player_inventory::PlayerInventorySnapshot>,
    ) -> anyhow::Result<Self> {
        if let Some(i) = &inventory {
            i.validate(&snapshot)?;
        }
        let mut registry = Self::new(snapshot, expected, max_live)?;
        registry.inventory = inventory;
        Ok(registry)
    }
    pub fn inventory_snapshot(
        &self,
    ) -> Option<crate::native_player_inventory::PlayerInventorySnapshot> {
        self.inventory.clone()
    }
    pub fn has_inventory(&self) -> bool {
        self.inventory.is_some()
    }
    /// One committed bag, read-only, without cloning the inventory section.
    /// Session projections read it; they never mutate or retain it.
    pub(crate) fn inventory_bag(
        &self,
        player_id: u64,
    ) -> Option<crate::native_player_inventory::PlayerBagRef<'_>> {
        self.inventory.as_ref()?.bag(player_id)
    }
    pub(crate) fn context_matches(&self, expected: &PlayerContext) -> bool {
        self.snapshot.context() == expected
    }
    pub(crate) fn inventory_binding(&self) -> Option<crate::simulation::PlayerInventoryBinding> {
        self.inventory
            .as_ref()
            .map(|i| crate::simulation::PlayerInventoryBinding {
                recipe_id: i.recipe_id().to_owned(),
                mode: i.mode(),
                declaration: self.snapshot.context().declaration_digest(),
            })
    }
    pub(crate) fn inventory_mode(
        &self,
    ) -> Option<crate::native_player_inventory::PlayerInventoryMode> {
        self.inventory.as_ref().map(|i| i.mode())
    }
    pub(crate) fn inventory_recipe_id(&self) -> Option<&str> {
        self.inventory
            .as_ref()
            .map(|inventory| inventory.recipe_id())
    }
    pub(crate) fn inventory_capture_identity(&self) -> Option<std::sync::Arc<()>> {
        self.inventory
            .as_ref()
            .map(|_| std::sync::Arc::clone(&self.capture_identity))
    }
    /// Queue bridge intents for attachments that still need activation.
    pub(crate) fn request_inventory_activation(&mut self, epoch: u64) {
        if !self.is_activated(epoch) {
            self.activation_requests.insert(epoch);
        }
    }
    pub fn enable_private_leave_proof(
        &mut self,
        proof: crate::leave_runtime_proof::PrivateLeaveProof,
    ) -> Result<(), crate::leave_runtime_proof::ProofError> {
        proof.health()?;
        if self.inventory.is_some()
            || self.private_leave_proof.is_some()
            || !self.attachments.is_empty()
            || !self.leaves.is_empty()
        {
            return Err(proof.fail(crate::leave_runtime_proof::ProofFailure::Order));
        }
        proof.registry_context(&self.snapshot)?;
        self.private_leave_proof = Some(proof);
        Ok(())
    }
    pub fn is_activated(&self, epoch: u64) -> bool {
        self.attachments.get(&epoch).is_some_and(|a| a.activated)
    }
    fn proof_health(&self) -> Result<(), PlayerError> {
        self.private_leave_proof.as_ref().map_or(Ok(()), |p| {
            p.health().map_err(|_| PlayerError::InvalidState)
        })
    }
    pub fn reserve(
        &mut self,
        key: PlayerKey,
        epoch: u64,
        initial: PlayerCheckpoint,
    ) -> Result<PlayerProjection, PlayerError> {
        self.proof_health()?;
        if epoch == 0 {
            return Err(PlayerError::InvalidIdentity);
        }
        if self.leaves.contains_key(&key) {
            return Err(PlayerError::Conflict);
        }
        if let Some(held) = self.attachments.get(&epoch) {
            if held.key != key {
                return Err(PlayerError::Conflict);
            }
            return self.projection(epoch).ok_or(PlayerError::Missing);
        }
        if epoch <= self.epoch_high_water {
            return Err(PlayerError::Conflict);
        }
        if self.attachments.len() >= self.max_live {
            return Err(PlayerError::Limit);
        }
        if self.attachments.values().any(|a| a.key == key) {
            return Err(PlayerError::Conflict);
        }
        let pending = if self.snapshot.projection(key).is_some() {
            None
        } else {
            initial.validate()?;
            self.snapshot.context().check_rows(&initial)?;
            let pending = self
                .attachments
                .values()
                .filter_map(|a| a.pending.as_ref())
                .collect::<Vec<_>>();
            PlayerSnapshot::check_capacity(
                self.snapshot
                    .len()
                    .checked_add(pending.len())
                    .and_then(|n| n.checked_add(1))
                    .ok_or(PlayerError::Limit)?,
            )?;
            let count = self
                .snapshot
                .records
                .iter()
                .filter(|r| r.key.account == key.account)
                .count()
                + pending
                    .iter()
                    .filter(|r| r.key.account == key.account)
                    .count();
            if count >= MAX_PLAYERS_PER_ACCOUNT {
                return Err(PlayerError::Limit);
            }
            let id = self
                .snapshot
                .high_water
                .checked_add(1)
                .ok_or(PlayerError::Exhausted)?;
            Some(PlayerRecord {
                key,
                id,
                revision: 1,
                checkpoint: initial,
            })
        };
        let is_new = pending.is_some();
        if let Some(r) = &pending {
            self.snapshot.high_water = r.id;
        }
        self.epoch_high_water = epoch;
        // A new reservation supersedes the old close, even if later cancelled.
        self.deferred_close_locations.remove(&key);
        self.attachments.insert(
            epoch,
            Attachment {
                key,
                pending,
                is_new,
                activated: false,
                resume: None,
                departing: false,
            },
        );
        let projection = self.projection(epoch).ok_or(PlayerError::Missing)?;
        if let Some(proof) = &self.private_leave_proof {
            proof
                .reserved(key, epoch, projection, self.snapshot.context())
                .map_err(|_| PlayerError::InvalidState)?;
        }
        Ok(projection)
    }
    pub fn activate(&mut self, epoch: u64) -> Result<PlayerProjection, PlayerError> {
        if self.inventory.is_some() {
            return Err(PlayerError::InvalidState);
        }
        self.proof_health()?;
        if let Some(proof) = &self.private_leave_proof
            && !proof.first_pawn_admitted(epoch)
        {
            return Err(PlayerError::InvalidState);
        }
        if self.is_leaving(epoch) {
            return Err(PlayerError::Conflict);
        }
        if self
            .attachments
            .get(&epoch)
            .ok_or(PlayerError::Missing)?
            .pending
            .is_some()
        {
            self.snapshot
                .records
                .try_reserve(1)
                .map_err(|_| PlayerError::Limit)?;
        }
        if !self.is_activated(epoch)
            && let Some(proof) = &self.private_leave_proof
        {
            proof
                .activated(epoch)
                .map_err(|_| PlayerError::InvalidState)?;
        }
        let held = self
            .attachments
            .get_mut(&epoch)
            .ok_or(PlayerError::Missing)?;
        if let Some(record) = held.pending.take() {
            self.snapshot.records.push(record);
            self.snapshot.records.sort_by_key(|r| r.key);
        }
        held.activated = true;
        self.projection(epoch).ok_or(PlayerError::Missing)
    }
    pub fn cancel(&mut self, epoch: u64) -> bool {
        // A close can win the race with the next controller bridge. Resolve
        // a failure already observed while attached. A pending write that
        // fails after detach remains an operator-owned preservation barrier.
        if let Some(held) = self.attachments.get(&epoch)
            && held.resume.is_some()
            && self
                .leave_status(held.key, epoch)
                .is_some_and(|s| matches!(s.phase, LeavePhase::Failed(_)))
        {
            self.resume_controller_leave(held.key, epoch);
        }
        self.activation_requests.remove(&epoch);
        self.attachments.remove(&epoch).is_some()
    }
    pub fn detach(&mut self, epoch: u64) -> bool {
        self.cancel(epoch)
    }
    pub fn projection(&self, epoch: u64) -> Option<PlayerProjection> {
        let a = self.attachments.get(&epoch)?;
        a.pending
            .as_ref()
            .map(|r| r.projection(a.is_new))
            .or_else(|| {
                self.snapshot
                    .records
                    .iter()
                    .find(|r| r.key == a.key)
                    .map(|r| r.projection(a.is_new))
            })
    }

    /// Keep a missing epoch distinct from a refused action on a known attachment.
    fn active_player(
        &self,
        key: PlayerKey,
        epoch: u64,
        player_id: u64,
    ) -> Result<Option<PlayerProjection>, PlayerError> {
        let held = self.attachments.get(&epoch).ok_or(PlayerError::Missing)?;
        if held.key != key
            || !held.activated
            || held.pending.is_some()
            || self.leaves.contains_key(&key)
        {
            return Ok(None);
        }
        Ok(self.projection(epoch).filter(|p| p.player_id == player_id))
    }

    /// In-memory acceptance only. A later successful snapshot publishes this revision.
    pub fn edit(
        &mut self,
        key: PlayerKey,
        expected_revision: u64,
        checkpoint: PlayerCheckpoint,
    ) -> Result<PlayerProjection, PlayerError> {
        if self.inventory.is_some() {
            return Err(PlayerError::InvalidState);
        }
        if self.leaves.contains_key(&key)
            || self
                .attachments
                .values()
                .any(|held| held.key == key && held.departing)
        {
            return Err(PlayerError::Conflict);
        }
        checkpoint.validate()?;
        let r = self
            .snapshot
            .records
            .iter_mut()
            .find(|r| r.key == key)
            .ok_or(PlayerError::Missing)?;
        let revision = prepare_checkpoint_edit(r, expected_revision, &checkpoint)?;
        r.checkpoint = checkpoint;
        r.revision = revision;
        Ok(r.projection(false))
    }
    /// Activated attachments only: pending returning records do not consume.
    pub fn activated_epochs(&self) -> Vec<u64> {
        self.attachments
            .iter()
            .filter_map(|(epoch, held)| held.activated.then_some(*epoch))
            .collect()
    }

    /// One authored period, in memory only; caller owns cadence and failure latching.
    /// Select at most 64 attached records, never scan cold records for scheduling.
    /// All selected invariants and revision increments pass before any mutation.
    /// Returns changed records; zero currents do not consume revisions. Detached
    /// records and reservations remain unchanged, with no offline catch-up.
    pub fn consume_activated(&mut self, rates: ConsumptionRates) -> Result<usize, PlayerError> {
        self.advance_activated(rates, DepletionDamageRates::ZERO)
    }

    fn advance_activated(
        &mut self,
        rates: ConsumptionRates,
        damage: DepletionDamageRates,
    ) -> Result<usize, PlayerError> {
        if self.inventory.is_some() || (self.private_leave_proof.is_some() && !damage.is_zero()) {
            return Err(PlayerError::InvalidState);
        }
        self.proof_health()?;
        if !(1..=64).contains(&self.max_live) || self.attachments.len() > self.max_live {
            return Err(PlayerError::Limit);
        }
        let mut edits = Vec::with_capacity(self.attachments.len());
        let mut selected_ids = std::collections::BTreeSet::new();
        for (&epoch, held) in &self.attachments {
            if !held.activated && held.resume.is_none() {
                continue;
            }
            if held.pending.is_some() {
                return Err(PlayerError::InvalidState);
            }
            let index = self
                .snapshot
                .records
                .binary_search_by_key(&held.key, |record| record.key)
                .map_err(|_| PlayerError::Missing)?;
            let record = held
                .resume
                .as_ref()
                .unwrap_or(&self.snapshot.records[index]);
            validate_selected_record(record, self.snapshot.high_water)?;
            self.snapshot.context().check_rows(&record.checkpoint)?;
            if !selected_ids.insert(record.id) {
                return Err(PlayerError::Duplicate);
            }
            let mut next = record.checkpoint;
            // Sample needs before any debit; becoming empty starts damage next batch.
            let loss = [
                (next.vitals.oxygen, damage.oxygen),
                (next.vitals.water, damage.water),
                (next.vitals.food, damage.food),
            ]
            .into_iter()
            .filter(|(need, _)| *need == 0)
            .map(|(_, delta)| i64::from(delta))
            .sum::<i64>();
            next.vitals.health = (i64::from(next.vitals.health) - loss).max(0) as i32;
            next.vitals.oxygen = next.vitals.oxygen.saturating_sub(rates.oxygen).max(0);
            next.vitals.water = next.vitals.water.saturating_sub(rates.water).max(0);
            next.vitals.food = next.vitals.food.saturating_sub(rates.food).max(0);
            if next == record.checkpoint {
                continue;
            }
            let revision = prepare_checkpoint_edit(record, record.revision, &next)?;
            edits.push((epoch, index, record.revision, revision, next));
        }
        // Validate the complete prepared CAS set before the first commit.
        for (epoch, index, expected, _, _) in &edits {
            let record = self.attachments[epoch]
                .resume
                .as_ref()
                .unwrap_or(&self.snapshot.records[*index]);
            if record.revision != *expected {
                return Err(PlayerError::StaleRevision);
            }
        }
        // Only published edits count. A continuation becomes visible on resume.
        let mut changed = 0;
        let proof_context = self
            .private_leave_proof
            .as_ref()
            .map(|_| self.snapshot.context().clone());
        for (epoch, index, _, revision, checkpoint) in edits {
            if let Some(resume) = &mut self
                .attachments
                .get_mut(&epoch)
                .expect("selected attachment")
                .resume
            {
                resume.checkpoint = checkpoint;
                resume.revision = revision;
                continue;
            }
            changed += 1;
            let record = &mut self.snapshot.records[index];
            let before = self.private_leave_proof.as_ref().map(|_| record.clone());
            record.checkpoint = checkpoint;
            record.revision = revision;
            if let (Some(proof), Some(before)) = (&self.private_leave_proof, before) {
                proof
                    .consumed(
                        epoch,
                        &before,
                        record,
                        proof_context.as_ref().expect("proof context"),
                    )
                    .map_err(|_| PlayerError::InvalidState)?;
            }
        }
        Ok(changed)
    }

    /// All live attachments, including reservations; retained for bridge cleanup.
    pub fn active_epochs(&self) -> Vec<u64> {
        self.attachments.keys().copied().collect()
    }
}
/// Configure an already opened player registry, never migrate old state. A
/// stored snapshot must have been opened against `expected` first
/// ([`PlayerSnapshot::open`]), which resolves its rows to the installed order.
pub fn install(world: &mut World, expected: &PlayerContext, max_live: usize) -> anyhow::Result<()> {
    let mut registry = world
        .get_resource_mut::<PlayerRegistry>()
        .ok_or(PlayerError::Missing)?;
    if registry.snapshot.context() != expected {
        return Err(PlayerError::InvalidContext.into());
    }
    if !(1..=64).contains(&max_live) || !registry.attachments.is_empty() {
        return Err(PlayerError::Conflict.into());
    }
    registry.max_live = max_live;
    Ok(())
}

/// Native operator-authored units per period; no original consumption rules implied.
#[derive(Clone, Copy, Debug)]
pub struct ConsumptionRates {
    oxygen: i32,
    water: i32,
    food: i32,
}
impl ConsumptionRates {
    pub const ZERO: Self = Self {
        oxygen: 0,
        water: 0,
        food: 0,
    };
    pub fn new(oxygen: i32, water: i32, food: i32) -> Result<Self, PlayerError> {
        if [oxygen, water, food]
            .iter()
            .any(|rate| !(0..=10_000_000).contains(rate))
            || (oxygen == 0 && water == 0 && food == 0)
        {
            return Err(PlayerError::InvalidState);
        }
        Ok(Self {
            oxygen,
            water,
            food,
        })
    }
}

/// Validated independent health deltas for one authoritative batch.
#[derive(Clone, Copy, Debug)]
pub struct DepletionDamageRates {
    oxygen: i32,
    water: i32,
    food: i32,
}
impl DepletionDamageRates {
    pub const ZERO: Self = Self {
        oxygen: 0,
        water: 0,
        food: 0,
    };
    pub fn new(oxygen: i32, water: i32, food: i32) -> Result<Self, PlayerError> {
        if [oxygen, water, food]
            .iter()
            .any(|rate| !(0..=10_000_000).contains(rate))
        {
            return Err(PlayerError::InvalidState);
        }
        Ok(Self {
            oxygen,
            water,
            food,
        })
    }
    fn is_zero(self) -> bool {
        self.oxygen == 0 && self.water == 0 && self.food == 0
    }
}

fn validate_selected_record(record: &PlayerRecord, high_water: u64) -> Result<(), PlayerError> {
    PlayerKey::new(record.key.account, record.key.slot)?;
    if record.id == 0 || record.id > high_water || record.revision == 0 {
        return Err(PlayerError::InvalidState);
    }
    record.checkpoint.validate()
}
fn prepare_checkpoint_edit(
    record: &PlayerRecord,
    expected_revision: u64,
    checkpoint: &PlayerCheckpoint,
) -> Result<u64, PlayerError> {
    checkpoint.validate()?;
    if record.revision != expected_revision {
        return Err(PlayerError::StaleRevision);
    }
    if !record.checkpoint.same_recipe(checkpoint) {
        return Err(PlayerError::InvalidContext);
    }
    record.revision.checked_add(1).ok_or(PlayerError::Exhausted)
}

/// Trusted server-only operation. Each held attachment is supplied independently.
pub fn apply_player_inventory_transfer(
    world: &mut World,
    source_key: PlayerKey,
    source_epoch: u64,
    destination_key: PlayerKey,
    destination_epoch: u64,
    request: &crate::native_player_inventory::PlayerInventoryTransferRequestV1,
) -> anyhow::Result<crate::native_player_inventory::AppliedPlayerInventoryTransfer> {
    reconcile_consumption_runtime(world)?;
    crate::network::reconcile_player_authority(world)?;
    let registry = world
        .get_resource::<PlayerRegistry>()
        .ok_or(PlayerError::Missing)?;
    registry.proof_health()?;
    anyhow::ensure!(
        !registry.writer_failed
            && source_key != destination_key
            && source_epoch != destination_epoch,
        "player inventory authority refused"
    );
    for (key, epoch, owner) in [
        (source_key, source_epoch, request.source.owner),
        (
            destination_key,
            destination_epoch,
            request.destination.owner,
        ),
    ] {
        anyhow::ensure!(
            registry
                .active_player(key, epoch, owner.player_id)?
                .is_some(),
            "player inventory authority refused"
        );
    }
    let generation = crate::simulation::capture(world)?;
    let (mut prepared, result) =
        crate::native_player_inventory::stage_transfer_owned(generation, request)?;
    preflight_live(
        &mut prepared,
        &world.resource::<PlayerRegistry>().attachments,
    )?;
    let players = prepared.native_players.expect("preflight players");
    let inventory = prepared.player_inventory.expect("preflight inventory");
    let mut registry = world.resource_mut::<PlayerRegistry>();
    registry.snapshot = players;
    registry.inventory = Some(inventory);
    Ok(result)
}

#[cfg(test)]
mod consumption_tests {
    use super::*;
    use crate::experimental::{
        pawn_open::CharacterVitals,
        release::{ReleasePin, network_checksum},
    };

    fn initial() -> PlayerCheckpoint {
        PlayerCheckpoint {
            location_cm: [100., 200., 300.],
            vitals: CharacterVitals {
                health: 90,
                max_health: 100,
                stamina: 80,
                max_stamina: 100,
                oxygen: 10,
                max_oxygen: 100,
                water: 20,
                max_water: 100,
                food: 30,
                max_food: 100,
                biome_row: 0,
                growth_row: 0,
            },
        }
    }
    pub(super) fn registry() -> PlayerRegistry {
        let release = ReleasePin {
            app_id: 2089300,
            build_id: 7,
            project_version: "authored".into(),
            network_checksum: network_checksum("authored"),
        };
        let context = PlayerContext::new(
            vec![65],
            "/Authored/Map".into(),
            crate::native_players::PlayerInputs {
                authored_gameplay: [1; 32],
                spawn: [1; 32],
                authored_world: [1; 32],
                declaration: [1; 32],
                initial_values: [1; 32],
            },
            vec!["Player".into()],
        )
        .unwrap();
        PlayerRegistry::new(
            PlayerSnapshot::fresh(context.clone(), &release).unwrap(),
            &context,
            64,
        )
        .unwrap()
    }
    fn key(account: u64) -> PlayerKey {
        PlayerKey::new(account, 3).unwrap()
    }
    fn rates() -> ConsumptionRates {
        ConsumptionRates::new(2, 3, 4).unwrap()
    }
    pub(super) fn attach(registry: &mut PlayerRegistry, account: u64, epoch: u64) {
        registry.reserve(key(account), epoch, initial()).unwrap();
        registry.activate(epoch).unwrap();
    }

    #[test]
    fn schema14_activation_does_not_require_full_world_capture() {
        let mut registry = registry();
        registry.reserve(key(1), 1, initial()).unwrap();
        let mut world = World::new();
        world.insert_resource(registry);
        activate_player(&mut world, 1).unwrap();
        assert_eq!(
            world.resource::<PlayerRegistry>().activated_epochs(),
            vec![1]
        );
    }

    #[test]
    fn survival_width_covers_mixed_cancellations_at_decimal_boundaries() {
        let mut registry = registry();
        for epoch in [1, 2] {
            attach(&mut registry, epoch, epoch);
        }
        let mut pinned = registry.snapshot();
        pinned.records[0].revision = 9;
        pinned.records[1].checkpoint.vitals.food = 10;
        let mut resumed = pinned.clone();
        for player in &mut resumed.records {
            player.revision += 1;
            player.checkpoint.vitals.food -= 1;
        }
        let bytes = |players: &PlayerSnapshot| serde_json::to_vec(players).unwrap().len();
        assert_eq!(bytes(&pinned), bytes(&resumed));
        let mut largest = pinned.clone();
        stage_wider_records(&mut largest, resumed.records.iter()).unwrap();
        assert_eq!(bytes(&largest), bytes(&pinned) + 1);
        assert_eq!(largest.records[0].revision, 10);
        assert_eq!(largest.records[1].checkpoint.vitals.food, 10);
    }

    #[test]
    fn inventory_survival_only_captures_a_generation_for_changed_vitals() {
        use crate::native_player_inventory::CompiledPlayerInventoryRecipe;
        let recipe = CompiledPlayerInventoryRecipe::parse(
            r#"{"format":1,"items":[{"key":"token","stack_limit":10}],
            "inventories":[{"key":"bag","initial_slots":1,
              "slot_rules":[{"allowed_items":["token"]}],"overflow_limit":0,
              "force_add_when_zero":false}],
            "starter":[{"inventory":"bag","requested_slot":0,"item":"token","count":1}]}"#,
        )
        .unwrap();
        let mut registry = registry();
        attach(&mut registry, 1, 1);
        registry.inventory = Some(recipe.empty().issue(1).unwrap().into());
        let mut world = World::new();
        world.insert_resource(registry);
        let before = world.resource::<PlayerRegistry>().snapshot();
        let zero = ConsumptionRates {
            oxygen: 0,
            water: 0,
            food: 0,
        };
        assert_eq!(consume_player_vitals(&mut world, zero).unwrap(), 0);
        // A real debit still requires the complete world and cannot commit when
        // its simulation clock/capture contract is absent.
        assert!(consume_player_vitals(&mut world, rates()).is_err());
        assert_eq!(world.resource::<PlayerRegistry>().snapshot(), before);
        {
            let mut registry = world.resource_mut::<PlayerRegistry>();
            let vitals = &mut registry.snapshot.records[0].checkpoint.vitals;
            vitals.oxygen = 0;
            vitals.water = 0;
            vitals.food = 0;
        }
        assert_eq!(consume_player_vitals(&mut world, rates()).unwrap(), 0);
        world.resource_mut::<PlayerRegistry>().detach(1);
        assert_eq!(consume_player_vitals(&mut world, rates()).unwrap(), 0);
        world.insert_resource(ConsumptionRuntime {
            failed: true,
            tick_hz: 7,
        });
        assert!(consume_player_vitals(&mut world, zero).is_err());
    }

    #[test]
    fn pending_new_and_returning_attachments_never_consume_before_activation() {
        let mut registry = registry();
        registry.reserve(key(1), 1, initial()).unwrap();
        assert_eq!(registry.active_epochs(), vec![1]);
        assert!(registry.activated_epochs().is_empty());
        assert_eq!(registry.consume_activated(rates()).unwrap(), 0);
        assert_eq!(registry.projection(1).unwrap().checkpoint, initial());
        registry.activate(1).unwrap();
        registry.activate(1).unwrap();
        assert_eq!(registry.activated_epochs(), vec![1]);
        assert_eq!(registry.consume_activated(rates()).unwrap(), 1);
        let saved = registry.snapshot();
        registry.detach(1);
        registry.reserve(key(1), 2, initial()).unwrap();
        assert!(!registry.projection(2).unwrap().is_new);
        assert!(registry.activated_epochs().is_empty());
        assert_eq!(registry.consume_activated(rates()).unwrap(), 0);
        assert_eq!(registry.snapshot(), saved);
        registry.activate(2).unwrap();
        assert_eq!(registry.consume_activated(rates()).unwrap(), 1);
        assert_eq!(registry.projection(2).unwrap().revision, 3);
    }

    #[test]
    fn consumption_changes_only_three_currents_with_one_revision_and_clamps_zero() {
        let mut registry = registry();
        attach(&mut registry, 1, 1);
        assert_eq!(registry.consume_activated(rates()).unwrap(), 1);
        let after = registry.projection(1).unwrap();
        let mut expected = initial();
        expected.vitals.oxygen = 8;
        expected.vitals.water = 17;
        expected.vitals.food = 26;
        assert_eq!(after.checkpoint, expected);
        assert_eq!(after.revision, 2);
        let large = ConsumptionRates::new(10_000_000, 10_000_000, 10_000_000).unwrap();
        assert_eq!(registry.consume_activated(large).unwrap(), 1);
        let zero = registry.snapshot();
        let after = registry.projection(1).unwrap();
        expected.vitals.oxygen = 0;
        expected.vitals.water = 0;
        expected.vitals.food = 0;
        assert_eq!(after.checkpoint, expected);
        assert_eq!(after.revision, 3);
        assert_eq!(registry.consume_activated(large).unwrap(), 0);
        assert_eq!(registry.snapshot(), zero);
    }

    #[test]
    fn detach_and_cancel_exclude_epochs_without_deleting_checkpoint() {
        let mut registry = registry();
        attach(&mut registry, 1, 1);
        attach(&mut registry, 2, 2);
        registry.detach(1);
        registry.cancel(2);
        let before = registry.snapshot();
        assert!(registry.active_epochs().is_empty());
        assert!(registry.activated_epochs().is_empty());
        assert_eq!(registry.consume_activated(rates()).unwrap(), 0);
        assert_eq!(registry.snapshot(), before);
        assert_eq!(before.len(), 2);
        assert!(registry.activate(1).is_err());
        assert!(!registry.detach(1));
        registry.reserve(key(1), 3, initial()).unwrap();
        assert_eq!(registry.consume_activated(rates()).unwrap(), 0);
        registry.activate(3).unwrap();
        assert_eq!(registry.consume_activated(rates()).unwrap(), 1);
        assert_eq!(
            registry.snapshot().projection(key(2)).unwrap().checkpoint,
            initial()
        );
    }

    #[test]
    fn last_record_exhaustion_or_invalid_state_aborts_every_prepared_edit() {
        for failure in [
            "revision",
            "id",
            "duplicate_id",
            "current",
            "growth",
            "missing",
            "pending",
        ] {
            let mut registry = registry();
            attach(&mut registry, 1, 1);
            attach(&mut registry, 2, 2);
            match failure {
                "revision" => registry.snapshot.records[1].revision = u64::MAX,
                "id" => registry.snapshot.records[1].id = 0,
                "duplicate_id" => registry.snapshot.records[1].id = registry.snapshot.records[0].id,
                "current" => registry.snapshot.records[1].checkpoint.vitals.food = 101,
                "growth" => registry.snapshot.records[1].checkpoint.vitals.growth_row = 1,
                "missing" => {
                    registry.snapshot.records.pop();
                }
                "pending" => {
                    registry.attachments.get_mut(&2).unwrap().pending =
                        Some(registry.snapshot.records[1].clone())
                }
                _ => unreachable!(),
            }
            let before = registry.snapshot();
            assert!(
                registry.consume_activated(rates()).is_err(),
                "failure={failure}"
            );
            assert_eq!(registry.snapshot(), before, "failure={failure}");
            assert_eq!(registry.snapshot().projection(key(1)).unwrap().revision, 1);
        }
    }

    #[test]
    fn maximum_live_batch_is_bounded_and_uses_canonical_record_lookup() {
        let mut registry = registry();
        // Readiness order may differ from key order; activation canonicalizes records.
        for epoch in 1..=64 {
            attach(&mut registry, 65 - epoch, epoch);
        }
        let before = registry.snapshot();
        assert_eq!(registry.activated_epochs().len(), 64);
        assert_eq!(registry.consume_activated(rates()).unwrap(), 64);
        assert_eq!(registry.snapshot().len(), 64);
        for epoch in registry.activated_epochs() {
            let after = registry.projection(epoch).unwrap();
            assert_eq!(after.revision, 2);
            assert_eq!(after.checkpoint.vitals.oxygen, 8);
        }
        assert!(registry.reserve(key(100), 65, initial()).is_err());
        assert_eq!(before.len(), 64);
    }

    #[test]
    fn retained_input_order_cannot_break_selected_record_binary_search() {
        let mut registry = registry();
        attach(&mut registry, 1, 1);
        attach(&mut registry, 2, 2);
        let mut snapshot = registry.snapshot();
        snapshot.records.reverse();
        let context = snapshot.context().clone();
        let mut restored = PlayerRegistry::new(snapshot, &context, 64).unwrap();
        restored.reserve(key(1), 1, initial()).unwrap();
        restored.activate(1).unwrap();
        assert_eq!(restored.consume_activated(rates()).unwrap(), 1);
        assert_eq!(
            restored
                .snapshot()
                .projection(key(1))
                .unwrap()
                .checkpoint
                .vitals
                .food,
            26
        );
        assert_eq!(
            restored
                .snapshot()
                .projection(key(2))
                .unwrap()
                .checkpoint
                .vitals
                .food,
            30
        );
    }

    #[test]
    fn authored_rate_bounds_refuse_and_zero_rate_leaves_selected_current_unchanged() {
        for values in [(0, 0, 0), (-1, 1, 1), (1, 10_000_001, 1), (1, 1, i32::MAX)] {
            assert!(ConsumptionRates::new(values.0, values.1, values.2).is_err());
        }
        let mut registry = registry();
        attach(&mut registry, 1, 1);
        registry
            .consume_activated(ConsumptionRates::new(0, 3, 0).unwrap())
            .unwrap();
        let current = registry.projection(1).unwrap().checkpoint.vitals;
        assert_eq!((current.oxygen, current.water, current.food), (10, 17, 30));
    }
    #[test]
    fn configured_attachment_limit_aborts_without_touching_live_records() {
        let mut registry = registry();
        attach(&mut registry, 1, 1);
        attach(&mut registry, 2, 2);
        // Model an invalid runtime reconfiguration; normal admission cannot exceed it.
        registry.max_live = 1;
        let before = registry.snapshot();
        assert!(matches!(
            registry.consume_activated(rates()),
            Err(PlayerError::Limit)
        ));
        assert_eq!(registry.snapshot(), before);
    }

    #[test]
    fn exhausted_unchanged_record_does_not_block_other_players_or_advance_revision() {
        let mut registry = registry();
        attach(&mut registry, 1, 1);
        attach(&mut registry, 2, 2);
        let depleted = &mut registry.snapshot.records[0];
        depleted.checkpoint.vitals.oxygen = 0;
        depleted.checkpoint.vitals.water = 0;
        depleted.checkpoint.vitals.food = 0;
        depleted.revision = u64::MAX;
        let before = registry.projection(1).unwrap();
        assert_eq!(registry.consume_activated(rates()).unwrap(), 1);
        assert_eq!(registry.projection(1).unwrap(), before);
        assert_eq!(registry.projection(2).unwrap().revision, 2);
    }

    #[test]
    fn schema14_day_and_fractional_consumption_resume_from_committed_tick() {
        use crate::{
            authored_world_bootstrap::AuthoredClockConfig,
            config::ServerConfig,
            persistence::SnapshotStore,
            simulation::{
                SNAPSHOT_SCHEMA_PLAYERS, SimulationClock, WorldSnapshot, build_app, capture,
            },
        };
        let registry = registry();
        let snapshot = WorldSnapshot {
            schema_version: SNAPSHOT_SCHEMA_PLAYERS,
            native_players: Some(registry.snapshot()),
            ..Default::default()
        };
        let config = ServerConfig {
            tick_hz: 7,
            ..Default::default()
        };
        let rates = ConsumptionConfig {
            oxygen: 2,
            water: 3,
            food: 4,
        };
        let clock = AuthoredClockConfig {
            initial_minute: 480,
            seconds_per_day: 2,
            tick_hz: 7,
        }
        .prepare()
        .unwrap();
        let mut app = build_app(&config, &snapshot).unwrap();
        install_consumption(&mut app, rates, 7).unwrap();
        attach(&mut app.world_mut().resource_mut::<PlayerRegistry>(), 1, 1);
        for _ in 0..3 {
            app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
        }
        let partial = capture(app.world_mut()).unwrap();
        assert_eq!(partial.schema_version, 14);
        assert_eq!(partial.tick, 3);
        let directory = tempfile::tempdir().unwrap();
        let mut store = SnapshotStore::open(directory.path()).unwrap();
        store.save(&partial).unwrap();
        let loaded = store.load().unwrap().unwrap().snapshot;
        assert_eq!(loaded.tick, 3);
        assert_eq!(
            clock.sample(loaded.tick).to_bits(),
            clock.sample(partial.tick).to_bits()
        );
        let mut reopened = build_app(&config, &loaded).unwrap();
        install_consumption(&mut reopened, rates, 7).unwrap();
        // Reopening never fabricates live attachments or charges elapsed wall time.
        assert_eq!(
            reopened.world().resource::<PlayerRegistry>().snapshot(),
            *loaded.native_players.as_ref().unwrap()
        );
        attach(
            &mut reopened.world_mut().resource_mut::<PlayerRegistry>(),
            1,
            1,
        );
        for _ in 0..4 {
            reopened
                .world_mut()
                .run_schedule(bevy::prelude::FixedUpdate);
        }
        assert!(consumption_runtime_health(reopened.world()).is_ok());
        assert_eq!(reopened.world().resource::<SimulationClock>().tick, 7);
        assert_eq!(clock.sample(7), 1200.0);
        let projected = reopened
            .world()
            .resource::<PlayerRegistry>()
            .projection(1)
            .unwrap();
        assert_eq!(
            (
                projected.checkpoint.vitals.oxygen,
                projected.checkpoint.vitals.water,
                projected.checkpoint.vitals.food
            ),
            (8, 17, 26)
        );
        let before = reopened.world().resource::<PlayerRegistry>().snapshot();
        reopened
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .detach(1);
        for _ in 0..7 {
            reopened
                .world_mut()
                .run_schedule(bevy::prelude::FixedUpdate);
        }
        assert_eq!(reopened.world().resource::<SimulationClock>().tick, 14);
        assert_eq!(clock.sample(14), 480.0);
        assert_eq!(
            reopened.world().resource::<PlayerRegistry>().snapshot(),
            before
        );
    }

    #[test]
    fn offline_clock_only_owner_failure_latches_without_tick_or_capture_and_no_feature_is_ordinary()
    {
        use crate::{
            authored_world_bootstrap::{AuthoredClockConfig, AuthoredWorldBootstrap},
            config::{NetworkConfig, PlayerPersistenceConfig, ServerConfig},
            simulation::{
                SNAPSHOT_SCHEMA_PLAYERS, SimulationClock, WorldSnapshot, build_app, capture,
            },
        };
        let config = ServerConfig {
            network: NetworkConfig {
                release_profile: Some("authored-release.toml".into()),
                data_pak: Some("authored-catalog.pak".into()),
                authored_gameplay: Some("authored-gameplay.json".into()),
                player_persistence: Some(PlayerPersistenceConfig {
                    prospect_id: "authored".into(),
                    map_url: "/Authored/Map".into(),
                    prospect_row: "AuthoredRow".into(),
                    difficulty: 2,
                }),
                authored_world: Some(AuthoredWorldBootstrap {
                    seed: 42,
                    seed_initialised: true,
                    flod_tile_count: 0,
                    clock: Some(AuthoredClockConfig {
                        initial_minute: 480,
                        seconds_per_day: 3600,
                        tick_hz: 30,
                    }),
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        for failure in ["clock", "fixed", "timestep"] {
            let players = registry().snapshot();
            let snapshot = WorldSnapshot {
                schema_version: SNAPSHOT_SCHEMA_PLAYERS,
                native_players: Some(players.clone()),
                ..Default::default()
            };
            let mut app = build_app(&config, &snapshot).unwrap();
            assert!(config.network.player_consumption.is_none());
            assert!(
                !app.world()
                    .contains_resource::<crate::experimental::peer_lab::PeerLab>()
            );
            let clock = if failure == "clock" {
                app.world_mut().remove_resource::<SimulationClock>()
            } else {
                None
            };
            let fixed = if failure == "fixed" {
                app.world_mut()
                    .remove_resource::<bevy::prelude::Time<bevy::prelude::Fixed>>()
            } else {
                None
            };
            if failure == "timestep" {
                app.world_mut()
                    .resource_mut::<bevy::prelude::Time<bevy::prelude::Fixed>>()
                    .set_timestep(std::time::Duration::from_secs(1));
            }
            app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
            assert!(crate::network::authored_clock_runtime_health(app.world()).is_err());
            if let Some(clock) = clock {
                app.insert_resource(clock);
            }
            if let Some(fixed) = fixed {
                app.insert_resource(fixed);
            }
            app.world_mut()
                .resource_mut::<bevy::prelude::Time<bevy::prelude::Fixed>>()
                .set_timestep(std::time::Duration::from_secs_f64(1.0 / 30.0));
            app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
            assert!(crate::network::authored_clock_runtime_health(app.world()).is_err());
            assert_eq!(app.world().resource::<SimulationClock>().tick, 0);
            assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), players);
            assert!(capture(app.world_mut()).is_err());
        }
        let mut ordinary = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        for _ in 0..2 {
            ordinary
                .world_mut()
                .run_schedule(bevy::prelude::FixedUpdate);
        }
        assert_eq!(ordinary.world().resource::<SimulationClock>().tick, 2);
        assert!(capture(ordinary.world_mut()).is_ok());
        assert!(crate::network::authored_clock_runtime_health(ordinary.world()).is_ok());
        assert!(!ordinary.world().contains_resource::<ConsumptionRuntime>());
    }

    #[test]
    fn offline_clockless_installation_rejects_and_latches_wrong_or_missing_fixed_time() {
        use crate::{
            config::ServerConfig,
            simulation::{SNAPSHOT_SCHEMA_PLAYERS, WorldSnapshot, build_app, capture},
        };
        for missing in [false, true] {
            let registry = registry();
            let before = registry.snapshot();
            let snapshot = WorldSnapshot {
                schema_version: SNAPSHOT_SCHEMA_PLAYERS,
                native_players: Some(before.clone()),
                ..Default::default()
            };
            let mut app = build_app(&ServerConfig::default(), &snapshot).unwrap();
            assert!(
                !app.world()
                    .contains_resource::<crate::experimental::peer_lab::PeerLab>()
            );
            let time = if missing {
                app.world_mut()
                    .remove_resource::<bevy::prelude::Time<bevy::prelude::Fixed>>()
            } else {
                app.world_mut()
                    .resource_mut::<bevy::prelude::Time<bevy::prelude::Fixed>>()
                    .set_timestep(std::time::Duration::from_secs(1));
                None
            };
            let rates = ConsumptionConfig {
                oxygen: 0,
                water: 0,
                food: 1,
            };
            assert!(install_consumption(&mut app, rates, 30).is_err());
            assert!(consumption_runtime_health(app.world()).is_err());
            if let Some(time) = time {
                app.insert_resource(time);
            }
            app.world_mut()
                .resource_mut::<bevy::prelude::Time<bevy::prelude::Fixed>>()
                .set_timestep(std::time::Duration::from_secs_f64(1.0 / 30.0));
            assert!(install_consumption(&mut app, rates, 30).is_err());
            assert!(capture(app.world_mut()).is_err());
            assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
        }
    }

    #[test]
    fn failed_owner_or_timestep_latches_and_reinsertion_cannot_publish_capture() {
        use crate::{
            config::ServerConfig,
            simulation::{SNAPSHOT_SCHEMA_PLAYERS, WorldSnapshot, build_app, capture},
        };
        for failure in ["owner", "timestep", "missing-fixed"] {
            let registry = registry();
            let snapshot = WorldSnapshot {
                schema_version: SNAPSHOT_SCHEMA_PLAYERS,
                native_players: Some(registry.snapshot()),
                ..Default::default()
            };
            let mut app = build_app(&ServerConfig::default(), &snapshot).unwrap();
            install_consumption(
                &mut app,
                ConsumptionConfig {
                    oxygen: 0,
                    water: 0,
                    food: 30,
                },
                30,
            )
            .unwrap();
            attach(&mut app.world_mut().resource_mut::<PlayerRegistry>(), 1, 1);
            let before = app.world().resource::<PlayerRegistry>().snapshot();
            let tick_before = app
                .world()
                .resource::<crate::simulation::SimulationClock>()
                .tick;
            let removed = if failure == "owner" {
                app.world_mut().remove_resource::<PlayerRegistry>()
            } else {
                None
            };
            let fixed = if failure == "missing-fixed" {
                app.world_mut()
                    .remove_resource::<bevy::prelude::Time<bevy::prelude::Fixed>>()
            } else {
                None
            };
            if failure == "timestep" {
                app.world_mut()
                    .resource_mut::<bevy::prelude::Time<bevy::prelude::Fixed>>()
                    .set_timestep(std::time::Duration::from_secs(1));
            }
            app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
            assert!(consumption_runtime_health(app.world()).is_err());
            assert_eq!(
                app.world()
                    .resource::<crate::simulation::SimulationClock>()
                    .tick,
                tick_before
            );
            if let Some(registry) = removed {
                app.insert_resource(registry);
            }
            if let Some(fixed) = fixed {
                app.insert_resource(fixed);
            }
            app.world_mut()
                .resource_mut::<bevy::prelude::Time<bevy::prelude::Fixed>>()
                .set_timestep(std::time::Duration::from_secs_f64(1.0 / 30.0));
            app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
            assert!(consumption_runtime_health(app.world()).is_err());
            assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
            assert_eq!(
                app.world()
                    .resource::<crate::simulation::SimulationClock>()
                    .tick,
                tick_before
            );
            assert!(capture(app.world_mut()).is_err());
        }
    }

    #[test]
    fn consumed_checkpoint_round_trips_and_only_reactivated_players_resume() {
        let mut registry = registry();
        attach(&mut registry, 1, 1);
        attach(&mut registry, 2, 2);
        registry.detach(2);
        assert_eq!(registry.consume_activated(rates()).unwrap(), 1);
        let before = registry.snapshot();
        let encoded = serde_json::to_vec(&before).unwrap();
        let decoded: PlayerSnapshot = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, before);
        let context = decoded.context().clone();
        let mut restored = PlayerRegistry::new(decoded, &context, 64).unwrap();
        assert_eq!(restored.consume_activated(rates()).unwrap(), 0);
        assert_eq!(restored.snapshot(), before);
        restored.reserve(key(1), 1, initial()).unwrap();
        assert_eq!(restored.consume_activated(rates()).unwrap(), 0);
        restored.activate(1).unwrap();
        assert_eq!(restored.consume_activated(rates()).unwrap(), 1);
        assert_eq!(restored.projection(1).unwrap().revision, 3);
        assert_eq!(restored.projection(1).unwrap().checkpoint.vitals.food, 22);
        assert_eq!(
            restored.snapshot().projection(key(2)).unwrap().checkpoint,
            initial()
        );
    }
}

/// Independently authored integer units per simulated second. No regeneration,
/// temperature, or original gameplay rates are inferred.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConsumptionConfig {
    pub oxygen: i32,
    pub water: i32,
    pub food: i32,
}
impl ConsumptionConfig {
    pub fn validate(self) -> anyhow::Result<()> {
        for (field, rate) in [
            ("oxygen", self.oxygen),
            ("water", self.water),
            ("food", self.food),
        ] {
            anyhow::ensure!(
                (0..=10_000_000).contains(&rate),
                "network.player_consumption.{field} must be 0..=10000000"
            );
        }
        anyhow::ensure!(
            self.oxygen != 0 || self.water != 0 || self.food != 0,
            "network.player_consumption requires at least one positive rate"
        );
        Ok(())
    }
    fn for_tick(self, tick: u64, tick_hz: u32) -> ConsumptionRates {
        let delta = |rate: i32| {
            let before = u128::from(tick) * rate as u128 / u128::from(tick_hz);
            let after = (u128::from(tick) + 1) * rate as u128 / u128::from(tick_hz);
            (after - before) as i32
        };
        ConsumptionRates {
            oxygen: delta(self.oxygen),
            water: delta(self.water),
            food: delta(self.food),
        }
    }
}

/// Explicit opt-in authored health units per second for pre-batch empty needs.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DepletionDamageConfig {
    pub oxygen: i32,
    pub water: i32,
    pub food: i32,
}
impl DepletionDamageConfig {
    pub fn validate(self) -> anyhow::Result<()> {
        for (field, rate) in [
            ("oxygen", self.oxygen),
            ("water", self.water),
            ("food", self.food),
        ] {
            anyhow::ensure!(
                (0..=10_000_000).contains(&rate),
                "network.player_depletion_damage.{field} must be 0..=10000000"
            );
        }
        anyhow::ensure!(
            self.oxygen != 0 || self.water != 0 || self.food != 0,
            "network.player_depletion_damage requires at least one positive rate"
        );
        Ok(())
    }
    fn for_tick(self, tick: u64, tick_hz: u32) -> DepletionDamageRates {
        let rates = ConsumptionConfig {
            oxygen: self.oxygen,
            water: self.water,
            food: self.food,
        }
        .for_tick(tick, tick_hz);
        DepletionDamageRates {
            oxygen: rates.oxygen,
            water: rates.water,
            food: rates.food,
        }
    }
}

/// Reuse schema14's existing declaration fingerprint. With no enabled rules,
/// retain the exact legacy JSON bytes; all enabled rules bind the actual rate.
pub(crate) fn player_declaration_digest(
    declaration: &crate::config::PlayerPersistenceConfig,
    consumption: Option<ConsumptionConfig>,
    actual_tick_hz: u32,
) -> anyhow::Result<[u8; 32]> {
    use sha2::Digest;
    let bytes = match consumption {
        None => serde_json::to_vec(declaration)?,
        Some(rates) => {
            rates.validate()?;
            anyhow::ensure!(
                (1..=240).contains(&actual_tick_hz),
                "invalid consumption simulation rate"
            );
            serde_json::to_vec(&(
                "authored_player_rules_v1",
                declaration,
                rates,
                actual_tick_hz,
            ))?
        }
    };
    Ok(sha2::Sha256::digest(bytes).into())
}

pub(crate) fn player_inventory_declaration_digest(
    declaration: &crate::config::PlayerPersistenceConfig,
    consumption: Option<ConsumptionConfig>,
    damage: Option<DepletionDamageConfig>,
    actual_tick_hz: u32,
    mode: crate::native_player_inventory::PlayerInventoryMode,
) -> anyhow::Result<[u8; 32]> {
    use crate::native_player_inventory::PlayerInventoryMode;
    use sha2::Digest;
    let base =
        player_survival_declaration_digest(declaration, consumption, damage, actual_tick_hz)?;
    let format = match mode {
        PlayerInventoryMode::LocalV1 => return Ok(base),
        PlayerInventoryMode::TransfersV2 => 2_u32,
        PlayerInventoryMode::AssignmentsV3 => 3_u32,
    };
    Ok(sha2::Sha256::digest(serde_json::to_vec(&(
        "authored_player_inventory_transfers_v1",
        true,
        mode.snapshot_schema(),
        format,
        base,
    ))?)
    .into())
}
pub(crate) fn inventory_pin_v2_overhead_bytes() -> usize {
    leave::inventory_pin_v2_overhead_bytes()
}

pub(crate) fn player_survival_declaration_digest(
    declaration: &crate::config::PlayerPersistenceConfig,
    consumption: Option<ConsumptionConfig>,
    damage: Option<DepletionDamageConfig>,
    actual_tick_hz: u32,
) -> anyhow::Result<[u8; 32]> {
    use sha2::Digest;
    if let Some(damage) = damage {
        damage.validate()?;
        let consumption = consumption.ok_or_else(|| {
            anyhow::anyhow!("player depletion damage requires player consumption")
        })?;
        consumption.validate()?;
        anyhow::ensure!(
            (1..=240).contains(&actual_tick_hz),
            "invalid survival simulation rate"
        );
        return Ok(sha2::Sha256::digest(serde_json::to_vec(&(
            "authored_player_depletion_damage_v1",
            declaration,
            consumption,
            damage,
            actual_tick_hz,
        ))?)
        .into());
    }
    player_declaration_digest(declaration, consumption, actual_tick_hz)
}

#[derive(Resource)]
pub(crate) struct ConsumptionRuntime {
    failed: bool,
    tick_hz: u32,
}

/// Failed gameplay intervals cannot advance the durable tick. In particular,
/// removing Time<Fixed> must latch before Finish's required time resource runs.
/// With consumption omitted, this condition preserves the ordinary schedule.
pub(crate) fn consumption_can_finish(state: Option<Res<ConsumptionRuntime>>) -> bool {
    state.is_none_or(|state| !state.failed)
}

fn validate_consumption_timestep(world: &World, tick_hz: u32) -> Result<(), PlayerError> {
    let expected = std::time::Duration::from_secs_f64(1.0 / f64::from(tick_hz));
    if world
        .get_resource::<bevy::prelude::Time<bevy::prelude::Fixed>>()
        .is_none_or(|time| time.timestep() != expected)
    {
        return Err(PlayerError::InvalidContext);
    }
    Ok(())
}

/// Failure remains latched until process restart; capture must never publish a
/// state after an unsuccessful authored gameplay step.
pub fn consumption_runtime_health(world: &World) -> anyhow::Result<()> {
    anyhow::ensure!(
        !world
            .get_resource::<ConsumptionRuntime>()
            .is_some_and(|state| state.failed),
        "authored player consumption failed"
    );
    Ok(())
}

/// Check ownership before Bevy itself reads Fixed time, even on a frame with
/// no fixed interval. This cut validates health only, never authentication or
/// player values; the authoritative eligibility cut remains immediately before debit.
pub(crate) fn reconcile_consumption_runtime(world: &mut World) -> anyhow::Result<()> {
    let Some(runtime) = world.get_resource::<ConsumptionRuntime>() else {
        return Ok(());
    };
    let tick_hz = runtime.tick_hz;
    let result = (|| -> anyhow::Result<()> {
        consumption_runtime_health(world)?;
        anyhow::ensure!(
            world.contains_resource::<crate::simulation::SimulationClock>(),
            "player consumption requires SimulationClock"
        );
        anyhow::ensure!(
            world.contains_resource::<PlayerRegistry>(),
            "player consumption registry missing"
        );
        validate_consumption_timestep(world, tick_hz)?;
        Ok(())
    })();
    if result.is_err() {
        world.resource_mut::<ConsumptionRuntime>().failed = true;
        crate::network::stop_admission(world);
    }
    result
}

pub(crate) fn install_consumption(
    app: &mut bevy::prelude::App,
    config: ConsumptionConfig,
    tick_hz: u32,
) -> anyhow::Result<()> {
    install_survival(app, config, None, tick_hz)
}

pub(crate) fn install_survival(
    app: &mut bevy::prelude::App,
    config: ConsumptionConfig,
    damage: Option<DepletionDamageConfig>,
    tick_hz: u32,
) -> anyhow::Result<()> {
    use bevy::prelude::{FixedUpdate, IntoScheduleConfigs};
    config.validate()?;
    if let Some(damage) = damage {
        damage.validate()?;
    }
    anyhow::ensure!(
        damage.is_none()
            || app
                .world()
                .get_resource::<PlayerRegistry>()
                .is_none_or(|registry| registry.private_leave_proof.is_none()),
        "private leave proof refuses depletion damage"
    );
    anyhow::ensure!(
        (1..=240).contains(&tick_hz),
        "invalid consumption simulation rate"
    );
    anyhow::ensure!(
        !app.world().contains_resource::<ConsumptionRuntime>(),
        "player consumption already installed"
    );
    app.insert_resource(ConsumptionRuntime {
        failed: false,
        tick_hz,
    });
    crate::simulation::install_authored_preloop_guard(app);
    if let Err(error) = validate_consumption_timestep(app.world(), tick_hz) {
        app.world_mut().resource_mut::<ConsumptionRuntime>().failed = true;
        crate::network::stop_admission(app.world_mut());
        return Err(error.into());
    }
    app.add_systems(
        FixedUpdate,
        (move |world: &mut World| {
            if consumption_runtime_health(world).is_err() {
                return;
            }
            let result = (|| -> Result<(), PlayerError> {
                let tick = world
                    .get_resource::<crate::simulation::SimulationClock>()
                    .ok_or(PlayerError::Missing)?
                    .tick;
                if tick == u64::MAX {
                    return Err(PlayerError::Exhausted);
                }
                validate_consumption_timestep(world, tick_hz)?;
                crate::network::reconcile_authored_clock(world)
                    .map_err(|_| PlayerError::InvalidContext)?;
                // This eligibility cut drains already queued auth outcomes and
                // detaches stale epochs only; it cannot publish projections.
                // Later outcomes affect the next interval's cut.
                crate::network::reconcile_player_authority(world)
                    .map_err(|_| PlayerError::InvalidIdentity)?;
                // The phase is the saved simulation tick, so restart neither loses
                // fractions nor charges elapsed wall time. A missing owner fails closed.
                advance_player_survival_boundary(
                    world,
                    config.for_tick(tick, tick_hz),
                    damage.map_or(DepletionDamageRates::ZERO, |rule| {
                        rule.for_tick(tick, tick_hz)
                    }),
                    Some(tick.checked_add(1).ok_or(PlayerError::Exhausted)?),
                )
                .map_err(|_| PlayerError::InvalidState)?;
                Ok(())
            })();
            if result.is_err() {
                world.resource_mut::<ConsumptionRuntime>().failed = true;
                crate::network::stop_admission(world);
            }
        })
        .after(crate::simulation::SimulationSet::Gameplay)
        .before(crate::simulation::SimulationSet::Finish)
        // A paused tick debits nothing; the next completed tick's boundary does.
        .run_if(crate::simulation::world_running),
    );
    app.add_systems(
        FixedUpdate,
        (|world: &mut World| {
            if consumption_runtime_health(world).is_ok()
                && crate::network::reconcile_authored_clock(world).is_ok()
            {
                crate::network::drain_player_bridge(world);
            }
        })
        .after(crate::simulation::SimulationSet::Finish),
    );
    Ok(())
}

#[cfg(test)]
mod consumption_phase_tests {
    use super::*;
    #[test]
    fn consumption_toml_errors_name_the_invalid_key_or_zero_rule() {
        let valid: ConsumptionConfig = toml::from_str("oxygen = 1\nwater = 2\nfood = 3\n").unwrap();
        assert!(valid.validate().is_ok());
        for field in ["oxygen", "water", "food"] {
            for invalid in [-1, 10_000_001] {
                let mut document = toml::Value::try_from(valid).unwrap();
                document[field] = toml::Value::Integer(invalid);
                let parsed: ConsumptionConfig = document.try_into().unwrap();
                let message = parsed.validate().unwrap_err().to_string();
                assert!(message.contains(&format!("network.player_consumption.{field}")));
                assert!(message.contains("0..=10000000"));
            }
        }
        let zero: ConsumptionConfig = toml::from_str("oxygen = 0\nwater = 0\nfood = 0\n").unwrap();
        assert!(
            zero.validate()
                .unwrap_err()
                .to_string()
                .contains("at least one positive rate")
        );
        assert!(
            toml::from_str::<ConsumptionConfig>("oxygen=1\nwater=2\nfood=3\nunknown=4\n").is_err()
        );
    }
    fn declaration() -> crate::config::PlayerPersistenceConfig {
        crate::config::PlayerPersistenceConfig {
            prospect_id: "authored".into(),
            map_url: "/Authored/Map".into(),
            prospect_row: "AuthoredRow".into(),
            difficulty: 2,
        }
    }

    #[test]
    fn transfer_policy_digest_preserves_false_and_wraps_exact_old_digest() {
        use sha2::Digest;
        let declaration = declaration();
        let rates = ConsumptionConfig {
            oxygen: 1,
            water: 2,
            food: 3,
        };
        let damage = DepletionDamageConfig {
            oxygen: 3,
            water: 2,
            food: 1,
        };
        for (consumption, damage) in [
            (None, None),
            (Some(rates), None),
            (Some(rates), Some(damage)),
        ] {
            let base =
                player_survival_declaration_digest(&declaration, consumption, damage, 7).unwrap();
            use crate::native_player_inventory::PlayerInventoryMode;
            let digest = |mode| {
                player_inventory_declaration_digest(&declaration, consumption, damage, 7, mode)
                    .unwrap()
            };
            assert_eq!(digest(PlayerInventoryMode::LocalV1), base);
            for (mode, schema, format) in [
                (PlayerInventoryMode::TransfersV2, 16_u32, 2_u32),
                (PlayerInventoryMode::AssignmentsV3, 17_u32, 3_u32),
            ] {
                let expected: [u8; 32] = sha2::Sha256::digest(
                    serde_json::to_vec(&(
                        "authored_player_inventory_transfers_v1",
                        true,
                        schema,
                        format,
                        base,
                    ))
                    .unwrap(),
                )
                .into();
                assert_eq!(digest(mode), expected);
                assert_ne!(expected, base);
            }
        }
    }
    #[test]
    fn omitted_rules_keep_exact_legacy_declaration_bytes_and_digest() {
        let declaration = declaration();
        let expected = br#"{"prospect_id":"authored","map_url":"/Authored/Map","prospect_row":"AuthoredRow","difficulty":2}"#;
        assert_eq!(serde_json::to_vec(&declaration).unwrap(), expected);
        let digest = [
            7, 17, 116, 110, 189, 117, 195, 83, 107, 237, 164, 65, 109, 200, 124, 34, 112, 176, 22,
            162, 61, 236, 204, 144, 243, 20, 7, 215, 75, 242, 77, 81,
        ];
        for hz in [1, 7, 30, 240] {
            assert_eq!(
                player_declaration_digest(&declaration, None, hz).unwrap(),
                digest
            );
        }
        let legacy = serde_json::to_vec(&crate::config::NetworkConfig::default()).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&legacy).unwrap();
        assert!(value.get("player_consumption").is_none());
    }

    #[test]
    fn enabled_rules_bind_declaration_every_rate_and_actual_hz_even_zero_debits() {
        let declaration = declaration();
        let rates = ConsumptionConfig {
            oxygen: 0,
            water: 0,
            food: 1,
        };
        assert_eq!(rates.for_tick(0, 7).food, 0);
        let enabled = player_declaration_digest(&declaration, Some(rates), 7).unwrap();
        assert_ne!(
            enabled,
            player_declaration_digest(&declaration, None, 7).unwrap()
        );
        assert_ne!(
            enabled,
            player_declaration_digest(&declaration, Some(rates), 30).unwrap()
        );
        for changed in [
            ConsumptionConfig { oxygen: 1, ..rates },
            ConsumptionConfig { water: 1, ..rates },
            ConsumptionConfig { food: 2, ..rates },
        ] {
            assert_ne!(
                enabled,
                player_declaration_digest(&declaration, Some(changed), 7).unwrap()
            );
        }
        let mut changed = declaration.clone();
        changed.difficulty = 3;
        assert_ne!(
            enabled,
            player_declaration_digest(&changed, Some(rates), 7).unwrap()
        );
        for hz in [0, 241] {
            assert!(player_declaration_digest(&declaration, Some(rates), hz).is_err());
        }
        let zero = ConsumptionConfig {
            oxygen: 0,
            water: 0,
            food: 0,
        };
        assert!(player_declaration_digest(&declaration, Some(zero), 7).is_err());
    }

    #[test]
    fn rational_phase_is_exact_for_every_supported_rate_and_extreme_tick() {
        let config = ConsumptionConfig {
            oxygen: 1,
            water: 239,
            food: 10_000_000,
        };
        for hz in 1..=240 {
            for start in [0, 3, u64::MAX - u64::from(hz)] {
                let mut sums = [0_i64; 3];
                for offset in 0..hz {
                    let rates = config.for_tick(start + u64::from(offset), hz);
                    for (sum, rate) in sums.iter_mut().zip([rates.oxygen, rates.water, rates.food])
                    {
                        *sum += i64::from(rate);
                    }
                }
                assert_eq!(sums, [1, 239, 10_000_000]);
            }
        }
    }
    #[test]
    fn exhausted_tick_latches_before_mutation_and_cannot_repeat_last_charge() {
        use crate::{
            config::ServerConfig,
            simulation::{SNAPSHOT_SCHEMA_PLAYERS, SimulationClock, WorldSnapshot, build_app},
        };
        for start in [u64::MAX - 1, u64::MAX] {
            let mut registry = super::consumption_tests::registry();
            super::consumption_tests::attach(&mut registry, 1, 1);
            let initial = registry.snapshot();
            let snapshot = WorldSnapshot {
                schema_version: SNAPSHOT_SCHEMA_PLAYERS,
                tick: start,
                native_players: Some(initial.clone()),
                ..Default::default()
            };
            let mut app = build_app(
                &ServerConfig {
                    tick_hz: 1,
                    ..Default::default()
                },
                &snapshot,
            )
            .unwrap();
            app.insert_resource(registry);
            install_consumption(
                &mut app,
                ConsumptionConfig {
                    oxygen: 1,
                    water: 1,
                    food: 1,
                },
                1,
            )
            .unwrap();
            if start < u64::MAX {
                app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
                assert!(consumption_runtime_health(app.world()).is_ok());
                assert_eq!(app.world().resource::<SimulationClock>().tick, u64::MAX);
                assert_eq!(
                    app.world()
                        .resource::<PlayerRegistry>()
                        .projection(1)
                        .unwrap()
                        .revision,
                    2
                );
            }
            let before = app.world().resource::<PlayerRegistry>().snapshot();
            for _ in 0..2 {
                app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
                assert!(consumption_runtime_health(app.world()).is_err());
                assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
            }
        }
    }

    #[test]
    fn missing_registry_latches_failure_and_rejects_capture_health() {
        let mut app = bevy::prelude::App::new();
        app.insert_resource(crate::simulation::SimulationClock { tick: 0 });
        app.insert_resource(bevy::prelude::Time::<bevy::prelude::Fixed>::from_hz(30.0));
        install_consumption(
            &mut app,
            ConsumptionConfig {
                oxygen: 1,
                water: 0,
                food: 0,
            },
            30,
        )
        .unwrap();
        app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
        assert!(consumption_runtime_health(app.world()).is_err());
        assert!(
            install_consumption(
                &mut app,
                ConsumptionConfig {
                    oxygen: 1,
                    water: 0,
                    food: 0
                },
                30
            )
            .is_err()
        );
        app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
        assert!(consumption_runtime_health(app.world()).is_err());
    }
}

#[cfg(test)]
mod authored_preloop_tests {
    use super::*;
    use crate::{
        authored_world_bootstrap::{AuthoredClockConfig, AuthoredWorldBootstrap},
        config::{NetworkConfig, PlayerPersistenceConfig, ServerConfig},
        experimental::{
            peer_lab::{PeerLab, PeerLabConfig, PeerLabPlugin},
            release::ReleaseProfile,
        },
        simulation::{SNAPSHOT_SCHEMA_PLAYERS, SimulationClock, WorldSnapshot, build_app, capture},
    };
    use bevy::{
        prelude::{App, Fixed, Time},
        time::TimeUpdateStrategy,
    };

    fn clock() -> AuthoredClockConfig {
        AuthoredClockConfig {
            initial_minute: 480,
            seconds_per_day: 3600,
            tick_hz: 30,
        }
    }
    fn app(clock_enabled: bool, consumption_enabled: bool) -> App {
        let mut registry = super::consumption_tests::registry();
        super::consumption_tests::attach(&mut registry, 1, 1);
        let snapshot = WorldSnapshot {
            schema_version: SNAPSHOT_SCHEMA_PLAYERS,
            native_players: Some(registry.snapshot()),
            ..Default::default()
        };
        let config = ServerConfig {
            network: NetworkConfig {
                release_profile: Some("authored-release.toml".into()),
                data_pak: Some("authored-catalog.pak".into()),
                authored_gameplay: Some("authored-gameplay.json".into()),
                player_persistence: Some(PlayerPersistenceConfig {
                    prospect_id: "authored".into(),
                    map_url: "/Authored/Map".into(),
                    prospect_row: "AuthoredRow".into(),
                    difficulty: 2,
                }),
                authored_world: Some(AuthoredWorldBootstrap {
                    seed: 42,
                    seed_initialised: true,
                    flod_tile_count: 0,
                    clock: clock_enabled.then(clock),
                }),
                player_consumption: consumption_enabled.then_some(ConsumptionConfig {
                    oxygen: 30,
                    water: 30,
                    food: 30,
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut app = build_app(&config, &snapshot).unwrap();
        app.insert_resource(registry)
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
        // Warm TimePlugin's initial zero delta, then exercise an ordinary frame.
        app.update();
        app.update();
        assert_eq!(app.world().resource::<SimulationClock>().tick, 1);
        app
    }

    /// A transport-free planned lab: the real poll plugin must return on
    /// failed health before trying to receive or publish. No socket is bound.
    fn add_unbound_lab(app: &mut App, clock_enabled: bool) {
        let config = NetworkConfig {
            enabled: true,
            port: 0,
            release_profile: Some(ReleaseProfile::fixture_path("3.0.35")),
            ..Default::default()
        };
        let mut prepared =
            crate::network::prepare_session(&config, crate::network::peer_lab_config(&config))
                .unwrap()
                .unwrap();
        let mut lab = std::mem::replace(
            &mut prepared.session_mut().lab,
            PeerLab::prepare(PeerLabConfig::default()).unwrap(),
        );
        if clock_enabled {
            lab.enable_authored_time_of_day(clock().prepare().unwrap(), 0)
                .unwrap();
        }
        app.insert_resource(lab).add_plugins(PeerLabPlugin);
    }

    #[test]
    fn normal_app_update_latches_missing_owners_and_wrong_rate_before_drivers_and_poll() {
        // Each feature independently protects normal App::update. Both together
        // additionally prove that installing the shared guard twice is harmless.
        for (clock_enabled, consumption_enabled) in [(true, false), (false, true), (true, true)] {
            for with_lab in [false, true] {
                for failure in ["fixed", "clock", "slow-fixed"] {
                    let mut app = app(clock_enabled, consumption_enabled);
                    let before = app.world().resource::<PlayerRegistry>().snapshot();
                    let tick = app.world().resource::<SimulationClock>().tick;
                    if with_lab {
                        add_unbound_lab(&mut app, clock_enabled);
                    }
                    let sent = app
                        .world()
                        .get_resource::<PeerLab>()
                        .map(|lab| lab.stats().game_state_updates_sent);
                    let time = app
                        .world()
                        .resource::<Time<bevy::prelude::Virtual>>()
                        .elapsed();
                    let owner = if failure == "clock" {
                        app.world_mut().remove_resource::<SimulationClock>()
                    } else {
                        None
                    };
                    let fixed = if failure == "fixed" {
                        app.world_mut().remove_resource::<Time<Fixed>>()
                    } else {
                        None
                    };
                    if failure == "slow-fixed" {
                        app.insert_resource(TimeUpdateStrategy::ManualDuration(
                            std::time::Duration::from_millis(1),
                        ));
                        app.world_mut()
                            .resource_mut::<Time<Fixed>>()
                            .set_timestep(std::time::Duration::from_secs(60));
                    }
                    // No catch_unwind: a Bevy missing-resource panic fails the test.
                    app.update();
                    if let Some(lab) = app.world().get_resource::<PeerLab>() {
                        assert!(!lab.is_admitting());
                    }
                    assert_eq!(
                        app.world()
                            .get_resource::<PeerLab>()
                            .map(|lab| lab.stats().game_state_updates_sent),
                        sent
                    );
                    assert_eq!(
                        app.world()
                            .resource::<Time<bevy::prelude::Virtual>>()
                            .elapsed(),
                        time
                    );
                    assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
                    if clock_enabled {
                        assert!(
                            crate::network::authored_clock_runtime_health(app.world()).is_err()
                        );
                    }
                    if consumption_enabled {
                        assert!(consumption_runtime_health(app.world()).is_err());
                    }
                    assert!(capture(app.world_mut()).is_err());
                    if let Some(owner) = owner {
                        app.insert_resource(owner);
                    }
                    if let Some(fixed) = fixed {
                        app.insert_resource(fixed);
                    }
                    app.world_mut()
                        .resource_mut::<Time<Fixed>>()
                        .set_timestep(std::time::Duration::from_secs_f64(1.0 / 30.0));
                    app.update();
                    assert_eq!(app.world().resource::<SimulationClock>().tick, tick);
                    assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
                    if clock_enabled {
                        assert!(
                            crate::network::authored_clock_runtime_health(app.world()).is_err()
                        );
                    }
                    if consumption_enabled {
                        assert!(consumption_runtime_health(app.world()).is_err());
                    }
                    assert!(capture(app.world_mut()).is_err());
                }
            }
        }
    }

    #[test]
    fn missing_fixed_after_first_is_caught_before_the_fixed_loop_driver() {
        let mut app = app(false, true);
        let before = app.world().resource::<PlayerRegistry>().snapshot();
        let tick = app.world().resource::<SimulationClock>().tick;
        // A later owner change must also be checked after First/TimeSystems.
        app.add_systems(bevy::prelude::PreUpdate, |world: &mut World| {
            world.remove_resource::<Time<Fixed>>();
        });
        app.update();
        assert!(consumption_runtime_health(app.world()).is_err());
        assert_eq!(app.world().resource::<SimulationClock>().tick, tick);
        assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
        assert!(capture(app.world_mut()).is_err());
    }

    #[test]
    fn omitted_features_keep_normal_app_time_and_fixed_ticks() {
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
        app.update();
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<SimulationClock>().tick, 3);
        assert!(capture(app.world_mut()).is_ok());
        assert!(!app.world().contains_resource::<ConsumptionRuntime>());
    }
}

/// Exclusive world boundary for atomic first issuance and returning activation.
/// Preparation never exposes a token or an unchecked registry commit API.
pub fn activate_player(world: &mut World, epoch: u64) -> anyhow::Result<PlayerProjection> {
    let registry = world
        .get_resource::<PlayerRegistry>()
        .ok_or(PlayerError::Missing)?;
    if !registry.has_inventory() {
        return Ok(world.resource_mut::<PlayerRegistry>().activate(epoch)?);
    }
    let mut generation = crate::simulation::capture(world)?;
    let registry = world.resource::<PlayerRegistry>();
    registry.proof_health()?;
    anyhow::ensure!(
        !registry.is_leaving(epoch),
        "player activation conflicts with leave"
    );
    let held = registry
        .attachments
        .get(&epoch)
        .ok_or(PlayerError::Missing)?;
    let projection = registry.projection(epoch).ok_or(PlayerError::Missing)?;
    let mut players = generation
        .native_players
        .take()
        .ok_or(PlayerError::Missing)?;
    let mut inventory = generation
        .player_inventory
        .take()
        .ok_or(PlayerError::Missing)?;
    if let Some(record) = &held.pending {
        players
            .records
            .try_reserve(1)
            .map_err(|_| PlayerError::Limit)?;
        inventory = inventory.issue(record.id)?;
        players.records.push(record.clone());
        players.records.sort_by_key(|r| r.key);
    } else {
        anyhow::ensure!(
            inventory.bag(projection.player_id).is_some(),
            "returning player bag missing"
        );
    }
    generation.native_players = Some(players);
    generation.player_inventory = Some(inventory);
    preflight_live(&mut generation, &registry.attachments)?;
    let players = generation.native_players.expect("preflight players");
    let inventory = generation.player_inventory.expect("preflight inventory");
    // No allocation, validation, callbacks or fallible work beyond this point.
    let mut registry = world.resource_mut::<PlayerRegistry>();
    registry.snapshot = players;
    registry.inventory = Some(inventory);
    let held = registry
        .attachments
        .get_mut(&epoch)
        .expect("staged attachment");
    held.pending = None;
    held.activated = true;
    Ok(projection)
}

pub fn apply_player_inventory_action(
    world: &mut World,
    key: PlayerKey,
    epoch: u64,
    request: &crate::native_player_inventory::PlayerInventoryRequestV1,
) -> anyhow::Result<crate::native_inventory::InventoryActionOutcomeV1> {
    if matches!(
        world
            .get_resource::<PlayerRegistry>()
            .and_then(|r| r.inventory_mode()),
        Some(
            crate::native_player_inventory::PlayerInventoryMode::TransfersV2
                | crate::native_player_inventory::PlayerInventoryMode::AssignmentsV3
        )
    ) {
        reconcile_consumption_runtime(world)?;
        crate::network::reconcile_player_authority(world)?;
    }
    let generation = crate::simulation::capture(world)?;
    let registry = world
        .get_resource::<PlayerRegistry>()
        .ok_or(PlayerError::Missing)?;
    registry.proof_health()?;
    let held = registry
        .attachments
        .get(&epoch)
        .ok_or(PlayerError::Missing)?;
    anyhow::ensure!(
        held.key == key
            && held.activated
            && held.pending.is_none()
            && !registry.leaves.contains_key(&key),
        "player inventory authority refused"
    );
    let projection = registry.projection(epoch).ok_or(PlayerError::Missing)?;
    anyhow::ensure!(
        projection.player_id == request.player_id,
        "player inventory authority refused"
    );
    let (mut prepared, outcome) = crate::native_player_inventory::stage_owned(generation, request)?;
    if outcome == crate::native_inventory::InventoryActionOutcomeV1::Applied {
        preflight_live(&mut prepared, &registry.attachments)?;
        let players = prepared.native_players.expect("preflight players");
        let inventory = prepared.player_inventory.expect("preflight inventory");
        let mut registry = world.resource_mut::<PlayerRegistry>();
        registry.snapshot = players;
        registry.inventory = Some(inventory);
    }
    Ok(outcome)
}

pub(crate) fn drain_inventory_activations(world: &mut World) -> Vec<u64> {
    let epochs = world
        .get_resource_mut::<PlayerRegistry>()
        .map(|mut r| std::mem::take(&mut r.activation_requests))
        .unwrap_or_default();
    let mut failed = Vec::new();
    for epoch in epochs {
        if activate_player(world, epoch).is_err() {
            world.resource_mut::<PlayerRegistry>().detach(epoch);
            failed.push(epoch);
        }
    }
    failed
}

/// Schemas 15–17 keep survival in the same exclusive full-generation admission
/// boundary. Schema 14 retains its original registry and proof behavior.
pub fn consume_player_vitals(world: &mut World, rates: ConsumptionRates) -> anyhow::Result<usize> {
    advance_player_survival(world, rates, DepletionDamageRates::ZERO)
}

/// Direct batches preserve the current simulation tick. Scheduled batches use
/// the completed tick for full-generation preflight before committing players.
pub fn advance_player_survival(
    world: &mut World,
    rates: ConsumptionRates,
    damage: DepletionDamageRates,
) -> anyhow::Result<usize> {
    advance_player_survival_boundary(world, rates, damage, None)
}

// Only these unsigned decimal widths can change during survival. A
// continuation can grow when its revision crosses a power of ten, or
// shrink when a need or health crosses one in the opposite direction.
fn survival_digits(record: &PlayerRecord) -> u32 {
    let v = record.checkpoint.vitals;
    record.revision.max(1).ilog10()
        + 1
        + [v.health, v.oxygen, v.water, v.food]
            .into_iter()
            .map(|n| n.max(1).ilog10() + 1)
            .sum::<u32>()
}

fn stage_wider_records<'a>(
    players: &mut PlayerSnapshot,
    resumes: impl Iterator<Item = &'a PlayerRecord>,
) -> Result<Vec<(usize, PlayerRecord)>, PlayerError> {
    let mut pinned = Vec::new();
    for resume in resumes {
        let index = players
            .records
            .binary_search_by_key(&resume.key, |r| r.key)
            .map_err(|_| PlayerError::Missing)?;
        let record = &mut players.records[index];
        if survival_digits(resume) > survival_digits(record) {
            pinned.push((index, std::mem::replace(record, resume.clone())));
        }
    }
    Ok(pinned)
}

// Any subset of waiting players may cancel after another player's edit.
// Check each player's larger representation in one pass, then restore the
// exact cutoffs before publishing. Failed generations are discarded.
fn preflight_live(
    generation: &mut crate::simulation::WorldSnapshot,
    attachments: &BTreeMap<u64, Attachment>,
) -> anyhow::Result<()> {
    let pinned = stage_wider_records(
        generation
            .native_players
            .as_mut()
            .ok_or(PlayerError::Missing)?,
        attachments.values().filter_map(|held| held.resume.as_ref()),
    )?;
    crate::persistence::SnapshotStore::preflight(generation)?;
    let players = generation
        .native_players
        .as_mut()
        .expect("preflight players");
    for (index, record) in pinned {
        players.records[index] = record;
    }
    Ok(())
}

fn advance_player_survival_boundary(
    world: &mut World,
    rates: ConsumptionRates,
    damage: DepletionDamageRates,
    completed_tick: Option<u64>,
) -> anyhow::Result<usize> {
    let registry = world
        .get_resource::<PlayerRegistry>()
        .ok_or(PlayerError::Missing)?;
    anyhow::ensure!(
        registry.private_leave_proof.is_none() || damage.is_zero(),
        "private leave proof refuses depletion damage"
    );
    if !registry.has_inventory() {
        return Ok(world
            .resource_mut::<PlayerRegistry>()
            .advance_activated(rates, damage)?);
    }
    registry.proof_health()?;
    crate::network::authored_clock_runtime_health(world)?;
    consumption_runtime_health(world)?;
    if ((rates.oxygen == 0 && rates.water == 0 && rates.food == 0) && damage.is_zero())
        || !registry
            .attachments
            .values()
            .any(|held| held.activated || held.resume.is_some())
    {
        return Ok(0);
    }
    let mut staged = PlayerRegistry::new(
        registry.snapshot(),
        registry.snapshot.context(),
        registry.max_live,
    )?;
    staged.attachments = registry.attachments.clone();
    let changed = staged.advance_activated(rates, damage)?;
    let waiting_changed = staged
        .attachments
        .iter()
        .any(|(epoch, held)| held.resume != registry.attachments[epoch].resume);
    if changed > 0 || waiting_changed {
        let mut generation = crate::simulation::capture(world)?;
        generation.native_players = Some(staged.snapshot);
        if let Some(tick) = completed_tick {
            generation.tick = tick;
        }
        preflight_live(&mut generation, &staged.attachments)?;
        let mut registry = world.resource_mut::<PlayerRegistry>();
        registry.attachments = staged.attachments;
        registry.snapshot = generation.native_players.expect("preflight players");
    }
    Ok(changed)
}

/// Authoritative checkpoint edits for an activated matching player. Inventory
/// contents and both inventory revision domains remain unchanged.
pub fn edit_player_checkpoint(
    world: &mut World,
    key: PlayerKey,
    epoch: u64,
    expected_revision: u64,
    checkpoint: PlayerCheckpoint,
) -> anyhow::Result<PlayerProjection> {
    let mut generation = crate::simulation::capture(world)?;
    let registry = world.resource::<PlayerRegistry>();
    let held = registry
        .attachments
        .get(&epoch)
        .ok_or(PlayerError::Missing)?;
    anyhow::ensure!(
        held.key == key
            && held.activated
            && held.pending.is_none()
            && !registry.leaves.contains_key(&key),
        "player checkpoint authority refused"
    );
    anyhow::ensure!(
        registry.has_inventory(),
        "world checkpoint edits require schema 15, 16 or 17"
    );
    let players = generation
        .native_players
        .as_mut()
        .ok_or(PlayerError::Missing)?;
    let record = players
        .records
        .iter_mut()
        .find(|r| r.key == key)
        .ok_or(PlayerError::Missing)?;
    let revision = prepare_checkpoint_edit(record, expected_revision, &checkpoint)?;
    record.revision = revision;
    record.checkpoint = checkpoint;
    let projection = record.projection(false);
    preflight_live(&mut generation, &registry.attachments)?;
    world.resource_mut::<PlayerRegistry>().snapshot =
        generation.native_players.expect("preflight players");
    Ok(projection)
}

/// One session location to commit into its player's checkpoint
/// ([`save_location_batch`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct LocationSave {
    pub key: PlayerKey,
    pub epoch: u64,
    pub location_cm: [f64; 3],
}

/// What [`save_location_batch`] did with one save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocationSaveOutcome {
    /// A new revision carries the location; nothing else changed.
    Saved,
    /// The checkpoint already holds it: no revision is consumed.
    Unchanged,
    /// Not an activated matching attachment, already cut off for leave, a
    /// duplicate or invalid edit: nothing changed.
    Refused,
    /// Eligible, but a box or the world height limit would block the return,
    /// or the live layout is missing. The previous location stays. A close
    /// still needs the rest of its checkpoint written.
    Blocked,
}

impl PlayerRegistry {
    /// Prepare every save against the current records: the attachment must
    /// match key and epoch, be activated and committed and not leaving; the
    /// record's current checkpoint with only its location replaced passes the
    /// ordinary edit rules (validation, compare-and-swap on the current
    /// revision, same recipe, one revision). Nothing is mutated.
    fn prepare_location_saves(
        &self,
        saves: &[LocationSave],
        clears: impl Fn([f64; 3]) -> bool,
    ) -> (
        Vec<(usize, u64, PlayerCheckpoint)>,
        Vec<LocationSaveOutcome>,
    ) {
        let mut edits = Vec::with_capacity(saves.len());
        let mut outcomes = Vec::with_capacity(saves.len());
        let mut keys = std::collections::BTreeSet::new();
        for save in saves {
            let outcome = (|| {
                let held = self.attachments.get(&save.epoch)?;
                if held.key != save.key
                    || !held.activated
                    || held.pending.is_some()
                    || self.leaves.contains_key(&save.key)
                    || !keys.insert(save.key)
                {
                    return None;
                }
                if !clears(save.location_cm) {
                    return Some(LocationSaveOutcome::Blocked);
                }
                let index = self
                    .snapshot
                    .records
                    .binary_search_by_key(&save.key, |record| record.key)
                    .ok()?;
                let record = &self.snapshot.records[index];
                validate_selected_record(record, self.snapshot.high_water).ok()?;
                self.snapshot
                    .context()
                    .check_rows(&record.checkpoint)
                    .ok()?;
                if record.checkpoint.location_cm == save.location_cm {
                    return Some(LocationSaveOutcome::Unchanged);
                }
                let mut next = record.checkpoint;
                next.location_cm = save.location_cm;
                let revision = prepare_checkpoint_edit(record, record.revision, &next).ok()?;
                edits.push((index, revision, next));
                Some(LocationSaveOutcome::Saved)
            })()
            .unwrap_or(LocationSaveOutcome::Refused);
            outcomes.push(outcome);
        }
        (edits, outcomes)
    }

    /// Pin only edits authorized at the close boundary, before detaching.
    /// No peer, attachment or generation is held for retry.
    fn defer_prepared_closes(&mut self, closed: &[LocationSave], outcomes: &[LocationSaveOutcome]) {
        for (save, &outcome) in closed.iter().zip(outcomes) {
            if matches!(
                outcome,
                LocationSaveOutcome::Refused | LocationSaveOutcome::Blocked
            ) {
                continue;
            }
            if let Ok(index) = self
                .snapshot
                .records
                .binary_search_by_key(&save.key, |r| r.key)
            {
                self.deferred_close_locations.insert(
                    save.key,
                    (self.snapshot.records[index].clone(), save.location_cm),
                );
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn defer_close_locations(&mut self, closed: &[LocationSave]) {
        let (_, outcomes) = self.prepare_location_saves(closed, |_| true);
        self.defer_prepared_closes(closed, &outcomes);
    }
}

/// Return (saved, refused) for the periodic location pass or teardown.
/// Only another incomplete capture keeps edits for a later pass, minus
/// blocked ones.
pub(crate) fn retry_location_batch(
    world: &mut World,
    clears: impl Fn(&World, [f64; 3]) -> bool,
) -> (u64, u64) {
    let Some(registry) = world.get_resource::<PlayerRegistry>() else {
        return (0, 0);
    };
    let count = registry.deferred_close_locations.len() as u64;
    if count == 0 {
        return (0, 0);
    }
    let mut blocked = Vec::new();
    let result = commit_deferred_locations(world, clears, &mut blocked);
    let mut registry = world.resource_mut::<PlayerRegistry>();
    // A blocked walk drops only its location. The closed player's other
    // changes still need a prompt write, even if this capture failed.
    if !blocked.is_empty() {
        registry.request_orderly_close_save();
    }
    if matches!(&result, Err(error) if error.is::<crate::simulation::IncompleteDomainEntity>()) {
        // Another player's retry must never revive a blocked location.
        for key in blocked {
            registry.deferred_close_locations.remove(&key);
        }
    } else {
        registry.deferred_close_locations.clear();
    }
    result.unwrap_or((0, count))
}

fn commit_deferred_locations(
    world: &mut World,
    clears: impl Fn(&World, [f64; 3]) -> bool,
    blocked: &mut Vec<PlayerKey>,
) -> anyhow::Result<(u64, u64)> {
    let registry = world.resource::<PlayerRegistry>();
    registry.proof_health()?;
    anyhow::ensure!(
        registry.has_inventory()
            && !registry.writer_failed
            && registry.private_leave_proof.is_none(),
        "deferred location checkpoint unavailable"
    );
    let mut players = registry.snapshot();
    let mut saved = 0;
    let mut refused = 0;
    for (before, location) in registry.deferred_close_locations.values() {
        let Ok(index) = players.records.binary_search_by_key(&before.key, |r| r.key) else {
            refused += 1;
            continue;
        };
        let record = &mut players.records[index];
        if record != before || registry.leaves.contains_key(&before.key) {
            refused += 1;
            continue;
        }
        if !clears(world, *location) {
            blocked.push(before.key);
            refused += 1;
            continue;
        }
        if record.checkpoint.location_cm != *location {
            let mut next = record.checkpoint;
            next.location_cm = *location;
            record.revision = prepare_checkpoint_edit(record, before.revision, &next)?;
            record.checkpoint = next;
            saved += 1;
        }
    }
    if refused < registry.deferred_close_locations.len() as u64 {
        commit_inventory_locations(world, players)?;
        world
            .resource_mut::<PlayerRegistry>()
            .request_orderly_close_save();
    }
    Ok((saved, refused))
}

/// Commit session locations into their players' checkpoints
/// (`network.checkpoint_saved_locations`) at an exclusive world boundary.
/// Each save replaces only the location of the current record, under the
/// rules of every other checkpoint edit, and is refused once its leave is cut
/// off. A failed checkpoint writer refuses the whole batch, as it refuses
/// inventory transfers and leave cut-offs: no later submission can publish
/// it. Schema 14 commits in memory, as survival debits do; schemas 15–17
/// stage every save and preflight the full generation once, as survival
/// does, committing all or none. The next writer submission publishes them.
/// The private leave proof refuses it: its journal binds every revision.
/// The first `close_count` offers are orderly closes. Only those that passed
/// this pass's checks may be retried if another entity prevents capture.
pub(crate) fn save_location_batch(
    world: &mut World,
    saves: &[LocationSave],
    close_count: usize,
    clears: impl Fn(&World, [f64; 3]) -> bool,
) -> anyhow::Result<Vec<LocationSaveOutcome>> {
    anyhow::ensure!(close_count <= saves.len(), "invalid location close count");
    let (edits, outcomes, staged) = {
        let registry = world
            .get_resource::<PlayerRegistry>()
            .ok_or(PlayerError::Missing)?;
        registry.proof_health()?;
        anyhow::ensure!(
            registry.private_leave_proof.is_none(),
            "private leave proof refuses saved locations"
        );
        anyhow::ensure!(
            !registry.writer_failed,
            "player checkpoint writer failed; saved locations refused"
        );
        let (edits, outcomes) =
            registry.prepare_location_saves(saves, |point| clears(world, point));
        let staged = (!edits.is_empty() && registry.has_inventory()).then(|| registry.snapshot());
        (edits, outcomes, staged)
    };
    if edits.is_empty() {
        return Ok(outcomes);
    }
    let commit = |players: &mut PlayerSnapshot| {
        for (index, revision, checkpoint) in &edits {
            let record = &mut players.records[*index];
            record.checkpoint = *checkpoint;
            record.revision = *revision;
        }
    };
    let Some(mut players) = staged else {
        commit(&mut world.resource_mut::<PlayerRegistry>().snapshot);
        return Ok(outcomes);
    };
    commit(&mut players);
    if let Err(error) = commit_inventory_locations(world, players) {
        let mut registry = world.resource_mut::<PlayerRegistry>();
        if error.is::<crate::simulation::IncompleteDomainEntity>() {
            registry.defer_prepared_closes(&saves[..close_count], &outcomes);
        }
        // A blocked close has no location to retry. Its other changes
        // still need a write as soon as a capture succeeds.
        if outcomes[..close_count].contains(&LocationSaveOutcome::Blocked) {
            registry.request_orderly_close_save();
        }
        return Err(error);
    }
    Ok(outcomes)
}

// Registry-only tests have no live lab. Never assume a bounded world is clear.
#[cfg(test)]
fn unbounded(world: &World, _: [f64; 3]) -> bool {
    crate::simulation::shared_object_declaration(world)
        .is_none_or(|layout| layout.bounds.is_empty())
}

#[cfg(test)]
pub(crate) fn save_player_locations(
    world: &mut World,
    saves: &[LocationSave],
) -> anyhow::Result<Vec<LocationSaveOutcome>> {
    save_location_batch(world, saves, 0, unbounded)
}

#[cfg(test)]
pub(crate) fn retry_close_locations(world: &mut World) -> (u64, u64) {
    retry_location_batch(world, unbounded)
}

fn commit_inventory_locations(world: &mut World, players: PlayerSnapshot) -> anyhow::Result<()> {
    let mut generation = crate::simulation::capture(world)?;
    generation.native_players = Some(players);
    preflight_live(
        &mut generation,
        &world.resource::<PlayerRegistry>().attachments,
    )?;
    world.resource_mut::<PlayerRegistry>().snapshot =
        generation.native_players.expect("preflight players");
    Ok(())
}

#[cfg(test)]
mod depletion_damage_tests {
    use super::*;
    use crate::{
        config::{PlayerPersistenceConfig, ServerConfig},
        persistence::SnapshotStore,
        simulation::{SNAPSHOT_SCHEMA_PLAYERS, SimulationClock, WorldSnapshot, build_app, capture},
    };
    use bevy::prelude::FixedUpdate;

    fn damage() -> DepletionDamageRates {
        DepletionDamageRates::new(2, 3, 4).unwrap()
    }
    fn activated() -> PlayerRegistry {
        let mut registry = super::consumption_tests::registry();
        super::consumption_tests::attach(&mut registry, 1, 1);
        registry
    }
    fn empty_needs(registry: &mut PlayerRegistry) {
        for record in &mut registry.snapshot.records {
            record.checkpoint.vitals.oxygen = 0;
            record.checkpoint.vitals.water = 0;
            record.checkpoint.vitals.food = 0;
        }
    }
    #[test]
    fn depletion_damage_samples_predebit_and_combines_one_revision() {
        let mut registry = activated();
        let initial = registry.projection(1).unwrap();
        registry.snapshot.records[0].checkpoint.vitals.oxygen = 0;
        registry.snapshot.records[0].checkpoint.vitals.water = 1;
        registry.snapshot.records[0].checkpoint.vitals.food = 0;
        assert_eq!(
            registry
                .advance_activated(ConsumptionRates::new(1, 1, 1).unwrap(), damage())
                .unwrap(),
            1
        );
        let first = registry.projection(1).unwrap();
        assert_eq!(
            first.checkpoint.vitals.health,
            initial.checkpoint.vitals.health - 6
        );
        assert_eq!(first.checkpoint.vitals.water, 0);
        assert_eq!(first.revision, initial.revision + 1);
        // Damage-only batches work even on zero-debit ticks.
        assert_eq!(
            registry
                .advance_activated(ConsumptionRates::ZERO, damage())
                .unwrap(),
            1
        );
        assert_eq!(registry.projection(1).unwrap().checkpoint.vitals.health, 75);
        assert_eq!(registry.projection(1).unwrap().revision, first.revision + 1);
        registry
            .advance_activated(
                ConsumptionRates::ZERO,
                DepletionDamageRates::new(10_000_000, 10_000_000, 10_000_000).unwrap(),
            )
            .unwrap();
        registry.snapshot.records[0].revision = u64::MAX;
        let exhausted = registry.snapshot();
        assert_eq!(
            registry
                .advance_activated(ConsumptionRates::ZERO, damage())
                .unwrap(),
            0
        );
        assert_eq!(registry.snapshot(), exhausted);
        for values in [(-1, 0, 0), (0, 10_000_001, 0), (0, 0, i32::MAX)] {
            assert!(DepletionDamageRates::new(values.0, values.1, values.2).is_err());
        }
    }
    #[test]
    fn depletion_damage_batch_rejection_is_atomic() {
        for failure in ["revision", "invalid", "missing", "pending"] {
            let mut registry = activated();
            super::consumption_tests::attach(&mut registry, 2, 2);
            empty_needs(&mut registry);
            match failure {
                "revision" => registry.snapshot.records[1].revision = u64::MAX,
                "invalid" => registry.snapshot.records[1].checkpoint.vitals.health = -1,
                "missing" => {
                    registry.snapshot.records.pop();
                }
                "pending" => {
                    registry.attachments.get_mut(&2).unwrap().pending =
                        Some(registry.snapshot.records[1].clone())
                }
                _ => unreachable!(),
            }
            let before = registry.snapshot();
            assert!(
                registry
                    .advance_activated(ConsumptionRates::ZERO, damage())
                    .is_err(),
                "{failure}"
            );
            assert_eq!(registry.snapshot(), before, "{failure}");
        }
        // An overflowed scheduled tick fails before a health-only mutation and Finish.
        // At 30 Hz, oxygen damage 30 guarantees a nonzero delta on this tick.
        let mut registry = activated();
        empty_needs(&mut registry);
        let state = WorldSnapshot {
            schema_version: SNAPSHOT_SCHEMA_PLAYERS,
            tick: u64::MAX,
            native_players: Some(registry.snapshot()),
            ..Default::default()
        };
        let mut app = build_app(&ServerConfig::default(), &state).unwrap();
        super::consumption_tests::attach(
            &mut app.world_mut().resource_mut::<PlayerRegistry>(),
            1,
            1,
        );
        install_survival(
            &mut app,
            ConsumptionConfig {
                oxygen: 0,
                water: 0,
                food: 1,
            },
            Some(DepletionDamageConfig {
                oxygen: 30,
                water: 1,
                food: 1,
            }),
            30,
        )
        .unwrap();
        let before = app.world().resource::<PlayerRegistry>().snapshot();
        app.world_mut().run_schedule(FixedUpdate);
        assert!(consumption_runtime_health(app.world()).is_err());
        assert!(capture(app.world_mut()).is_err());
        assert_eq!(app.world().resource::<SimulationClock>().tick, u64::MAX);
        assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
    }
    #[test]
    fn depletion_damage_authority_excludes_pending_and_detached() {
        let mut registry = activated();
        super::consumption_tests::attach(&mut registry, 2, 2);
        empty_needs(&mut registry);
        registry.detach(2);
        let key = registry.snapshot.records[1].key;
        registry
            .reserve(key, 3, registry.snapshot.records[1].checkpoint)
            .unwrap();
        let before = registry.snapshot.records[1].clone();
        assert_eq!(
            registry
                .advance_activated(ConsumptionRates::ZERO, damage())
                .unwrap(),
            1
        );
        assert!(registry.snapshot.records[1] == before);
        registry.detach(1);
        assert_eq!(
            registry
                .advance_activated(ConsumptionRates::ZERO, damage())
                .unwrap(),
            0
        );
    }
    #[test]
    fn depletion_damage_optin_preserves_legacy_digests() {
        use sha2::{Digest, Sha256};
        let declaration = PlayerPersistenceConfig {
            prospect_id: "authored".into(),
            map_url: "/Authored/Map".into(),
            prospect_row: "AuthoredRow".into(),
            difficulty: 2,
        };
        let consumption = ConsumptionConfig {
            oxygen: 0,
            water: 0,
            food: 1,
        };
        let rule = DepletionDamageConfig {
            oxygen: 2,
            water: 3,
            food: 4,
        };
        let plain = br#"{"prospect_id":"authored","map_url":"/Authored/Map","prospect_row":"AuthoredRow","difficulty":2}"#;
        let legacy = br#"["authored_player_rules_v1",{"prospect_id":"authored","map_url":"/Authored/Map","prospect_row":"AuthoredRow","difficulty":2},{"oxygen":0,"water":0,"food":1},7]"#;
        for (rates, golden) in [
            (None, plain.as_slice()),
            (Some(consumption), legacy.as_slice()),
        ] {
            assert_eq!(
                player_survival_declaration_digest(&declaration, rates, None, 7).unwrap(),
                <[u8; 32]>::from(Sha256::digest(golden))
            );
        }
        let enabled =
            player_survival_declaration_digest(&declaration, Some(consumption), Some(rule), 7)
                .unwrap();
        let expected = serde_json::to_vec(&(
            "authored_player_depletion_damage_v1",
            &declaration,
            consumption,
            rule,
            7u32,
        ))
        .unwrap();
        assert_eq!(enabled, <[u8; 32]>::from(Sha256::digest(expected)));
        for changed in [
            DepletionDamageConfig { oxygen: 3, ..rule },
            DepletionDamageConfig { water: 4, ..rule },
            DepletionDamageConfig { food: 5, ..rule },
        ] {
            assert_ne!(
                enabled,
                player_survival_declaration_digest(
                    &declaration,
                    Some(consumption),
                    Some(changed),
                    7
                )
                .unwrap()
            );
        }
        for changed in [
            ConsumptionConfig {
                oxygen: 1,
                ..consumption
            },
            ConsumptionConfig {
                water: 1,
                ..consumption
            },
            ConsumptionConfig {
                food: 2,
                ..consumption
            },
        ] {
            assert_ne!(
                enabled,
                player_survival_declaration_digest(&declaration, Some(changed), Some(rule), 7)
                    .unwrap()
            );
        }
        assert_ne!(
            enabled,
            player_survival_declaration_digest(&declaration, Some(consumption), Some(rule), 8)
                .unwrap()
        );
        assert!(player_survival_declaration_digest(&declaration, None, Some(rule), 7).is_err());
        for document in [
            "oxygen=0\nwater=0\nfood=0",
            "oxygen=-1\nwater=0\nfood=1",
            "oxygen=1\nwater=10000001\nfood=0",
        ] {
            assert!(
                toml::from_str::<DepletionDamageConfig>(document)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
        for document in [
            "oxygen=1\nwater=2",
            "oxygen=1\nwater=2\nfood=3\nextra=1",
            "oxygen=1.5\nwater=2\nfood=3",
        ] {
            assert!(toml::from_str::<DepletionDamageConfig>(document).is_err());
        }
        let defaults = serde_json::to_value(crate::config::NetworkConfig::default()).unwrap();
        assert!(defaults.get("player_depletion_damage").is_none());
        for hz in [1, 7, 30, 240] {
            let sum: i64 = (0..hz)
                .map(|t| i64::from(rule.for_tick(u64::from(t), hz).food))
                .sum();
            assert_eq!(sum, 4);
            let extreme = rule.for_tick(u64::MAX, hz);
            assert!((0..=4).contains(&extreme.food));
        }
    }
    #[test]
    fn depletion_damage_restart_resumes_saved_phase_schema14() {
        let mut registry = activated();
        empty_needs(&mut registry);
        let state = WorldSnapshot {
            schema_version: SNAPSHOT_SCHEMA_PLAYERS,
            native_players: Some(registry.snapshot()),
            ..Default::default()
        };
        let config = ServerConfig {
            tick_hz: 7,
            ..Default::default()
        };
        let rates = ConsumptionConfig {
            oxygen: 1,
            water: 0,
            food: 0,
        };
        let rule = DepletionDamageConfig {
            oxygen: 2,
            water: 3,
            food: 4,
        };
        let mut app = build_app(&config, &state).unwrap();
        super::consumption_tests::attach(
            &mut app.world_mut().resource_mut::<PlayerRegistry>(),
            1,
            1,
        );
        install_survival(&mut app, rates, Some(rule), 7).unwrap();
        for _ in 0..3 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        let saved = capture(app.world_mut()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let mut store = SnapshotStore::open(root.path()).unwrap();
        store.save(&saved).unwrap();
        app.world_mut().run_schedule(FixedUpdate);
        let later = capture(app.world_mut()).unwrap();
        store.save(&later).unwrap();
        let current_state = store.load().unwrap().unwrap().snapshot;
        let mut current = build_app(&config, &current_state).unwrap();
        install_survival(&mut current, rates, Some(rule), 7).unwrap();
        super::consumption_tests::attach(
            &mut current.world_mut().resource_mut::<PlayerRegistry>(),
            1,
            20,
        );
        current.world_mut().run_schedule(FixedUpdate);
        app.world_mut().run_schedule(FixedUpdate);
        assert_eq!(
            capture(current.world_mut()).unwrap(),
            capture(app.world_mut()).unwrap()
        );
        drop(store);
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.path().join("manifest.json")).unwrap())
                .unwrap();
        let current = manifest["current"]["number"].as_u64().unwrap();
        std::fs::write(
            root.path().join(format!("snapshot-{current}.json")),
            b"corrupt authored current",
        )
        .unwrap();
        let loaded = SnapshotStore::open_existing(root.path())
            .unwrap()
            .load()
            .unwrap()
            .unwrap()
            .snapshot;
        assert_eq!(loaded, saved);
        let mut previous = build_app(&config, &loaded).unwrap();
        install_survival(&mut previous, rates, Some(rule), 7).unwrap();
        super::consumption_tests::attach(
            &mut previous.world_mut().resource_mut::<PlayerRegistry>(),
            1,
            30,
        );
        previous.world_mut().run_schedule(FixedUpdate);
        assert_eq!(capture(previous.world_mut()).unwrap(), later);
        let mut reopened = build_app(&config, &loaded).unwrap();
        install_survival(&mut reopened, rates, Some(rule), 7).unwrap();
        // Offline fixed ticks have no attachment, even though the global phase advances.
        for _ in 0..2 {
            reopened.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(
            reopened.world().resource::<PlayerRegistry>().snapshot(),
            saved.native_players.clone().unwrap()
        );
        super::consumption_tests::attach(
            &mut reopened.world_mut().resource_mut::<PlayerRegistry>(),
            1,
            10,
        );
        let tick = reopened.world().resource::<SimulationClock>().tick;
        let before = reopened
            .world()
            .resource::<PlayerRegistry>()
            .projection(10)
            .unwrap();
        reopened.world_mut().run_schedule(FixedUpdate);
        let delta = rule.for_tick(tick, 7);
        assert_eq!(
            reopened
                .world()
                .resource::<PlayerRegistry>()
                .projection(10)
                .unwrap()
                .checkpoint
                .vitals
                .health,
            before.checkpoint.vitals.health - delta.oxygen - delta.water - delta.food
        );
        assert_eq!(
            reopened.world().resource::<SimulationClock>().tick,
            tick + 1
        );
    }
    #[test]
    fn depletion_damage_direct_proof_refusal_precedes_any_staging() {
        use std::{
            io::Write,
            os::unix::fs::{OpenOptionsExt, PermissionsExt},
        };
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let descriptor = root.path().join("worker-descriptor.json");
        let value = serde_json::json!({"format":1,"case_id":root.path().file_name().unwrap().to_str().unwrap(),
            "phase":1,"output":"worker-proof.jsonl","predecessor":null,"exit_seal":null});
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&descriptor)
            .unwrap();
        file.write_all(&serde_json::to_vec(&value).unwrap())
            .unwrap();
        drop(file);
        let proof = crate::leave_runtime_proof::PrivateLeaveProof::open_authored_fixture(
            &descriptor,
            root.path(),
            "11111111111111111111111111111111",
        )
        .unwrap();
        let mut registry = super::consumption_tests::registry();
        let snapshot = WorldSnapshot {
            schema_version: SNAPSHOT_SCHEMA_PLAYERS,
            native_players: Some(registry.snapshot()),
            ..Default::default()
        };
        proof.observe_load(None).unwrap();
        proof.observe_opened(&snapshot).unwrap();
        registry.enable_private_leave_proof(proof.clone()).unwrap();
        // Inject an activated authored record after proof installation so a missing
        // early guard would reach the health-changing planner, not a no-op.
        let mut selected = activated();
        empty_needs(&mut selected);
        registry.snapshot = selected.snapshot;
        registry.attachments = selected.attachments;
        let before = registry.snapshot();
        let journal = std::fs::read(root.path().join("worker-proof.jsonl")).unwrap();
        assert!(
            registry
                .advance_activated(ConsumptionRates::ZERO, damage())
                .is_err()
        );
        let mut world = World::new();
        world.insert_resource(registry);
        assert!(advance_player_survival(&mut world, ConsumptionRates::ZERO, damage()).is_err());
        assert_eq!(world.resource::<PlayerRegistry>().snapshot(), before);
        assert_eq!(
            std::fs::read(root.path().join("worker-proof.jsonl")).unwrap(),
            journal
        );
        proof.health().unwrap();
        assert_eq!(
            consume_player_vitals(&mut world, ConsumptionRates::ZERO).unwrap(),
            0
        );
        let mut app = build_app(&ServerConfig::default(), &snapshot).unwrap();
        app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .enable_private_leave_proof(proof)
            .unwrap();
        assert!(
            install_survival(
                &mut app,
                ConsumptionConfig {
                    oxygen: 0,
                    water: 0,
                    food: 1
                },
                Some(DepletionDamageConfig {
                    oxygen: 1,
                    water: 0,
                    food: 0
                }),
                30
            )
            .is_err()
        );
        assert!(!app.world().contains_resource::<ConsumptionRuntime>());
    }
}

#[cfg(test)]
mod location_save_tests {
    use super::*;

    /// A failed checkpoint writer refuses every location save, as it refuses
    /// inventory transfers and leave cut-offs; nothing changes.
    #[test]
    fn a_failed_writer_refuses_location_saves() {
        let mut registry = super::consumption_tests::registry();
        super::consumption_tests::attach(&mut registry, 1, 1);
        let key = PlayerKey::new(1, 3).unwrap();
        let mut world = World::new();
        world.insert_resource(registry);
        let save = |location_cm| LocationSave {
            key,
            epoch: 1,
            location_cm,
        };
        assert_eq!(
            save_player_locations(&mut world, &[save([110.0, 200.0, 300.0])]).unwrap(),
            [LocationSaveOutcome::Saved]
        );
        world.resource_mut::<PlayerRegistry>().writer_failed = true;
        let before = world.resource::<PlayerRegistry>().snapshot();
        assert!(save_player_locations(&mut world, &[save([120.0, 200.0, 300.0])]).is_err());
        assert_eq!(world.resource::<PlayerRegistry>().snapshot(), before);
        assert_eq!(
            before.projection(key).unwrap().checkpoint.location_cm,
            [110.0, 200.0, 300.0]
        );
    }
}
