//! Authored loopback/writer tests; no original client or menu behavior is claimed.
use super::*;
use crate::{
    config::ServerConfig,
    experimental::{
        actor_channel::{ActorBunchBody, BlockTarget, ContentBlock, encode_actor_bunch_body},
        packet::{BunchHeader, Name, Packet, write_packet},
        release::ControllerLeavePlan,
        rep_rpc::{
            ControllerLeaveRequest as Request, LeaveProspectSessionType as Kind,
            encode_controller_leave_request, write_field_header,
        },
        sequencing::wire_reliable_sequence,
        session_open::ACTOR_CHANNEL_NAME_INDEX,
    },
    native_player_runtime::{CheckpointWriter, ConsumptionRates, LeavePhase},
    simulation::{SimulationClock, build_app},
};
use bevy::{prelude::App, time::TimeUpdateStrategy};

#[path = "private_leave_proof.rs"]
mod private_proof_tests;

pub(super) fn leave_lab(enabled: bool) -> (PeerLab, ControllerLeavePlan) {
    let profile = current_release_profile();
    let plan = profile.controller_leave_plan().unwrap().unwrap();
    let mut lab = current_checkpoint_lab(&profile);
    lab.enable_spawn_points(&spawn_points()).unwrap();
    lab.enable_player_checkpoints(vitals()).unwrap();
    if enabled {
        lab.enable_authored_controller_leave(plan.clone()).unwrap();
    }
    lab.attach_listener(SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0), None)
        .unwrap();
    (lab, plan)
}

/// The location options of a [`Fixture`]: saved locations always, with
/// correction when `correct` (early pawn only); `returning` stores the player
/// at that location before the join; `other_leaves` unresolved leave
/// obligations of other players are held before it.
#[derive(Clone, Copy)]
struct Located {
    correct: bool,
    returning: Option<[f64; 3]>,
    other_leaves: u64,
}

impl Default for Located {
    fn default() -> Self {
        Self {
            correct: true,
            returning: None,
            other_leaves: 0,
        }
    }
}

struct Fixture {
    lab: PeerLab,
    app: App,
    socket: UdpSocket,
    address: SocketAddrV4,
    client: PacketSequencer,
    raw: u32,
    epoch: u64,
    plan: ControllerLeavePlan,
}

impl Fixture {
    fn new(enabled: bool) -> Self {
        Self::with_proof(enabled, None)
    }

    fn with_proof(
        enabled: bool,
        proof: Option<crate::leave_runtime_proof::PrivateLeaveProof>,
    ) -> Self {
        Self::build(enabled, proof, false, None)
    }

    /// Leave dispatch with the early checkpoint pawn (no private proof).
    fn early() -> Self {
        Self::build(true, None, true, None)
    }

    /// [`Self::early`] with move reading, saved locations and live
    /// relocation (`network.checkpoint_saved_locations`,
    /// `network.checkpoint_location_correction`).
    fn located() -> Self {
        Self::build(true, None, true, Some(Located::default()))
    }

    /// Leave dispatch with the gated pawn (no early pawn), move reading and
    /// saved locations.
    fn located_gated() -> Self {
        Self::build(true, None, false, Some(Located::default()))
    }

    /// Leave dispatch over a schema-15 bag world with
    /// `network.player_inventory_projection` on, in either pawn order: the
    /// starter bag was projected before the record.
    fn projected(early: bool) -> Self {
        Self::projected_with_locations(early, false)
    }

