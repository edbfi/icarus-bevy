//! Reliable press requests from two authored loopback clients.
use super::*;
use crate::{
    config::{PlayerBody, SharedObjectBounds},
    simulation::DomainId,
};

fn usable() -> (Inputs, ServerConfig, ReleaseProfile) {
    let (inputs, mut config, profile) = door_inputs();
    config.network.authoritative_movement = true;
    config.network.refused_walk_correction = true;
    config.autosave_seconds = 600;
    config.network.player_body = Some(PlayerBody {
        half_width_cm: 15,
        below_actor_cm: 60,
        above_actor_cm: 60,
        step_height_cm: None,
    });
    config.network.shared_object_bounds = vec![SharedObjectBounds {
        id: 42,
        half_extents_cm: [4, 70, 90],
    }];
    config.validate().unwrap();
    (inputs, config, profile)
}

#[test]
fn door_requires_correction_for_early_pawns_even_without_location_saves() {
    let (_inputs, mut config, _) = usable();
    config.network.checkpoint_location_correction = false;
    for saved in [true, false] {
        config.network.checkpoint_saved_locations = saved;
        assert!(config.validate().is_err(), "saved locations = {saved}");
    }
    config.network.checkpoint_pawn_before_identity = false;
    config.validate().unwrap();
}

#[test]
fn door_requires_refused_walk_correction() {
    let (_inputs, mut config, _) = usable();
    config.network.refused_walk_correction = false;
    assert!(config.validate().is_err());
}

#[test]
fn door_rejects_a_session_that_lost_movement_authority() {
    let (_inputs, config, _) = usable();
    let (mut session, _app) = prepare_object_host(&config);
    session.session_mut().lab.authoritative_movement = false;
    let error = session
        .bind_hosted::<()>(|| anyhow::bail!("unexpected hosting callback"))
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("authoritative_movement"),
        "{error:#}"
    );
}

#[test]
fn door_requires_clear_correction_drops_for_every_early_spawn() {
    let (_inputs, mut config, _) = usable();
    let mut second = config.network.spawn.points[0];
    second.x = 1060.;
    // The lower face, expanded for the player, is at 150. A drop
    // starting exactly there touches it even though the spawn clears.
    second.z = 100.;
    config.network.spawn.points.push(second);
    for step in [None, Some(25)] {
        config.network.player_body.as_mut().unwrap().step_height_cm = step;
        for z in [99., crate::spawn_placement::SPAWN_COMPONENT_LIMIT_CM] {
            config.network.spawn.points[1].z = z;
            config.validate().unwrap();
        }
        // Exact tangency is clear for a capsule. A box needs a gap.
        config.network.spawn.points[1].z = 100.;
        assert_eq!(config.validate().is_ok(), step.is_some());
        for z in [101., 130.] {
            config.network.spawn.points[1].z = z;
            let error = config.validate().unwrap_err().to_string();
            assert!(
                error.contains("network.spawn.points[1]")
                    && error.contains("network.shared_object_bounds[0]"),
                "{error}"
            );
        }
    }
    config.network.checkpoint_pawn_before_identity = false;
    config.network.checkpoint_location_correction = false;
    config.validate().unwrap();
}

#[test]
fn door_requires_the_session_to_release_movement() {
    let (_inputs, config, _) = usable();
    let accepted = [true, false].map(|records| {
        let mut network = config.network.clone();
        network.server_frozen_movement_release = !records;
        network.connected_player_records = records;
        network::prepare_run_in_data_dir(
            &network,
            network::peer_lab_config(&network),
            config.tick_hz,
            &config.data_dir,
        )
        .is_ok()
    });
    assert_eq!(accepted, [false; 2]);
}

fn start(config: ServerConfig, mode: SnapshotMode) -> Server {
    let mut server = Server::start_config(config, None, mode);
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
    server
}

fn state(server: &Server) -> DoorState {
    server
        .app
        .world()
        .iter_entities()
        .find_map(|e| e.get::<DoorState>().copied())
        .unwrap()
}

fn press(peer: &mut StockClient) {
    let mut writer = BitWriter::new();
    writer.write_bits(3, 4);
    queue_fields(peer, [(73, writer)]);
}

fn walk(peer: &mut StockClient, server: &mut Server, time: f32, x: f32) {
    peer.exchange(
        server,
        &[authored_move(
            time,
            [x, SPAWN[1], SPAWN[2]],
            Some(MOVEMENT_MODE_WALKING),
        )],
    );
}

// Each exchange advances exactly one fixed tick. Advance at least
// 450 ms so the press on the first tick has left the 350 ms cooldown.
fn pump(server: &mut Server, peers: &mut [StockClient]) {
    let ticks = (server.config.tick_hz * 450).div_ceil(1000);
    for _ in 0..ticks.div_ceil(peers.len() as u32) {
        for peer in &mut *peers {
            peer.exchange(server, &[]);
        }
    }
}

fn flush_locations(server: &mut Server) {
    server
        .app
        .world_mut()
        .resource_scope(|world, mut lab: bevy::prelude::Mut<PeerLab>| {
            lab.flush_saved_locations(world)
        });
}

fn updates(peer: &StockClient, channel: u32, profile: &ReleaseProfile) -> Vec<u8> {
    let layout = crate::experimental::rep_layout::bp_door_rep_layout(profile.tags.tag_encoding());
    peer.seen
        .others
        .iter()
        .filter(|b| b.channel_index == channel && !b.open && !b.close)
        .map(|b| {
            assert!(b.reliable);
            let body =
                read_actor_bunch_body(&mut b.payload.reader(), false, &peer.codec.actor).unwrap();
            let [block] = body.blocks.as_slice() else {
                panic!()
            };
            assert!(block.has_rep_layout && matches!(block.target, BlockTarget::Actor));
            let props = parse_rep_properties(&block.payload, &layout, &peer.codec).unwrap();
            assert_eq!(props.entries.len(), 1);
            assert_eq!(props.entries[0].handle, 51);
            let RepValue::Byte(value) = props.entries[0].value else {
                panic!()
            };
            value
        })
        .collect()
}

