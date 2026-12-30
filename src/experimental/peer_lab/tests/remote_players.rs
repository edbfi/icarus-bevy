//! Players shown to each other, over real loopback sessions of the project's
//! own client. Names, places and profiles are authored here; nothing shows
//! what a stock client does with these bunches.
use super::super::super::{
    actor_channel::{ActorBunchBody, BlockTarget, SubObjectClass, read_actor_bunch_body},
    archive::ByteOrder,
    packet::Bunch,
    pawn_open::{character_state_handle as state, handle, remote_pawn_movement},
    rep_layout::{RepCommand, parse_rep_properties},
    sequencing::PacketSequencer,
};
use super::move_acks::{authored_move, move_at, moving_lab};
use super::spawn_placement::open_body;
use super::*;

struct Player {
    socket: UdpSocket,
    address: SocketAddrV4,
    client: PacketSequencer,
    connection: u32,
}

fn shown_lab() -> PeerLab {
    let mut lab = moving_lab(true);
    lab.enable_remote_player_pawns().unwrap();
    lab
}

/// Join `connection` and answer its Begin; [`finalise`] ends its join.
fn join(lab: &mut PeerLab, connection: u32) -> Player {
    let (socket, address, client) = record_peer(lab, connection, &format!("Authored{connection}"));
    // The fixture skips the login messages, not the opens that follow them.
    lab.peers.get_mut(&address).unwrap().admission.state = ClientLoginState::Joined;
    complete_record_player(lab, address);
    Player {
        socket,
        address,
        client,
        connection,
    }
}

fn finalise(lab: &mut PeerLab, players: &[&mut Player]) {
    for player in players {
        lab.controller_call(player.address, ControllerCall::FriendsList);
    }
    lab.finalise_connected_players();
    for player in players {
        assert!(lab.peers[&player.address].profiles.finalised);
    }
}

/// One poll's worth of the passes under test at `now`, then everything this
/// player was sent, ACKed or not.
fn pass(lab: &mut PeerLab, player: &mut Player, now: Instant, delivered: bool) -> Vec<Bunch> {
    lab.retry_connected_player_records();
    lab.replicate_remote_players(now);
    deliver_bunches(lab, &player.socket, &mut player.client, |_| delivered)
}

/// Run passes until nobody is sent anything more; each player's bunches.
fn settle(lab: &mut PeerLab, players: &mut [&mut Player], now: Instant) -> Vec<Vec<Bunch>> {
    let mut all = vec![Vec::new(); players.len()];
    for _ in 0..32 {
        let mut quiet = true;
        for (player, seen) in players.iter_mut().zip(&mut all) {
            let bunches = pass(lab, player, now, true);
            quiet &= bunches.is_empty();
            seen.extend(bunches);
        }
        if quiet {
            return all;
        }
    }
    panic!("the passes never settle");
}

fn body(bunch: &Bunch) -> ActorBunchBody {
    assert!(!bunch.header.partial);
    let codec = actor_codec(17, ByteOrder::Little);
    read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec).unwrap()
}

fn actor_values(body: &ActorBunchBody, layout: &[RepCommand]) -> BTreeMap<u32, RepValue> {
    assert_eq!(body.blocks[0].target, BlockTarget::Actor);
    parse_rep_properties(&body.blocks[0].payload, layout, &record_codec())
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| (entry.handle, entry.value))
        .collect()
}

fn layouts(lab: &PeerLab) -> (Vec<RepCommand>, Vec<RepCommand>) {
    (
        lab.player_state_open.as_ref().unwrap().layout.clone(),
        lab.pawn_open.as_ref().unwrap().0.layout.clone(),
    )
}

