//! Explicit authored normal-leave policy. Static codecs alone never install it.
use super::super::{
    release::ControllerLeavePlan,
    rep_rpc::{ControllerLeaveRequest, LeaveProspectSessionType},
    session_open::compose_controller_leave_completed_update,
};
use super::*;
use crate::native_player_runtime::LeavePhase;

const CUTOFF_INTERVAL: Duration = Duration::from_secs(1);

/// Aggregate native transport transitions. ACK means delivery of the reliable
/// prefix, never client application or menu success. Retained after departure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct ControllerLeaveCounts {
    pub intents_accepted: u64,
    pub cancel_suppressions: u64,
    pub completions_admitted: u64,
    pub completion_prefix_acked: u64,
}

pub(super) struct Operation {
    pub(super) connection: CheckpointConnection,
    key: PlayerKey,
    session_type: LeaveProspectSessionType,
    stage: Stage,
    pub(super) receipt: InitialisationReceipt,
    pub(super) retry_ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    // Waiting for the per-player cutoff or batch capture delay. Still playing.
    Waiting,
    Requested,
    // A repeat keeps the exact cutoff and deadline unless this attempt
    // has already failed when the bridge observes the new request.
    Saving { repeated: bool },
    // Durable but still cancellable until reliable admission.
    Ready { since: Instant },
    // Irrevocable. No-save enters here immediately, even under pressure.
    Delivering { since: Instant },
}

impl PeerEntry {
    pub(super) fn leave_cutoff_due(&self) -> bool {
        self.controller_leave
            .as_ref()
            .is_some_and(Operation::awaiting_cutoff)
    }

    pub(super) fn leave_started(&self) -> bool {
        self.controller_leave
            .as_ref()
            .is_some_and(|op| op.stage != Stage::Waiting)
    }

    pub(super) fn held_for_departure(&self) -> bool {
        matches!(
            self.controller_leave.as_ref().map(|op| op.stage),
            Some(Stage::Delivering { .. })
        )
    }

    // A suppressed property pass may have consumed the only notification
    // of an already staged revision, even the player's death.
    fn drop_controller_leave(&mut self) {
        self.controller_leave = None;
        self.pawn_property_retry_ready = true;
    }
}

impl Operation {
    pub(super) fn delivery_expired(&self, now: Instant) -> bool {
        // Unrelated ACKs and repeated NAKs count as transport progress.
        // One budget from observed durability through admission and ACK.
        matches!(self.stage, Stage::Ready { since } | Stage::Delivering { since }
            if !self.receipt.settled && now.saturating_duration_since(since) >= Duration::from_secs(60))
    }

    pub(super) fn blocks_close_location(&self) -> bool {
        matches!(
            self.stage,
            Stage::Saving { .. } | Stage::Ready { .. } | Stage::Delivering { .. }
        )
    }

    /// A staged normal leave whose registry cut-off is not taken yet.
    pub(super) fn awaiting_cutoff(&self) -> bool {
        self.stage == Stage::Requested
    }
}

fn leave_identity(
    address: SocketAddrV4,
    entry: &PeerEntry,
) -> Option<(CheckpointConnection, PlayerKey)> {
    let (epoch, slot) = located::eligible_checkpoint(entry)?;
    let key = PlayerKey::new(entry.auth_identity?, slot).ok()?;
    Some((
        CheckpointConnection {
            address,
            connection_id: entry.connection_id?,
            epoch,
        },
        key,
    ))
}

impl PeerLab {
    /// Whether an authored leave policy is installed.
    pub fn has_authored_controller_leave(&self) -> bool {
        self.authored_controller_leave.is_some()
    }

    /// Install an explicit authored policy separately from codec qualification.
    /// A caller must opt in separately from static codec qualification; no
    /// active pin or default grants dispatch or client qualification.
    pub fn enable_authored_controller_leave(&mut self, plan: ControllerLeavePlan) -> Result<()> {
        ensure!(
            self.peers.is_empty() && self.peak_peers == 0,
            "authored controller leave must precede admission"
        );
        ensure!(
            self.checkpoint_initial_vitals.is_some(),
            "authored controller leave requires player checkpoints"
        );
        ensure!(
            self.config.local_network_version == Some(plan.network_checksum()),
            "authored controller leave differs from session network checksum"
        );
        let controller = self
            .player_controller_open
            .as_ref()
            .context("authored controller leave requires a controller plan")?;
        plan.validate_controller_open(controller)?;
        ensure!(
            self.authored_controller_leave.is_none(),
            "authored controller leave already installed"
        );
        self.authored_controller_leave = Some(plan);
        Ok(())
    }