#[test]
fn door_press_uses_live_position_reuses_target_and_survives_loss_and_restart() {
    let (inputs, config, profile) = usable();
    let mut server = start(config.clone(), SnapshotMode::Durable);
    let mut peers = join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], [0, 1]);
    let actor = check_open(&peers[0], &profile, 0);
    let channels = peers
        .each_ref()
        .map(|p| server.lab().peers[&p.address].opened_actors[&42]);
    // A hit before the first accepted move cannot grant reach by itself.
    queue_hit_and_press(&mut peers[0], actor);
    peers[0].exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    walk(&mut peers[0], &mut server, 1., 1005.);
    walk(&mut peers[1], &mut server, 1., 1008.);
    walk(&mut peers[1], &mut server, 2., 1100.);
    assert_eq!(
        server.lab().peers[&peers[1].address]
            .pawn_moves
            .location
            .unwrap()
            .0[0],
        1008.
    );
    pump(&mut server, &mut peers);
    walk(&mut peers[0], &mut server, 2., 800.);
    assert_eq!(
        server.lab().peers[&peers[0].address]
            .pawn_moves
            .location
            .unwrap()
            .0[0],
        800.
    );
    press(&mut peers[0]);
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::Closed, "out of reach");
    walk(&mut peers[0], &mut server, 3., 1005.);
    let committed = server.commits;
    press(&mut peers[0]);
    // Lose the first update to the second peer. A later packet reports the gap.
    let mut lost = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !lost {
        assert!(Instant::now() < deadline, "no door change after pressing");
        peers[0].exchange(&mut server, &[]);
        for bytes in drain(&peers[1].socket) {
            let packet = read_packet(&bytes, &peers[1].read).unwrap();
            if !lost
                && packet.bunches.iter().any(|b| {
                    b.header.channel_index == channels[1] && b.header.reliable && !b.header.open
                })
            {
                lost = true;
            } else {
                peers[1].receive(Some(server.lab()), &bytes);
            }
        }
    }
    assert_eq!(state(&server), DoorState::OpenA);
    press(&mut peers[0]);
    peers[0].exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA, "cooldown");
    pump(&mut server, &mut peers);
    peers[0].until(
        &mut server,
        Duration::from_secs(3),
        "prompt door checkpoint",
        |_, s| s.commits > committed,
    );
    for i in 0..2 {
        assert_eq!(updates(&peers[i], channels[i], &profile), [1]);
    }
    walk(&mut peers[1], &mut server, 3., 1060.);
    assert_eq!(
        server.lab().peers[&peers[1].address]
            .pawn_moves
            .location
            .unwrap()
            .0[0],
        1060.
    );
    press(&mut peers[0]);
    peers[0].exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA, "occupied opening");
    pump(&mut server, &mut peers);
    flush_locations(&mut server);
    walk(&mut peers[1], &mut server, 4., 1100.);
    assert_eq!(
        server.lab().peers[&peers[1].address]
            .pawn_moves
            .location
            .unwrap()
            .0[0],
        1100.
    );
    press(&mut peers[0]);
    peers[0].exchange(&mut server, &[]);
    assert_eq!(
        state(&server),
        DoorState::Closed,
        "a save must skip the opening"
    );
    let counts = server
        .lab()
        .pawn_field_diagnostics(peers[0].address)
        .unwrap();
    assert_eq!(counts.door_used, 2);
    assert_eq!(server.lab().pawn_receive_diagnostics().fields.door_used, 2);
    assert_eq!(
        (
            counts.door_too_far,
            counts.door_occupied,
            counts.door_blocks_return
        ),
        (1, 1, 0)
    );
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::Closed);
    queue_hit_and_press(&mut peers[1], actor);
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::OpenB);
    for i in 0..2 {
        assert_eq!(updates(&peers[i], channels[i], &profile), [1, 0, 2]);
    }
    assert_eq!(server.shutdown().save_failures, 0);
    let mut server = start(config, SnapshotMode::Durable);
    // Answer the return corrections for both players before pressing
    // again. The saved position must become a usable interaction point.
    let mut returning = [ACCOUNT + 1, ACCOUNT].map(|account| {
        let mut peer = StockClient::connect(&mut server, &inputs, account, true);
        let limit = Duration::from_secs(5);
        peer.until(&mut server, limit, "return record", |seen, _| {
            seen.own_record_packet.is_some()
        });
        walk(&mut peer, &mut server, 50., SPAWN[0]);
        peer.until(&mut server, limit, "correction", |seen, _| {
            !seen.responses.is_empty()
        });
        let [MoveResponse::Correction(correction)] = peer.seen.responses.as_slice() else {
            panic!("expected a saved position correction");
        };
        let target = correction.location;
        assert_eq!(
            target,
            [
                if account == ACCOUNT { 1005. } else { 1100. },
                SPAWN[1],
                SPAWN[2] + CLEARANCE_CM
            ]
        );
        peer.exchange(
            &mut server,
            &[authored_move(50.2, target, Some(MOVEMENT_MODE_FALLING))],
        );
        peer.until(&mut server, limit, "release after correction", |seen, _| {
            seen.released
        });
        peer
    });
    pump(&mut server, &mut returning);
    let [_, actor] = returning
        .each_ref()
        .map(|peer| check_open(peer, &profile, 2));
    queue_hit_and_press(&mut returning[1], actor);
    pump(&mut server, &mut returning);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(server.shutdown().save_failures, 0);
}

#[test]
fn door_yaw_and_checkpoint_failure_leave_the_latest_change_due() {
    let (inputs, mut config, profile) = usable();
    config.network.shared_objects[0]
        .door
        .as_mut()
        .unwrap()
        .yaw_degrees = 180;
    let mut server = start(config.clone(), SnapshotMode::Durable);
    let mut peer = join_first(&mut server, &inputs);
    let actor = check_open(&peer, &profile, 0);
    let spawn = peer
        .seen
        .others
        .iter()
        .filter(|b| b.open)
        .map(|b| read_spawn(&mut b.payload.reader(), &peer.codec.actor).unwrap())
        .find(|spawn| spawn.actor.guid == actor)
        .unwrap();
    assert_eq!(
        spawn.dynamic.unwrap().rotation.unwrap().degrees(),
        [0., 180., 0.]
    );
    let writer = server.writer.as_mut().unwrap();
    writer.submit(server.app.world_mut()).unwrap();
    let receipt = writer
        .settle_before(
            server.app.world_mut(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap()
        .unwrap()
        .unwrap();
    let blocked = config
        .data_dir
        .join(format!("snapshot-{}.json", receipt.generation + 1));
    std::fs::create_dir(&blocked).unwrap();
    queue_hit_and_press(&mut peer, actor);
    pump(&mut server, std::slice::from_mut(&mut peer));
    assert_eq!(state(&server), DoorState::OpenB);
    peer.until(
        &mut server,
        Duration::from_secs(3),
        "failed door checkpoint",
        |_, s| s.save_failures == 1,
    );
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peer.address)
            .unwrap()
            .door_storage,
        1
    );
    assert_eq!(
        state(&server),
        DoorState::OpenB,
        "writer failure blocks new toggles"
    );
    std::fs::remove_dir(&blocked).unwrap();
    let world = server.app.world_mut();
    let retry = Instant::now() + Duration::from_secs(10);
    assert!(
        world
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(retry)
    );
    let writer = server.writer.as_mut().unwrap();
    writer.submit(world).unwrap();
    let saved = writer
        .settle_before(world, retry)
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(saved.generation > receipt.generation);
    assert!(
        !world
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(retry)
    );
    // Inspect the retry's own generation before the shutdown write.
    let bytes = std::fs::read(
        config
            .data_dir
            .join(format!("snapshot-{}.json", saved.generation)),
    )
    .unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(stored["entities"][0]["door"], "open_b");
    assert_eq!(server.shutdown().save_failures, 1);
}