    fn projected_with_locations(early: bool, located: bool) -> Self {
        use super::bag_projection_tests as bags;
        let (mut lab, plan) = leave_lab(true);
        lab.config.packet.sent_capacity = 16;
        if early {
            lab.enable_checkpoint_early_pawn().unwrap();
        }
        if located {
            lab.enable_pawn_move_acks().unwrap();
            lab.enable_checkpoint_saved_locations().unwrap();
        }
        lab.enable_player_inventory_projection(bags::projection())
            .unwrap();
        let mut app = bags::inventory_world(false);
        let session = bags::join(&mut lab, &mut app, 1, ACCOUNT);
        assert_eq!(session.log, ["bag", "finalised"]);
        let epoch = lab.peers[&session.address].checkpoint_epoch.unwrap();
        let raw = session.client.initial_reliable().1 + 1;
        app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO));
        Self {
            lab,
            app,
            socket: session.socket,
            address: session.address,
            client: session.client,
            raw,
            epoch,
            plan,
        }
    }

    fn build(
        enabled: bool,
        proof: Option<crate::leave_runtime_proof::PrivateLeaveProof>,
        early: bool,
        located: Option<Located>,
    ) -> Self {
        let (mut lab, plan) = leave_lab(enabled);
        let mut registry = registry();
        if let Some(Located {
            returning: Some(stored),
            ..
        }) = located
        {
            // A player stored before this join, detached: the join returns.
            let current = PlayerCheckpoint {
                location_cm: stored,
                vitals: vitals(),
            };
            registry
                .reserve(PlayerKey::new(ACCOUNT, 3).unwrap(), 1_000, current)
                .unwrap();
            registry.activate(1_000).unwrap();
            assert!(registry.detach(1_000));
        }
        for account in 0..located.map_or(0, |located| located.other_leaves) {
            // Unresolved leave obligations of other players, detached.
            let (key, epoch) = (
                PlayerKey::new(ACCOUNT + 1 + account, 3).unwrap(),
                2_000 + account,
            );
            let checkpoint = PlayerCheckpoint {
                location_cm: [0.0; 3],
                vitals: vitals(),
            };
            registry.reserve(key, epoch, checkpoint).unwrap();
            registry.activate(epoch).unwrap();
            let revision = registry.projection(epoch).unwrap().revision;
            registry
                .request_leave(
                    key,
                    epoch,
                    revision,
                    Instant::now(),
                    Duration::from_secs(60),
                )
                .unwrap();
            assert!(registry.detach(epoch));
        }
        lab.config.packet.sent_capacity = 16;
        if early {
            lab.enable_checkpoint_early_pawn().unwrap();
        }
        if let Some(located) = located {
            // The registry's epochs continue above the players stored above.
            if located.returning.is_some() || located.other_leaves > 0 {
                lab.next_checkpoint_epoch = 10_000;
            }
            lab.enable_pawn_move_acks().unwrap();
            lab.enable_checkpoint_saved_locations().unwrap();
            if early && located.correct {
                lab.enable_checkpoint_location_correction().unwrap();
            }
        }
        if let Some(proof) = proof {
            registry.enable_private_leave_proof(proof.clone()).unwrap();
            lab.enable_private_leave_proof(proof.clone()).unwrap();
            // Composition fixtures begin at synthetic accepted authentication;
            // the separate admission tests exercise actual wire Join handling.
            proof
                .joined(1, crate::leave_runtime_proof::ProofJoinKind::Join)
                .unwrap();
        }
        let (socket, address, mut client, _) = peer(&mut lab, 1, ACCOUNT, true);
        identify(&mut lab, &socket, &mut client, address, 3, 3);
        lab.bridge_player_checkpoints(&mut registry);
        deliver_bunches(&mut lab, &socket, &mut client, |_| true);
        finish(&mut lab, &mut registry, &socket, &mut client, address);
        if lab.private_leave_proof.is_some() {
            registry
                .consume_activated(ConsumptionRates::new(0, 0, 1).unwrap())
                .unwrap();
        }
        let epoch = lab.peers[&address].checkpoint_epoch.unwrap();
        let raw = client.initial_reliable().1 + 1;
        let snapshot = WorldSnapshot {
            schema_version: SNAPSHOT_SCHEMA_PLAYERS,
            native_players: Some(registry.snapshot()),
            ..Default::default()
        };
        let mut app = build_app(&ServerConfig::default(), &snapshot).unwrap();
        app.insert_resource(registry);
        app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO));
        Self {
            lab,
            app,
            socket,
            address,
            client,
            raw,
            epoch,
            plan,
        }
    }

    fn registry(&self) -> &PlayerRegistry {
        self.app.world().resource::<PlayerRegistry>()
    }

    /// The leave bridge, after the saved-location pass as in `poll_peer_lab`
    /// (a no-op unless saved locations are on).
    fn bridge(&mut self) {
        self.lab.bridge_saved_locations(self.app.world_mut());
        let mut registry = self.app.world_mut().resource_mut::<PlayerRegistry>();
        self.lab.bridge_controller_leaves(&mut registry);
    }

    fn elapse_cutoff_interval(&mut self) {
        let last = self
            .lab
            .recent_leave_cutoffs
            .get_mut(&PlayerKey::new(ACCOUNT, 3).unwrap())
            .unwrap();
        *last -= Duration::from_secs(1);
    }

    fn send(&mut self, request: Request) {
        let bytes = self.datagram(request, false);
        receive_authored_at(&mut self.lab, &self.socket, &bytes, Instant::now());
    }

    fn leave_bunch(&mut self, request: Request, malformed_tail: bool) -> Bunch {
        let codec = RepLayoutCodec {
            actor: actor_codec(self.plan.engine_net_version(), ByteOrder::Little),
            checksums: false,
            limits: Default::default(),
        };
        let field = encode_controller_leave_request(request, &self.plan, &codec).unwrap();
        let mut fields = BitWriter::new();
        write_field_header(&mut fields, &field, self.plan.field_index_bound()).unwrap();
        if malformed_tail {
            // A valid leave followed by a truncated field header must apply
            // none of the bunch's staged calls.
            fields.write_bit(true);
        }
        let payload = encode_actor_bunch_body(
            &ActorBunchBody {
                spawn: None,
                blocks: vec![ContentBlock {
                    has_rep_layout: false,
                    target: BlockTarget::Actor,
                    payload: Payload::from_writer(fields),
                }],
            },
            &codec.actor,
        )
        .unwrap();
        let raw = self.raw;
        self.raw += 1;
        Bunch {
            header: BunchHeader {
                control: false,
                open: false,
                close: false,
                close_reason: None,
                paused: false,
                reliable: true,
                channel_index: self.lab.peers[&self.address]
                    .player_controller_channel
                    .unwrap(),
                has_package_map_exports: false,
                has_must_be_mapped_guids: false,
                partial: false,
                reliable_sequence_raw: Some(wire_reliable_sequence(raw)),
                partial_initial: false,
                partial_final: false,
                channel_name: Some(Name::Hardcoded(ACTOR_CHANNEL_NAME_INDEX)),
            },
            payload,
        }
    }

    fn datagram(&mut self, request: Request, malformed_tail: bool) -> Vec<u8> {
        let bunch = self.leave_bunch(request, malformed_tail);
        let bytes = write_packet(
            &Packet {
                magic: 0,
                header: self.client.header().unwrap(),
                info: None,
                bunches: vec![bunch],
            },
            &self.lab.config.packet.packet,
        )
        .unwrap();
        self.client.commit().unwrap();
        bytes
    }

    fn deliver(&mut self, accepted: bool) -> Vec<Bunch> {
        deliver_bunches(&mut self.lab, &self.socket, &mut self.client, |_| accepted)
    }

    fn completions(&self, bunches: &[Bunch]) -> Vec<u32> {
        let codec = RepLayoutCodec {
            actor: actor_codec(self.plan.engine_net_version(), ByteOrder::Little),
            checksums: false,
            limits: Default::default(),
        };
        let channel = self
            .lab
            .player_controller_open
            .as_ref()
            .unwrap()
            .channel_index;
        bunches
            .iter()
            .filter(|b| {
                b.header.channel_index == channel
                    && b.header.reliable
                    && !b.header.open
                    && !b.header.has_package_map_exports
            })
            .flat_map(|b| {
                read_actor_bunch_body(&mut b.payload.reader(), false, &codec.actor)
                    .unwrap()
                    .blocks
            })
            .filter(|block| block.has_rep_layout)
            .flat_map(|block| {
                read_rep_properties(
                    &mut block.payload.reader(),
                    self.plan.actor_layout(),
                    &codec,
                )
                .unwrap()
                .entries
            })
            .filter(|entry| entry.handle == 26)
            .map(|entry| match entry.value {
                RepValue::Enum(value) => value,
                _ => panic!("leave completion enum"),
            })
            .collect()
    }

    fn phase(&self) -> Option<LeavePhase> {
        self.registry()
            .leave_status(PlayerKey::new(ACCOUNT, 3).unwrap(), self.epoch)
            .map(|s| s.phase)
    }

    fn writer(&self) -> (tempfile::TempDir, CheckpointWriter) {
        let directory = tempfile::tempdir().unwrap();
        if self.lab.private_leave_proof.is_some() {
            use std::os::unix::fs::PermissionsExt;
            // The proof reader deliberately refuses a publicly traversable
            // store; tempfile's directory mode is otherwise umask-dependent.
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let writer =
            CheckpointWriter::spawn(SnapshotStore::open(directory.path()).unwrap()).unwrap();
        (directory, writer)
    }

    fn save(&mut self, writer: &mut CheckpointWriter) -> crate::persistence::SaveReceipt {
        writer.submit(self.app.world_mut()).unwrap();
        writer
            .finish_before(
                self.app.world_mut(),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap()
            .unwrap()
    }

    fn pressure(&mut self) {
        let capacity = self.lab.peers[&self.address].peer.config().sent_capacity;
        let pending = self.lab.peers[&self.address]
            .peer
            .sequencer()
            .notify()
            .sent_records()
            .len();
        for _ in pending..capacity {
            let packet = self
                .lab
                .peers
                .get_mut(&self.address)
                .unwrap()
                .peer
                .ack_packet()
                .unwrap();
            assert!(self.lab.send(&packet, self.address));
        }
    }
}

#[test]
fn normal_leave_freezes_without_ticks_and_waits_for_exact_receipt_then_reliable_ack() {
    for (kind, replacement) in [
        (Kind::Quit, Kind::ReturnToCharacterSelect),
        (Kind::ReturnToCharacterSelect, Kind::ReturnToTitlescreen),
        (Kind::ReturnToTitlescreen, Kind::Quit),
    ] {
        let mut f = Fixture::new(true);
        let (directory, mut writer) = f.writer();
        writer.submit(f.app.world_mut()).unwrap();
        let pinned = f.registry().projection(f.epoch).unwrap();
        f.send(Request::Normal(Some(kind)));
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        assert_eq!(f.registry().leave_counts().cutoffs_accepted, 1);
        assert_eq!(f.registry().leave_counts().durable, 0);
        f.app.update();
        assert_eq!(f.app.world().resource::<SimulationClock>().tick, 0);
        {
            let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
            assert!(registry.activated_epochs().is_empty());
            registry
                .consume_activated(ConsumptionRates::new(1, 1, 1).unwrap())
                .unwrap();
            assert_eq!(registry.projection(f.epoch).unwrap(), pinned);
            assert!(
                registry
                    .edit(
                        PlayerKey::new(ACCOUNT, 3).unwrap(),
                        pinned.revision,
                        pinned.checkpoint
                    )
                    .is_err()
            );
        }
        let older = writer
            .finish_before(f.app.world_mut(), Instant::now() + Duration::from_secs(5))
            .unwrap()
            .unwrap();
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        let before_receipt = f.deliver(true);
        assert!(f.completions(&before_receipt).is_empty());
        // A new type replaces the destination, keeping the original cutoff.
        let kind = replacement;
        f.send(Request::Normal(Some(kind)));
        f.bridge();
        assert_eq!(f.registry().leave_counts().cutoffs_accepted, 1);
        assert_eq!(
            f.lab
                .session_counts()
                .controller_leave
                .unwrap()
                .intents_accepted,
            1
        );
        let receipt = f.save(&mut writer);
        assert_eq!(older.tick, receipt.tick);
        assert!(receipt.generation > older.generation);
        assert_eq!(
            f.phase(),
            Some(LeavePhase::Durable {
                generation: receipt.generation,
                tick: receipt.tick
            })
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(directory.path().join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["current"]["number"], receipt.generation);
        f.bridge();
        assert!(
            f.registry().projection(f.epoch).is_some(),
            "enqueue is not ACK settlement"
        );
        let completion = f.deliver(false);
        assert_eq!(f.completions(&completion), vec![kind as u32]);
        f.bridge();
        assert!(f.lab.peers.contains_key(&f.address));
        assert!(f.registry().projection(f.epoch).is_some());
        let transport = f.lab.session_counts().controller_leave.unwrap();
        assert_eq!(transport.completions_admitted, 1);
        assert_eq!(transport.completion_prefix_acked, 0);
        assert!(f.lab.peers[&f.address].peer.pending_resends() > 0);
        // Reliable NAKs queue their unchanged bunch for the next written
        // datagram. Use ordinary ACK traffic to drive that transport step.
        let packet = f
            .lab
            .peers
            .get_mut(&f.address)
            .unwrap()
            .peer
            .ack_packet()
            .unwrap();
        assert!(f.lab.send(&packet, f.address));
        let repair = f.deliver(true);
        assert_eq!(f.completions(&repair), vec![kind as u32]);
        assert_eq!(
            completion
                .iter()
                .find(|b| b.header.reliable)
                .unwrap()
                .payload,
            repair.iter().find(|b| b.header.reliable).unwrap().payload
        );
        f.bridge();
        assert!(!f.lab.peers.contains_key(&f.address));
        assert!(f.registry().projection(f.epoch).is_none());
        assert_eq!(f.phase(), None);
        let counts = f.registry().leave_counts();
        assert_eq!(
            (
                counts.cutoffs_accepted,
                counts.durable,
                counts.detached_settled
            ),
            (1, 1, 1)
        );
        assert_eq!(
            (counts.pending, counts.failed, counts.durable_unsettled),
            (0, 0, 0)
        );
        assert_eq!(counts.last_durable.unwrap().generation, receipt.generation);
        let transport = f.lab.session_counts().controller_leave.unwrap();
        assert_eq!(
            (
                transport.intents_accepted,
                transport.completions_admitted,
                transport.completion_prefix_acked
            ),
            (1, 1, 1)
        );
        assert_eq!(
            f.registry()
                .snapshot()
                .projection(PlayerKey::new(ACCOUNT, 3).unwrap())
                .unwrap()
                .checkpoint,
            pinned.checkpoint
        );
        let expected = f.registry().snapshot();
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(5);
        let store = loop {
            match SnapshotStore::open_existing(directory.path()) {
                Ok(store) => break store,
                Err(_) if Instant::now() < deadline => std::thread::yield_now(),
                Err(error) => panic!("checkpoint writer did not release store: {error:#}"),
            }
        };
        let restored = store
            .load()
            .unwrap()
            .unwrap()
            .snapshot
            .native_players
            .unwrap();
        assert_eq!(restored, expected);
        let mut restarted = PlayerRegistry::new(restored, &context(), 8).unwrap();
        let projection = restarted
            .reserve(PlayerKey::new(ACCOUNT, 3).unwrap(), 1, pinned.checkpoint)
            .unwrap();
        assert!(!projection.is_new);
        assert_eq!(projection.checkpoint, pinned.checkpoint);
    }
}

#[test]
fn unsupported_requests_and_disabled_dispatch_do_not_cut_off_or_complete() {
    for enabled in [false, true] {
        let mut f = Fixture::new(enabled);
        let before = f.registry().snapshot();
        let mut requests = vec![
            Request::Normal(None),
            Request::Normal(Some(Kind::None)),
            Request::Normal(Some(Kind::LeaveByDropship)),
            Request::Normal(Some(Kind::Disconnected)),
            Request::Cancel,
        ];
        if !enabled {
            requests.push(Request::Normal(Some(Kind::Quit)));
            requests.push(Request::WithoutSave);
        }
        for request in requests {
            f.send(request);
            f.bridge();
            assert_eq!(f.phase(), None);
            assert_eq!(f.registry().snapshot(), before);
            assert_eq!(f.registry().activated_epochs(), vec![f.epoch]);
            let received = f.deliver(true);
            assert!(f.completions(&received).is_empty());
            assert_eq!(f.registry().leave_counts(), Default::default());
            assert_eq!(
                f.lab.session_counts().controller_leave,
                enabled.then_some(Default::default())
            );
        }
    }
}

#[test]
fn cancel_before_admission_resumes_the_original_checkpoint() {
    for stage in ["staged", "pending", "durable"] {
        let mut f = Fixture::new(true);
        let (_directory, mut writer) = f.writer();
        f.send(Request::Normal(Some(Kind::Quit)));
        let before = f.registry().snapshot();
        if stage != "staged" {
            f.bridge();
        }
        if stage == "durable" {
            f.save(&mut writer);
            f.pressure();
            f.bridge();
        }
        f.send(Request::Cancel);
        f.bridge();
        f.send(Request::Cancel);
        f.bridge();
        if stage != "durable" {
            f.save(&mut writer);
        }
        for _ in 0..3 {
            let received = f.deliver(true);
            assert!(f.completions(&received).is_empty());
            f.bridge();
            assert_eq!(f.phase(), None);
            assert!(f.registry().is_activated(f.epoch));
            assert_eq!(f.registry().snapshot(), before);
            assert!(f.lab.peers.contains_key(&f.address));
        }
        f.lab.remove_peer(f.address);
        f.bridge();
        assert_eq!(f.phase(), None);
        assert_eq!(f.registry().snapshot(), before);
        let transport = f.lab.session_counts().controller_leave.unwrap();
        assert_eq!(
            (
                transport.intents_accepted,
                transport.cancel_suppressions,
                transport.completions_admitted
            ),
            (1, 1, 0)
        );
        assert_eq!(f.registry().leave_counts().detached_settled, 0);
    }
}

#[test]
fn cancel_then_identical_leave_ignores_the_first_writers_receipt() {
    for same_pass in [false, true] {
        let mut f = Fixture::new(true);
        let (_directory, mut writer) = f.writer();
        let normal = Request::Normal(Some(Kind::Quit));
        f.send(normal);
        f.bridge();
        writer.submit(f.app.world_mut()).unwrap();
        f.send(Request::Cancel);
        if !same_pass {
            f.bridge();
            assert!(f.registry().is_activated(f.epoch));
        }
        f.send(normal);
        f.bridge();
        assert!(f.registry().is_activated(f.epoch));
        f.elapse_cutoff_interval();
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        writer
            .finish_before(f.app.world_mut(), Instant::now() + Duration::from_secs(5))
            .unwrap()
            .unwrap();
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        assert_eq!(f.registry().leave_counts().cutoffs_accepted, 2);
        let received = f.deliver(true);
        assert!(f.completions(&received).is_empty());
        f.save(&mut writer);
        f.bridge();
        let received = f.deliver(true);
        assert_eq!(f.completions(&received), [Kind::Quit as u32]);
    }
}

#[test]
fn cancel_applies_waiting_survival_and_late_save_cannot_undo_an_edit() {
    use crate::native_player_runtime::{DepletionDamageRates, advance_player_survival};
    let mut f = Fixture::new(true);
    let (_directory, mut writer) = f.writer();
    let before = f.registry().projection(f.epoch).unwrap();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    writer.submit(f.app.world_mut()).unwrap();
    for _ in 0..3 {
        advance_player_survival(
            f.app.world_mut(),
            ConsumptionRates::new(1, 2, 60).unwrap(),
            DepletionDamageRates::new(0, 0, 50).unwrap(),
        )
        .unwrap();
        assert_eq!(f.registry().projection(f.epoch).unwrap(), before);
    }
    f.send(Request::Cancel);
    f.bridge();
    let resumed = f.registry().projection(f.epoch).unwrap();
    let mut expected = before.checkpoint;
    expected.vitals.oxygen -= 3;
    expected.vitals.water -= 6;
    expected.vitals.food = 0;
    expected.vitals.health = 0;
    assert_eq!(resumed.checkpoint, expected);
    expected.location_cm[0] += 1.;
    let edited = f
        .app
        .world_mut()
        .resource_mut::<PlayerRegistry>()
        .edit(
            PlayerKey::new(ACCOUNT, 3).unwrap(),
            resumed.revision,
            expected,
        )
        .unwrap();
    writer
        .finish_before(f.app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    f.bridge();
    assert_eq!(stored_checkpoint(f.app.world()), edited);
    assert!(f.registry().is_activated(f.epoch));
    assert_eq!(f.registry().leave_counts().durable, 0);
    let received = f.deliver(true);
    assert!(f.completions(&received).is_empty());
}

#[test]
fn repeated_leave_changes_type_without_extending_deadline_and_can_retry_on_expiry() {
    let mut f = Fixture::new(true);
    let (_directory, mut writer) = f.writer();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let expired = Instant::now() + Duration::from_secs(60);
    f.send(Request::Normal(Some(Kind::ReturnToCharacterSelect)));
    f.bridge();
    assert_eq!(f.registry().leave_counts().cutoffs_accepted, 1);
    assert!(
        !f.app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(expired)
    );
    f.elapse_cutoff_interval();
    f.send(Request::Normal(Some(Kind::ReturnToTitlescreen)));
    f.bridge();
    assert_eq!(f.phase(), Some(LeavePhase::Pending));
    assert_eq!(f.registry().leave_counts().deadline_failed, 1);
    f.save(&mut writer);
    f.bridge();
    let received = f.deliver(true);
    assert_eq!(f.completions(&received), [Kind::ReturnToTitlescreen as u32]);
}

#[test]
fn without_save_requires_the_registry_attachment_to_match_the_join() {
    for (account, slot) in [(ACCOUNT, 3), (ACCOUNT + 1, 3), (ACCOUNT, 4)] {
        let mut f = Fixture::new(true);
        let entry = f.lab.peers.get_mut(&f.address).unwrap();
        entry.auth_identity = Some(account);
        entry.profiles.character_slot = Some(slot);
        entry.character_slot = Some(slot);
        f.send(Request::WithoutSave);
        f.bridge();
        let received = f.deliver(true);
        if (account, slot) == (ACCOUNT, 3) {
            assert_eq!(f.completions(&received), [Kind::ReturnToTitlescreen as u32]);
            assert!(!f.registry().is_activated(f.epoch));
        } else {
            assert!(f.completions(&received).is_empty());
            assert!(f.registry().is_activated(f.epoch));
        }
    }
}

#[test]
fn without_save_queues_titlescreen_immediately_even_during_normal_write() {
    for pending in [false, true] {
        let mut f = Fixture::located();
        let (_directory, mut writer) = f.writer();
        if pending {
            f.send(Request::Normal(Some(Kind::Quit)));
            f.bridge();
            writer.submit(f.app.world_mut()).unwrap();
        }
        let before = f.registry().snapshot();
        f.send(Request::WithoutSave);
        f.bridge();
        let received = f.deliver(true);
        assert_eq!(f.completions(&received), [Kind::ReturnToTitlescreen as u32]);
        assert!(
            !f.app
                .world_mut()
                .resource_mut::<PlayerRegistry>()
                .checkpoint_save_needed(Instant::now())
        );
        f.bridge();
        assert!(!f.lab.has_peer(f.address));
        assert_eq!(f.registry().projection(f.epoch), None);
        if pending {
            writer
                .finish_before(f.app.world_mut(), Instant::now() + Duration::from_secs(5))
                .unwrap()
                .unwrap();
        }
        assert_eq!(f.phase(), None);
        assert_eq!(f.registry().snapshot(), before);
        assert_eq!(f.registry().leave_counts().durable, 0);
        assert_eq!(
            f.registry().leave_counts().cutoffs_accepted,
            u64::from(pending)
        );
    }
}

#[test]
fn cancel_retries_death_staged_behind_a_pawn_update() {
    let mut f = Fixture::early();
    let key = PlayerKey::new(ACCOUNT, 3).unwrap();
    // An earlier change still owns the channel when the final debit lands.
    for health in [1, 0] {
        let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
        let current = registry.projection(f.epoch).unwrap();
        let mut checkpoint = current.checkpoint;
        checkpoint.vitals.health = health;
        registry.edit(key, current.revision, checkpoint).unwrap();
        f.lab.bridge_player_checkpoints(&mut registry);
    }
    assert!(f.lab.peers[&f.address].pawn_property_retry_ready);
    let intent = f.leave_bunch(Request::Normal(Some(Kind::Quit)), false);
    let first =
        deliver_bunches_and_reply(&mut f.lab, &f.socket, &mut f.client, |_| true, vec![intent]);
    assert_eq!(pawn_updates(&first).len(), 1);
    f.bridge();
    f.lab.bridge_world_checkpoints(f.app.world_mut());
    assert!(pawn_updates(&f.deliver(true)).is_empty());
    f.send(Request::Cancel);
    f.bridge();
    f.lab.bridge_world_checkpoints(f.app.world_mut());
    let received = f.deliver(true);
    let [update] = pawn_updates(&received).try_into().unwrap();
    let dead = f.registry().projection(f.epoch).unwrap().checkpoint.vitals;
    assert_eq!(dead.health, 0);
    assert_eq!(
        update_values(&f.lab, &update.payload, ByteOrder::Little),
        with_alive(dead)
    );
}

#[test]
fn without_save_under_pressure_keeps_the_bag_frozen_despite_cancel() {
    use super::bag_projection_tests::{act_at, bag_deltas, bridge, endpoint};
    use crate::native_player_inventory::PlayerInventoryActionV1;
    let mut f = Fixture::projected(true);
    let player = f.registry().projection(f.epoch).unwrap().player_id;
    let source = endpoint(&f.app, player, "bag", 0);
    act_at(
        &mut f.app,
        &f.lab,
        f.address,
        PlayerInventoryActionV1::Use { source },
    );
    f.pressure();
    f.send(Request::WithoutSave);
    f.bridge();
    bridge(&mut f.lab, &mut f.app);
    assert!(
        f.lab.peers[&f.address]
            .bag_projection
            .as_ref()
            .unwrap()
            .is_frozen()
    );
    f.deliver(true);
    f.send(Request::Cancel);
    f.bridge();
    bridge(&mut f.lab, &mut f.app);
    let received = f.deliver(true);
    assert!(bag_deltas(&f.lab, 1, &received).is_empty());
    assert_eq!(f.completions(&received), [Kind::ReturnToTitlescreen as u32]);
}

#[test]
fn without_save_is_final_even_while_the_completion_waits_for_space() {
    let mut f = Fixture::located();
    f.pressure();
    f.send(Request::WithoutSave);
    f.bridge();
    assert!(f.registry().is_leaving(f.epoch));
    let before = f.registry().projection(f.epoch).unwrap();
    for request in [
        Request::WithoutSave,
        Request::Cancel,
        Request::Normal(Some(Kind::Quit)),
    ] {
        f.send(request);
        f.bridge();
        assert_eq!(f.lab.stats.controller_leave.intents_accepted, 1);
        assert!(f.registry().is_leaving(f.epoch));
        assert_eq!(f.phase(), None);
    }
    let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(
        registry
            .consume_activated(ConsumptionRates::new(1, 1, 1).unwrap())
            .unwrap(),
        0
    );
    assert!(
        registry
            .edit(
                PlayerKey::new(ACCOUNT, 3).unwrap(),
                before.revision,
                before.checkpoint
            )
            .is_err()
    );
    f.deliver(true);
    f.bridge();
    let replies = f.deliver(true);
    assert_eq!(f.completions(&replies), [Kind::ReturnToTitlescreen as u32]);
}

#[test]
fn without_save_awaiting_capacity_expires_and_cannot_relocate() {
    let mut f = Fixture::build(
        true,
        None,
        true,
        Some(Located {
            returning: Some([5_000., 5_000., 600.]),
            ..Located::default()
        }),
    );
    f.pressure();
    let received = Instant::now() + Duration::from_secs(5);
    let bytes = f.datagram(Request::WithoutSave, false);
    receive_authored_at(&mut f.lab, &f.socket, &bytes, received);
    f.bridge();
    let before = f.lab.occupied_spans().collect::<Vec<_>>();
    let later = received + Duration::from_secs(60);
    let just_before = later - Duration::from_millis(1);
    f.lab
        .peers
        .get_mut(&f.address)
        .unwrap()
        .delivery_progress_at = Some(just_before);
    f.lab.expire_stalled_delivery(just_before);
    assert!(f.lab.has_peer(f.address));
    f.lab.retry_pawn_move_acks(later);
    assert_eq!(f.lab.occupied_spans().collect::<Vec<_>>(), before);
    let entry = f.lab.peers.get_mut(&f.address).unwrap();
    entry.delivery_progress_at = Some(later);
    f.lab.expire_stalled_delivery(later);
    f.bridge();
    assert!(!f.lab.has_peer(f.address));
    assert!(f.registry().projection(f.epoch).is_none());
    assert_eq!(f.registry().leave_counts().cutoffs_accepted, 0);
    assert_eq!(f.lab.stats.controller_leave.completions_admitted, 0);
}

#[test]
fn cutoff_limit_survives_a_new_attachment_for_the_same_player() {
    let mut f = Fixture::new(true);
    let normal = Request::Normal(Some(Kind::Quit));
    f.send(normal);
    f.bridge();
    f.send(Request::Cancel);
    f.bridge();
    f.lab.remove_peer(f.address);
    f.bridge();
    let (socket, address, mut client, _) = peer(&mut f.lab, 2, ACCOUNT, true);
    identify(&mut f.lab, &socket, &mut client, address, 3, 3);
    let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
    f.lab.bridge_player_checkpoints(&mut registry);
    deliver_bunches(&mut f.lab, &socket, &mut client, |_| true);
    finish(&mut f.lab, &mut registry, &socket, &mut client, address);
    let epoch = f.lab.peers[&address].checkpoint_epoch.unwrap();
    assert_ne!(epoch, f.epoch);
    f.lab
        .stage_authored_controller_leave(address, normal, Instant::now());
    f.lab.bridge_controller_leaves(&mut registry);
    assert_eq!(registry.leave_counts().cutoffs_accepted, 1);
    assert!(registry.is_activated(epoch));
    assert!(f.lab.peers[&address].controller_leave.is_some());
}

#[test]
fn completion_gets_the_one_slot_freed_before_a_standalone_ack() {
    use super::super::move_acks::{
        authored_move, client_packet, move_bunch_payload, unreliable_bunch,
    };
    use crate::experimental::packet::{PacketConfig, Receiver, read_packet};
    let normal = Request::Normal(Some(Kind::Quit));
    for (request, moving) in [
        (normal, false),
        (Request::WithoutSave, false),
        (normal, true),
    ] {
        let mut f = Fixture::located();
        f.lab.game_state_open = None;
        f.send(request);
        f.pressure();
        f.bridge();
        if request != Request::WithoutSave {
            let (_directory, mut writer) = f.writer();
            f.save(&mut writer);
            f.bridge();
        }
        assert_eq!(f.lab.stats.controller_leave.completions_admitted, 0);
        // ACK just the oldest packet. All later packets remain in the ring.
        let mut buffer = [0; 2048];
        let length = f.socket.recv(&mut buffer).unwrap();
        let packet = read_packet(
            &buffer[..length],
            &PacketConfig {
                receiver: Receiver::Client,
                ..f.lab.config.packet.packet
            },
        )
        .unwrap();
        let received = f.client.receive(&packet.header).unwrap().unwrap();
        f.client.ack_seq(received.sequence, true).unwrap();
        let bunches = if moving {
            let engine = f.lab.pawn_open.as_ref().unwrap().0.engine_net_version;
            let walk = authored_move(4., [110., 200., 300.], Some(1));
            vec![unreliable_bunch(
                PAWN_CHANNEL_INDEX,
                move_bunch_payload(walk, engine),
            )]
        } else {
            Vec::new()
        };
        let ack = client_packet(&f.lab, &mut f.client, bunches);
        f.socket.send(&ack).unwrap();
        f.app.insert_resource(f.lab);
        poll_peer_lab(f.app.world_mut());
        let lab = f.app.world().resource::<PeerLab>();
        assert_eq!(
            lab.stats.controller_leave.completions_admitted, 1,
            "{request:?} moving {moving}"
        );
        assert!(!lab.peers[&f.address].ack_pending);
    }
}

#[test]
fn admitted_completion_stops_moves_replies_and_occupancy_changes() {
    use super::super::move_acks::authored_move;
    for request in [Request::Normal(Some(Kind::Quit)), Request::WithoutSave] {
        let mut f = Fixture::located();
        let start = Instant::now();
        super::move_now(
            &mut f.lab,
            &f.socket,
            &mut f.client,
            Some(authored_move(4., [110., 200., 300.], Some(1))),
            start,
        );
        f.send(request);
        f.bridge();
        if request != Request::WithoutSave {
            let (_directory, mut writer) = f.writer();
            f.save(&mut writer);
            f.bridge();
        }
        assert_eq!(f.lab.stats.controller_leave.completions_admitted, 1);
        let before = f.lab.occupied_spans().collect::<Vec<_>>();
        let replies = super::move_now(
            &mut f.lab,
            &f.socket,
            &mut f.client,
            Some(authored_move(5., [120., 200., 300.], Some(1))),
            start + Duration::from_secs(1),
        );
        assert_eq!(f.lab.occupied_spans().collect::<Vec<_>>(), before);
        assert!(super::move_responses(&f.lab, &replies).is_empty());
        assert_eq!(f.completions(&replies).len(), 1);
    }
}

#[test]
fn durable_window_wait_and_delivery_share_one_deadline_despite_other_acks() {
    use crate::experimental::packet_lab::MAX_PENDING_RELIABLE;
    for (cancel, drain) in [(false, false), (true, false), (false, true)] {
        let mut f = Fixture::new(true);
        let (_directory, mut writer) = f.writer();
        f.send(Request::Normal(Some(Kind::Quit)));
        f.bridge();
        f.save(&mut writer);
        fill_controller_window(&mut f.lab, &f.socket, &mut f.client, f.address);
        f.bridge();
        let deadline = Instant::now() + Duration::from_secs(60);
        // Reject the oldest repair but acknowledge the other packets.
        f.pressure();
        let packets = deliver_bunches(&mut f.lab, &f.socket, &mut f.client, |index| index != 0);
        assert!(f.completions(&packets).is_empty());
        let entry = &f.lab.peers[&f.address];
        let channel = entry.player_controller_channel.unwrap();
        assert_eq!(
            entry.peer.pending_actor_reliable(channel),
            Some(MAX_PENDING_RELIABLE)
        );
        assert!(entry.peer.sequencer().notify().sent_records().is_empty());
        f.send(Request::Normal(Some(Kind::ReturnToCharacterSelect)));
        f.bridge();
        assert!(!f.lab.peers[&f.address].held_for_departure());
        if cancel {
            f.send(Request::Cancel);
            f.bridge();
            assert!(f.registry().is_activated(f.epoch));
            assert_eq!(f.phase(), None);
            continue;
        }
        if drain {
            f.pressure();
            f.deliver(true);
            f.bridge();
            assert!(f.lab.peers[&f.address].held_for_departure());
        }
        let entry = f.lab.peers.get_mut(&f.address).unwrap();
        entry.last_seen = deadline;
        entry.delivery_progress_at = Some(deadline);
        f.lab.expire_idle(deadline);
        f.lab.expire_stalled_delivery(deadline);
        f.bridge();
        assert!(!f.lab.has_peer(f.address));
        let counts = f.lab.session_counts();
        assert_eq!(counts.closed_by_delivery_stall, 0);
        assert_eq!(counts.controller_leave.unwrap().delivery_expired, 1);
        assert_eq!(f.lab.stats.controller_leave.completion_prefix_acked, 0);
        assert_eq!(f.registry().leave_counts().detached_settled, 1);
    }
}

#[test]
fn operator_request_after_completion_admission_is_refused() {
    let mut f = Fixture::new(true);
    let (_directory, mut writer) = f.writer();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    f.save(&mut writer);
    f.bridge();
    assert!(f.lab.peers[&f.address].held_for_departure());
    let revision = f.registry().projection(f.epoch).unwrap().revision;
    assert_eq!(
        f.app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .request_leave(
                PlayerKey::new(ACCOUNT, 3).unwrap(),
                f.epoch,
                revision,
                Instant::now(),
                Duration::from_secs(60)
            ),
        Err(crate::native_players::PlayerError::Conflict)
    );
}

#[test]
fn incomplete_delivery_expires_despite_other_packet_progress() {
    for request in [Request::Normal(Some(Kind::Quit)), Request::WithoutSave] {
        let mut f = Fixture::new(true);
        f.send(request);
        f.bridge();
        if request != Request::WithoutSave {
            let (_directory, mut writer) = f.writer();
            f.save(&mut writer);
            f.bridge();
        }
        let replies = f.deliver(false);
        assert_eq!(f.completions(&replies).len(), 1);
        let later = Instant::now() + Duration::from_secs(60);
        let entry = f.lab.peers.get_mut(&f.address).unwrap();
        entry.last_seen = later;
        entry.delivery_progress_at = Some(later);
        f.lab.expire_idle(later);
        f.lab.expire_stalled_delivery(later);
        f.bridge();
        assert!(!f.lab.has_peer(f.address));
        assert!(f.registry().projection(f.epoch).is_none());
        let counts = f.lab.session_counts();
        assert_eq!(counts.closed_by_delivery_stall, 0);
        assert_eq!(counts.controller_leave.unwrap().delivery_expired, 1);
        assert_eq!(f.lab.stats.controller_leave.completion_prefix_acked, 0);
        assert_eq!(
            f.registry().leave_counts().detached_settled,
            u64::from(request != Request::WithoutSave)
        );
    }
}

#[test]
fn incomplete_world_pins_the_leave_and_the_writer_retries_after_repair() {
    use crate::simulation::{DomainId, Position};
    for cancel in [false, true] {
        let mut f = Fixture::projected(false);
        let (_directory, mut writer) = f.writer();
        let incomplete = f.app.world_mut().spawn(DomainId(42)).id();
        let before = stored_checkpoint(f.app.world());
        f.send(Request::Normal(Some(Kind::Quit)));
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        let error = writer.submit_autosave(f.app.world_mut()).unwrap_err();
        assert!(error.is::<crate::simulation::IncompleteDomainEntity>());
        run_food_debits(&mut f);
        crate::native_player_runtime::consumption_runtime_health(f.app.world()).unwrap();
        assert_eq!(f.app.world().resource::<SimulationClock>().tick, 2);
        assert_eq!(stored_checkpoint(f.app.world()), before);
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        if cancel {
            f.send(Request::Cancel);
            f.bridge();
            let resumed = stored_checkpoint(f.app.world());
            assert_eq!(resumed.revision, before.revision + 2);
            assert_eq!(
                resumed.checkpoint.vitals.food,
                before.checkpoint.vitals.food - 2
            );
            assert_eq!(f.phase(), None);
            continue;
        }
        f.app
            .world_mut()
            .entity_mut(incomplete)
            .insert(Position([0.; 3]));
        let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
        let now = Instant::now();
        assert!(!registry.checkpoint_save_needed(now));
        assert!(registry.checkpoint_save_needed(now + Duration::from_secs(5)));
        writer.submit_autosave(f.app.world_mut()).unwrap();
        writer
            .finish_before(f.app.world_mut(), now + Duration::from_secs(5))
            .unwrap()
            .unwrap();
        f.bridge();
        let packets = f.deliver(true);
        assert_eq!(f.completions(&packets), [Kind::Quit as u32]);
        f.bridge();
        assert!(!f.lab.has_peer(f.address));
    }
}

fn run_food_debits(f: &mut Fixture) {
    use crate::native_player_runtime::{ConsumptionConfig, install_consumption};
    install_consumption(
        &mut f.app,
        ConsumptionConfig {
            oxygen: 0,
            water: 0,
            food: 30,
        },
        30,
    )
    .unwrap();
    for _ in 0..2 {
        f.app.world_mut().run_schedule(bevy::prelude::FixedUpdate);
    }
}

#[test]
fn incomplete_inventory_debit_still_requires_capture_for_a_published_change() {
    let mut f = Fixture::projected(false);
    f.app.world_mut().spawn(crate::simulation::DomainId(42));
    let before = stored_checkpoint(f.app.world());
    run_food_debits(&mut f);
    assert!(crate::native_player_runtime::consumption_runtime_health(f.app.world()).is_err());
    assert_eq!(f.app.world().resource::<SimulationClock>().tick, 0);
    assert_eq!(stored_checkpoint(f.app.world()), before);
}

#[test]
fn cancel_flood_limits_cutoffs_location_saves_and_writes_without_skipping_food() {
    use super::super::move_acks::authored_move;
    let mut f = Fixture::projected_with_locations(true, true);
    let (_directory, mut writer) = f.writer();
    let before = f.registry().projection(f.epoch).unwrap();
    let mut writes = 0;
    let now = Instant::now();
    for step in 1..=10_u16 {
        let at = f32::from(step);
        super::move_now(
            &mut f.lab,
            &f.socket,
            &mut f.client,
            Some(authored_move(at, [100. + at, 200., 300.], Some(1))),
            now,
        );
        f.send(Request::Normal(Some(Kind::Quit)));
        f.bridge();
        crate::native_player_runtime::consume_player_vitals(
            f.app.world_mut(),
            ConsumptionRates::new(0, 0, 1).unwrap(),
        )
        .unwrap();
        let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
        if registry.checkpoint_save_needed(now) {
            f.save(&mut writer);
            writes += 1;
        }
        f.send(Request::Cancel);
        f.bridge();
        f.deliver(true);
    }
    assert_eq!(f.lab.stats.pawn_move_positions_accepted, 10);
    assert_eq!(f.registry().leave_counts().cutoffs_accepted, 1);
    assert_eq!(f.lab.stats.checkpoint_saved_locations.saved_at_leave, 1);
    assert_eq!(writes, 1);
    assert_eq!(
        f.registry()
            .projection(f.epoch)
            .unwrap()
            .checkpoint
            .vitals
            .food,
        before.checkpoint.vitals.food - 10
    );
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    assert!(f.registry().is_activated(f.epoch));
    f.elapse_cutoff_interval();
    f.bridge();
    assert_eq!(f.registry().leave_counts().cutoffs_accepted, 2);
    assert_eq!(
        f.registry()
            .projection(f.epoch)
            .unwrap()
            .checkpoint
            .location_cm,
        [110., 200., 300.]
    );
    assert!(
        f.app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(Instant::now() + Duration::from_secs(5))
    );
}

#[test]
fn completion_waits_under_queue_pressure_and_cancel_after_admission_cannot_retract_it() {
    let mut f = Fixture::new(true);
    let (_directory, mut writer) = f.writer();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    f.save(&mut writer);
    f.pressure();
    for _ in 0..3 {
        f.bridge();
        assert!(matches!(f.phase(), Some(LeavePhase::Durable { .. })));
        assert!(f.registry().projection(f.epoch).is_some());
        assert!(
            !f.app
                .world_mut()
                .resource_mut::<PlayerRegistry>()
                .checkpoint_save_needed(Instant::now())
        );
    }
    let pressure = f.deliver(true);
    assert!(f.completions(&pressure).is_empty());
    f.bridge();
    // The completion has entered the reliable channel but remains unacknowledged.
    f.send(Request::Cancel);
    f.bridge();
    assert!(f.lab.peers.contains_key(&f.address));
    let completion = f.deliver(true);
    assert_eq!(f.completions(&completion), vec![Kind::Quit as u32]);
    f.bridge();
    assert!(!f.lab.peers.contains_key(&f.address));
    assert_eq!(f.phase(), None);
    assert_eq!(
        f.lab
            .session_counts()
            .controller_leave
            .unwrap()
            .cancel_suppressions,
        0
    );
}

#[test]
fn storage_failure_resumes_without_completion_and_allows_a_new_request() {
    let mut f = Fixture::new(true);
    let (directory, mut writer) = f.writer();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let before = f.registry().snapshot();
    std::fs::create_dir(directory.path().join("manifest.json")).unwrap();
    writer.submit(f.app.world_mut()).unwrap();
    assert!(
        writer
            .finish_before(f.app.world_mut(), Instant::now() + Duration::from_secs(5))
            .is_err()
    );
    assert_eq!(
        f.phase(),
        Some(LeavePhase::Failed(
            crate::native_player_runtime::LeaveFailure::Storage
        ))
    );
    f.bridge();
    let received = f.deliver(true);
    assert!(f.completions(&received).is_empty());
    assert_eq!(f.phase(), None);
    assert!(f.registry().is_activated(f.epoch));
    assert_eq!(f.registry().snapshot(), before);
    assert_eq!(f.registry().leave_counts().storage_failed, 1);
    std::fs::remove_dir(directory.path().join("manifest.json")).unwrap();
    f.elapse_cutoff_interval();
    f.send(Request::Normal(Some(Kind::ReturnToCharacterSelect)));
    f.bridge();
    assert_eq!(f.phase(), Some(LeavePhase::Pending));
    f.save(&mut writer);
    f.bridge();
    let received = f.deliver(true);
    assert_eq!(
        f.completions(&received),
        [Kind::ReturnToCharacterSelect as u32]
    );
}

#[test]
fn revoked_disconnected_or_reused_destinations_never_receive_late_completion() {
    for destination in 0..3 {
        let mut f = Fixture::new(true);
        let (_directory, mut writer) = f.writer();
        f.send(Request::Normal(Some(Kind::Quit)));
        f.bridge();
        let before = f.registry().snapshot();
        writer.submit(f.app.world_mut()).unwrap();
        let mut replacement_client = None;
        if destination == 0 {
            let (auth, backend) = AuthClient::test_bridge(8);
            f.lab.authenticator = Some(auth);
            backend
                .event(crate::steam_auth::AuthEvent {
                    request_id: 1,
                    outcome: AuthOutcome::Revoked,
                })
                .unwrap();
        } else {
            f.lab.remove_peer(f.address);
        }
        f.bridge();
        assert!(f.registry().projection(f.epoch).is_none());
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        if destination == 2 {
            let (socket, other, client, _) = peer(&mut f.lab, 2, ACCOUNT + 1, true);
            let replacement = f.lab.peers.remove(&other).unwrap();
            f.lab.peers.insert(f.address, replacement);
            replacement_client = Some((socket, client));
        }
        writer
            .finish_before(f.app.world_mut(), Instant::now() + Duration::from_secs(5))
            .unwrap()
            .unwrap();
        f.bridge();
        assert_eq!(
            f.phase(),
            None,
            "only detached durable obligations can settle without a response"
        );
        assert_eq!(f.registry().snapshot(), before);
        let counts = f.registry().leave_counts();
        assert_eq!(
            (
                counts.cutoffs_accepted,
                counts.durable,
                counts.detached_settled
            ),
            (1, 1, 1)
        );
        let transport = f.lab.session_counts().controller_leave.unwrap();
        assert_eq!(
            (
                transport.completions_admitted,
                transport.completion_prefix_acked
            ),
            (0, 0)
        );
        if let Some((_socket, _client)) = replacement_client {
            assert!(f.lab.peers.contains_key(&f.address));
            assert!(f.lab.peers[&f.address].peer.actor_channel_settled(
                f.lab.player_controller_open.as_ref().unwrap().channel_index
            ));
            let received = f.deliver(true);
            assert!(f.completions(&received).is_empty());
        } else {
            assert!(!f.lab.peers.contains_key(&f.address));
        }
    }
}

#[test]
fn dispatch_cannot_be_enabled_without_checkpoints_or_reconfigured_with_live_peers() {
    let selected = current_release_profile();
    let mut unprepared = current_checkpoint_lab(&selected);
    let (mut mismatched, plan) = leave_lab(false);
    assert!(
        unprepared
            .enable_authored_controller_leave(plan.clone())
            .is_err()
    );
    mismatched
        .player_controller_open
        .as_mut()
        .unwrap()
        .profile
        .archetype[0]
        .checksum ^= 1;
    assert!(
        mismatched
            .enable_authored_controller_leave(plan.clone())
            .is_err()
    );
    for version in [None, Some(selected.pin.network_checksum ^ 1)] {
        let (mut wrong_version, _) = leave_lab(false);
        wrong_version.config.local_network_version = version;
        assert!(
            wrong_version
                .enable_authored_controller_leave(plan.clone())
                .is_err()
        );
    }
    let mut f = Fixture::new(false);
    let before = f.registry().snapshot();
    assert!(f.lab.enable_authored_controller_leave(plan).is_err());
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    assert_eq!(f.phase(), None);
    assert_eq!(f.registry().snapshot(), before);
}

#[test]
fn malformed_tail_cannot_apply_an_earlier_valid_leave() {
    let mut f = Fixture::new(true);
    let before = f.registry().snapshot();
    let bytes = f.datagram(Request::Normal(Some(Kind::Quit)), true);
    receive_authored_at(&mut f.lab, &f.socket, &bytes, Instant::now());
    f.bridge();
    assert_eq!(f.phase(), None);
    assert_eq!(f.registry().snapshot(), before);
    assert_eq!(f.registry().activated_epochs(), vec![f.epoch]);
    let received = f.deliver(true);
    assert!(f.completions(&received).is_empty());
}

// Construct a complete schema-15 generation before asking for a cutoff.
// Only the sizes of some entity IDs vary to hit the exact byte boundary.
fn padded_inventory(available: usize, revision: u64, food: i32) -> Fixture {
    use crate::{native_player_runtime::activate_player, simulation::capture};
    let mut f = Fixture::projected_with_locations(true, true);
    let mut state = capture(f.app.world_mut()).unwrap();
    state.tick = 99;
    let players = state.native_players.as_mut().unwrap();
    players.high_water = 9;
    let first = &mut players.records[0];
    first.revision = revision;
    first.checkpoint.vitals.food = food;
    let (key, initial) = (first.key, first.checkpoint);
    f.app = build_app(&ServerConfig::default(), &state).unwrap();
    let world = f.app.world_mut();
    world
        .resource_mut::<PlayerRegistry>()
        .reserve(key, f.epoch, initial)
        .unwrap();
    let projection = activate_player(world, f.epoch).unwrap();
    f.lab
        .peers
        .get_mut(&f.address)
        .unwrap()
        .checkpoint_projection = Some(projection);

    pad_inventory_world(world, available);
    f
}

#[test]
fn survival_reserve_accepts_an_object_move_at_exactly_4096_bytes_free() {
    use crate::{
        native_player_runtime::{MovableObject, SharedObjectMove, move_shared_object},
        simulation::{DomainId, EntityRecord, Position},
    };
    let object = EntityRecord {
        door: None,
        id: DomainId(42),
        position: Position([98., 200., 300.]),
    };
    // Include the object and its separating comma in the fixture.
    let mut f = padded_inventory(
        4096 + 1 + serde_json::to_vec(&object).unwrap().len(),
        21,
        99,
    );
    f.lab.authoritative_movement = true;
    super::move_now(
        &mut f.lab,
        &f.socket,
        &mut f.client,
        Some(super::super::move_acks::authored_move(
            1.,
            [110., 200., 300.],
            Some(1),
        )),
        Instant::now(),
    );
    let key = PlayerKey::new(ACCOUNT, 3).unwrap();
    let mut request = SharedObjectMove {
        player_id: stored_checkpoint(f.app.world()).player_id,
        object: object.id,
        expected: object.position,
        destination: Position([99., 200., 300.]),
    };
    f.app.insert_resource(f.lab);
    let world = f.app.world_mut();
    let entity = world
        .spawn((object.id, object.position, MovableObject))
        .id();
    move_shared_object(world, key, f.epoch, &request).unwrap();
    request.expected = request.destination;
    request.destination.0[0] = 100.;
    let error = move_shared_object(world, key, f.epoch, &request).unwrap_err();
    assert!(
        error.to_string().contains("insufficient snapshot space"),
        "{error:#}"
    );
    assert_eq!(world.get::<Position>(entity), Some(&request.expected));
}

#[test]
fn one_byte_left_move_and_quit_do_not_break_the_next_debit() {
    use super::super::move_acks::{
        authored_move, client_packet, move_bunch_payload, unreliable_bunch,
    };
    let mut f = before_tick_growth();
    let engine = f.lab.pawn_open.as_ref().unwrap().0.engine_net_version;
    let walk = authored_move(1., [110.25, 200., 300.], Some(1));
    let moved = unreliable_bunch(PAWN_CHANNEL_INDEX, move_bunch_payload(walk, engine));
    let quit = f.leave_bunch(Request::Normal(Some(Kind::Quit)), false);
    let packet = client_packet(&f.lab, &mut f.client, vec![moved, quit]);
    f.socket.send(&packet).unwrap();
    f.app.insert_resource(f.lab);
    poll_peer_lab(f.app.world_mut());
    f.lab = f.app.world_mut().remove_resource::<PeerLab>().unwrap();
    finish_two_steps(&mut f);
    assert_eq!(f.lab.stats.checkpoint_saved_locations.refused, 1);
    assert_eq!(f.phase(), Some(LeavePhase::Pending));
    assert_eq!(
        stored_checkpoint(f.app.world()).checkpoint.location_cm,
        [100., 200., 300.]
    );
    f.send(Request::Cancel);
    f.bridge();
    assert_eq!(
        f.registry()
            .projection(f.epoch)
            .unwrap()
            .checkpoint
            .vitals
            .food,
        98
    );
}

#[test]
fn one_byte_left_checkpoint_without_leave_does_not_break_the_next_debit() {
    let mut f = before_tick_growth();
    let before = stored_checkpoint(f.app.world());
    let mut next = before.checkpoint;
    next.location_cm[0] = 110.25;
    let edit = crate::native_player_runtime::edit_player_checkpoint(
        f.app.world_mut(),
        PlayerKey::new(ACCOUNT, 3).unwrap(),
        f.epoch,
        before.revision,
        next,
    );
    finish_two_steps(&mut f);
    assert!(edit.is_err());
    let after = stored_checkpoint(f.app.world());
    assert_eq!(after.checkpoint.location_cm, before.checkpoint.location_cm);
    assert_eq!((after.revision, after.checkpoint.vitals.food), (22, 98));
}

// A location of 110.25 instead of 100.0 costs the last byte. Tick 100
// adds a digit before tick 101 debits food without shortening its encoding.
fn before_tick_growth() -> Fixture {
    use crate::native_player_runtime::{ConsumptionConfig, install_consumption};
    let mut f = padded_inventory(1, 21, 99);
    install_consumption(
        &mut f.app,
        ConsumptionConfig {
            oxygen: 0,
            water: 0,
            food: 14,
        },
        30,
    )
    .unwrap();
    f.app.insert_resource(TimeUpdateStrategy::FixedTimesteps(2));
    f.app.update();
    assert_eq!(f.app.world().resource::<SimulationClock>().tick, 99);
    f
}

fn finish_two_steps(f: &mut Fixture) {
    f.app.update();
    crate::native_player_runtime::consumption_runtime_health(f.app.world()).unwrap();
    assert_eq!(f.app.world().resource::<SimulationClock>().tick, 101);
}

#[test]
fn inventory_leave_survives_high_water_growth_and_cancellation() {
    use crate::{
        native_player_runtime::{consume_player_vitals, edit_player_checkpoint},
        simulation::capture,
    };
    // This is the last admissible byte. Both the continuation revision
    // and high_water will grow from 9 to 10 during the wait.
    let mut f = padded_inventory(4 * 1024, 9, 99);
    // No leave pending. A move of the same width would add exactly one
    // byte for the revision, entering the reserve.
    let mut moved = stored_checkpoint(f.app.world()).checkpoint;
    moved.location_cm[0] = 110.;
    let error = edit_player_checkpoint(
        f.app.world_mut(),
        PlayerKey::new(ACCOUNT, 3).unwrap(),
        f.epoch,
        9,
        moved,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("insufficient snapshot space"),
        "{error:#}"
    );
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    assert_eq!(f.phase(), Some(LeavePhase::Pending));
    let epoch = f.epoch + 1;
    let other = PlayerKey::new(ACCOUNT + 1, 3).unwrap();
    let initial = f.registry().projection(f.epoch).unwrap().checkpoint;
    let world = f.app.world_mut();
    consume_player_vitals(world, ConsumptionRates::new(0, 0, 1).unwrap()).unwrap();
    let next = world
        .resource_mut::<PlayerRegistry>()
        .reserve(other, epoch, initial)
        .unwrap();
    assert_eq!(next.player_id, 10);
    let error = crate::native_player_runtime::activate_player(world, epoch).unwrap_err();
    assert!(
        error.to_string().contains("insufficient snapshot space"),
        "{error:#}"
    );
    assert!(world.resource_mut::<PlayerRegistry>().cancel(epoch));
    f.send(Request::Cancel);
    f.bridge();
    let resumed = f.registry().projection(f.epoch).unwrap();
    assert_eq!((resumed.revision, resumed.checkpoint.vitals.food), (10, 98));
    let state = capture(f.app.world_mut()).unwrap();
    assert_eq!(state.native_players.as_ref().unwrap().high_water, 10);
    let directory = tempfile::tempdir().unwrap();
    SnapshotStore::open(directory.path())
        .unwrap()
        .save(&state)
        .unwrap();
    // Cancellation does not release the reserve for the next activation.
    let world = f.app.world_mut();
    world
        .resource_mut::<PlayerRegistry>()
        .reserve(other, epoch + 1, initial)
        .unwrap();
    assert!(crate::native_player_runtime::activate_player(world, epoch + 1).is_err());
}

#[test]
fn waiting_leave_cancel_allows_walk_correction_before_the_next_cutoff() {
    let mut f = Fixture::located_gated();
    let normal = Request::Normal(Some(Kind::Quit));
    f.send(normal);
    f.bridge();
    f.send(Request::Cancel);
    f.bridge();
    f.send(normal);
    f.bridge();
    assert_eq!(f.phase(), None);
    assert!(f.lab.peers[&f.address].controller_leave.is_some());
    f.elapse_cutoff_interval();
    check_walk_and_cancel(f, 2);
}

#[test]
fn failed_leave_without_saved_locations_allows_walk_correction_before_cancel() {
    let mut f = Fixture::located_gated();
    f.lab.checkpoint_saved_locations = false;
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    f.app
        .world_mut()
        .resource_mut::<PlayerRegistry>()
        .expire_leaves(Instant::now() + Duration::from_secs(60));
    assert!(matches!(f.phase(), Some(LeavePhase::Failed(_))));
    check_walk_and_cancel(f, 0);
}

fn check_walk_and_cancel(mut f: Fixture, cancellations: u64) {
    use super::super::move_acks::{
        authored_move, client_packet, move_bunch_payload, unreliable_bunch,
    };
    f.lab.authoritative_movement = true;
    f.lab.refused_walk_correction = true;
    let engine = f.lab.pawn_open.as_ref().unwrap().0.engine_net_version;
    let walk = authored_move(4., [2_000_000., 0., 0.], Some(1));
    let refused = unreliable_bunch(PAWN_CHANNEL_INDEX, move_bunch_payload(walk, engine));
    let cancel = f.leave_bunch(Request::Cancel, false);
    let packet = client_packet(&f.lab, &mut f.client, vec![refused, cancel]);
    f.socket.send(&packet).unwrap();
    f.app.insert_resource(f.lab);
    poll_peer_lab(f.app.world_mut());
    let lab = f.app.world().resource::<PeerLab>();
    assert_eq!(lab.stats.pawn_move_positions_rejected, 1);
    assert_eq!(lab.stats.pawn_move_corrections_sent, 1);
    assert_eq!(
        lab.stats.controller_leave.cancel_suppressions,
        cancellations
    );
    assert_eq!(
        f.app
            .world()
            .resource::<PlayerRegistry>()
            .activated_epochs(),
        [f.epoch]
    );
}

#[test]
fn real_poll_plugin_freezes_before_zero_or_multiple_consumption_ticks() {
    use crate::native_player_runtime::{ConsumptionConfig, install_consumption};
    for consuming in [false, true] {
        for duration in [Duration::ZERO, Duration::from_millis(100)] {
            let mut f = Fixture::new(true);
            let pinned = f.registry().projection(f.epoch).unwrap();
            if consuming {
                install_consumption(
                    &mut f.app,
                    ConsumptionConfig {
                        oxygen: 30,
                        water: 30,
                        food: 30,
                    },
                    30,
                )
                .unwrap();
            }
            let bytes = f.datagram(Request::Normal(Some(Kind::Quit)), false);
            let Fixture {
                lab,
                mut app,
                socket,
                address,
                epoch,
                ..
            } = f;
            app.insert_resource(lab).add_plugins(PeerLabPlugin);
            app.update(); // Warm TimePlugin's first zero delta.
            app.insert_resource(TimeUpdateStrategy::ManualDuration(duration));
            socket.send(&bytes).unwrap();
            app.update();
            let registry = app.world().resource::<PlayerRegistry>();
            assert_eq!(
                registry
                    .leave_status(PlayerKey::new(ACCOUNT, 3).unwrap(), epoch)
                    .unwrap()
                    .phase,
                LeavePhase::Pending
            );
            assert_eq!(registry.projection(epoch).unwrap(), pinned);
            assert!(registry.activated_epochs().is_empty());
            let tick = app.world().resource::<SimulationClock>().tick;
            if duration.is_zero() {
                assert_eq!(tick, 0);
            } else {
                assert!(tick >= 2);
            }
            assert!(
                app.world()
                    .resource::<PeerLab>()
                    .peers
                    .contains_key(&address)
            );
        }
    }
}

#[test]
fn completion_ack_waits_for_earlier_reliable_bunch_but_not_later_traffic() {
    check_completion_gap(Fixture::new(true));
}

fn check_completion_gap(mut f: Fixture) -> Fixture {
    let (_directory, mut writer) = f.writer();
    let kind = if f.lab.private_leave_proof.is_some() {
        Kind::ReturnToCharacterSelect
    } else {
        Kind::Quit
    };
    f.send(Request::Normal(Some(kind)));
    f.bridge();
    if let Some(proof) = &f.lab.private_leave_proof {
        proof
            .health()
            .expect("exact registry cutoff before gap test");
    }
    f.save(&mut writer);
    if let Some(proof) = &f.lab.private_leave_proof {
        proof
            .health()
            .expect("exact writer readback before gap test");
    }
    let channel = f.lab.peers[&f.address].player_controller_channel.unwrap();
    let payload = encode_actor_bunch_body(
        &ActorBunchBody {
            spawn: None,
            blocks: vec![],
        },
        &actor_codec(f.plan.engine_net_version(), ByteOrder::Little),
    )
    .unwrap();
    let predecessor = f
        .lab
        .peers
        .get_mut(&f.address)
        .unwrap()
        .peer
        .reliable_actor_bunch(channel, payload.clone())
        .unwrap();
    assert!(f.lab.send(&predecessor, f.address));
    f.bridge();
    let received = deliver_bunches(&mut f.lab, &f.socket, &mut f.client, |index| index != 0);
    assert_eq!(f.completions(&received), vec![kind as u32]);
    f.bridge();
    assert!(
        f.lab.peers.contains_key(&f.address),
        "completion's packet ACK cannot cross an earlier reliable gap"
    );
    assert!(f.registry().projection(f.epoch).is_some());
    assert!(matches!(f.phase(), Some(LeavePhase::Durable { .. })));
    assert_eq!(
        f.lab
            .session_counts()
            .controller_leave
            .unwrap()
            .completion_prefix_acked,
        0
    );
    assert!(f.lab.peers[&f.address].peer.pending_resends() > 0);
    let repair = f
        .lab
        .peers
        .get_mut(&f.address)
        .unwrap()
        .peer
        .ack_packet()
        .unwrap();
    assert!(f.lab.send(&repair, f.address));
    // Later traffic is outside the fixed completion receipt. NAK it while
    // acknowledging the predecessor's repair, so channel-empty is false.
    let later = f
        .lab
        .peers
        .get_mut(&f.address)
        .unwrap()
        .peer
        .reliable_actor_bunch(channel, payload)
        .unwrap();
    assert!(f.lab.send(&later, f.address));
    let received = deliver_bunches(&mut f.lab, &f.socket, &mut f.client, |index| index == 0);
    assert!(
        f.completions(&received).is_empty(),
        "repair retransmits the predecessor, not the already acknowledged completion"
    );
    assert!(!f.lab.peers[&f.address].peer.actor_channel_settled(channel));
    f.bridge();
    assert!(!f.lab.peers.contains_key(&f.address));
    assert!(f.registry().projection(f.epoch).is_none());
    assert_eq!(f.phase(), None);
    f
}

#[test]
fn aggregate_diagnostics_survive_teardown_and_final_writer_observation_without_private_values() {
    let mut f = Fixture::new(true);
    let (_directory, mut writer) = f.writer();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let transport = f.lab.session_counts().controller_leave;
    let address = f.address.to_string();
    let Fixture { lab, mut app, .. } = f;
    app.insert_resource(lab);
    crate::network::teardown(app.world_mut());
    assert_eq!(
        crate::network::session_counts(app.world())
            .unwrap()
            .controller_leave,
        transport
    );
    assert_eq!(
        app.world()
            .resource::<PlayerRegistry>()
            .leave_counts()
            .pending,
        1
    );
    writer.submit(app.world_mut()).unwrap();
    let receipt = writer
        .finish_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let counts = app.world().resource::<PlayerRegistry>().leave_counts();
    assert_eq!(
        (
            counts.cutoffs_accepted,
            counts.pending,
            counts.durable,
            counts.durable_unsettled
        ),
        (1, 0, 1, 1)
    );
    assert_eq!(counts.last_durable.unwrap().generation, receipt.generation);
    assert_eq!(
        crate::network::session_counts(app.world())
            .unwrap()
            .controller_leave,
        transport
    );
    let encoded = serde_json::to_string(
        &serde_json::json!({"player_leave": counts, "controller_leave": transport}),
    )
    .unwrap();
    for sentinel in [
        ACCOUNT.to_string(),
        address,
        "PRIVATE-NAME-SENTINEL".into(),
        "UNTRUSTED-LOGIN-SENTINEL".into(),
    ] {
        assert!(!encoded.contains(&sentinel));
    }
    for key in [
        "account",
        "slot",
        "epoch",
        "revision",
        "checkpoint",
        "location",
        "vitals",
        "ticket",
        "address",
        "guid",
        "hash",
    ] {
        assert!(!encoded.contains(&format!("\"{key}\"")));
    }
}

#[test]
fn early_pawn_leave_keeps_types_ack_detach_and_cancel_suppression() {
    for kind in [
        Kind::Quit,
        Kind::ReturnToCharacterSelect,
        Kind::ReturnToTitlescreen,
    ] {
        let mut f = Fixture::early();
        assert!(f.lab.has_checkpoint_early_pawn());
        assert_eq!(f.registry().activated_epochs(), vec![f.epoch]);
        let (_directory, mut writer) = f.writer();
        let pinned = f.registry().projection(f.epoch).unwrap();
        f.send(Request::Normal(Some(kind)));
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        assert!(f.registry().activated_epochs().is_empty());
        let before_receipt = f.deliver(true);
        assert!(f.completions(&before_receipt).is_empty());
        let receipt = f.save(&mut writer);
        assert_eq!(
            f.phase(),
            Some(LeavePhase::Durable {
                generation: receipt.generation,
                tick: receipt.tick
            })
        );
        f.bridge();
        let completion = f.deliver(false);
        assert_eq!(f.completions(&completion), vec![kind as u32]);
        f.bridge();
        assert!(f.lab.peers.contains_key(&f.address), "NAK is no settlement");
        let packet = f
            .lab
            .peers
            .get_mut(&f.address)
            .unwrap()
            .peer
            .ack_packet()
            .unwrap();
        assert!(f.lab.send(&packet, f.address));
        let repair = f.deliver(true);
        assert_eq!(f.completions(&repair), vec![kind as u32]);
        f.bridge();
        assert!(!f.lab.peers.contains_key(&f.address));
        assert!(f.registry().projection(f.epoch).is_none());
        assert_eq!(f.phase(), None);
        let counts = f.registry().leave_counts();
        assert_eq!(
            (
                counts.cutoffs_accepted,
                counts.durable,
                counts.detached_settled
            ),
            (1, 1, 1)
        );
        let transport = f.lab.session_counts().controller_leave.unwrap();
        assert_eq!(
            (
                transport.intents_accepted,
                transport.completions_admitted,
                transport.completion_prefix_acked
            ),
            (1, 1, 1)
        );
        assert_eq!(
            f.registry()
                .snapshot()
                .projection(PlayerKey::new(ACCOUNT, 3).unwrap())
                .unwrap()
                .checkpoint,
            pinned.checkpoint
        );
    }
    let mut f = Fixture::early();
    let (_directory, mut writer) = f.writer();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let before = f.registry().snapshot();
    f.send(Request::Cancel);
    f.bridge();
    f.save(&mut writer);
    for _ in 0..3 {
        let received = f.deliver(true);
        assert!(f.completions(&received).is_empty());
        f.bridge();
        assert_eq!(f.phase(), None);
        assert!(f.registry().is_activated(f.epoch));
        assert_eq!(f.registry().snapshot(), before);
        assert!(f.lab.peers.contains_key(&f.address));
    }
    f.lab.remove_peer(f.address);
    f.bridge();
    assert_eq!(f.phase(), None);
    let transport = f.lab.session_counts().controller_leave.unwrap();
    assert_eq!(
        (
            transport.intents_accepted,
            transport.cancel_suppressions,
            transport.completions_admitted
        ),
        (1, 1, 0)
    );
    assert_eq!(f.registry().leave_counts().detached_settled, 0);
}

#[test]
fn early_pawn_leave_before_identity_is_ignored() {
    let (mut lab, _) = leave_lab(true);
    let mut registry = registry();
    lab.enable_checkpoint_early_pawn().unwrap();
    let (socket, address, mut client, _) = peer(&mut lab, 1, ACCOUNT, true);
    assert!(
        lab.peers[&address]
            .peer
            .has_actor_channel(PAWN_CHANNEL_INDEX)
    );
    for request in [
        Request::Normal(Some(Kind::Quit)),
        Request::Cancel,
        Request::Normal(Some(Kind::ReturnToTitlescreen)),
    ] {
        lab.controller_call(address, ControllerCall::Leave(request));
        lab.bridge_controller_leaves(&mut registry);
        assert!(lab.peers[&address].controller_leave.is_none());
    }
    assert_eq!(
        lab.session_counts().controller_leave,
        Some(Default::default())
    );
    identify(&mut lab, &socket, &mut client, address, 3, 3);
    lab.bridge_player_checkpoints(&mut registry);
    deliver_bunches(&mut lab, &socket, &mut client, |_| true);
    finish(&mut lab, &mut registry, &socket, &mut client, address);
    let epoch = lab.peers[&address].checkpoint_epoch.unwrap();
    lab.bridge_controller_leaves(&mut registry);
    assert_eq!(registry.activated_epochs(), vec![epoch]);
    assert_eq!(registry.leave_counts(), Default::default());
    assert_eq!(
        registry.leave_status(PlayerKey::new(ACCOUNT, 3).unwrap(), epoch),
        None
    );
}

#[test]
fn projected_bag_leave_keeps_types_ack_detach_and_sends_no_bag_after_cutoff() {
    use super::bag_projection_tests::bag_deltas;
    for early in [true, false] {
        for kind in [
            Kind::Quit,
            Kind::ReturnToCharacterSelect,
            Kind::ReturnToTitlescreen,
        ] {
            let mut f = Fixture::projected(early);
            assert!(f.lab.has_player_inventory_projection());
            assert_eq!(f.registry().activated_epochs(), vec![f.epoch]);
            let connection = f.lab.peers[&f.address].connection_id.unwrap();
            let projected = f.lab.session_counts().player_bag_projection.unwrap();
            let bags = crate::simulation::capture(f.app.world_mut())
                .unwrap()
                .player_inventory;
            let (_directory, mut writer) = f.writer();
            let pinned = f.registry().projection(f.epoch).unwrap();
            f.send(Request::Normal(Some(kind)));
            f.bridge();
            assert_eq!(f.phase(), Some(LeavePhase::Pending));
            assert!(f.registry().activated_epochs().is_empty());
            let before_receipt = f.deliver(true);
            assert!(f.completions(&before_receipt).is_empty());
            let receipt = f.save(&mut writer);
            assert_eq!(
                f.phase(),
                Some(LeavePhase::Durable {
                    generation: receipt.generation,
                    tick: receipt.tick
                })
            );
            f.bridge();
            let completion = f.deliver(false);
            assert_eq!(f.completions(&completion), vec![kind as u32]);
            f.bridge();
            assert!(f.lab.peers.contains_key(&f.address), "NAK is no settlement");
            let packet = f
                .lab
                .peers
                .get_mut(&f.address)
                .unwrap()
                .peer
                .ack_packet()
                .unwrap();
            assert!(f.lab.send(&packet, f.address));
            let repair = f.deliver(true);
            assert_eq!(f.completions(&repair), vec![kind as u32]);
            for bunches in [&before_receipt, &completion, &repair] {
                assert!(bag_deltas(&f.lab, connection, bunches).is_empty());
            }
            assert_eq!(
                f.lab.session_counts().player_bag_projection.unwrap(),
                projected,
                "the leave sends and observes no bag"
            );
            f.bridge();
            assert!(!f.lab.peers.contains_key(&f.address));
            assert!(f.registry().projection(f.epoch).is_none());
            assert_eq!(f.phase(), None);
            let counts = f.registry().leave_counts();
            assert_eq!(
                (
                    counts.cutoffs_accepted,
                    counts.durable,
                    counts.detached_settled
                ),
                (1, 1, 1)
            );
            assert_eq!(
                f.registry()
                    .snapshot()
                    .projection(PlayerKey::new(ACCOUNT, 3).unwrap())
                    .unwrap()
                    .checkpoint,
                pinned.checkpoint
            );
            assert_eq!(
                crate::simulation::capture(f.app.world_mut())
                    .unwrap()
                    .player_inventory,
                bags,
                "the projection never edits the pinned bag"
            );
        }
    }
}

#[test]
fn a_bag_change_pending_at_the_leave_cutoff_waits_for_cancellation() {
    use super::bag_projection_tests::{act_at, bag_deltas, bridge as full_bridge, endpoint};
    use crate::native_player_inventory::PlayerInventoryActionV1;
    for (early, cancel) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut f = Fixture::projected(early);
        let connection = f.lab.peers[&f.address].connection_id.unwrap();
        let player = f.lab.peers[&f.address]
            .checkpoint_projection
            .unwrap()
            .player_id;
        let projected = f.lab.session_counts().player_bag_projection.unwrap();
        // A Use commits in the same interval as the leave request: no
        // checkpoint bridge has projected it when the cut-off is taken.
        let source = endpoint(&f.app, player, "bag", 0);
        act_at(
            &mut f.app,
            &f.lab,
            f.address,
            PlayerInventoryActionV1::Use { source },
        );
        let bags = crate::simulation::capture(f.app.world_mut())
            .unwrap()
            .player_inventory;
        let (_directory, mut writer) = f.writer();
        f.send(Request::Normal(Some(Kind::Quit)));
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending), "early {early}");
        let mut after_cutoff = Vec::new();
        // `run` bridges checkpoints after the leave bridge in every interval.
        for _ in 0..3 {
            full_bridge(&mut f.lab, &mut f.app);
            after_cutoff.extend(f.deliver(true));
        }
        assert!(
            bag_deltas(&f.lab, connection, &after_cutoff).is_empty(),
            "the committed Use is not sent after the cut-off (early {early})"
        );
        let bag = f.lab.peers[&f.address].bag_projection.as_ref().unwrap();
        assert!(bag.is_frozen() && !bag.due());
        assert_eq!(
            bag.target_revision(),
            Some(1),
            "the Use is not yet looked up"
        );
        if cancel {
            f.send(Request::Cancel);
            f.bridge();
            full_bridge(&mut f.lab, &mut f.app);
            let received = f.deliver(true);
            assert!(!bag_deltas(&f.lab, connection, &received).is_empty());
            assert_eq!(
                crate::simulation::capture(f.app.world_mut())
                    .unwrap()
                    .player_inventory,
                bags
            );
            assert!(f.registry().is_activated(f.epoch));
            continue;
        }
        let receipt = f.save(&mut writer);
        assert_eq!(
            f.phase(),
            Some(LeavePhase::Durable {
                generation: receipt.generation,
                tick: receipt.tick
            })
        );
        f.bridge();
        full_bridge(&mut f.lab, &mut f.app);
        let completion = f.deliver(false);
        after_cutoff.extend(completion.iter().cloned());
        assert_eq!(f.completions(&completion), vec![Kind::Quit as u32]);
        f.bridge();
        let packet = f
            .lab
            .peers
            .get_mut(&f.address)
            .unwrap()
            .peer
            .ack_packet()
            .unwrap();
        assert!(f.lab.send(&packet, f.address));
        let repair = f.deliver(true);
        assert_eq!(f.completions(&repair), vec![Kind::Quit as u32]);
        after_cutoff.extend(repair);
        assert!(
            bag_deltas(&f.lab, connection, &after_cutoff).is_empty(),
            "no bag bytes after the cut-off (early {early})"
        );
        let counts = f.lab.session_counts().player_bag_projection.unwrap();
        assert_eq!(
            (counts.updates_queued, counts.revisions_observed),
            (projected.updates_queued, projected.revisions_observed)
        );
        assert_eq!(counts.sessions_closed, 0);
        f.bridge();
        assert!(!f.lab.peers.contains_key(&f.address), "the leave completes");
        assert!(f.registry().projection(f.epoch).is_none());
        assert_eq!(f.registry().leave_counts().detached_settled, 1);
        assert_eq!(
            crate::simulation::capture(f.app.world_mut())
                .unwrap()
                .player_inventory,
            bags,
            "the store holds the committed bag, Use included"
        );
    }
}