    pub(super) fn stage_authored_controller_leave(
        &mut self,
        address: SocketAddrV4,
        request: ControllerLeaveRequest,
        now: Instant,
    ) {
        if !self.private_proof_ready() {
            return;
        }
        if self.authored_controller_leave.is_none() {
            return;
        }
        let Some(entry) = self.peers.get_mut(&address) else {
            return;
        };
        let Some((connection, key)) = leave_identity(address, entry) else {
            return;
        };
        let CheckpointConnection {
            connection_id,
            epoch,
            ..
        } = connection;
        if let Some(operation) = &mut entry.controller_leave {
            if operation.connection != connection || operation.key != key {
                return;
            }
            if request != ControllerLeaveRequest::Normal(Some(operation.session_type))
                && let Some(proof) = &self.private_leave_proof
            {
                let _ = proof.fail(crate::leave_runtime_proof::ProofFailure::Abandoned);
                return;
            }
            if matches!(operation.stage, Stage::Delivering { .. }) {
                return;
            }
        }
        let (session_type, stage) = match request {
            ControllerLeaveRequest::Normal(Some(
                kind @ (LeaveProspectSessionType::Quit
                | LeaveProspectSessionType::ReturnToCharacterSelect
                | LeaveProspectSessionType::ReturnToTitlescreen),
            )) => {
                if let Some(operation) = &mut entry.controller_leave {
                    operation.session_type = kind;
                    if let Stage::Saving { repeated } = &mut operation.stage {
                        *repeated = true;
                    }
                    return;
                }
                let stage = if self.leave_capture_failed_at.is_some()
                    || self.recent_leave_cutoffs.contains_key(&key)
                {
                    Stage::Waiting
                } else {
                    Stage::Requested
                };
                (kind, stage)
            }
            ControllerLeaveRequest::Cancel | ControllerLeaveRequest::WithoutSave => {
                if let Some(proof) = &self.private_leave_proof {
                    let _ = proof.fail(crate::leave_runtime_proof::ProofFailure::Mismatch);
                    return;
                }
                if let Some(operation) = &entry.controller_leave {
                    if matches!(operation.stage, Stage::Saving { .. } | Stage::Ready { .. }) {
                        // A close later in this very packet removes the peer.
                        // Retain only its already validated cutoff identity.
                        self.cancelled_leaves.insert(epoch, key);
                    }
                    entry.drop_controller_leave();
                    if request == ControllerLeaveRequest::Cancel {
                        bump(&mut self.stats.controller_leave.cancel_suppressions);
                    }
                }
                if request == ControllerLeaveRequest::Cancel {
                    return;
                }
                (
                    LeaveProspectSessionType::ReturnToTitlescreen,
                    Stage::Delivering { since: now },
                )
            }
            _ => {
                if let Some(proof) = &self.private_leave_proof {
                    let _ = proof.fail(crate::leave_runtime_proof::ProofFailure::Mismatch);
                }
                return;
            }
        };
        if let Some(proof) = &self.private_leave_proof
            && proof
                .normal_intent(connection_id, key, epoch, session_type)
                .is_err()
        {
            self.admitting = false;
            return;
        }
        entry.controller_leave = Some(Operation {
            connection,
            key,
            session_type,
            stage,
            receipt: InitialisationReceipt::default(),
            retry_ready: true,
        });
        bump(&mut self.stats.controller_leave.intents_accepted);
    }

    /// Resolve a cancellation before a same-pass close or a fresh leave can
    /// take its location. A failed save never constitutes permission to leave.
    pub(super) fn prepare_controller_leaves(
        &mut self,
        registry: &mut PlayerRegistry,
        now: Instant,
    ) {
        // Decide once before both the location pass and the inventory pin.
        // The key survives a new attachment, while a detached pending save
        // never has to wait on this throttle.
        self.recent_leave_cutoffs
            .retain(|_, last| now.saturating_duration_since(*last) < CUTOFF_INTERVAL);
        self.leave_capture_failed_at
            .take_if(|last| now.saturating_duration_since(*last) >= CUTOFF_INTERVAL);
        for (epoch, key) in std::mem::take(&mut self.cancelled_leaves) {
            registry.resume_controller_leave(key, epoch);
        }
        self.resolve_failed_controller_leaves(registry, now);
        for entry in self.peers.values_mut() {
            let Some(operation) = &mut entry.controller_leave else {
                continue;
            };
            match &mut operation.stage {
                Stage::Saving { repeated } => *repeated = false,
                Stage::Waiting
                    if self.leave_capture_failed_at.is_none()
                        && !self.recent_leave_cutoffs.contains_key(&operation.key) =>
                {
                    operation.stage = Stage::Requested;
                }
                _ => {}
            }
        }
    }