#[test]
fn door_changes_share_one_fixed_step_but_use_sequential_sight_lines() {
    let (inputs, mut config, _) = usable();
    let mut second = config.network.shared_objects[0].clone();
    second.id = 43;
    second.position_cm[0] = 1120;
    config.network.shared_objects.push(second);
    config
        .network
        .shared_object_bounds
        .push(SharedObjectBounds {
            id: 43,
            half_extents_cm: [4, 70, 90],
        });
    let mut server = start(config, SnapshotMode::Durable);
    let mut peers = join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], [1, 0]);
    for peer in &mut peers {
        walk(peer, &mut server, 1., 1005.);
    }
    let states = |server: &mut Server| {
        let world = server.app.world_mut();
        network::shared_objects::resolve(world, &server.config.network)
            .unwrap()
            .into_iter()
            .map(|(entity, _)| *world.get::<DoorState>(entity).unwrap())
            .collect::<Vec<_>>()
    };
    // Initially the first door hides the second. The lower player key
    // opens it first, even though the other input arrives first.
    for (peer, key) in peers.iter_mut().zip([42, 43]).rev() {
        let actor = server.lab().peers[&peer.address].door_mappings[&key].actor;
        queue_hit_and_press(peer, actor);
        peer.send(&[]);
    }
    server.step();
    assert_eq!(states(&mut server), [DoorState::OpenA; 2]);
    assert_eq!(server.save_submissions, 1);
    pump(&mut server, &mut peers);
    peers[0].until(
        &mut server,
        Duration::from_secs(3),
        "shared door checkpoint",
        |_, s| s.commits == 1,
    );
    // Closing the first blocks the other's line of sight again.
    for peer in &mut peers {
        press(peer);
        peer.send(&[]);
    }
    server.step();
    assert_eq!(states(&mut server), [DoorState::Closed, DoorState::OpenA]);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peers[1].address)
            .unwrap()
            .door_obstructed,
        1
    );
    assert_eq!(server.shutdown().save_failures, 0);
}

#[test]
fn door_orders_opposite_presses_and_coalesces_until_the_viewer_acks() {
    let (inputs, config, profile) = usable();
    let mut server = start(config, SnapshotMode::Durable);
    let mut peers = join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], [1, 0]);
    let actor = check_open(&peers[0], &profile, 0);
    let address = peers[1].address;
    let channel = server.lab().peers[&address].opened_actors[&42];
    walk(&mut peers[0], &mut server, 1., 1005.);
    walk(&mut peers[1], &mut server, 1., 1008.);
    queue_hit_and_press(&mut peers[0], actor);
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::OpenA);
    walk(&mut peers[1], &mut server, 2., 1100.);
    queue_hit_and_press(&mut peers[1], actor);
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(updates(&peers[1], channel, &profile), [1, 0]);
    // Send the higher key first. The same fixed step processes both.
    for peer in peers.iter_mut().rev() {
        press(peer);
        peer.send(&[]);
    }
    pump(&mut server, &mut peers[..1]);
    assert_eq!(state(&server), DoorState::OpenA, "lower player key wins");
    assert!(
        !server.lab().peers[&address]
            .peer
            .actor_channel_settled(channel)
    );
    // The channel open was acknowledged long ago. The viewer can still
    // use the door while an earlier state update awaits its ACK.
    press(&mut peers[1]);
    peers[1].send(&[]);
    pump(&mut server, &mut peers[..1]);
    assert_eq!(state(&server), DoorState::Closed);
    // OpenA is still in flight and Closed is staged behind it. Skip
    // replication for the next tick to prove the toggle itself invalidates
    // stale work even for a viewer not selected this time.
    let pending = |s: &Server| {
        s.lab().peers[&address].door_mappings[&42]
            .pending
            .as_ref()
            .map(|(state, _)| *state)
    };
    assert_eq!(pending(&server), Some(DoorState::Closed));
    let session = server
        .app
        .world_mut()
        .remove_resource::<crate::session_replication::SessionReplication>()
        .unwrap();
    press(&mut peers[1]);
    peers[1].send(&[]);
    server.step();
    assert_eq!(state(&server), DoorState::OpenB);
    assert_eq!(pending(&server), None);
    assert!(
        !server.lab().peers[&address]
            .peer
            .actor_channel_settled(channel)
    );
    server.app.insert_resource(session);
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::OpenB);
    assert_eq!(updates(&peers[1], channel, &profile), [1, 0, 1, 2]);
    assert_eq!(server.shutdown().save_failures, 0);
}

fn join_first(server: &mut Server, inputs: &Inputs) -> StockClient {
    let mut peer = enter(server, inputs, Duration::from_secs(5));
    let address = peer.address;
    peer.until(server, Duration::from_secs(3), "door ACK", |_, server| {
        let e = &server.lab().peers[&address];
        e.opened_actors
            .get(&42)
            .is_some_and(|&ch| e.peer.actor_channel_settled(ch))
            && e.frozen_release.acked_at.is_some()
    });
    walk(&mut peer, server, 1., 1005.);
    peer
}

#[test]
fn door_store_preserves_the_generation_binding_through_offline_edits() {
    for schema in 14..=17 {
        check_offline_door_edit(schema);
    }
}