#[test]
fn players_see_each_other_once_both_joins_are_over() {
    let mut lab = shown_lab();
    let now = Instant::now();
    let mut first = join(&mut lab, 1);
    let mut second = join(&mut lab, 2);
    // An authored published profile, only its first value: the name.
    let name = RepValue::Str(ArchiveText::text("AUTHORED-CHARACTER").unwrap());
    lab.peers
        .get_mut(&first.address)
        .unwrap()
        .profiles
        .character_values = vec![name.clone()];
    lab.replicate_remote_players(now);
    assert_eq!(lab.stats.remote_players, RemotePlayerCounts::default());
    finalise(&mut lab, &[&mut first, &mut second]);
    // The pawn names the PlayerState, so it waits for that open's ACK.
    lab.replicate_remote_players(now);
    lab.replicate_remote_players(now);
    assert_eq!(lab.stats.remote_players.player_states_opened, 2);
    assert_eq!(lab.stats.remote_players.pawns_opened, 0);
    let [_, seen] = settle(&mut lab, &mut [&mut first, &mut second], now)
        .try_into()
        .unwrap();
    assert_eq!(lab.stats.remote_players.player_states_opened, 2);
    assert_eq!(lab.stats.remote_players.pawns_opened, 2);
    assert_eq!(lab.stats.remote_players.movements_sent, 0, "nobody moved");
    assert_eq!(lab.stats.remote_players.errors, 0);

    // The second player got the first one's PlayerState, then their pawn.
    let (state_layout, pawn_layout) = layouts(&lab);
    let [pawn, state] = lab.peers[&second.address].remote_players[&1].channels();
    let opened: Vec<u32> = seen
        .iter()
        .filter(|bunch| bunch.header.open)
        .map(|bunch| bunch.header.channel_index)
        .collect();
    assert_eq!(opened, [state.unwrap(), pawn.unwrap()]);
    let open = |channel: Option<u32>| {
        let codec = actor_codec(17, ByteOrder::Little);
        let payload = open_body(&seen, channel.unwrap());
        read_actor_bunch_body(&mut payload.reader(), true, &codec).unwrap()
    };
    let (state, pawn) = (open(state), open(pawn));
    let (controller, player_state) = lab.peers[&first.address].controller_open_guids.unwrap();
    assert_eq!(state.spawn.as_ref().unwrap().actor.guid, player_state);
    let values = actor_values(&state, &state_layout);
    assert_eq!(values[&5], RepValue::Byte(1));
    assert_eq!(values[&17], RepValue::Int(1));
    assert_eq!(values[&33], name);
    assert!(values.contains_key(&77) && !values.contains_key(&13));

    let guid = lab.peers[&first.address]
        .controller_startup_pawn_guid
        .unwrap();
    assert_eq!(pawn.spawn.as_ref().unwrap().actor.guid, guid);
    let values = actor_values(&pawn, &pawn_layout);
    assert_eq!(values[&handle::REMOTE_ROLE], RepValue::Byte(1));
    assert_eq!(values[&handle::ROLE], RepValue::Byte(3));
    assert!(values.contains_key(&handle::REPLICATED_MOVEMENT));
    let RepValue::Object(reference) = &values[&handle::PLAYER_STATE] else {
        panic!("a PlayerState reference");
    };
    assert_eq!(reference.guid, player_state);
    // Neither open names the first player's controller, and the pawn brings
    // no inventory or other runtime subobject.
    assert!(!values.contains_key(&handle::OWNER) && !values.contains_key(&handle::CONTROLLER));
    assert!(values.values().all(
        |value| !matches!(value, RepValue::Object(reference) if reference.guid == controller)
    ));
    assert!(pawn.blocks.iter().all(|block| !matches!(
        &block.target,
        BlockTarget::SubObject {
            class: SubObjectClass::Class(_),
            ..
        }
    )));

    // Both players' records are now listed on both connections.
    let both: Vec<u32> = [&first, &second]
        .map(|player| {
            lab.peers[&player.address]
                .connected_player
                .as_ref()
                .unwrap()
                .index
        })
        .to_vec();
    for player in [&first, &second] {
        assert_eq!(lab.peers[&player.address].connected_players_sent, both);
    }
}