    // A failed capture affects every cutoff, including requests arriving
    // after this pass. Retry through the location pass with the latest pose.
    pub(super) fn defer_controller_cutoffs(&mut self) {
        if self.private_leave_proof.is_some() {
            return;
        }
        self.leave_capture_failed_at = Some(Instant::now());
        for entry in self.peers.values_mut() {
            if let Some(operation) = &mut entry.controller_leave
                && operation.awaiting_cutoff()
            {
                operation.stage = Stage::Waiting;
                entry.pawn_property_retry_ready = true;
            }
        }
    }

    /// Safe before receive: restore play after a failed save without
    /// promoting waiting requests or consuming a new packet's intents.
    pub(super) fn resolve_failed_controller_leaves(
        &mut self,
        registry: &mut PlayerRegistry,
        now: Instant,
    ) {
        registry.expire_leaves(now);
        for (&address, entry) in &mut self.peers {
            let Some(operation) = &entry.controller_leave else {
                continue;
            };
            let Stage::Saving { repeated } = operation.stage else {
                continue;
            };
            let key = operation.key;
            let epoch = operation.connection.epoch;
            if leave_identity(address, entry) != Some((operation.connection, key))
                || !registry
                    .leave_status(key, epoch)
                    .is_some_and(|s| matches!(s.phase, LeavePhase::Failed(_)))
                || !registry.resume_controller_leave(key, epoch)
            {
                continue;
            }
            if repeated {
                entry.pawn_property_retry_ready = true;
                let operation = entry.controller_leave.as_mut().expect("checked leave");
                operation.stage = Stage::Waiting;
                bump(&mut self.stats.controller_leave.intents_accepted);
            } else {
                entry.drop_controller_leave();
            }
        }
    }