fn check_offline_door_edit(schema: u32) {
    let (inputs, mut config, _) = usable();
    if schema == 14 {
        config.network.player_inventory = None;
        config.network.player_inventory_projection = None;
    }
    config.network.player_inventory_transfers = schema >= 16;
    config.network.player_inventory_assignments = schema == 17;
    let mut server = start(config, SnapshotMode::InMemory);
    let request = (schema >= 15).then(|| {
        let peer = join_first(&mut server, &inputs);
        let epoch = server.lab().peers[&peer.address].checkpoint_epoch.unwrap();
        let player_id = server.registry().projection(epoch).unwrap().player_id;
        let held = revisions(&server.app, player_id);
        PlayerInventoryRequestV1 {
            player_id,
            expected_player_revision: held.expected_player_revision,
            expected_bag_revision: held.expected_bag_revision,
            action: PlayerInventoryActionV1::Consume {
                source: endpoint(&server.app, player_id, "bag", 0),
                amount: 1,
            },
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut store = SnapshotStore::open(dir.path()).unwrap();
    let snapshot = capture(server.app.world_mut()).unwrap();
    let receipt = store.save_new(&snapshot).unwrap();
    if schema == 14 {
        let bytes = std::fs::read(
            dir.path()
                .join(format!("snapshot-{}.json", receipt.generation)),
        )
        .unwrap();
        let mut proof = SnapshotStore::parse_player_generation(&bytes).unwrap();
        assert_eq!(proof.schema_version, schema);
        SnapshotStore::preflight(&proof).unwrap();
        proof.entities[0].door = None;
        assert!(SnapshotStore::preflight(&proof).is_err());
    }
    let loaded = store.load_current().unwrap().snapshot;
    assert_eq!(loaded.schema_version, schema);
    let mut missing = loaded.clone();
    missing.entities[0].door = None;
    let removed = store.save(&missing);
    assert!(removed.is_err());
    let mut extra = loaded.clone();
    let mut added = extra.entities[0].clone();
    added.id = DomainId(43);
    extra.entities.push(added);
    assert!(store.save(&extra).is_err());
    let Some(request) = request else {
        return;
    };
    let (next, outcome) =
        crate::native_player_inventory::prepare_offline(&loaded, &request).unwrap();
    assert_eq!(outcome, InventoryActionOutcomeV1::Applied);
    store.save(&next).unwrap();
    assert_eq!(
        store.load_current().unwrap().snapshot.entities,
        snapshot.entities
    );
}

#[test]
fn door_store_allows_corrected_rows_but_pins_kind_and_yaw() {
    let (_inputs, mut config, _) = usable();
    let prepare = |config: &ServerConfig| {
        let n = &config.network;
        network::prepare_run_in_data_dir(
            n,
            network::peer_lab_config(n),
            config.tick_hz,
            &config.data_dir,
        )
        .unwrap()
        .1
        .unwrap()
    };
    let original = prepare(&config);
    let fresh = network::fresh_configured_snapshot(Some(&original), &config.network).unwrap();
    let loaded = || serde_json::from_slice(&serde_json::to_vec(&fresh).unwrap()).unwrap();
    let names = config.network.shared_objects[0].door.as_mut().unwrap();
    names.item = "AuthoredWater".into();
    names.interactable = "Unused".into();
    names.interaction = "Other".into();
    network::open_player_snapshot(&mut loaded(), Some(&prepare(&config))).unwrap();
    config.network.shared_objects[0]
        .door
        .as_mut()
        .unwrap()
        .yaw_degrees = 180;
    assert!(network::open_player_snapshot(&mut loaded(), Some(&prepare(&config))).is_err());
    let object = &mut config.network.shared_objects[0];
    object.door = None;
    object.archetype = BENCH_ARCHETYPE.into();
    object.package = "/Authored/WorkshopBench".into();
    object.checksum = 44;
    assert!(network::open_player_snapshot(&mut loaded(), Some(&prepare(&config))).is_err());
}

#[test]
fn door_refusal_throttles_the_player_even_when_capture_failed() {
    let (inputs, config, profile) = usable();
    let mut server = start(config, SnapshotMode::InMemory);
    let mut peer = join_first(&mut server, &inputs);
    let actor = check_open(&peer, &profile, 0);
    let incomplete = server.app.world_mut().spawn(DomainId(999)).id();
    queue_hit_and_press(&mut peer, actor);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    server.app.world_mut().despawn(incomplete);
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    let counts = server.lab().pawn_field_diagnostics(peer.address).unwrap();
    assert_eq!((counts.door_storage, counts.door_cooldown), (1, 1));
}

#[test]
fn door_ordinary_autosave_failure_blocks_toggles_until_a_successful_write() {
    let (inputs, config, profile) = usable();
    let mut server = start(config.clone(), SnapshotMode::Durable);
    let mut peer = join_first(&mut server, &inputs);
    let actor = check_open(&peer, &profile, 0);
    // Force the regular runner deadline, then keep the next periodic
    // write well outside the test. Only a refused use can request recovery.
    server.config.autosave_seconds = 0;
    peer.exchange(&mut server, &[]);
    server.config.autosave_seconds = 600;
    peer.until(
        &mut server,
        Duration::from_secs(3),
        "initial autosave",
        |_, s| s.commits == 1,
    );
    let blocked = config.data_dir.join("snapshot-2.json");
    std::fs::create_dir(&blocked).unwrap();
    server.config.autosave_seconds = 0;
    peer.exchange(&mut server, &[]);
    server.config.autosave_seconds = 600;
    peer.until(
        &mut server,
        Duration::from_secs(3),
        "failed autosave",
        |_, s| s.save_failures == 1,
    );
    std::fs::remove_dir(blocked).unwrap();
    walk(&mut peer, &mut server, 2., 800.);
    queue_hit_and_press(&mut peer, actor);
    peer.exchange(&mut server, &[]);
    let fields = server.lab().pawn_field_diagnostics(peer.address).unwrap();
    assert_eq!((fields.door_too_far, fields.door_storage), (1, 0));
    assert!(
        !server
            .app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(Instant::now() + Duration::from_secs(6))
    );
    pump(&mut server, std::slice::from_mut(&mut peer));
    walk(&mut peer, &mut server, 3., 1005.);
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peer.address)
            .unwrap()
            .door_storage,
        1
    );
    assert_eq!(server.save_submissions, 2);
    peer.until(
        &mut server,
        Duration::from_secs(8),
        "door recovery",
        |_, s| s.commits == 2,
    );
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA);
    assert_eq!(
        server.save_submissions, 4,
        "a recovery did not save a door change"
    );
    assert_eq!(server.shutdown().save_failures, 1);
}

#[test]
fn door_cannot_close_on_an_early_pawn_before_it_reserves_a_checkpoint() {
    let (inputs, mut config, profile) = usable();
    let mut second = config.network.spawn.points[0];
    second.x = 1030.;
    config.network.spawn.points.push(second);
    let mut server = start(config, SnapshotMode::InMemory);
    let mut first = join_first(&mut server, &inputs);
    let actor = check_open(&first, &profile, 0);
    queue_hit_and_press(&mut first, actor);
    first.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA);
    let mut early = StockClient::connect(&mut server, &inputs, ACCOUNT + 1, false);
    early.until(
        &mut server,
        Duration::from_secs(3),
        "early pawn before Begin",
        |seen, _| seen.restart.is_some(),
    );
    walk(&mut early, &mut server, 1., 1060.);
    let entry = &server.lab().peers[&early.address];
    assert!(entry.checkpoint_epoch.is_none());
    assert_eq!(entry.placement.unwrap().location, [1030., -2000., 300.]);
    assert_eq!(entry.pawn_moves.location.unwrap().0[0], 1060.);
    let mut peers = [first, early];
    pump(&mut server, &mut peers);
    press(&mut peers[0]);
    peers[0].exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peers[0].address)
            .unwrap()
            .door_occupied,
        1
    );
}