#[test]
fn successive_poll_gaps_keep_the_two_pawns_balances_separate() {
    let mut lab = shown_lab();
    let mut first = join(&mut lab, 1);
    let mut second = join(&mut lab, 2);
    finalise(&mut lab, &[&mut first, &mut second]);
    let mut now = Instant::now();
    settle(&mut lab, &mut [&mut first, &mut second], now);
    // Each second starts a fresh gap. A spends everything, B has a
    // balance going into the next stall. Neither can spend it there.
    for (a, b) in [
        (&[0.][..], &[0.][..]),
        (&[1000., 5500., 5501.], &[500.]),
        (&[6500., 10500., 10501.], &[6001., 1000., 6000., 6001.]),
    ] {
        lab.begin_receive_pass(now);
        for i in 0..a.len().max(b.len()) {
            for (player, route) in [(&mut first, a), (&mut second, b)] {
                if let Some(&x) = route.get(i) {
                    let field = authored_move(1., [x, 0., 0.], Some(1));
                    move_at(
                        &mut lab,
                        &player.socket,
                        &mut player.client,
                        Some(field),
                        now,
                    );
                }
            }
        }
        now += Duration::from_secs(1);
    }
    for (player, x) in [(&first, 10500.), (&second, 6000.)] {
        let moves = &lab.peers[&player.address].pawn_moves;
        assert_eq!(moves.location.unwrap().0[0], x);
        assert_eq!(moves.counts.positions_rejected, 2);
        assert_eq!(moves.remaining_slack_cm, Some(0.));
    }
}

#[test]
fn accepted_moves_reach_the_other_player_and_a_lost_one_is_sent_again() {
    let mut lab = shown_lab();
    let mut now = Instant::now();
    let mut first = join(&mut lab, 1);
    let mut second = join(&mut lab, 2);
    finalise(&mut lab, &[&mut first, &mut second]);
    settle(&mut lab, &mut [&mut first, &mut second], now);
    let (_, pawn_layout) = layouts(&lab);
    let pawn_channel = lab.peers[&second.address].remote_players[&first.connection].channels()[0];
    let mut walk = |lab: &mut PeerLab, at: [f32; 3], now: Instant| {
        let timestamp = 1.0 + at[0] / 1000.0;
        let field = authored_move(timestamp, at, Some(1));
        move_at(lab, &first.socket, &mut first.client, Some(field), now);
    };
    let movement = |bunches: &[Bunch]| -> Vec<RepValue> {
        bunches
            .iter()
            .filter(|bunch| Some(bunch.header.channel_index) == pawn_channel)
            .map(|bunch| {
                assert!(!bunch.header.reliable && !bunch.header.open);
                let values = actor_values(&body(bunch), &pawn_layout);
                assert_eq!(values.len(), 1);
                values[&handle::REPLICATED_MOVEMENT].clone()
            })
            .collect()
    };
    // The authored move faces 0x4000, a quarter turn.
    let facing =
        |at: [f32; 3]| RepValue::Movement(remote_pawn_movement(at, 90.0).expect("in range"));

    let place = [125.25, -40.5, 300.0];
    walk(&mut lab, place, now);
    let bunches = pass(&mut lab, &mut second, now, true);
    assert_eq!(movement(&bunches), [facing(place)]);
    // Standing still sends nothing.
    now += Duration::from_secs(1);
    assert!(movement(&pass(&mut lab, &mut second, now, true)).is_empty());

    // The first move goes out, then the latest accepted move follows.
    let (near, far) = ([130.0, -40.5, 300.0], [135.0, -40.5, 300.0]);
    walk(&mut lab, near, now);
    let lost = pass(&mut lab, &mut second, now, false);
    assert_eq!(movement(&lost), [facing(near)]);
    assert_eq!(lab.stats.remote_players.movements_lost, 1);
    assert!(movement(&pass(&mut lab, &mut second, now, true)).is_empty());
    now += REMOTE_MOVEMENT_INTERVAL;
    let again = pass(&mut lab, &mut second, now, true);
    assert_eq!(movement(&again), [facing(near)]);
    // Remote display alone shares the margin. After the move to far,
    // spend 250 cm each way and try to add 1 cm at the same instant.
    walk(&mut lab, far, now);
    walk(&mut lab, [385.0, -40.5, 300.0], now);
    walk(&mut lab, far, now);
    walk(&mut lab, [136.0, -40.5, 300.0], now);
    assert!(movement(&pass(&mut lab, &mut second, now, true)).is_empty());
    now += REMOTE_MOVEMENT_INTERVAL;
    let newest = pass(&mut lab, &mut second, now, true);
    assert_eq!(movement(&newest), [facing(far)]);

    // A refused location is not shown to anyone.
    walk(&mut lab, [900_000.0, 0.0, 0.0], now);
    assert_eq!(lab.stats.pawn_move_positions_rejected, 2);
    now += REMOTE_MOVEMENT_INTERVAL;
    assert!(movement(&pass(&mut lab, &mut second, now, true)).is_empty());
    assert_eq!(lab.stats.remote_players.movements_sent, 4);
    assert_eq!(lab.stats.remote_players.errors, 0);
}

