//! Both scripted peers inspect the entire first open, including the
//! current state after a restart. These doors have no bounds, so presses
//! are decoded but cannot change the state. Bounded use is in door_use.
use super::*;
use crate::{
    experimental::rep_layout::{
        MovementLevel, RotationLevel, RowHandle, actor_component_rep_layout,
        bp_deployable_base_rep_layout, interactable_behaviour_rep_layout,
        trait_component_rep_layout,
    },
    pak_writer::table_json,
    simulation::DoorState,
};

fn door_inputs() -> (Inputs, ServerConfig, ReleaseProfile) {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let profile = ReleaseProfile::load(&release).unwrap();
    let inputs = Inputs::with_release(
        true,
        None,
        &release,
        &[
            ("Door/D_Interactable.json", table_json(&["Unused", "Latch"])),
            (
                "Door/D_Interactions.json",
                table_json(&["Unused", "Other", "Swing"]),
            ),
        ],
    );
    let mut config = Server::resolve_config(&inputs.config);
    config.network.remote_player_pawns = true;
    config.network.shared_objects.push(
        toml::from_str(
            r#"
        id = 42
        position_cm = [1060, -2000, 300]
        door = {item = "AuthoredRation", interactable = "Latch", interaction = "Swing"}
    "#,
        )
        .unwrap(),
    );
    (inputs, config, profile)
}

#[test]
fn door_open_reaches_both_peers_after_each_stored_state_change() {
    let (inputs, config, profile) = door_inputs();
    for (order, state, next) in [
        ([0, 1], 0, DoorState::OpenA),
        ([1, 0], 1, DoorState::OpenB),
        ([0, 1], 2, DoorState::Closed),
    ] {
        let mut server = Server::start_config(config.clone(), None, SnapshotMode::Durable);
        let mut peers = join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], order);
        let guids = peers
            .each_ref()
            .map(|peer| check_open(peer, &profile, state));
        assert_eq!(guids[0], guids[1]);
        let peer = &mut peers[0];
        let address = peer.address;
        queue_hit_and_press(peer, guids[0]);
        peer.until(
            &mut server,
            Duration::from_secs(3),
            "door request fields",
            |_, server| {
                let fields = &server
                    .lab()
                    .pawn_field_diagnostics(address)
                    .unwrap()
                    .entries;
                [74, 73].into_iter().all(|index| {
                    fields.iter().any(|row| {
                        row.index == index
                            && row.reliable
                            && row.disposition == PawnFieldDisposition::Recognized
                    })
                })
            },
        );
        if state == 0 {
            check_door_close(&mut server, peer);
            assert!(
                server.lab().peers[&peers[1].address]
                    .door_mappings
                    .contains_key(&42)
            );
        }
        let world = server.app.world_mut();
        let door = network::shared_objects::resolve(world, &config.network).unwrap()[0].0;
        let mut live = world.get_mut::<DoorState>(door).unwrap();
        assert_eq!(
            *live,
            [DoorState::Closed, DoorState::OpenA, DoorState::OpenB][state as usize]
        );
        *live = next;
        assert_eq!(server.shutdown().save_failures, 0);
        let saved = SnapshotStore::open_existing(&config.data_dir)
            .unwrap()
            .load_current()
            .unwrap()
            .snapshot;
        assert_eq!(saved.entities[0].door, Some(next));
        // A step can share its storage preflight only while changing
        // door states never changes the encoded generation size.
        assert_eq!(
            serde_json::to_vec(&next).unwrap().len(),
            b"\"closed\"".len()
        );
    }
}

fn check_door_close(server: &mut Server, peer: &mut StockClient) {
    use crate::{session_replication::SessionReplication, simulation::DomainId};

    let address = peer.address;
    peer.until(
        server,
        Duration::from_secs(3),
        "door open ACK",
        |_, server| {
            let entry = &server.lab().peers[&address];
            entry.peer.actor_channel_settled(entry.opened_actors[&42])
        },
    );
    let session = server.app.world().resource::<SessionReplication>().clone();
    let mut lab = server.app.world_mut().resource_mut::<PeerLab>();
    let entry = &lab.peers[&address];
    let connection = entry.connection_id.unwrap();
    let channel = entry.opened_actors[&42];
    let components = entry.door_mappings[&42].components.clone();
    assert_eq!(components.len(), 5);
    assert!(lab.close_actor(connection, 42, 3));
    let entry = &lab.peers[&address];
    assert!(!entry.door_mappings.contains_key(&42));
    assert!(components.iter().all(|&guid| !entry.exports.is_acked(guid)));
    assert_eq!(entry.closing_legacy_actors[&channel], 42);
    assert!(
        lab.open_door(
            connection,
            42,
            &session.doors[&DomainId(42)],
            DoorState::Closed,
            session.first_channel
        )
        .is_none()
    );
}

