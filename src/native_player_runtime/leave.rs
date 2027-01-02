//! Authored checkpoint cutoff and single-writer receipt association. This is
//! deliberately not a stock-client leave protocol or a complete player save.
use super::*;
use crate::{
    persistence::{SaveReceipt, SaveWorker, SaveWorkerDisconnected, SnapshotStore},
    simulation::{IncompleteDomainEntity, WorldSnapshot, capture},
};
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};

const MAX_LEAVES: usize = 64;
const MAX_ATTEMPT: Duration = Duration::from_secs(60);
pub(super) const CHECKPOINT_RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// Process-local aggregate transitions and current obligations. No player
/// identity, checkpoint contents or per-player revision is exposed or saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct PlayerLeaveCounts {
    pub cutoffs_accepted: u64,
    /// Explicit retries and automatic retries of detached controller leaves.
    pub retries_accepted: u64,
    pub durable: u64,
    pub capture_failed: u64,
    pub storage_failed: u64,
    pub worker_failed: u64,
    pub deadline_failed: u64,
    pub detached_settled: u64,
    pub pending: usize,
    pub failed: usize,
    pub durable_unsettled: usize,
    pub last_durable: Option<DurableLeaveReceipt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct DurableLeaveReceipt {
    pub generation: u64,
    pub tick: u64,
}