#[test]
fn changed_vitals_reach_the_other_player_even_when_the_update_is_lost() {
    let mut lab = shown_lab();
    let now = Instant::now();
    let mut first = join(&mut lab, 1);
    let mut second = join(&mut lab, 2);
    finalise(&mut lab, &[&mut first, &mut second]);
    settle(&mut lab, &mut [&mut first, &mut second], now);
    assert_eq!(lab.stats.remote_players.vitals_sent, 0, "nothing changed");
    let pawn = lab.peers[&second.address].remote_players[&1].channels()[0];
    let layout = lab.pawn_open.as_ref().unwrap().0.content.clone();
    let vitals = |bunches: &[Bunch]| -> Vec<BTreeMap<u32, RepValue>> {
        bunches
            .iter()
            .filter(|bunch| Some(bunch.header.channel_index) == pawn && bunch.header.reliable)
            .map(|bunch| {
                let body = body(bunch);
                let [block] = body.blocks.as_slice() else {
                    panic!("one character state block");
                };
                assert!(matches!(
                    &block.target,
                    BlockTarget::SubObject {
                        class: SubObjectClass::StablyNamed,
                        ..
                    }
                ));
                let layout = &layout.character_state_layout;
                let values = parse_rep_properties(&block.payload, layout, &record_codec());
                let entries = values.unwrap().entries.into_iter();
                entries.map(|entry| (entry.handle, entry.value)).collect()
            })
            .collect()
    };
    let set = |lab: &mut PeerLab, values: [(u32, RepValue); 2]| {
        let entry = lab.peers.get_mut(&first.address).unwrap();
        entry
            .pawn_character_state
            .get_or_insert_default()
            .extend(values);
    };
    let died = [
        (state::HEALTH, RepValue::Int(0)),
        (state::CURRENT_ALIVE_STATE, RepValue::Enum(1)),
    ];
    set(&mut lab, died.clone());
    let lost = pass(&mut lab, &mut second, now, false);
    assert_eq!(vitals(&lost), [BTreeMap::from(died.clone())]);
    // Later values wait for the lost update's repair instead of passing it.
    let revived = [
        (state::HEALTH, RepValue::Int(80)),
        (state::CURRENT_ALIVE_STATE, RepValue::Enum(0)),
    ];
    set(&mut lab, revived.clone());
    let entry = lab.peers.get_mut(&first.address).unwrap();
    let now = now + REMOTE_VITALS_INTERVAL;
    entry.pawn_moves.location = Some(([50.0, 0.0, 300.0], now));
    lab.replicate_remote_players(now);
    assert_eq!(lab.stats.remote_players.vitals_sent, 1);
    // Movement does not wait for it.
    assert_eq!(lab.stats.remote_players.movements_sent, 1);
    let entry = lab.peers.get_mut(&second.address).unwrap();
    let repair = entry.peer.ack_packet().unwrap();
    assert!(lab.send(&repair, second.address));
    let now = now + REMOTE_VITALS_INTERVAL;
    let seen = settle(&mut lab, &mut [&mut second], now).remove(0);
    assert_eq!(vitals(&seen), [died, revived].map(BTreeMap::from));
    assert_eq!(lab.stats.remote_players.vitals_sent, 2);
    assert_eq!(lab.stats.remote_players.errors, 0);
    // The owner is told nothing about themselves on this path.
    let own = deliver_bunches(&mut lab, &first.socket, &mut first.client, |_| true);
    assert!(own.is_empty());

    // A temperature sent to the owner reaches the other player the same way.
    let patch = PawnTemperatureState {
        external: Some(-7),
        ..Default::default()
    };
    lab.refresh_pawn_temperature(1, patch).unwrap();
    assert!(lab.update_pawn_properties(None, false).is_empty());
    // Too soon after the last update; later changes would join this one.
    assert!(vitals(&settle(&mut lab, &mut [&mut second], now)[0]).is_empty());
    let now = now + REMOTE_VITALS_INTERVAL;
    let seen = settle(&mut lab, &mut [&mut second], now).remove(0);
    let external = (state::EXTERNAL_TEMPERATURE, RepValue::Int(-7));
    assert_eq!(vitals(&seen), [BTreeMap::from([external])]);

    // A value that cannot be composed refuses the whole update. The change
    // beside it is not lost, and the retry keeps the interval.
    let unknown = state::LAST + 1;
    let hungry = (state::FOOD, RepValue::Int(5));
    set(&mut lab, [hungry.clone(), (unknown, RepValue::Int(0))]);
    let now = now + REMOTE_VITALS_INTERVAL;
    for _ in 0..3 {
        assert!(vitals(&settle(&mut lab, &mut [&mut second], now)[0]).is_empty());
        assert_eq!(lab.stats.remote_players.errors, 1);
    }
    let owner = lab.peers.get_mut(&first.address).unwrap();
    owner
        .pawn_character_state
        .as_mut()
        .unwrap()
        .remove(&unknown);
    let now = now + REMOTE_VITALS_INTERVAL;
    let seen = settle(&mut lab, &mut [&mut second], now).remove(0);
    assert_eq!(vitals(&seen), [BTreeMap::from([hungry])]);
}