#[test]
fn door_closed_between_walk_reports_corrects_the_walker_to_the_near_side() {
    let (inputs, config, profile) = usable();
    let mut server = start(config, SnapshotMode::InMemory);
    let mut peers = join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], [0, 1]);
    let actor = check_open(&peers[0], &profile, 0);
    walk(&mut peers[0], &mut server, 1., 1005.);
    queue_hit_and_press(&mut peers[0], actor);
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::OpenA);
    walk(&mut peers[1], &mut server, 1., 1030.);
    press(&mut peers[0]);
    peers[0].exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    walk(&mut peers[1], &mut server, 2., 1100.);
    peers[1].until(
        &mut server,
        Duration::from_secs(3),
        "refused crossing correction",
        |seen, _| matches!(seen.responses.last(), Some(MoveResponse::Correction(_))),
    );
    let Some(MoveResponse::Correction(reply)) = peers[1].seen.responses.last() else {
        unreachable!();
    };
    assert_eq!(reply.timestamp, 2.);
    assert_eq!(reply.location, [1030., SPAWN[1], SPAWN[2]]);
    assert_eq!(
        server.lab().peers[&peers[1].address]
            .pawn_moves
            .location
            .unwrap()
            .0[0],
        1030.
    );
}

#[test]
fn door_use_stops_at_cutoff_and_resumes_on_cancel_even_with_a_waiting_request() {
    let (inputs, mut config, profile) = usable();
    config.network.authored_controller_leave = true;
    let mut server = start(config, SnapshotMode::InMemory);
    let mut peer = join_first(&mut server, &inputs);
    let actor = check_open(&peer, &profile, 0);
    let epoch = server.lab().peers[&peer.address].checkpoint_epoch.unwrap();

    peer.queue_leave(LeaveProspectSessionType::Quit);
    peer.exchange(&mut server, &[]);
    assert!(server.registry().is_leaving(epoch));
    queue_hit_and_press(&mut peer, actor);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peer.address)
            .unwrap()
            .door_player_state,
        1
    );

    peer.queue_leave_request(ControllerLeaveRequest::Cancel);
    peer.exchange(&mut server, &[]);
    assert!(server.registry().is_activated(epoch));
    // A repeat inside the interval has no cut-off yet.
    peer.queue_leave(LeaveProspectSessionType::Quit);
    peer.exchange(&mut server, &[]);
    let entry = &server.lab().peers[&peer.address];
    assert!(entry.controller_leave.is_some() && !entry.leave_started());
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert!(server.registry().is_activated(epoch));
    assert_eq!(state(&server), DoorState::OpenA);
}

#[test]
fn door_press_during_a_zero_tick_leave_cannot_replay_after_cancellation() {
    let (inputs, mut config, profile) = usable();
    config.network.authored_controller_leave = true;
    let mut server = start(config, SnapshotMode::InMemory);
    let mut peer = join_first(&mut server, &inputs);
    let actor = check_open(&peer, &profile, 0);
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
    peer.queue_leave(LeaveProspectSessionType::Quit);
    peer.exchange(&mut server, &[]);
    queue_hit_and_press(&mut peer, actor);
    peer.exchange(&mut server, &[]);
    peer.queue_leave_request(ControllerLeaveRequest::Cancel);
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peer.address)
            .unwrap()
            .door_player_state,
        1
    );
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA);
}

#[test]
fn door_cannot_close_on_a_pawn_held_for_departure() {
    let (inputs, mut config, profile) = usable();
    config.network.authored_controller_leave = true;
    let mut server = start(config, SnapshotMode::InMemory);
    let mut peers = join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], [0, 1]);
    let actor = check_open(&peers[0], &profile, 0);
    walk(&mut peers[0], &mut server, 1., 1005.);
    walk(&mut peers[1], &mut server, 1., 1008.);
    queue_hit_and_press(&mut peers[0], actor);
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::OpenA);
    walk(&mut peers[1], &mut server, 2., 1060.);
    peers[1].queue_leave_request(ControllerLeaveRequest::WithoutSave);
    queue_hit_and_press(&mut peers[1], actor);
    peers[1].exchange(&mut server, &[]);
    let departing = peers[1].address;
    assert!(server.lab().peers[&departing].held_for_departure());
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(departing)
            .unwrap()
            .door_player_state,
        1
    );
    // Withhold the acknowledgement so the departing body is still there.
    press(&mut peers[0]);
    peers[0].exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peers[0].address)
            .unwrap()
            .door_occupied,
        1
    );
}

#[test]
fn door_use_after_a_failed_leave_needs_a_healthy_writer_and_survives_departure() {
    let (inputs, mut config, profile) = usable();
    config.network.authored_controller_leave = true;
    let mut server = start(config.clone(), SnapshotMode::Durable);
    let mut peer = join_first(&mut server, &inputs);
    let actor = check_open(&peer, &profile, 0);
    let epoch = server.lab().peers[&peer.address].checkpoint_epoch.unwrap();
    let blocked = config.data_dir.join("snapshot-1.json");
    std::fs::create_dir(&blocked).unwrap();
    // The hit arrives with the leave. Its press must be discarded,
    // but a new press after the failed save can use the same target.
    queue_hit_and_press(&mut peer, actor);
    peer.queue_leave(LeaveProspectSessionType::Quit);
    peer.until(
        &mut server,
        Duration::from_secs(5),
        "leave failure and resumption",
        |_, s| s.save_failures == 1 && s.registry().is_activated(epoch),
    );
    std::fs::remove_dir(blocked).unwrap();
    assert!(peer.seen.completions.is_empty());
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peer.address)
            .unwrap()
            .door_storage,
        1
    );

    // One ordinary successful save restores the writer for door changes.
    server.config.autosave_seconds = 0;
    peer.exchange(&mut server, &[]);
    server.config.autosave_seconds = 600;
    peer.until(
        &mut server,
        Duration::from_secs(5),
        "writer recovery",
        |_, s| s.commits == 1,
    );
    pump(&mut server, std::slice::from_mut(&mut peer));
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA);
    leave(&mut peer, &mut server);
    assert_eq!(
        server
            .sessions()
            .controller_leave
            .unwrap()
            .completion_prefix_acked,
        1
    );
    assert_eq!(server.shutdown().save_failures, 1);
    let reopened = start(config, SnapshotMode::Durable);
    assert_eq!(state(&reopened), DoorState::OpenA);
    assert_eq!(reopened.shutdown().save_failures, 0);
}