#[test]
fn detached_controller_close_crossing_deadline_keeps_the_frozen_record_until_saved() {
    check_detached_deadline(DeadlineOrder::CloseDuringReceive);
}

#[test]
fn detached_controller_membership_revocation_before_poll_expiry_keeps_the_cutoff() {
    check_detached_deadline(DeadlineOrder::RevokedBeforePoll);
}

#[test]
fn detached_controller_membership_revocation_before_autosave_expiry_keeps_the_cutoff() {
    check_detached_deadline(DeadlineOrder::RevokedBeforeAutosave);
}

enum DeadlineOrder {
    CloseDuringReceive,
    RevokedBeforePoll,
    RevokedBeforeAutosave,
}

fn revoke_membership(
    lab: &mut PeerLab,
    address: SocketAddrV4,
) -> crate::steam_service::TestBackend {
    let (auth, backend) = AuthClient::test_bridge(8);
    lab.authenticator = Some(auth);
    backend
        .event(crate::steam_auth::AuthEvent {
            request_id: lab.peers[&address].auth_request.unwrap(),
            outcome: AuthOutcome::Revoked,
        })
        .unwrap();
    lab.authenticated_membership().unwrap();
    assert!(!lab.has_peer(address));
    backend
}

fn check_detached_deadline(order: DeadlineOrder) {
    let mut f = Fixture::located();
    let key = PlayerKey::new(ACCOUNT, 3).unwrap();
    let (_directory, mut writer) = f.writer();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let frozen = f.registry().snapshot().projection(key).unwrap();
    assert!(frozen.checkpoint.vitals.food > 0);
    writer.submit(f.app.world_mut()).unwrap();
    let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
    registry
        .consume_activated(ConsumptionRates::new(0, 0, 1).unwrap())
        .unwrap();
    let before = Instant::now();
    let expired = before + Duration::from_secs(60);
    assert_eq!(f.phase(), Some(LeavePhase::Pending));
    let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
    match order {
        DeadlineOrder::CloseDuringReceive => {
            f.lab
                .resolve_failed_controller_leaves(&mut registry, before);
            f.lab.remove_peer(f.address).unwrap();
            f.lab.save_locations(f.app.world_mut(), expired, false);
            f.lab
                .bridge_controller_leaves(&mut f.app.world_mut().resource_mut::<PlayerRegistry>());
        }
        DeadlineOrder::RevokedBeforePoll | DeadlineOrder::RevokedBeforeAutosave => {
            let _backend = revoke_membership(&mut f.lab, f.address);
            if matches!(order, DeadlineOrder::RevokedBeforeAutosave) {
                assert!(!registry.checkpoint_save_needed(expired));
            }
            f.lab
                .resolve_failed_controller_leaves(&mut registry, expired);
            f.bridge();
        }
    }
    assert_eq!(
        f.phase(),
        Some(LeavePhase::Failed(
            crate::native_player_runtime::LeaveFailure::Deadline
        ))
    );
    assert!(f.registry().projection(f.epoch).is_none());
    let late = writer
        .finish_before(f.app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    f.bridge();
    let next = f.epoch + 1;
    let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(
        registry.reserve(key, next, frozen.checkpoint),
        Err(crate::native_players::PlayerError::Conflict)
    );
    assert_eq!(registry.snapshot().projection(key), Some(frozen));
    let fresh = f.save(&mut writer);
    assert!(fresh.generation > late.generation);
    f.bridge();
    let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.leave_counts().detached_settled, 1);
    assert_eq!(
        registry.reserve(key, next, frozen.checkpoint).unwrap(),
        frozen
    );
}