    /// Apply accepted intents at an exclusive boundary before fixed ticks,
    /// including updates with zero ticks. The registry and its exact writer
    /// receipt alone establish durability; reliable admission and ACK are
    /// separate stages. Bounded by the admitted peer count, one operation each.
    pub fn bridge_controller_leaves(&mut self, world: &mut bevy::prelude::World) {
        if !self.private_proof_ready() || self.authored_controller_leave.is_none() {
            return;
        }
        let Some(mut registry) = world.get_resource_mut::<PlayerRegistry>() else {
            return;
        };
        // The location pass already made the cutoff decision. Promoting a
        // waiting request here could skip that pass as its throttle expires.
        if !self.checkpoint_saved_locations {
            self.prepare_controller_leaves(&mut registry, Instant::now());
        }
        self.reconcile_player_authority(&mut registry);
        if !self.private_proof_ready() {
            return;
        }
        // Cutoffs do not change the stored generation. One capture covers
        // the batch after cancellations and location saves. The throttle
        // below limits each player to one attempt per second, even on refusal.
        let needs_capture =
            registry.has_inventory() && self.peers.values().any(PeerEntry::leave_cutoff_due);
        let cutoff_fits = if needs_capture {
            match crate::simulation::capture(world) {
                Ok(state) => crate::persistence::SnapshotStore::preflight_leave(&state).is_ok(),
                Err(_) => {
                    self.defer_controller_cutoffs();
                    false
                }
            }
        } else {
            true
        };
        let mut registry = world.resource_mut::<PlayerRegistry>();
        let mut addresses: Vec<_> = self.peers.keys().copied().collect();
        addresses.sort_unstable();
        let mut departing = Vec::new();
        let mut outgoing = Vec::new();
        for address in addresses {
            if !self.private_proof_ready() {
                return;
            }
            let Some(entry) = self.peers.get_mut(&address) else {
                continue;
            };
            let Some(mut operation) = entry.controller_leave.take() else {
                continue;
            };
            let epoch = operation.connection.epoch;
            if leave_identity(address, entry) != Some((operation.connection, operation.key)) {
                if let Some(proof) = &self.private_leave_proof {
                    let _ = proof.abandoned(epoch);
                }
                registry.detach(epoch);
                continue;
            }
            if operation.stage == Stage::Waiting {
                entry.controller_leave = Some(operation);
                continue;
            }
            if operation.awaiting_cutoff() {
                // Charge attempts even when the cutoff is refused. Location
                // preflight has already run. Keys belong to the bounded roster.
                self.recent_leave_cutoffs
                    .insert(operation.key, Instant::now());
                if !cutoff_fits
                    || registry
                        .request_controller_leave(operation.key, epoch)
                        .is_err()
                {
                    if let Some(proof) = &self.private_leave_proof {
                        let _ = proof.fail(crate::leave_runtime_proof::ProofFailure::Mismatch);
                    }
                    entry.drop_controller_leave();
                    continue;
                }
                operation.stage = Stage::Saving { repeated: false };
            }
            if operation.receipt.settled || operation.receipt.abandoned {
                let success = operation.receipt.settled && !operation.receipt.abandoned;
                if !success && let Some(proof) = &self.private_leave_proof {
                    let _ = proof.abandoned(epoch);
                }
                departing.push((address, epoch, success));
                continue;
            }
            let without_save = matches!(operation.stage, Stage::Delivering { .. })
                && operation.receipt.channel.is_none();
            if without_save {
                if !registry.can_leave_without_save(operation.key, epoch) {
                    entry.drop_controller_leave();
                    continue;
                }
                registry.hold_departing_player(epoch);
            }
            let durable = registry
                .leave_status(operation.key, epoch)
                .is_some_and(|status| matches!(status.phase, LeavePhase::Durable { .. }));
            if durable && matches!(operation.stage, Stage::Saving { .. }) {
                operation.stage = Stage::Ready {
                    since: Instant::now(),
                };
            }
            if (durable || without_save)
                && operation.receipt.channel.is_none()
                && let Some(channel) = entry.player_controller_channel
                && entry.peer.has_actor_channel(channel)
                && !entry.peer.actor_channel_closing(channel)
                && std::mem::take(&mut operation.retry_ready)
            {
                let plan = self
                    .authored_controller_leave
                    .as_ref()
                    .expect("enabled leave plan");
                let codec = RepLayoutCodec {
                    actor: actor_codec(
                        plan.engine_net_version(),
                        entry.peer.connection_byte_order(),
                    ),
                    checksums: false,
                    limits: Default::default(),
                };
                let sent = (|| {
                    let payload = compose_controller_leave_completed_update(
                        plan,
                        operation.session_type,
                        &codec,
                    )?;
                    let sent = entry
                        .peer
                        .reliable_actor_update_datagrams(channel, payload, &[])?;
                    Ok::<_, anyhow::Error>(sent)
                })();
                match sent {
                    Ok(sent) => {
                        if let Stage::Ready { since } = operation.stage {
                            operation.stage = Stage::Delivering { since };
                            registry.hold_departing_player(epoch);
                        }
                        // An ACK can cover a queued completion before an earlier
                        // reliable bunch arrives. Keep repairing predecessors
                        // until the whole prefix through completion settles.
                        operation.receipt = InitialisationReceipt::through(&entry.peer, channel)
                            .expect("committed leave controller channel");
                        if let Some(proof) = &self.private_leave_proof
                            && proof
                                .completion_admitted(
                                    epoch,
                                    channel,
                                    operation.receipt.first,
                                    operation.receipt.last,
                                )
                                .is_err()
                        {
                            entry.controller_leave = Some(operation);
                            self.admitting = false;
                            return;
                        }
                        bump(&mut self.stats.controller_leave.completions_admitted);
                        entry.ack_pending = false;
                        outgoing.push((address, sent));
                    }
                    Err(error) if transport_capacity_can_drain(entry, &error, channel) => (),
                    Err(_) => {
                        if let Some(proof) = &self.private_leave_proof {
                            let _ = proof.abandoned(epoch);
                        }
                        departing.push((address, epoch, false));
                    }
                }
            }
            entry.controller_leave = Some(operation);
        }
        for (address, sent) in outgoing {
            if !self.private_proof_ready() {
                return;
            }
            self.send_all(&sent, address);
        }
        for (address, epoch, success) in departing {
            registry.detach(epoch);
            self.private_expected_detach = success.then_some(epoch);
            self.remove_peer(address);
            self.private_expected_detach = None;
            if success && let Some(proof) = &self.private_leave_proof {
                let _ = proof.detached(
                    epoch,
                    !registry.active_epochs().contains(&epoch),
                    !self.peers.contains_key(&address),
                );
            }
        }
        // A lost completion destination suppresses delivery, never durability.
        // Pending/failed obligations survive and continue to block reattachment.
        registry.settle_detached_durable_leaves();
    }
}