impl PlayerLeaveCounts {
    fn failure(&mut self, failure: LeaveFailure) {
        let count = match failure {
            LeaveFailure::Capture => &mut self.capture_failed,
            LeaveFailure::Storage => &mut self.storage_failed,
            LeaveFailure::Worker => &mut self.worker_failed,
            LeaveFailure::Deadline => &mut self.deadline_failed,
        };
        *count = count.saturating_add(1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaveFailure {
    Capture,
    Storage,
    Worker,
    Deadline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeavePhase {
    Pending,
    /// No preservation claim. The checkpoint and barrier remain owned until
    /// a retry succeeds; timeout cannot cancel or roll back a write.
    Failed(LeaveFailure),
    Durable {
        generation: u64,
        tick: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaveStatus {
    pub epoch: u64,
    pub revision: u64,
    pub phase: LeavePhase,
}

pub(super) struct LeaveOperation {
    // A cancelled and immediately repeated leave may have the same
    // epoch, attempt, revision, checkpoint and bag.
    identity: std::sync::Arc<()>,
    epoch: u64,
    record: PlayerRecord,
    inventory: Option<PlayerInventoryPin>,
    attempt: u64,
    deadline: Instant,
    phase: LeavePhase,
    retry_when_detached: bool,
    failed_at: Option<Instant>,
}
#[derive(Clone, PartialEq)]
struct PlayerInventoryPinV1 {
    recipe_id: String,
    baseline: crate::native_inventory::InventoryInitialTotalsV1,
    bag: crate::native_player_inventory::PlayerBagV1,
}
#[derive(Clone, PartialEq)]
struct PlayerInventoryPinV2 {
    recipe_id: String,
    baseline: crate::native_inventory::InventoryInitialTotalsV1,
    bag: crate::native_player_inventory::PlayerBagV2,
    mode: crate::native_player_inventory::PlayerInventoryMode,
    declaration: [u8; 32],
}
#[derive(Clone, PartialEq)]
enum PlayerInventoryPin {
    V1(PlayerInventoryPinV1),
    V2(Box<PlayerInventoryPinV2>),
}
pub(super) fn inventory_pin_v2_overhead_bytes() -> usize {
    // V2 owns a boxed pin as well as the unchanged-size V1 carrier. Both
    // roots are charged; aggregate copies already reserve the bag payload.
    std::mem::size_of::<PlayerInventoryPin>() + std::mem::size_of::<PlayerInventoryPinV2>()
        - std::mem::size_of::<crate::native_player_inventory::PlayerBagV2>()
}
fn inventory_pin(
    inventory: Option<&crate::native_player_inventory::PlayerInventorySnapshot>,
    id: u64,
    declaration: [u8; 32],
) -> std::result::Result<Option<PlayerInventoryPin>, PlayerError> {
    use crate::native_player_inventory::PlayerInventorySnapshot;
    if let Some(inventory) = inventory {
        match inventory {
            PlayerInventorySnapshot::V1(v) => {
                crate::native_inventory::player_inventory_charge(v, 8)
            }
            PlayerInventorySnapshot::V2(v) => {
                crate::native_inventory::player_inventory_v2_charge(v, 8)
            }
            PlayerInventorySnapshot::V3(v) => {
                crate::native_inventory::player_inventory_v3_charge(v, 8)
            }
        }
        .map_err(|_| PlayerError::Limit)?;
    }
    charged_inventory_pin(inventory, id, declaration)
}

// The cutoff charges the inventory directly. Submission validation already
// charges the whole section, including space for every player's pin.
fn charged_inventory_pin(
    inventory: Option<&crate::native_player_inventory::PlayerInventorySnapshot>,
    id: u64,
    declaration: [u8; 32],
) -> std::result::Result<Option<PlayerInventoryPin>, PlayerError> {
    use crate::native_player_inventory::{PlayerInventoryMode, PlayerInventorySnapshot};
    inventory
        .map(|inventory| match inventory {
            PlayerInventorySnapshot::V1(v) => Ok(PlayerInventoryPin::V1(PlayerInventoryPinV1 {
                recipe_id: v.recipe_id.clone(),
                baseline: v.baseline.clone(),
                bag: v.bag(id).ok_or(PlayerError::Missing)?.clone(),
            })),
            PlayerInventorySnapshot::V2(v) => {
                Ok(PlayerInventoryPin::V2(Box::new(PlayerInventoryPinV2 {
                    recipe_id: v.recipe_id.clone(),
                    baseline: v.baseline.clone(),
                    bag: v.bag(id).ok_or(PlayerError::Missing)?.clone(),
                    mode: PlayerInventoryMode::TransfersV2,
                    declaration,
                })))
            }
            PlayerInventorySnapshot::V3(v) => {
                Ok(PlayerInventoryPin::V2(Box::new(PlayerInventoryPinV2 {
                    recipe_id: v.transfers.recipe_id.clone(),
                    baseline: v.owner_baseline(id).map_err(|_| PlayerError::Missing)?,
                    bag: v.transfers.bag(id).ok_or(PlayerError::Missing)?.clone(),
                    mode: PlayerInventoryMode::AssignmentsV3,
                    declaration,
                })))
            }
        })
        .transpose()
}
impl LeaveOperation {
    fn set_phase(&mut self, phase: LeavePhase, now: Instant) {
        self.phase = phase;
        self.failed_at = matches!(phase, LeavePhase::Failed(_)).then_some(now);
    }

    fn detached_retry(&self, attachments: &BTreeMap<u64, Attachment>) -> Option<(Instant, u64)> {
        let failed = self.failed_at?;
        if !self.retry_when_detached || attachments.contains_key(&self.epoch) {
            return None;
        }
        Some((failed, self.attempt.checked_add(1)?))
    }

    fn start_retry(
        &mut self,
        attempt: u64,
        now: Instant,
        deadline: Instant,
        counts: &mut PlayerLeaveCounts,
    ) {
        self.attempt = attempt;
        self.deadline = deadline;
        self.set_phase(LeavePhase::Pending, now);
        counts.retries_accepted = counts.retries_accepted.saturating_add(1);
    }

    fn status(&self) -> LeaveStatus {
        LeaveStatus {
            epoch: self.epoch,
            revision: self.record.revision,
            phase: self.phase,
        }
    }
}

impl PlayerRegistry {
    pub fn leave_counts(&self) -> PlayerLeaveCounts {
        let mut counts = self.leave_counts;
        for operation in self.leaves.values() {
            match operation.phase {
                LeavePhase::Pending => counts.pending += 1,
                LeavePhase::Failed(_) => counts.failed += 1,
                LeavePhase::Durable { .. } => counts.durable_unsettled += 1,
            }
        }
        counts
    }
    /// Synchronous exclusive ECS boundary: validate an activated attachment and
    /// freeze its exact current revision before returning. No queued intent can
    /// slip past a zero-fixed-tick frame. Duplicate identity/revision reuses the
    /// same operation, without extending its deadline or taking another cutoff.
    /// Epochs are registry-validated, monotonic attachment identities, not addresses.
    pub fn request_leave(
        &mut self,
        key: PlayerKey,
        epoch: u64,
        expected_revision: u64,
        now: Instant,
        timeout: Duration,
    ) -> Result<LeaveStatus, PlayerError> {
        self.proof_health()?;
        if let Some(op) = self.leaves.get(&key) {
            // An operator cannot take over a leave the controller still owns.
            return if op.epoch == epoch
                && op.record.revision == expected_revision
                && !self.controller_cutoff(epoch)
            {
                Ok(op.status())
            } else {
                Err(PlayerError::Conflict)
            };
        }
        let deadline = attempt_deadline(now, timeout)?;
        // Bound unresolved records INCLUDING detached and durable-but-unsettled
        // records. Refusal precedes every mutation of attachment/checkpoint.
        if self.leaves.len() >= MAX_LEAVES {
            return Err(PlayerError::Limit);
        }
        if self.writer_failed {
            return Err(PlayerError::InvalidState);
        }
        let held = self.attachments.get(&epoch).ok_or(PlayerError::Missing)?;
        if held.key != key || !held.activated || held.pending.is_some() {
            return Err(PlayerError::Conflict);
        }
        let record = self
            .snapshot
            .records
            .binary_search_by_key(&key, |r| r.key)
            .ok()
            .map(|index| &self.snapshot.records[index])
            .ok_or(PlayerError::Missing)?;
        validate_selected_record(record, self.snapshot.high_water)?;
        self.snapshot.context().check_rows(&record.checkpoint)?;
        if record.revision != expected_revision {
            return Err(PlayerError::StaleRevision);
        }
        let op = LeaveOperation {
            identity: std::sync::Arc::new(()),
            epoch,
            record: record.clone(),
            inventory: inventory_pin(
                self.inventory.as_ref(),
                record.id,
                self.snapshot.context().declaration_digest(),
            )?,
            attempt: 1,
            deadline,
            phase: LeavePhase::Pending,
            retry_when_detached: false,
            failed_at: None,
        };
        let status = op.status();
        self.leaves.insert(key, op);
        self.leave_counts.cutoffs_accepted = self.leave_counts.cutoffs_accepted.saturating_add(1);
        self.attachments
            .get_mut(&epoch)
            .expect("validated attachment")
            .activated = false;
        if let Some(proof) = &self.private_leave_proof {
            let op = self.leaves.get(&key).expect("inserted cutoff");
            proof
                .cutoff(epoch, op.attempt, &op.record, self.snapshot.context())
                .map_err(|_| PlayerError::InvalidState)?;
        }
        Ok(status)
    }

    // The operator API keeps its non-cancellable barrier. A controller
    // must own a fresh cutoff to have any right to release it.
    pub(crate) fn request_controller_leave(
        &mut self,
        key: PlayerKey,
        epoch: u64,
    ) -> Result<(), PlayerError> {
        if self.is_leaving(epoch) {
            return Err(PlayerError::Conflict);
        }
        let projection = self.projection(epoch).ok_or(PlayerError::Missing)?;
        self.request_leave(key, epoch, projection.revision, Instant::now(), MAX_ATTEMPT)?;
        if self.private_leave_proof.is_none() {
            let op = self.leaves.get_mut(&key).expect("fresh controller cutoff");
            op.retry_when_detached = true;
            self.attachments
                .get_mut(&epoch)
                .expect("validated attachment")
                .resume = Some(op.record.clone());
        }
        Ok(())
    }

    /// Keep any write already submitted. Its receipt belongs only to the
    /// removed cutoff, even if an identical leave arrives in the same poll.
    pub(crate) fn resume_controller_leave(&mut self, key: PlayerKey, epoch: u64) -> bool {
        let Some(op) = self.leaves.get(&key) else {
            return false;
        };
        let Some(held) = self.attachments.get_mut(&epoch) else {
            return false;
        };
        if op.epoch != epoch
            || held.key != key
            || self.writer_failed
            || self.private_leave_proof.is_some()
        {
            return false;
        }
        let Some(record) = self.snapshot.records.iter_mut().find(|r| r.key == key) else {
            return false;
        };
        if *record != op.record {
            return false;
        }
        let Some(resume) = held.resume.take() else {
            return false;
        };
        *record = resume;
        self.leaves.remove(&key);
        held.activated = true;
        true
    }

    fn controller_cutoff(&self, epoch: u64) -> bool {
        self.attachments.get(&epoch).is_some_and(|held| {
            held.resume.is_some() || held.departing || self.private_leave_proof.is_some()
        })
    }

    pub(crate) fn can_leave_without_save(&self, key: PlayerKey, epoch: u64) -> bool {
        self.private_leave_proof.is_none()
            && !self.leaves.contains_key(&key)
            && self.attachments.get(&epoch).is_some_and(|held| {
                held.key == key && (held.activated || held.departing) && held.pending.is_none()
            })
    }

    /// Irrevocable at normal completion admission or acceptance of no-save.
    /// No new activation or edit is permitted through ACK or disconnect.
    pub(crate) fn hold_departing_player(&mut self, epoch: u64) {
        let held = self
            .attachments
            .get_mut(&epoch)
            .expect("validated attachment");
        held.activated = false;
        held.resume = None;
        held.departing = true;
    }

    pub fn leave_status(&self, key: PlayerKey, epoch: u64) -> Option<LeaveStatus> {
        self.leaves
            .get(&key)
            .filter(|op| op.epoch == epoch)
            .map(LeaveOperation::status)
    }

    pub fn is_leaving(&self, epoch: u64) -> bool {
        self.leaves.values().any(|op| op.epoch == epoch)
            || self
                .attachments
                .get(&epoch)
                .is_some_and(|held| held.departing)
    }

    /// Explicit retry. Detached controller leaves also retry automatically
    /// on the next complete capture. Both preserve the cutoff and reject late
    /// receipts from earlier attempts. Worker loss requires a restart.
    pub fn retry_leave(
        &mut self,
        key: PlayerKey,
        epoch: u64,
        now: Instant,
        timeout: Duration,
    ) -> Result<LeaveStatus, PlayerError> {
        self.proof_health()?;
        if let Some(proof) = &self.private_leave_proof {
            proof.fail(crate::leave_runtime_proof::ProofFailure::Order);
            return Err(PlayerError::InvalidState);
        }
        let deadline = attempt_deadline(now, timeout)?;
        if self.writer_failed {
            return Err(PlayerError::InvalidState);
        }
        if self.controller_cutoff(epoch) {
            return Err(PlayerError::Conflict);
        }
        let op = self.leaves.get_mut(&key).ok_or(PlayerError::Missing)?;
        if op.epoch != epoch || !matches!(op.phase, LeavePhase::Failed(_)) {
            return Err(PlayerError::Conflict);
        }
        let attempt = op.attempt.checked_add(1).ok_or(PlayerError::Exhausted)?;
        op.start_retry(attempt, now, deadline, &mut self.leave_counts);
        Ok(op.status())
    }

    /// Safe explicit settlement: durability observed AND original attachment
    /// detached. A lost completion destination needs no wire response; an
    /// operator can inspect durability, then settle. Failure never clears a key.
    pub fn settle_leave(&mut self, key: PlayerKey, epoch: u64) -> Result<(), PlayerError> {
        let op = self.leaves.get(&key).ok_or(PlayerError::Missing)?;
        if op.epoch != epoch
            || !matches!(op.phase, LeavePhase::Durable { .. })
            || self.attachments.contains_key(&epoch)
        {
            return Err(PlayerError::Conflict);
        }
        self.leaves.remove(&key);
        self.leave_counts.detached_settled = self.leave_counts.detached_settled.saturating_add(1);
        Ok(())
    }

    /// Release durable cutoffs whose original attachment has gone away. No
    /// response destination remains for these operations; pending and failed
    /// writes continue to protect their player keys.
    pub fn settle_detached_durable_leaves(&mut self) -> usize {
        let before = self.leaves.len();
        self.leaves.retain(|_, op| {
            !matches!(op.phase, LeavePhase::Durable { .. })
                || self.attachments.contains_key(&op.epoch)
        });
        let settled = before - self.leaves.len();
        self.leave_counts.detached_settled = self
            .leave_counts
            .detached_settled
            .saturating_add(settled as u64);
        settled
    }

    pub(crate) fn expire_leaves(&mut self, now: Instant) {
        for op in self.leaves.values_mut() {
            if op.phase == LeavePhase::Pending && now >= op.deadline {
                op.set_phase(LeavePhase::Failed(LeaveFailure::Deadline), now);
                self.leave_counts.failure(LeaveFailure::Deadline);
                if let Some(proof) = &self.private_leave_proof {
                    proof.fail(crate::leave_runtime_proof::ProofFailure::Order);
                }
            }
        }
    }

    fn automatic_retries_enabled(&self) -> bool {
        !self.writer_failed && self.private_leave_proof.is_none()
    }

    // Only the prompt is delayed. Any new submission can carry these cutoffs
    // sooner, each with a fresh attempt and the original record and bag (N-184).
    fn retry_detached_leaves(&mut self, now: Instant) {
        if !self.automatic_retries_enabled() {
            return;
        }
        let Some(deadline) = now.checked_add(MAX_ATTEMPT) else {
            return;
        };
        for op in self.leaves.values_mut() {
            if let Some((_, attempt)) = op.detached_retry(&self.attachments) {
                op.start_retry(attempt, now, deadline, &mut self.leave_counts);
            }
        }
    }

    /// Request a prompt write for the location accepted at close. Multiple
    /// closes coalesce. A submission keeps its own token so its completion
    /// cannot clear a request made after that snapshot was captured.
    pub(crate) fn request_orderly_close_save(&mut self) {
        self.orderly_close_save = Some(std::sync::Arc::new(()));
    }

    /// Call once per runner frame even while the writer is busy. Real monotonic
    /// time, independent of simulation ticks or the periodic autosave deadline.
    pub fn checkpoint_save_needed(&mut self, now: Instant) -> bool {
        self.expire_leaves(now);
        if self
            .checkpoint_capture_refused_at
            .is_some_and(|failed| now.saturating_duration_since(failed) < CHECKPOINT_RETRY_INTERVAL)
        {
            return false;
        }
        let close_due = self.orderly_close_save.is_some()
            && self.close_write_failed_at.is_none_or(|failed| {
                now.saturating_duration_since(failed) >= CHECKPOINT_RETRY_INTERVAL
            });
        close_due
            || self.door_saves.due(now)
            || self.leaves.values().any(|op| {
                op.phase == LeavePhase::Pending
                    || (self.automatic_retries_enabled()
                        && op
                            .detached_retry(&self.attachments)
                            .is_some_and(|(failed, _)| {
                                now.saturating_duration_since(failed) >= CHECKPOINT_RETRY_INTERVAL
                            }))
            })
    }

    fn fail_pending(&mut self, failure: LeaveFailure) {
        self.writer_failed |= failure == LeaveFailure::Worker;
        let now = Instant::now();
        for op in self.leaves.values_mut() {
            if op.phase == LeavePhase::Pending {
                op.set_phase(LeavePhase::Failed(failure), now);
                self.leave_counts.failure(failure);
                if let Some(proof) = &self.private_leave_proof {
                    proof.fail(crate::leave_runtime_proof::ProofFailure::Mismatch);
                }
            }
        }
    }
}

fn attempt_deadline(now: Instant, timeout: Duration) -> Result<Instant, PlayerError> {
    if timeout.is_zero() || timeout > MAX_ATTEMPT {
        return Err(PlayerError::Limit);
    }
    now.checked_add(timeout).ok_or(PlayerError::Exhausted)
}

// Kept with the actual single writer, never matched by generation or tick.
// At most 64 entries; each pins full authored contents as well as ID/revision.
struct IncludedLeave {
    identity: std::sync::Arc<()>,
    key: PlayerKey,
    epoch: u64,
    attempt: u64,
    record: PlayerRecord,
    inventory: Option<PlayerInventoryPin>,
}
#[derive(Default)]
struct Submission {
    leaves: Vec<IncludedLeave>,
    orderly_close_save: Option<std::sync::Arc<()>>,
    door_save: Option<std::sync::Arc<()>>,
}
impl Submission {
    fn capture(world: &mut World, snapshot: &WorldSnapshot) -> Result<Self> {
        snapshot.validate()?;
        let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() else {
            return Ok(Self::default());
        };
        for (key, op) in &registry.leaves {
            let record = snapshot.native_players.as_ref().and_then(|players| {
                players
                    .records
                    .binary_search_by_key(key, |record| record.key)
                    .ok()
                    .map(|index| &players.records[index])
            });
            ensure!(
                record == Some(&op.record)
                    && charged_inventory_pin(
                        snapshot.player_inventory.as_ref(),
                        op.record.id,
                        snapshot
                            .native_players
                            .as_ref()
                            .ok_or(PlayerError::Missing)?
                            .context()
                            .declaration_digest()
                    )? == op.inventory,
                "leave cutoff differs from captured player record"
            );
        }
        // Validate every pin before starting any retry. The new attempts
        // change only the submission metadata, never a record or bag.
        registry.retry_detached_leaves(Instant::now());
        let mut included = Vec::with_capacity(registry.leaves.len());
        for (key, op) in &registry.leaves {
            if op.phase == LeavePhase::Pending {
                included.push(IncludedLeave {
                    identity: op.identity.clone(),
                    key: *key,
                    epoch: op.epoch,
                    attempt: op.attempt,
                    record: op.record.clone(),
                    inventory: op.inventory.clone(),
                });
            }
        }
        Ok(Self {
            leaves: included,
            orderly_close_save: registry.orderly_close_save.clone(),
            door_save: registry.door_saves.pending.clone(),
        })
    }

    fn complete(self, world: &mut World, result: Result<&SaveReceipt, LeaveFailure>, now: Instant) {
        let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() else {
            return;
        };
        registry.expire_leaves(now);
        registry
            .door_saves
            .complete(self.door_save, result.is_ok(), now);
        if let (Some(included), Some(pending)) =
            (&self.orderly_close_save, &registry.orderly_close_save)
        {
            let saved_latest = result.is_ok() && std::sync::Arc::ptr_eq(included, pending);
            // A newer close shares the retry delay on a failing store.
            registry.close_write_failed_at = result.is_err().then_some(now);
            if saved_latest {
                registry.orderly_close_save = None;
            }
        }
        for included in self.leaves {
            if let Some(op) = registry.leaves.get_mut(&included.key)
                && std::sync::Arc::ptr_eq(&op.identity, &included.identity)
                && op.epoch == included.epoch
                && op.attempt == included.attempt
                && op.record == included.record
                && op.inventory == included.inventory
                && op.phase == LeavePhase::Pending
            {
                let phase = match result {
                    Ok(receipt) => LeavePhase::Durable {
                        generation: receipt.generation,
                        tick: receipt.tick,
                    },
                    Err(failure) => LeavePhase::Failed(failure),
                };
                op.set_phase(phase, now);
                match phase {
                    LeavePhase::Durable { generation, tick } => {
                        registry.leave_counts.durable =
                            registry.leave_counts.durable.saturating_add(1);
                        registry.leave_counts.last_durable =
                            Some(DurableLeaveReceipt { generation, tick });
                    }
                    LeavePhase::Failed(failure) => registry.leave_counts.failure(failure),
                    LeavePhase::Pending => (),
                }
                if let Some(proof) = &registry.private_leave_proof {
                    match result {
                        Ok(receipt) => {
                            let _ = proof.durable(included.epoch, included.attempt, receipt);
                        }
                        Err(_) => {
                            proof.fail(crate::leave_runtime_proof::ProofFailure::Mismatch);
                        }
                    }
                }
            }
        }
    }
}

/// Narrow wrapper around the existing writer: every accepted submission owns
/// its exact leave set and close-save token until its own result is observed.
/// All runner paths, including shutdown, use this wrapper so an old autosave
/// cannot finish a later checkpoint request even at the same simulation tick.
pub struct CheckpointWriter {
    worker: SaveWorker,
    submission: Option<Submission>,
}
impl CheckpointWriter {
    pub fn spawn(store: SnapshotStore) -> Result<Self> {
        Ok(Self {
            worker: SaveWorker::spawn(store)?,
            submission: None,
        })
    }
    pub fn is_busy(&self) -> bool {
        self.worker.is_busy()
    }

    pub fn submit(&mut self, world: &mut World) -> Result<()> {
        self.submit_inner(world, None, false)
    }
    /// A normal autosave may defer a transient capture refusal before it has
    /// submitted anything. Strict callers still fail their pending operations.
    pub(crate) fn submit_autosave(&mut self, world: &mut World) -> Result<()> {
        self.submit_inner(world, None, true)
    }
    pub fn submit_before(&mut self, world: &mut World, deadline: Instant) -> Result<()> {
        self.submit_inner(world, Some(deadline), false)
    }
    fn submit_inner(
        &mut self,
        world: &mut World,
        deadline: Option<Instant>,
        defer_incomplete: bool,
    ) -> Result<()> {
        // Queue pressure refuses before capture or changing any operation.
        ensure!(!self.worker.is_busy(), "snapshot worker busy");
        if let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() {
            registry.expire_leaves(Instant::now());
        }
        let prepared = capture(world)
            .and_then(|snapshot| Ok((Submission::capture(world, &snapshot)?, snapshot)));
        let (submission, snapshot) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() {
                    if defer_incomplete && error.is::<IncompleteDomainEntity>() {
                        registry.checkpoint_capture_refused_at = Some(Instant::now());
                    } else {
                        registry.fail_pending(LeaveFailure::Capture);
                    }
                }
                return Err(error);
            }
        };
        let proof_selection = world.get_resource::<PlayerRegistry>().and_then(|registry| {
            let proof = registry.private_leave_proof.as_ref()?;
            if proof.health().is_err() || submission.leaves.is_empty() {
                return None;
            }
            if submission.leaves.len() != 1 {
                proof.fail(crate::leave_runtime_proof::ProofFailure::Mismatch);
                return None;
            }
            let included = &submission.leaves[0];
            snapshot.native_players.as_ref().and_then(|players| {
                proof
                    .writer_selection(included.epoch, included.attempt, &included.record, players)
                    .ok()
            })
        });
        let result = if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            Err(anyhow::anyhow!("snapshot shutdown deadline exceeded"))
        } else {
            self.worker.submit_private(snapshot, proof_selection)
        };
        if let Err(error) = result {
            let failure = if error.is::<SaveWorkerDisconnected>() {
                LeaveFailure::Worker
            } else {
                LeaveFailure::Deadline
            };
            submission.complete(world, Err(failure), Instant::now());
            if failure == LeaveFailure::Worker {
                Self::worker_lost(world);
            }
            return Err(error);
        }
        if let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() {
            registry.checkpoint_capture_refused_at = None;
        }
        self.submission = Some(submission);
        Ok(())
    }

    pub fn poll(&mut self, world: &mut World) -> Result<Option<SaveReceipt>> {
        let result = self.worker.poll();
        self.observe(world, &result);
        result
    }
    fn observe(&mut self, world: &mut World, result: &Result<Option<SaveReceipt>>) {
        if let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() {
            registry.expire_leaves(Instant::now());
        }
        match result {
            Ok(None) => (),
            Ok(Some(receipt)) => {
                if let Some(submission) = self.submission.take() {
                    submission.complete(world, Ok(receipt), Instant::now());
                }
            }
            Err(error) => {
                let failure = if error.is::<SaveWorkerDisconnected>() {
                    LeaveFailure::Worker
                } else {
                    LeaveFailure::Storage
                };
                if let Some(submission) = self.submission.take() {
                    submission.complete(world, Err(failure), Instant::now());
                }
                if failure == LeaveFailure::Worker {
                    Self::worker_lost(world);
                }
            }
        }
    }
    fn worker_lost(world: &mut World) {
        if let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() {
            registry.fail_pending(LeaveFailure::Worker);
        }
    }

    pub fn settle_before(
        &mut self,
        world: &mut World,
        deadline: Instant,
    ) -> Result<Option<Result<SaveReceipt>>> {
        match self.worker.settle_before(deadline) {
            Ok(Some(result)) => {
                // Keep the save's own failure separate so final shutdown capture
                // can still run, just as for SaveWorker::settle_before.
                let observed = result.map(Some);
                self.observe(world, &observed);
                Ok(Some(observed.map(|receipt| receipt.expect("completion"))))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                let failure = if error.is::<SaveWorkerDisconnected>() {
                    LeaveFailure::Worker
                } else {
                    LeaveFailure::Deadline
                };
                if let Some(submission) = self.submission.take() {
                    submission.complete(world, Err(failure), Instant::now());
                }
                if failure == LeaveFailure::Worker {
                    Self::worker_lost(world);
                }
                Err(error)
            }
        }
    }
    pub fn finish_before(
        &mut self,
        world: &mut World,
        deadline: Instant,
    ) -> Result<Option<SaveReceipt>> {
        self.settle_before(world, deadline)?.transpose()
    }
}

#[cfg(test)]
mod tests;