#[test]
fn detached_controller_ack_failure_allows_a_retry_before_the_next_poll() {
    use crate::native_player_runtime::{ConsumptionConfig, install_consumption};
    let mut f = Fixture::located();
    install_consumption(
        &mut f.app,
        ConsumptionConfig {
            oxygen: 0,
            water: 0,
            food: 30,
        },
        30,
    )
    .unwrap();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let entry = f.lab.peers.get_mut(&f.address).unwrap();
    entry.ack_pending = true;
    entry.peer.fail_for_test();
    f.app.insert_resource(f.lab);
    // ACK transmission can remove the peer after the leave bridge. No
    // fixed tick will reconcile attachments before this frame's writer poll.
    poll_peer_lab(f.app.world_mut());
    let lab = f.app.world().resource::<PeerLab>();
    assert_eq!(lab.stats.ack_errors, 1);
    assert!(!lab.has_peer(f.address));
    check_periodic_retry_before_next_poll(&mut f.app, f.epoch);
}

#[test]
fn detached_controller_revocation_allows_a_retry_before_the_next_poll() {
    let mut f = Fixture::located();
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let _backend = revoke_membership(&mut f.lab, f.address);
    f.app.insert_resource(f.lab);
    check_periodic_retry_before_next_poll(&mut f.app, f.epoch);
}