#[test]
fn a_nearly_full_ring_takes_turns_between_players_and_kinds_of_update() {
    let mut lab = shown_lab();
    let mut now = Instant::now();
    let mut players = [1, 2, 3].map(|connection| join(&mut lab, connection));
    let [first, second, viewer] = &mut players;
    finalise(&mut lab, &[&mut *first, &mut *second, &mut *viewer]);
    settle(
        &mut lab,
        &mut [&mut *first, &mut *second, &mut *viewer],
        now,
    );
    let mut served = Vec::new();
    for step in 1..=8_u8 {
        now += Duration::from_secs(1);
        let at = [f32::from(step) * 10.0, 0.0, 300.0];
        for player in [&mut *first, &mut *second] {
            let field = authored_move(f32::from(step), at, Some(1));
            move_at(
                &mut lab,
                &player.socket,
                &mut player.client,
                Some(field),
                now,
            );
            let entry = lab.peers.get_mut(&player.address).unwrap();
            let values = entry.pawn_character_state.get_or_insert_default();
            values.insert(state::HEALTH, RepValue::Int(i32::from(step)));
        }
        // Unanswered packets leave room for one more update.
        loop {
            let entry = lab.peers.get_mut(&viewer.address).unwrap();
            let sent = entry.peer.sequencer().notify().sent_records().len();
            if (sent + 1) * 2 > entry.peer.config().sent_capacity {
                break;
            }
            let filler = entry.peer.ack_packet().unwrap();
            assert!(lab.send(&filler, viewer.address));
        }
        lab.replicate_remote_players(now);
        let shown = &lab.peers[&viewer.address].remote_players;
        for owner in [1, 2] {
            let times = [shown[&owner].movement_at, shown[&owner].vitals_at];
            let sent = times.map(|at| at == Some(now));
            served.extend(sent[0].then_some((owner, "movement")));
            served.extend(sent[1].then_some((owner, "vitals")));
        }
        deliver_bunches(&mut lab, &viewer.socket, &mut viewer.client, |_| true);
    }
    assert_eq!(served.len(), 8, "one update fits each time");
    // In each round of four updates everyone's movement and vitals went out once.
    for round in served.chunks(4) {
        assert_eq!(BTreeSet::from_iter(round).len(), 4, "{served:?}");
    }
}