fn check_open(peer: &StockClient, profile: &ReleaseProfile, expected: u8) -> u32 {
    let body = peer
        .seen
        .others
        .iter()
        .filter(|b| b.open)
        .find_map(|b| {
            let body =
                read_actor_bunch_body(&mut b.payload.reader(), true, &peer.codec.actor).unwrap();
            let spawn = body.spawn.as_ref()?.dynamic.as_ref()?;
            (peer
                .tracker
                .package_map()
                .resolve_path(spawn.archetype.guid)
                == Some("Default__BP_Door_Wood_C"))
            .then_some(body)
        })
        .unwrap();
    let [actor, stat, state, shelter, component, behaviour] = body.blocks.as_slice() else {
        panic!("six door blocks")
    };
    let spawn = body.spawn.as_ref().unwrap();
    let map = peer.tracker.package_map();
    let dynamic = spawn.dynamic.as_ref().unwrap();
    assert_eq!(
        dynamic.location,
        Some(quantize_spawn_vector([1060., -2000., 300.]).unwrap())
    );
    assert_eq!(
        map.get(dynamic.archetype.guid).unwrap().checksum,
        Some(3943037141)
    );
    for (block, name) in [
        (stat, "Stat Container"),
        (state, "ActorState"),
        (shelter, "BP_ShelteredComponent"),
    ] {
        let BlockTarget::SubObject {
            object,
            class: SubObjectClass::StablyNamed,
        } = &block.target
        else {
            panic!("stable door component")
        };
        assert_eq!(map.resolve_path(object.guid), Some(name));
        assert_eq!(map.resolve_outer_guid(object.guid), Some(spawn.actor.guid));
    }
    for (block, name) in [
        (component, "InteractableComponent"),
        (behaviour, "BP_Interactable_OpenClose_Door_C"),
    ] {
        let BlockTarget::SubObject {
            object,
            class: SubObjectClass::Class(class),
        } = &block.target
        else {
            panic!("runtime door component")
        };
        assert_eq!(object.guid % 2, 0);
        assert_eq!(map.resolve_path(class.guid), Some(name));
    }
    let values = |block: &ContentBlock, layout: Vec<RepCommand>| {
        parse_rep_properties(&block.payload, &layout, &peer.codec)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| (e.handle, e.value))
            .collect::<BTreeMap<_, _>>()
    };
    let reference = |block: &ContentBlock| match &block.target {
        BlockTarget::SubObject { object, .. } => RepValue::Object(object.clone()),
        _ => panic!(),
    };
    let mut layout = bp_deployable_base_rep_layout(
        MovementLevel::Whole,
        MovementLevel::Whole,
        RotationLevel::Bytes,
        profile.tags.tag_encoding(),
    );
    layout.push(RepCommand::Byte { enum_bits: Some(3) });
    let props = values(actor, layout);
    assert_eq!(props[&5], RepValue::Byte(1));
    assert_eq!(props[&14], RepValue::Byte(3));
    assert_eq!(props[&16], reference(stat));
    assert_eq!(props[&17], reference(state));
    assert_eq!(props[&20], RepValue::UInt16(2));
    assert_eq!(props[&40], RepValue::Enum(5));
    assert_eq!(props[&51], RepValue::Byte(expected));
    assert_eq!(
        values(shelter, actor_component_rep_layout())[&2],
        RepValue::Bool(true)
    );
    let mut trait_layout = trait_component_rep_layout();
    profile.apply_row_handle_profile(&mut trait_layout).unwrap();
    let trait_values = values(component, trait_layout);
    assert_eq!(trait_values[&2], RepValue::Bool(true));
    assert_eq!(
        trait_values[&3],
        RepValue::RowHandle(RowHandle {
            table_index: 254,
            row_index: Some(1)
        })
    );
    let offer = values(behaviour, interactable_behaviour_rep_layout());
    assert_eq!(offer[&3], reference(component));
    assert_eq!(offer[&4], RepValue::Enum(1));
    assert_eq!(offer[&7], RepValue::Byte(2));
    spawn.actor.guid
}

fn queue_hit_and_press(peer: &mut StockClient, actor: u32) {
    let mut hit = BitWriter::new();
    hit.write_bits(3, 2);
    hit.write_int_packed(actor);
    hit.write_int_packed(1);
    hit.write_bits(5, 8);
    hit.write_int_packed(actor);
    hit.write_u32(13);
    hit.write_bytes(b"DeployableSK\0");
    hit.write_u32(3618395815);
    for (k, values) in [(14, [10600, -20000, 3000]), (3, [-10, 0, 0])] {
        hit.write_int_max(k, 24).unwrap();
        for v in values {
            hit.write_bits((v + (1i32 << (k + 1))) as u32, k + 2);
        }
    }
    let mut press = BitWriter::new();
    press.write_bits(3, 4);
    queue_fields(peer, [(74, hit), (73, press)]);
}

fn queue_fields(peer: &mut StockClient, requests: impl IntoIterator<Item = (u32, BitWriter)>) {
    let mut fields = BitWriter::new();
    for (index, writer) in requests {
        write_field_header(
            &mut fields,
            &FieldHeader {
                index,
                payload: Payload::from_writer(writer),
            },
            PAWN_FIELD_BOUND,
        )
        .unwrap();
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
        &peer.codec.actor,
    )
    .unwrap();
    let header = peer.reliable_header(PAWN_CHANNEL_INDEX, false, false);
    peer.queue(Bunch { header, payload });
}

#[path = "door_use.rs"]
mod door_use;