fn check_periodic_retry_before_next_poll(app: &mut App, epoch: u64) {
    let directory = tempfile::tempdir().unwrap();
    let mut writer =
        CheckpointWriter::spawn(SnapshotStore::open(directory.path()).unwrap()).unwrap();
    let registry = app.world().resource::<PlayerRegistry>();
    assert_eq!(registry.leave_counts().pending, 1);
    assert!(!crate::network::checkpoint_save_needed(
        app.world_mut(),
        Instant::now() + Duration::from_secs(60)
    ));
    // A periodic write can fall due before the next peer poll.
    writer.submit_autosave(app.world_mut()).unwrap();
    writer
        .finish_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    poll_peer_lab(app.world_mut());
    let registry = app.world().resource::<PlayerRegistry>();
    assert!(registry.projection(epoch).is_none());
    assert_eq!(registry.leave_counts().retries_accepted, 1);
    assert_eq!(registry.leave_counts().detached_settled, 1);
}

#[test]
fn failed_leave_close_in_next_poll_preserves_survival_and_location() {
    let mut f = Fixture::located();
    let (auth, _backend) = AuthClient::test_bridge(8);
    f.lab.authenticator = Some(auth);
    f.lab
        .peers
        .get_mut(&f.address)
        .unwrap()
        .auth_ticket_expires_at = Some(u64::MAX);
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let mut before = stored_checkpoint(f.app.world());
    super::move_now(
        &mut f.lab,
        &f.socket,
        &mut f.client,
        Some(super::super::move_acks::authored_move(
            4.0,
            [110.0, 200.0, 300.0],
            Some(1),
        )),
        Instant::now(),
    );
    let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
    registry
        .consume_activated(ConsumptionRates::new(0, 0, 1).unwrap())
        .unwrap();
    registry.expire_leaves(Instant::now() + Duration::from_secs(60));
    assert!(matches!(f.phase(), Some(LeavePhase::Failed(_))));
    before.revision += 1;
    before.checkpoint.vitals.food -= 1;
    let close = client_close_bunch(&f.lab.peers[&f.address].peer, CLOSE_REASON_DESTROYED);
    let bytes = super::super::move_acks::client_packet(&f.lab, &mut f.client, vec![close]);
    f.socket.send(&bytes).unwrap();
    f.app.insert_resource(f.lab);
    poll_peer_lab(f.app.world_mut());
    let lab = f.app.world().resource::<PeerLab>();
    assert!(!lab.has_peer(f.address));
    assert_close_location(lab, f.app.world(), before, true);
    let mut registry = f.app.world_mut().resource_mut::<PlayerRegistry>();
    assert!(registry.projection(f.epoch).is_none());
    assert!(registry.checkpoint_save_needed(Instant::now()));
}