#[test]
fn a_leaving_player_is_closed_and_a_later_one_is_shown() {
    let mut lab = shown_lab();
    let now = Instant::now();
    let mut first = join(&mut lab, 1);
    let mut second = join(&mut lab, 2);
    finalise(&mut lab, &[&mut first, &mut second]);
    settle(&mut lab, &mut [&mut first, &mut second], now);
    let open: Vec<u32> = lab.peers[&second.address].remote_players[&1]
        .channels()
        .into_iter()
        .flatten()
        .collect();
    let gone = lab.peers[&first.address].connected_player.as_ref().unwrap();
    let gone = gone.index;
    let keyed = lab.guid_cache.keyed_count();
    let components = lab.peers[&second.address].remote_players[&1]
        .components
        .clone();
    let viewer = second.address;
    let tracked = |lab: &PeerLab| lab.peers[&viewer].exports.tracked_count();
    let exported = tracked(&lab);
    assert!(!components.is_empty());
    lab.remove_peer(first.address).unwrap();
    assert!(lab.guid_cache.keyed_count() < keyed);

    // The pawn's close is lost once and repaired by the reliable layer; the
    // PlayerState it names stays open until that is ACKed.
    let closed = |bunches: &[Bunch]| -> Vec<u32> {
        let closes = bunches.iter().filter(|bunch| bunch.header.close);
        closes.map(|bunch| bunch.header.channel_index).collect()
    };
    let lost = pass(&mut lab, &mut second, now, false);
    assert_eq!(closed(&lost), open[..1]);
    lab.replicate_remote_players(now);
    let entry = lab.peers.get_mut(&second.address).unwrap();
    let repair = entry.peer.ack_packet().unwrap();
    assert!(lab.send(&repair, second.address));
    let repaired = settle(&mut lab, &mut [&mut second], now).remove(0);
    assert_eq!(closed(&repaired), open, "the pawn, then its PlayerState");
    assert_eq!(lab.stats.remote_players.channels_closed, 2);
    let entry = &lab.peers[&second.address];
    assert!(entry.remote_players.is_empty());
    assert_eq!(tracked(&lab), exported - components.len());
    assert!(!entry.connected_players_sent.contains(&gone));
    assert!(open.iter().all(|c| !entry.peer.has_actor_channel(*c)));

    let mut third = join(&mut lab, 3);
    finalise(&mut lab, &[&mut second, &mut third]);
    settle(&mut lab, &mut [&mut second, &mut third], now);
    assert_eq!(lab.stats.remote_players.pawns_opened, 4);
    assert_eq!(lab.stats.remote_players.errors, 0);
    for (viewer, other) in [(&second, 3), (&third, 2)] {
        let shown: Vec<u32> = lab.peers[&viewer.address]
            .remote_players
            .keys()
            .copied()
            .collect();
        assert_eq!(shown, [other]);
    }
}

#[test]
fn showing_players_needs_their_opens_and_moves_before_admission() {
    let mut lab = record_lab(true);
    assert!(lab.enable_remote_player_pawns().is_err(), "no moves");
    lab.enable_pawn_move_acks().unwrap();
    lab.enable_remote_player_pawns().unwrap();
    assert!(lab.disable_pawn_move_acks().is_err());
    let mut lab = moving_lab(true);
    let _player = join(&mut lab, 1);
    assert!(lab.enable_remote_player_pawns().is_err(), "a peer exists");
    assert!(!lab.has_remote_player_pawns());
}