#[test]
fn detached_leave_failure_blocks_door_until_retry_settles_both_and_allows_rejoin() {
    let (inputs, mut config, profile) = usable();
    config.network.authored_controller_leave = true;
    config.autosave_seconds = 600;
    let mut server = start(config.clone(), SnapshotMode::Durable);
    let [mut leaving, mut staying] =
        join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], [0, 1]);
    let staying_address = staying.address;
    staying.until(&mut server, Duration::from_secs(3), "door ACK", |_, s| {
        let e = &s.lab().peers[&staying_address];
        e.opened_actors
            .get(&42)
            .is_some_and(|&ch| e.peer.actor_channel_settled(ch))
            && e.frozen_release.acked_at.is_some()
    });
    let actor = check_open(&staying, &profile, 0);
    walk(&mut staying, &mut server, 1., 1005.);

    let blocked = config.data_dir.join("snapshot-1.json");
    std::fs::create_dir(&blocked).unwrap();
    leaving.queue_leave(LeaveProspectSessionType::Quit);
    leaving.exchange(&mut server, &[]);
    leaving.queue_close();
    leaving.exchange(&mut server, &[]);
    staying.until(
        &mut server,
        Duration::from_secs(5),
        "detached leave storage failure",
        |_, s| s.save_failures == 1,
    );
    assert_eq!(server.registry().leave_counts().failed, 1);
    std::fs::remove_dir(blocked).unwrap();

    // The failed detached-leave write marks the writer unhealthy for doors.
    queue_hit_and_press(&mut staying, actor);
    staying.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(staying_address)
            .unwrap()
            .door_storage,
        1
    );

    // One successful save retries the detached leave and restores door writes.
    server.config.autosave_seconds = 0;
    staying.exchange(&mut server, &[]);
    server.config.autosave_seconds = 600;
    staying.until(
        &mut server,
        Duration::from_secs(5),
        "detached leave retry commit",
        |_, s| s.commits == 1 && s.registry().leave_counts().detached_settled == 1,
    );
    assert_eq!(server.registry().leave_counts().retries_accepted, 1);

    // The staying player can now toggle the door and the detached player can
    // rejoin without restarting the server.
    pump(&mut server, std::slice::from_mut(&mut staying));
    press(&mut staying);
    staying.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenA);
    let mut returned = StockClient::connect(&mut server, &inputs, ACCOUNT, true);
    returned.until(
        &mut server,
        Duration::from_secs(5),
        "rejoined player record",
        |seen, _| seen.log.iter().any(|event| event == "record"),
    );
    assert_eq!(server.shutdown().save_failures, 1);
}

#[test]
fn door_missing_position_defers_autosave_and_keeps_the_original_leave() {
    use crate::simulation::{IncompleteDomainEntity, Position};

    let (inputs, mut config, _) = usable();
    config.network.authored_controller_leave = true;
    let mut server = start(config, SnapshotMode::Durable);
    let mut peer = join_first(&mut server, &inputs);
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let epoch = server.lab().peers[&peer.address].checkpoint_epoch.unwrap();
    // Drive the autosave by hand after the bridge pins the leave.
    let mut writer = server.writer.take().unwrap();
    peer.queue_leave(LeaveProspectSessionType::ReturnToTitlescreen);
    peer.exchange(&mut server, &[]);
    let cutoff = server.registry().leave_status(key, epoch).unwrap();
    assert_eq!(cutoff.phase, LeavePhase::Pending);
    let world = server.app.world_mut();
    let (door, position) =
        network::shared_objects::resolve(world, &server.config.network).unwrap()[0];
    world.entity_mut(door).remove::<Position>();
    let error = writer.submit_autosave(world).unwrap_err();
    assert!(error.is::<IncompleteDomainEntity>(), "{error:#}");
    assert!(!writer.is_busy());
    let mut registry = world.resource_mut::<PlayerRegistry>();
    assert_eq!(registry.leave_status(key, epoch), Some(cutoff));
    assert!(!registry.checkpoint_save_needed(Instant::now()));
    assert!(registry.checkpoint_save_needed(Instant::now() + Duration::from_secs(6)));
    world.entity_mut(door).insert(position);
    writer.submit_autosave(world).unwrap();
    let receipt = writer
        .settle_before(world, Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap()
        .unwrap();
    let registry = world.resource::<PlayerRegistry>();
    let saved = registry.leave_status(key, epoch).unwrap();
    assert_eq!(saved.revision, cutoff.revision);
    assert!(
        matches!(saved.phase, LeavePhase::Durable { generation, .. } if generation == receipt.generation)
    );
    let counts = registry.leave_counts();
    assert_eq!(
        (
            counts.cutoffs_accepted,
            counts.retries_accepted,
            counts.capture_failed
        ),
        (1, 0, 0)
    );
    server.writer = Some(writer);
    finish_leave(&mut peer, &mut server);
    assert_eq!(server.shutdown().save_failures, 0);
}

#[test]
fn door_capture_rejects_bad_state_even_while_positions_are_missing() {
    use crate::simulation::{IncompleteDomainEntity, Position};

    let (_inputs, mut config, _) = usable();
    add_fixed_bench(&mut config);
    // Only the box check can refuse a movable bench inside the doorway.
    config.network.shared_objects[1].movable = true;
    let mut server = start(config, SnapshotMode::Durable);
    let world = server.app.world_mut();
    let objects = network::shared_objects::resolve(world, &server.config.network).unwrap();
    let (door, position) = objects[0];
    let (bench, bench_position) = objects[1];
    let fatal = |world: &mut bevy::prelude::World| {
        let error = capture(world).unwrap_err();
        assert!(!error.is::<IncompleteDomainEntity>(), "{error:#}");
    };

    world
        .entity_mut(door)
        .remove::<Position>()
        .remove::<DoorState>();
    fatal(world);
    world
        .entity_mut(door)
        .insert((DoorState::Closed, DomainId(43)));
    fatal(world);
    world.entity_mut(door).insert(DomainId(42));
    let other = world.spawn((DomainId(42), position)).id();
    fatal(world);
    world
        .entity_mut(other)
        .insert((DomainId(43), Position([f32::NAN; 3])));
    fatal(world);
    world.despawn(other);
    world.entity_mut(bench).insert(position);
    fatal(world);

    // Repairing only the bench leaves a retryable world for autosaves.
    // The final save must still return the error without queuing a write.
    world.entity_mut(bench).insert(bench_position);
    let writer = server.writer.as_mut().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let error = writer.submit_before(world, deadline).unwrap_err();
    assert!(error.is::<IncompleteDomainEntity>(), "{error:#}");
    assert!(!writer.is_busy());
    world.entity_mut(door).insert(position);
    assert_eq!(server.shutdown().save_failures, 0);
}

#[test]
fn door_respects_the_survival_reserve_and_leave_startup_check() {
    let (inputs, mut config, profile) = usable();
    config.network.player_consumption = None;
    config.network.authored_controller_leave = true;
    // Counting and loading the padded 64 MiB generation interrupts polling.
    config.network.session_timeout_seconds = 120;
    let mut server = start(config.clone(), SnapshotMode::InMemory);
    let mut peer = join_first(&mut server, &inputs);
    let actor = check_open(&peer, &profile, 0);
    flush_locations(&mut server);
    pad_inventory_world(server.app.world_mut(), 2800);
    let snapshot = capture(server.app.world_mut()).unwrap();
    SnapshotStore::preflight(&snapshot).unwrap();
    let error = build_app(&config, &snapshot).expect_err("leave needs room for survival");
    assert!(error.to_string().contains("2842"), "{error:#}");
    config.network.authored_controller_leave = false;
    drop(build_app(&config, &snapshot).unwrap());
    drop(snapshot);

    queue_hit_and_press(&mut peer, actor);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peer.address)
            .unwrap()
            .door_storage,
        1
    );
    assert!(
        !server
            .app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(Instant::now())
    );

    // A use without that room must not ask for a recovery write either.
    let now = Instant::now();
    server
        .app
        .world_mut()
        .resource_mut::<PlayerRegistry>()
        .fail_door_save(now);
    pump(&mut server, std::slice::from_mut(&mut peer));
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peer.address)
            .unwrap()
            .door_storage,
        2
    );
    assert!(
        !server
            .app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(now + Duration::from_secs(60))
    );
}