/// A close cannot reopen the location cut-off or rescue a transport the server ended.
#[test]
fn client_close_only_offers_location_for_an_open_session_before_its_cutoff() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum State {
        Open,
        LocationAlreadyInMemory,
        LeaveCutoff,
        CancelAndClose,
        ServerClosing,
        TransportFailed,
    }

    for state in [
        State::Open,
        State::LocationAlreadyInMemory,
        State::LeaveCutoff,
        State::CancelAndClose,
        State::ServerClosing,
        State::TransportFailed,
    ] {
        let mut f = Fixture::located();
        let (auth, _backend) = AuthClient::test_bridge(8);
        f.lab.authenticator = Some(auth);
        f.lab
            .peers
            .get_mut(&f.address)
            .unwrap()
            .auth_ticket_expires_at = Some(u64::MAX);
        let start = Instant::now();
        f.lab.save_locations(f.app.world_mut(), start, false);
        if matches!(state, State::LeaveCutoff | State::CancelAndClose) {
            f.send(Request::Normal(Some(Kind::Quit)));
            f.bridge();
            assert_eq!(f.phase(), Some(LeavePhase::Pending));
        }
        let before = stored_checkpoint(f.app.world());
        super::move_now(
            &mut f.lab,
            &f.socket,
            &mut f.client,
            Some(super::super::move_acks::authored_move(
                4.0,
                [110.0, 200.0, 300.0],
                Some(1),
            )),
            start,
        );
        assert_eq!(
            f.lab.peers[&f.address].pawn_moves.location.unwrap().0,
            [110.0, 200.0, 300.0]
        );
        match state {
            State::LocationAlreadyInMemory => {
                f.lab.save_locations(f.app.world_mut(), start, true);
                assert_close_location(&f.lab, f.app.world(), before, true);
                assert!(
                    !f.app
                        .world_mut()
                        .resource_mut::<PlayerRegistry>()
                        .checkpoint_save_needed(start)
                );
            }
            State::ServerClosing => {
                // This fixture starts after login. Put a real outgoing
                // control close on its established transport.
                let datagram = f
                    .lab
                    .peers
                    .get_mut(&f.address)
                    .unwrap()
                    .peer
                    .reliable_control_close(CLOSE_REASON_DESTROYED)
                    .unwrap();
                assert!(f.lab.send(&datagram, f.address));
                assert!(f.lab.peers[&f.address].peer.control_closing());
            }
            State::TransportFailed => f
                .lab
                .peers
                .get_mut(&f.address)
                .unwrap()
                .peer
                .fail_for_test(),
            State::Open | State::LeaveCutoff | State::CancelAndClose => {}
        }
        let close = client_close_bunch(&f.lab.peers[&f.address].peer, CLOSE_REASON_DESTROYED);
        let mut reply = Vec::new();
        if state == State::CancelAndClose {
            reply.push(f.leave_bunch(Request::Cancel, false));
        }
        reply.push(close);
        deliver_bunches_and_reply(&mut f.lab, &f.socket, &mut f.client, |_| true, reply);
        let eligible = matches!(
            state,
            State::Open | State::LocationAlreadyInMemory | State::CancelAndClose
        );
        assert!(!f.lab.has_peer(f.address), "{state:?}");
        assert_eq!(
            f.lab.closed_locations.len(),
            usize::from(eligible),
            "{state:?}"
        );
        f.lab
            .save_locations(f.app.world_mut(), start + Duration::from_secs(1), false);
        assert_close_location(&f.lab, f.app.world(), before, eligible);
        if eligible {
            assert!(
                f.app
                    .world_mut()
                    .resource_mut::<PlayerRegistry>()
                    .checkpoint_save_needed(start)
            );
        }
    }
}

/// Both location options on (with the early pawn and move reading): a normal
/// leave saves the player's last accepted move location in the same pass,
/// just before the cut-off, so the pinned and durable record carries it;
/// refused and based moves never reach it; nothing after the cut-off does;
/// leave types, completion, ACK, detach and Cancel suppression are unchanged.
#[test]
fn located_leave_saves_the_last_accepted_location_before_its_cutoff() {
    let key = PlayerKey::new(ACCOUNT, 3).unwrap();
    for kind in [
        Kind::Quit,
        Kind::ReturnToCharacterSelect,
        Kind::ReturnToTitlescreen,
    ] {
        let mut f = Fixture::located();
        assert!(
            f.lab.has_checkpoint_saved_locations() && f.lab.has_checkpoint_location_correction()
        );
        let (directory, mut writer) = f.writer();
        let before = f.registry().projection(f.epoch).unwrap();
        assert_eq!(before.checkpoint.location_cm, [100.0, 200.0, 300.0]);
        super::located_moves(
            &mut f.lab,
            &f.socket,
            &mut f.client,
            Instant::now(),
            [100.0, 200.0, 300.0],
            4.0,
        );
        assert_eq!(f.lab.stats.pawn_move_positions_rejected, 1);
        assert_eq!(f.lab.stats.pawn_move_positions_skipped, 1);
        f.send(Request::Normal(Some(kind)));
        assert!(
            f.lab
                .occupied_spans()
                .eq([VerticalSpan::point([130.0, 200.0, 300.0])])
        );
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        let status = f.registry().leave_status(key, f.epoch).unwrap();
        // One revision for the location, then the cut-off pins it.
        assert_eq!(status.revision, before.revision + 1);
        let pinned = f.registry().snapshot().projection(key).unwrap();
        assert_eq!(pinned.revision, status.revision);
        assert_eq!(pinned.checkpoint.location_cm, [130.0, 200.0, 300.0]);
        assert!(
            f.lab
                .occupied_spans()
                .eq([VerticalSpan::point(pinned.checkpoint.location_cm)])
        );
        assert_eq!(pinned.checkpoint.vitals, before.checkpoint.vitals);
        assert_eq!(
            f.lab.session_counts().checkpoint_saved_locations,
            Some(SavedLocationCounts {
                saved: 1,
                saved_at_leave: 1,
                refused: 0,
                withheld: 0
            })
        );
        // An accepted move after the cut-off is refused at every pass.
        super::move_now(
            &mut f.lab,
            &f.socket,
            &mut f.client,
            Some(super::super::move_acks::authored_move(
                9.0,
                [140.0, 200.0, 300.0],
                Some(1),
            )),
            Instant::now(),
        );
        f.lab.flush_saved_locations(f.app.world_mut());
        f.bridge();
        assert_eq!(f.registry().snapshot().projection(key).unwrap(), pinned);
        assert_eq!(f.registry().leave_counts().cutoffs_accepted, 1);
        let refused = f.lab.session_counts().checkpoint_saved_locations.unwrap();
        assert_eq!((refused.saved, refused.refused), (1, 1));
        let receipt = f.save(&mut writer);
        assert_eq!(
            f.phase(),
            Some(LeavePhase::Durable {
                generation: receipt.generation,
                tick: receipt.tick
            })
        );
        f.bridge();
        let completion = f.deliver(false);
        assert_eq!(f.completions(&completion), vec![kind as u32]);
        f.bridge();
        assert!(f.lab.peers.contains_key(&f.address), "NAK is no settlement");
        let packet = f
            .lab
            .peers
            .get_mut(&f.address)
            .unwrap()
            .peer
            .ack_packet()
            .unwrap();
        assert!(f.lab.send(&packet, f.address));
        let repair = f.deliver(true);
        assert_eq!(f.completions(&repair), vec![kind as u32]);
        f.bridge();
        assert!(!f.lab.peers.contains_key(&f.address));
        assert!(f.lab.occupied_spans().next().is_none());
        assert_eq!(f.phase(), None);
        let counts = f.registry().leave_counts();
        assert_eq!(
            (
                counts.cutoffs_accepted,
                counts.durable,
                counts.detached_settled
            ),
            (1, 1, 1)
        );
        let transport = f.lab.session_counts().controller_leave.unwrap();
        assert_eq!(
            (
                transport.intents_accepted,
                transport.completions_admitted,
                transport.completion_prefix_acked
            ),
            (1, 1, 1)
        );
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(5);
        let store = loop {
            match SnapshotStore::open_existing(directory.path()) {
                Ok(store) => break store,
                Err(_) if Instant::now() < deadline => std::thread::yield_now(),
                Err(error) => panic!("checkpoint writer did not release store: {error:#}"),
            }
        };
        let restored = store
            .load()
            .unwrap()
            .unwrap()
            .snapshot
            .native_players
            .unwrap();
        assert_eq!(
            restored.projection(key).unwrap().checkpoint,
            pinned.checkpoint
        );
    }
    // Cancel before admission suppresses the completion; the pinned
    // location stands.
    let mut f = Fixture::located();
    let (_directory, mut writer) = f.writer();
    super::move_now(
        &mut f.lab,
        &f.socket,
        &mut f.client,
        Some(super::super::move_acks::authored_move(
            4.0,
            [150.0, 200.0, 300.0],
            Some(1),
        )),
        Instant::now(),
    );
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    let before = f.registry().snapshot();
    assert_eq!(
        before.projection(key).unwrap().checkpoint.location_cm,
        [150.0, 200.0, 300.0]
    );
    f.send(Request::Cancel);
    f.bridge();
    f.save(&mut writer);
    for _ in 0..3 {
        let received = f.deliver(true);
        assert!(f.completions(&received).is_empty());
        f.bridge();
        assert_eq!(f.phase(), None);
        assert!(f.registry().is_activated(f.epoch));
        assert_eq!(f.registry().snapshot(), before);
    }
    f.lab.remove_peer(f.address);
    f.bridge();
    assert_eq!(f.phase(), None);
    let transport = f.lab.session_counts().controller_leave.unwrap();
    assert_eq!(
        (
            transport.intents_accepted,
            transport.cancel_suppressions,
            transport.completions_admitted
        ),
        (1, 1, 0)
    );
}