#[test]
fn door_use_is_blocked_by_a_wall_and_a_leaving_player() {
    for wall in [true, false] {
        let (inputs, mut config, profile) = usable();
        if wall {
            add_fixed_bench(&mut config);
            config.network.shared_objects[1].position_cm = [1030, -2000, 300];
        }
        let mut server = start(config, SnapshotMode::InMemory);
        let mut peer = join_first(&mut server, &inputs);
        let actor = check_open(&peer, &profile, 0);
        if !wall {
            let epoch = server.lab().peers[&peer.address].checkpoint_epoch.unwrap();
            let player = server.registry().projection(epoch).unwrap();
            let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
            server
                .app
                .world_mut()
                .resource_mut::<PlayerRegistry>()
                .request_leave(
                    key,
                    epoch,
                    player.revision,
                    Instant::now(),
                    Duration::from_secs(3),
                )
                .unwrap();
        }
        queue_hit_and_press(&mut peer, actor);
        peer.exchange(&mut server, &[]);
        assert_eq!(state(&server), DoorState::Closed);
        let counts = server.lab().pawn_field_diagnostics(peer.address).unwrap();
        assert_eq!(
            if wall {
                counts.door_obstructed
            } else {
                counts.door_player_state
            },
            1
        );
    }
}

#[test]
fn door_supports_a_capsule_and_the_hinge_plane_opens_for_a_late_viewer() {
    let (inputs, mut config, profile) = usable();
    config.network.player_body.as_mut().unwrap().step_height_cm = Some(25);
    let mut server = start(config, SnapshotMode::InMemory);
    let mut peer = join_first(&mut server, &inputs);
    let actor = check_open(&peer, &profile, 0);
    let mut step = |time, at| {
        peer.exchange(
            &mut server,
            &[authored_move(time, at, Some(MOVEMENT_MODE_WALKING))],
        );
        assert_eq!(
            server.lab().peers[&peer.address]
                .pawn_moves
                .location
                .unwrap()
                .0,
            at.map(f64::from)
        );
    };
    step(2., [1005., -2000., 450.]);
    step(3., [1060., -2000., 450.]);
    queue_hit_and_press(&mut peer, actor);
    peer.exchange(&mut server, &[]);
    assert_eq!(
        server
            .lab()
            .pawn_field_diagnostics(peer.address)
            .unwrap()
            .door_supporting,
        1
    );
    assert_eq!(state(&server), DoorState::Closed);
    pump(&mut server, std::slice::from_mut(&mut peer));
    for (time, z) in [(4., 450.), (5., 300.)] {
        peer.exchange(
            &mut server,
            &[authored_move(
                time,
                [1060., -1900., z],
                Some(MOVEMENT_MODE_WALKING),
            )],
        );
    }
    assert_eq!(
        server.lab().peers[&peer.address]
            .pawn_moves
            .location
            .unwrap()
            .0,
        [1060., -1900., 300.]
    );
    press(&mut peer);
    peer.exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::OpenB);
    let late = StockClient::connect(&mut server, &inputs, ACCOUNT + 1, true);
    let mut peers = [peer, late];
    let deadline = Instant::now() + Duration::from_secs(5);
    while !peers[1].seen.released
        || !peers[1].seen.others.iter().any(|b| {
            b.open
                && read_spawn(&mut b.payload.reader(), &peers[1].codec.actor)
                    .is_ok_and(|spawn| spawn.actor.guid == actor)
        })
    {
        assert!(
            Instant::now() < deadline,
            "late viewer never received the door"
        );
        for viewer in &mut peers {
            viewer.exchange(&mut server, &[]);
        }
    }
    assert!(server.lab().peers.contains_key(&peers[0].address));
    check_open(&peers[1], &profile, 2);
}

#[test]
fn door_logout_in_the_opening_preserves_the_last_clear_return() {
    check_door_logout(true);
}

#[test]
fn door_logout_in_the_opening_without_a_flush_keeps_the_older_return() {
    check_door_logout(false);
}

fn check_door_logout(flush: bool) {
    let (inputs, config, profile) = usable();
    let mut server = start(config, SnapshotMode::Durable);
    let mut peers = join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], [0, 1]);
    let actor = check_open(&peers[0], &profile, 0);
    walk(&mut peers[0], &mut server, 1., 1005.);
    walk(&mut peers[1], &mut server, 1., 1008.);
    if flush {
        flush_locations(&mut server);
    }
    queue_hit_and_press(&mut peers[0], actor);
    pump(&mut server, &mut peers);
    assert_eq!(state(&server), DoorState::OpenA);
    walk(&mut peers[1], &mut server, 2., 1060.);
    let address = peers[1].address;
    peers[1].queue_close();
    peers[1].send(&[]);
    peers[0].until(&mut server, Duration::from_secs(3), "disconnect", |_, s| {
        !s.lab().peers.contains_key(&address)
    });
    let key = PlayerKey::new(ACCOUNT + 1, SLOT).unwrap();
    assert_eq!(
        server.registry().stored_location(key),
        Some(if flush { [1008., -2000., 300.] } else { SPAWN })
    );
    press(&mut peers[0]);
    peers[0].exchange(&mut server, &[]);
    assert_eq!(state(&server), DoorState::Closed);
    assert_eq!(server.shutdown().save_failures, 0);
}