/// The completion-gap check with both location options on: the location
/// saved before the cut-off adds no reliable traffic of its own, so the
/// completion's receipt and its ACK prefix are unchanged.
#[test]
fn located_completion_ack_waits_for_earlier_reliable_bunch_but_not_later_traffic() {
    let mut f = Fixture::located();
    assert!(f.lab.has_checkpoint_saved_locations() && f.lab.has_checkpoint_location_correction());
    let moved = super::move_now(
        &mut f.lab,
        &f.socket,
        &mut f.client,
        Some(super::super::move_acks::authored_move(
            4.0,
            [150.0, 200.0, 300.0],
            Some(1),
        )),
        Instant::now(),
    );
    assert!(moved.iter().all(|bunch| !bunch.header.reliable));
    let f = check_completion_gap(f);
    let key = PlayerKey::new(ACCOUNT, 3).unwrap();
    assert_eq!(
        f.registry()
            .snapshot()
            .projection(key)
            .unwrap()
            .checkpoint
            .location_cm,
        [150.0, 200.0, 300.0]
    );
    let saved = f.lab.session_counts().checkpoint_saved_locations.unwrap();
    assert_eq!((saved.saved, saved.saved_at_leave), (1, 1));
}

/// A returning player whose stored location the live pawn does not stand on
/// (correction off: left unapplied; on: the relocation still pending) never
/// saves at the leave cut-off: the pinned and durable record keep the stored
/// location, and the save is counted `withheld`.
#[test]
fn a_leave_never_saves_over_an_unapplied_stored_location() {
    let key = PlayerKey::new(ACCOUNT, 3).unwrap();
    let stored = [5000.0, 5000.0, 600.0];
    for correct in [false, true] {
        let mut f = Fixture::build(
            true,
            None,
            true,
            Some(Located {
                correct,
                returning: Some(stored),
                other_leaves: 0,
            }),
        );
        let (directory, mut writer) = f.writer();
        let entry = &f.lab.peers[&f.address];
        assert_eq!(entry.pawn_moves.relocation.is_some(), correct);
        assert!(!entry.pawn_moves.saves_location);
        if correct {
            assert!(f.lab.occupied_spans().eq([
                VerticalSpan::point([100.0, 200.0, 300.0]),
                VerticalSpan::correction(stored.map(|v| v as f32), 650.0)
            ]));
        }
        let before = f.registry().snapshot();
        assert_eq!(
            before.projection(key).unwrap().checkpoint.location_cm,
            stored
        );
        super::move_now(
            &mut f.lab,
            &f.socket,
            &mut f.client,
            Some(super::super::move_acks::authored_move(
                4.0,
                [110.0, 200.0, 300.0],
                Some(1),
            )),
            Instant::now(),
        );
        if !correct {
            assert_eq!(
                f.lab.peers[&f.address]
                    .pawn_moves
                    .location
                    .map(|(at, _)| at),
                Some([110.0, 200.0, 300.0])
            );
        }
        f.send(Request::Normal(Some(Kind::Quit)));
        f.bridge();
        assert_eq!(f.phase(), Some(LeavePhase::Pending));
        assert_eq!(f.registry().snapshot(), before, "correct {correct}");
        let saved = f.lab.session_counts().checkpoint_saved_locations.unwrap();
        assert_eq!((saved.saved, saved.saved_at_leave), (0, 0));
        // Off: the accepted move is withheld. On: the held move was never
        // stored, so nothing is offered at all.
        assert_eq!(saved.withheld, u64::from(!correct), "correct {correct}");
        f.save(&mut writer);
        assert!(matches!(f.phase(), Some(LeavePhase::Durable { .. })));
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(5);
        let store = loop {
            match SnapshotStore::open_existing(directory.path()) {
                Ok(store) => break store,
                Err(_) if Instant::now() < deadline => std::thread::yield_now(),
                Err(error) => panic!("checkpoint writer did not release store: {error:#}"),
            }
        };
        let restored = store
            .load()
            .unwrap()
            .unwrap()
            .snapshot
            .native_players
            .unwrap();
        assert_eq!(
            restored.projection(key).unwrap().checkpoint.location_cm,
            stored
        );
    }
}

/// A staged leave whose cut-off the registry refuses (here: the bound on
/// unresolved leave obligations is full) gets one leave save, not one per
/// poll: the refused cut-off drops the staged leave, so later polls do no
/// leave save; a new intent restages it for exactly one more; only the
/// periodic pass repeats.
#[test]
fn a_leave_that_cannot_be_cut_off_saves_once_not_every_poll() {
    let key = PlayerKey::new(ACCOUNT, 3).unwrap();
    let mut f = Fixture::build(
        true,
        None,
        true,
        Some(Located {
            other_leaves: 64,
            ..Located::default()
        }),
    );
    assert_eq!(f.registry().leave_counts().cutoffs_accepted, 64);
    let start = Instant::now();
    let mut step = 0_u16;
    let mut move_and_bridge = |f: &mut Fixture| {
        step += 1;
        super::move_now(
            &mut f.lab,
            &f.socket,
            &mut f.client,
            Some(super::super::move_acks::authored_move(
                4.0 + f32::from(step) * 0.15,
                [100.0 + f32::from(step) * 10.0, 200.0, 300.0],
                Some(1),
            )),
            start + Duration::from_millis(u64::from(step) * 150),
        );
        f.bridge();
    };
    let location = |f: &Fixture| {
        f.registry()
            .snapshot()
            .projection(key)
            .unwrap()
            .checkpoint
            .location_cm
    };
    let counts = |f: &Fixture| {
        let saved = f.lab.session_counts().checkpoint_saved_locations.unwrap();
        (saved.saved, saved.saved_at_leave)
    };
    f.send(Request::Normal(Some(Kind::Quit)));
    move_and_bridge(&mut f);
    assert_eq!(location(&f), [110.0, 200.0, 300.0]);
    assert_eq!(counts(&f), (1, 1));
    // The cut-off was refused and the staged leave dropped.
    assert_eq!(f.registry().leave_status(key, f.epoch), None);
    assert!(f.lab.peers[&f.address].controller_leave.is_none());
    for _ in 0..5 {
        move_and_bridge(&mut f);
    }
    assert_eq!(f.registry().leave_counts().cutoffs_accepted, 64);
    assert_eq!(location(&f), [110.0, 200.0, 300.0]);
    assert_eq!(counts(&f), (1, 1));
    // Refused attempts are limited too, since they still ran preflight.
    f.send(Request::Normal(Some(Kind::Quit)));
    move_and_bridge(&mut f);
    assert_eq!(counts(&f), (1, 1));
    f.elapse_cutoff_interval();
    f.bridge();
    assert_eq!(location(&f), [170.0, 200.0, 300.0]);
    assert_eq!(counts(&f), (2, 2));
    assert!(f.lab.peers[&f.address].controller_leave.is_none());
    move_and_bridge(&mut f);
    assert_eq!(counts(&f), (2, 2));
    // The periodic pass still saves the latest accepted move.
    f.lab.save_locations(
        f.app.world_mut(),
        Instant::now() + LOCATION_SAVE_INTERVAL,
        false,
    );
    assert_eq!(location(&f), [180.0, 200.0, 300.0]);
    assert_eq!(counts(&f), (3, 2));
}

/// The gated pawn order (no early pawn): a fresh player moves and leaves;
/// the leave saves the last accepted move before the cut-off, and the
/// durable record carries it.
#[test]
fn a_gated_pawns_leave_saves_its_last_accepted_location() {
    let key = PlayerKey::new(ACCOUNT, 3).unwrap();
    let mut f = Fixture::located_gated();
    assert!(!f.lab.has_checkpoint_early_pawn());
    assert!(f.lab.has_checkpoint_saved_locations() && !f.lab.has_checkpoint_location_correction());
    assert!(f.lab.peers[&f.address].pawn_moves.saves_location);
    let (directory, mut writer) = f.writer();
    let before = f.registry().projection(f.epoch).unwrap();
    super::move_now(
        &mut f.lab,
        &f.socket,
        &mut f.client,
        Some(super::super::move_acks::authored_move(
            4.0,
            [150.0, 200.0, 300.0],
            Some(1),
        )),
        Instant::now(),
    );
    f.send(Request::Normal(Some(Kind::Quit)));
    f.bridge();
    assert_eq!(f.phase(), Some(LeavePhase::Pending));
    let pinned = f.registry().snapshot().projection(key).unwrap();
    assert_eq!(pinned.revision, before.revision + 1);
    assert_eq!(pinned.checkpoint.location_cm, [150.0, 200.0, 300.0]);
    let saved = f.lab.session_counts().checkpoint_saved_locations.unwrap();
    assert_eq!(
        (saved.saved, saved.saved_at_leave, saved.withheld),
        (1, 1, 0)
    );
    f.save(&mut writer);
    drop(writer);
    let deadline = Instant::now() + Duration::from_secs(5);
    let store = loop {
        match SnapshotStore::open_existing(directory.path()) {
            Ok(store) => break store,
            Err(_) if Instant::now() < deadline => std::thread::yield_now(),
            Err(error) => panic!("checkpoint writer did not release store: {error:#}"),
        }
    };
    let restored = store
        .load()
        .unwrap()
        .unwrap()
        .snapshot
        .native_players
        .unwrap();
    assert_eq!(
        restored.projection(key).unwrap().checkpoint,
        pinned.checkpoint
    );
}