#[test]
fn door_protects_an_old_stored_opening_but_ignores_an_unrepresentable_drop() {
    for (point, expected) in [
        ([1060., -2000., 300.], DoorState::OpenA),
        (
            [
                900.,
                -2000.,
                crate::experimental::peer_lab::MOVE_WORLD_BOUND_CM,
            ],
            DoorState::Closed,
        ),
    ] {
        let (inputs, mut config, profile) = usable();
        config.network.checkpoint_pawn_before_identity = false;
        config.network.checkpoint_location_correction = false;
        config.network.player_inventory = None;
        config.network.player_inventory_projection = None;
        let mut server = start(config.clone(), SnapshotMode::Durable);
        let vitals = server.initial_vitals.unwrap();
        let world = server.app.world_mut();
        let door = network::shared_objects::resolve(world, &config.network).unwrap()[0].0;
        *world.get_mut::<DoorState>(door).unwrap() = DoorState::OpenA;
        let key = PlayerKey::new(ACCOUNT + 1, SLOT).unwrap();
        let mut registry = world.resource_mut::<PlayerRegistry>();
        registry
            .reserve(
                key,
                1,
                PlayerCheckpoint {
                    location_cm: point,
                    vitals,
                },
            )
            .unwrap();
        registry.activate(1).unwrap();
        assert!(registry.detach(1));
        assert_eq!(server.shutdown().save_failures, 0);

        config.network.checkpoint_pawn_before_identity = true;
        config.network.checkpoint_location_correction = true;
        let mut server = start(config, SnapshotMode::Durable);
        assert_eq!(
            server.registry().stored_location(key),
            Some(point.map(|v| v as f32))
        );
        let mut peer = join_first(&mut server, &inputs);
        let actor = check_open(&peer, &profile, 1);
        queue_hit_and_press(&mut peer, actor);
        peer.exchange(&mut server, &[]);
        assert_eq!(state(&server), expected, "{point:?}");
        assert_eq!(
            server
                .lab()
                .pawn_receive_diagnostics()
                .fields
                .door_blocks_return,
            u64::from(expected == DoorState::OpenA)
        );
        assert_eq!(server.shutdown().save_failures, 0);
    }
}

#[test]
fn door_update_uses_the_one_slot_freed_before_a_standalone_ack() {
    check_door_retry(false);
}

#[test]
fn door_update_follows_staged_vitals_in_the_same_zero_tick_poll() {
    check_door_retry(true);
}

fn check_door_retry(with_vitals: bool) {
    let (inputs, mut config, profile) = usable();
    config.network.player_consumption = None;
    config.network.player_inventory = None;
    config.network.player_inventory_projection = None;
    let mut server = start(config.clone(), SnapshotMode::InMemory);
    server
        .app
        .world_mut()
        .resource_mut::<PeerLab>()
        .config
        .packet
        .sent_capacity = 32;
    let mut peer = join_first(&mut server, &inputs);
    let address = peer.address;
    let channel = server.lab().peers[&address].opened_actors[&42];
    // Isolate staged updates from periodic clock packets.
    server
        .app
        .world_mut()
        .resource_mut::<PeerLab>()
        .game_state_open
        .as_mut()
        .unwrap()
        .updated_at = Some(Instant::now());
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
    // Hold one ACK-only datagram, plus one more if a vital change
    // should take the first slot. Fill the remaining slots in memory.
    peer.send(&[]);
    server.step();
    let mut held = drain(&peer.socket);
    assert_eq!(held.len(), 1);
    let prior_updates = peer.seen.pawn_updates.len();
    let world = server.app.world_mut();
    let entity = network::shared_objects::resolve(world, &config.network).unwrap()[0].0;
    *world.get_mut::<DoorState>(entity).unwrap() = DoorState::OpenA;
    world.resource_scope(|world, mut lab: bevy::prelude::Mut<PeerLab>| {
        let entry = lab.peers.get_mut(&address).unwrap();
        let connection = entry.connection_id.unwrap();
        assert_eq!(entry.peer.sequencer().notify().sent_records().len(), 1);
        let epoch = entry.checkpoint_epoch.unwrap();
        if with_vitals {
            held.push(entry.peer.ack_packet().unwrap());
        }
        for _ in held.len()..entry.peer.config().sent_capacity {
            entry.peer.ack_packet().unwrap();
        }
        let session = world.resource::<crate::session_replication::SessionReplication>();
        let plan = &session.doors[&DomainId(42)];
        lab.update_door(connection, 42, plan, DoorState::OpenB);
        lab.update_door(connection, 42, plan, DoorState::Closed);
        assert!(lab.peers[&address].door_mappings[&42].pending.is_none());
        lab.update_door(connection, 42, plan, DoorState::OpenA);
        assert!(lab.peers[&address].door_mappings[&42].pending.is_some());
        if with_vitals {
            let mut registry = world.resource_mut::<PlayerRegistry>();
            let baseline = registry.projection(epoch).unwrap();
            let mut checkpoint = baseline.checkpoint;
            checkpoint.vitals.health -= 1;
            registry
                .edit(
                    PlayerKey::new(ACCOUNT, SLOT).unwrap(),
                    baseline.revision,
                    checkpoint,
                )
                .unwrap();
            lab.refresh_checkpoint_projections(&registry);
        }
    });
    assert!(drain(&peer.socket).is_empty());
    for bytes in held {
        peer.receive(Some(server.lab()), &bytes);
    }
    peer.send(&[]);
    server.step();
    let packets = drain(&peer.socket);
    assert_eq!(packets.len(), 1 + usize::from(with_vitals));
    for (i, bytes) in packets.iter().enumerate() {
        peer.receive(Some(server.lab()), bytes);
        if with_vitals && i == 0 {
            assert_eq!(peer.seen.pawn_updates.len(), prior_updates + 1);
            let values = vitals_update(
                server.lab(),
                &peer.seen.pawn_updates[prior_updates],
                peer.seen.pawn_character_state.unwrap(),
            );
            assert_eq!(
                values[&character_state_handle::HEALTH],
                RepValue::Int(server.initial_vitals.unwrap().health - 1)
            );
            assert!(updates(&peer, channel, &profile).is_empty());
        }
    }
    assert_eq!(updates(&peer, channel, &profile), [1]);
    assert!(!server.lab().peers[&address].ack_pending);
}
