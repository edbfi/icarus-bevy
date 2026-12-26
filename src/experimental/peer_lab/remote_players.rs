//! EXPERIMENTAL, default off (`network.remote_player_pawns`): each
//! finalised player's PlayerState and pawn opened on every other finalised
//! player's connection, moved with the owner's accepted locations (F-1128)
//! and closed when the owner leaves.
//!
//! The opens carry what F-1557 finds has no owner-only audience: the
//! PlayerState identity with the owner's published character, the pawn's
//! tags, UID and character state, and `ReplicatedMovement`. Character state
//! that changes later follows once the owner's own update carried it. Left
//! out on purpose are the PlayerController references (never open on
//! another connection), the user profile, stats, the frozen-movement flag
//! and all inventory contents.
//!
//! Limits: movement carries no velocity, movement mode, crouch or movement
//! base, and a move on a base is not relayed because it is never accepted
//! as a world location. Every player sees every other one, whatever the
//! distance. Loopback tests show the bytes and their order only, not that a
//! stock client renders them.
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddrV4;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::super::{
    control_messages::ArchiveText,
    packet::Payload,
    packet_lab::ActorOpenSent,
    pawn_open::{
        RemotePawnState, compose_remote_pawn_movement_update, compose_remote_pawn_open,
        remote_pawn_movement,
    },
    pawn_restore::compose_character_state_update,
    profile_exchange,
    rep_layout::{RepMovement, RepValue},
    session_open::{
        ComposedActorOpen, ConnectionExports, PlayerStateOpenState,
        compose_remote_player_state_open, replicated_unique_net_id,
    },
};
use super::{
    ClientLoginState, PeerEntry, PeerLab, bump, commit_exports, login_user_id, pawn_key,
    transport_capacity_can_drain,
};

/// Authored: the shortest time between two movement updates of one player to
/// one other player. A lost update is repaired by the next one.
pub const REMOTE_MOVEMENT_INTERVAL: Duration = Duration::from_millis(50);

/// Authored: the shortest time between two character state updates of one
/// player to one other player, so that changes in between go out as one.
pub const REMOTE_VITALS_INTERVAL: Duration = Duration::from_millis(250);

/// `EChannelCloseReason::Destroyed`: the owner left.
const CLOSE_DESTROYED: u32 = 0;

/// First handle of the character profile and of `PlayerCharacterID` in the
/// PlayerState, as their owner's updates write them.
const PS_CHARACTER_HANDLE: u32 = 33;
const PS_CHARACTER_ID_HANDLE: u32 = 77;

/// What the server sent about other players ([`PeerLab::enable_remote_player_pawns`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RemotePlayerCounts {
    pub player_states_opened: u64,
    pub pawns_opened: u64,
    /// Reliable updates of changed character state.
    pub vitals_sent: u64,
    pub movements_sent: u64,
    /// Newest movement updates reported lost, which are sent again. An update
    /// already followed by a newer one is not counted.
    pub movements_lost: u64,
    pub channels_closed: u64,
    /// Opens given up on, and updates or closes that could not be framed.
    pub errors: u64,
}

/// One other player as this connection has them.
#[derive(Debug, Default)]
pub(super) struct RemotePlayer {
    player_state: Option<u32>,
    pawn: Option<u32>,
    /// The pawn's component GUIDs, tracked as exports until it is closed.
    pub(super) components: Vec<u32>,
    /// An open can never be sent; nothing more is opened for this player.
    failed: bool,
    /// The client has ACKed both opens, so a record may name them.
    pub(super) settled: bool,
    /// The character state sent so far, by handle.
    character_state: BTreeMap<u32, RepValue>,
    /// The GUID of the pawn's character-state component, from its open.
    character_state_guid: Option<u32>,
    /// When a character state update was last sent or refused.
    pub(super) vitals_at: Option<Instant>,
    /// The movement the client was last sent and has not reported lost.
    movement: Option<RepMovement>,
    /// The packet of the newest movement update, until it is ACKed or lost.
    movement_packet: Option<u32>,
    pub(super) movement_at: Option<Instant>,
}

impl RemotePlayer {
    /// The pawn's and the PlayerState's channel, in closing order.
    pub(super) fn channels(&self) -> [Option<u32>; 2] {
        [self.pawn, self.player_state]
    }

    /// `channel`, if it was one of this player's, is closed and its index free
    /// for another actor. Returns whether neither actor is left.
    pub(super) fn released(&mut self, channel: u32, exports: &mut ConnectionExports) -> bool {
        let had = self.channels().contains(&Some(channel));
        if self.pawn == Some(channel) {
            exports.forget(&std::mem::take(&mut self.components));
        }
        self.pawn = self.pawn.filter(|open| *open != channel);
        self.player_state = self.player_state.filter(|open| *open != channel);
        had && self.channels() == [None, None]
    }

    pub(super) fn acked(&mut self, packet: u32) {
        if self.movement_packet == Some(packet) {
            self.movement_packet = None;
        }
    }

    /// Whether the lost `packet` carried this player's newest movement, which
    /// is then due again.
    pub(super) fn naked(&mut self, packet: u32) -> bool {
        let lost = self.movement_packet == Some(packet);
        if lost {
            self.movement_packet = None;
            self.movement = None;
        }
        lost
    }
}

impl PeerEntry {
    /// Note which other players' opens the client has now ACKed in full.
    /// Returns whether any was new.
    pub(super) fn settle_remote_players(&mut self) -> bool {
        let peer = &self.peer;
        let mut any = false;
        for remote in self.remote_players.values_mut() {
            if !remote.settled
                && remote
                    .channels()
                    .into_iter()
                    .all(|channel| channel.is_some_and(|c| peer.actor_channel_settled(c)))
            {
                remote.settled = true;
                any = true;
            }
        }
        any
    }
}

/// Half the sent ring stays free for the connection's own traffic.
fn has_room(entry: &PeerEntry) -> bool {
    let sent = entry.peer.sequencer().notify().sent_records().len();
    sent * 2 <= entry.peer.config().sent_capacity
}

impl PeerLab {
    /// Show every finalised player to every other one (module docs). Needs the
    /// PlayerState and pawn opens and decoded moves, before any peer exists;
    /// the private leave proof refuses it.
    pub fn enable_remote_player_pawns(&mut self) -> Result<()> {
        ensure!(
            self.peers.is_empty() && self.peak_peers == 0,
            "remote player pawns are configured before admission"
        );
        ensure!(
            self.pawn_open.is_some() && self.player_state_open.is_some(),
            "remote player pawns need the pawn and PlayerState opens"
        );
        ensure!(
            self.pawn_move_acks,
            "remote player pawns need decoded pawn moves"
        );
        ensure!(
            self.private_leave_proof.is_none(),
            "the private leave proof refuses remote player pawns"
        );
        self.remote_player_pawns = true;
        Ok(())
    }

    /// Whether players are shown to each other.
    pub fn has_remote_player_pawns(&self) -> bool {
        self.remote_player_pawns
    }

    fn pawn_is_open(&self, entry: &PeerEntry) -> bool {
        self.pawn_open
            .as_ref()
            .is_some_and(|(_, channel, _)| entry.has_open_pawn(*channel))
    }

    /// The player's own join is over: only then is their UID final, and only
    /// then do they show to, or see, anyone.
    pub(super) fn remote_ready(&self, entry: &PeerEntry) -> bool {
        entry.controller_leave.is_none() && self.joined_pawn(entry)
    }

    /// A staged leave stops replication before the pawn departs.
    pub(super) fn joined_pawn(&self, entry: &PeerEntry) -> bool {
        entry.connection_id.is_some()
            && entry.admission.state == ClientLoginState::Joined
            && entry.profiles.finalised
            && entry.pending_pawn_restore.is_none()
            && entry
                .initial_opens
                .as_ref()
                .is_none_or(|pending| pending.remaining.is_empty())
            && self.pawn_is_open(entry)
    }

    /// Where the player stands and faces: the last accepted move, else where
    /// their pawn opened.
    fn remote_pose(&self, entry: &PeerEntry) -> Option<([f32; 3], f32)> {
        let accepted = entry
            .pawn_moves
            .location
            .map(|(location, _)| location.map(|component| component as f32));
        let location = accepted
            .or_else(|| entry.placement.map(|placement| placement.location))
            .or_else(|| {
                self.player_controller_open
                    .as_ref()
                    .map(|plan| plan.spawn_location)
            })?;
        let placed = entry.placement.and_then(|placement| placement.yaw);
        Some((location, entry.pawn_moves.yaw.or(placed).unwrap_or(0.0)))
    }

    /// One pass per poll: close players who left, open at most one more player
    /// per connection, then send the vitals and movement that are due.
    pub(super) fn replicate_remote_players(&mut self, now: Instant) {
        if !self.remote_player_pawns {
            return;
        }
        let present: BTreeSet<u32> = self
            .peers
            .values()
            .filter(|entry| self.pawn_is_open(entry))
            .filter_map(|entry| entry.connection_id)
            .collect();
        let ready: Vec<(u32, SocketAddrV4)> = self
            .peers
            .iter()
            .filter(|(_, entry)| self.remote_ready(entry))
            .filter_map(|(address, entry)| Some((entry.connection_id?, *address)))
            .collect();
        let viewers: Vec<SocketAddrV4> = self.peers.keys().copied().collect();
        for viewer in viewers {
            // A departed player's UID is free again, so nobody new is opened
            // while a body may still carry it here.
            if self.close_departed_players(viewer, &present)
                && ready.iter().any(|(_, address)| *address == viewer)
            {
                self.open_next_remote_player(viewer, &ready);
            }
            if ready.iter().any(|(_, address)| *address == viewer) {
                // With little room only the first pass sends, so the kind
                // sent less recently goes first.
                let latest = |at: fn(&RemotePlayer) -> Option<Instant>| {
                    let remotes = self.peers.get(&viewer).map(|entry| &entry.remote_players);
                    remotes.and_then(|remotes| remotes.values().filter_map(at).max())
                };
                if latest(|remote| remote.vitals_at) <= latest(|remote| remote.movement_at) {
                    self.send_remote_vitals(viewer, &ready, now);
                    self.send_remote_movement(viewer, &ready, now);
                } else {
                    self.send_remote_movement(viewer, &ready, now);
                    self.send_remote_vitals(viewer, &ready, now);
                }
            }
        }
    }

    /// Close each departed player's pawn and, once the client has ACKed that,
    /// their PlayerState, which the pawn names. An entry stays until both are
    /// ACKed ([`RemotePlayer::released`]).
    /// Returns whether no departed player is left open on `viewer`.
    fn close_departed_players(&mut self, viewer: SocketAddrV4, present: &BTreeSet<u32>) -> bool {
        let Some(entry) = self.peers.get_mut(&viewer) else {
            return false;
        };
        // An owner who left before anything was opened leaves nothing to close.
        entry.remote_players.retain(|owner, remote| {
            present.contains(owner) || remote.channels().iter().any(Option::is_some)
        });
        let departed: Vec<u32> = entry
            .remote_players
            .iter()
            .filter(|(owner, _)| !present.contains(owner))
            .filter_map(|(_, remote)| remote.channels().into_iter().flatten().next())
            .collect();
        for channel in &departed {
            let Some(entry) = self.peers.get_mut(&viewer) else {
                return false;
            };
            if entry.peer.actor_channel_closing(*channel) {
                continue;
            }
            match entry.peer.reliable_actor_close(*channel, CLOSE_DESTROYED) {
                Ok(datagram) => {
                    entry.ack_pending = false;
                    bump(&mut self.stats.remote_players.channels_closed);
                    self.send(&datagram, viewer);
                }
                Err(error) if transport_capacity_can_drain(entry, &error, *channel) => {
                    return false;
                }
                Err(_) => {
                    // The client would keep a body nobody owns.
                    bump(&mut self.stats.remote_players.errors);
                    self.remove_peer(viewer);
                    bump(&mut self.stats.peers_failed);
                    return false;
                }
            }
        }
        departed.is_empty()
    }

    /// Open the first ready player `viewer` does not have yet: their
    /// PlayerState and, once the client has ACKed all of it, the pawn, which
    /// names it. Pressure leaves the rest to a later poll.
    fn open_next_remote_player(&mut self, viewer: SocketAddrV4, ready: &[(u32, SocketAddrV4)]) {
        let Some(entry) = self.peers.get(&viewer) else {
            return;
        };
        let next = ready.iter().find(|(owner, address)| {
            *address != viewer
                && self.peers.contains_key(address)
                && entry
                    .remote_players
                    .get(owner)
                    .is_none_or(|remote| !remote.failed && remote.pawn.is_none())
        });
        let Some(&(owner, owner_address)) = next else {
            return;
        };
        let state = entry
            .remote_players
            .get(&owner)
            .and_then(|remote| remote.player_state);
        match state {
            None => self.open_remote_actor(viewer, owner, owner_address, false),
            Some(state) if entry.peer.actor_channel_settled(state) => {
                self.open_remote_actor(viewer, owner, owner_address, true);
            }
            Some(_) => {}
        }
    }

    /// Open `owner`'s pawn (`pawn`) or PlayerState on `viewer`'s connection.
    /// GUID and export state is committed only once every datagram is built.
    fn open_remote_actor(
        &mut self,
        viewer: SocketAddrV4,
        owner: u32,
        owner_address: SocketAddrV4,
        pawn: bool,
    ) {
        let Some(entry) = self.peers.get(&viewer).filter(|entry| has_room(entry)) else {
            return;
        };
        let first = self
            .reserved_session_channels()
            .into_iter()
            .max()
            .map_or(2, |channel| channel + 1);
        let order = entry.peer.connection_byte_order();
        let channel = entry.peer.free_actor_channel(first);
        let mut cache = self.guid_cache.clone();
        let mut exports = entry.exports.clone();
        let composed = (|| {
            let channel = channel.context("no free actor channel for a remote player")?;
            let source = self
                .peers
                .get(&owner_address)
                .context("the remote player is gone")?;
            let (_, player_state) = source
                .controller_open_guids
                .context("no committed controller open")?;
            let mut shown = None;
            let open: ComposedActorOpen = if pawn {
                let (plan, _, content) = self.pawn_open.as_ref().context("no pawn plan")?;
                let (location, yaw) = self.remote_pose(source).context("no pawn location")?;
                let movement = remote_pawn_movement(location, yaw)?;
                let character_state = source.pawn_character_state.clone().unwrap_or_default();
                let state = RemotePawnState {
                    key: pawn_key(owner),
                    player_state,
                    location,
                    movement: movement.clone(),
                    icarus_uid: source.pawn_uid,
                    gameplay_tags: content.gameplay_tags.clone(),
                    character_state: character_state.clone(),
                };
                let (open, guids) = compose_remote_pawn_open(
                    &mut cache,
                    &mut exports,
                    plan,
                    &state,
                    channel,
                    order,
                )?;
                let component = guids.components.get(plan.actor_state).copied().flatten();
                shown = Some((movement, guids, component, character_state));
                open
            } else {
                let plan = self
                    .player_state_open
                    .as_ref()
                    .context("no PlayerState plan")?;
                let state = self.remote_player_state(source, player_state)?;
                compose_remote_player_state_open(
                    &mut cache,
                    &mut exports,
                    plan,
                    &state,
                    remote_published(source)?,
                    channel,
                    order,
                )?
            };
            Ok::<_, anyhow::Error>((open, channel, shown))
        })();
        let Some(entry) = self.peers.get_mut(&viewer) else {
            return;
        };
        let sent = composed.and_then(|(open, channel, shown)| {
            let parts: Vec<Payload> = open.exports.into_iter().collect();
            let sent: ActorOpenSent = entry
                .peer
                .reliable_actor_open_datagrams(&open.bunch, &parts)?;
            Ok((sent, channel, shown))
        });
        let (sent, channel, shown) = match sent {
            Ok(sent) => sent,
            Err(error) => {
                if channel.is_some_and(|c| transport_capacity_can_drain(entry, &error, c)) {
                    return;
                }
                bump(&mut self.stats.remote_players.errors);
                entry.remote_players.entry(owner).or_default().failed = true;
                if entry.peer.is_failed() {
                    self.remove_peer(viewer);
                    bump(&mut self.stats.peers_failed);
                }
                return;
            }
        };
        commit_exports(&mut exports, &sent);
        entry.exports = exports;
        entry.ack_pending = false;
        let remote = entry.remote_players.entry(owner).or_default();
        if let Some((movement, guids, component, character_state)) = shown {
            remote.pawn = Some(channel);
            remote.movement = Some(movement);
            remote.components = guids.components.into_iter().flatten().collect();
            remote.character_state = character_state;
            remote.character_state_guid = component;
            bump(&mut self.stats.remote_players.pawns_opened);
        } else {
            remote.player_state = Some(channel);
            bump(&mut self.stats.remote_players.player_states_opened);
        }
        self.guid_cache = cache;
        self.send_all(&sent, viewer);
    }

    fn remote_player_state(
        &self,
        source: &PeerEntry,
        player_state: u32,
    ) -> Result<PlayerStateOpenState> {
        let admission = self.config.admission.as_ref().context("no admission")?;
        let player = source.player.as_ref().context("no admitted player")?;
        let login = source.login_unique_id.as_ref().context("no login ID")?;
        Ok(PlayerStateOpenState {
            player_state,
            owner: 0,
            player_id: player.player_id,
            unique_id: replicated_unique_net_id(login, admission.indexed_subsystems),
            player_name: ArchiveText::new(&player.name_units)?,
            is_host: source.player_state_is_host,
        })
    }

    /// The players `viewer` may be told about, whoever `at` names as served
    /// longest ago first, so a full ring cannot keep skipping the same ones.
    fn waiting_players(
        &self,
        viewer: SocketAddrV4,
        ready: &[(u32, SocketAddrV4)],
        at: fn(&RemotePlayer) -> Option<Instant>,
    ) -> Vec<(u32, SocketAddrV4)> {
        let Some(entry) = self.peers.get(&viewer) else {
            return Vec::new();
        };
        let mut waiting: Vec<_> = ready
            .iter()
            .filter_map(|(owner, address)| {
                Some((at(entry.remote_players.get(owner)?), *owner, *address))
            })
            .collect();
        waiting.sort_unstable();
        let players = waiting.into_iter();
        players
            .map(|(_, owner, address)| (owner, address))
            .collect()
    }

    /// Send `viewer` what changed in every other player's character state since
    /// it was last sent. The update is reliable, and the next one waits until
    /// the pawn's channel is ACKed, so each carries the values of its moment.
    fn send_remote_vitals(
        &mut self,
        viewer: SocketAddrV4,
        ready: &[(u32, SocketAddrV4)],
        now: Instant,
    ) {
        for (owner, owner_address) in self.waiting_players(viewer, ready, |r| r.vitals_at) {
            let current = self
                .peers
                .get(&owner_address)
                .and_then(|source| source.pawn_character_state.as_ref());
            let (Some((plan, _, _)), Some(entry), Some(current)) =
                (&self.pawn_open, self.peers.get(&viewer), current)
            else {
                continue;
            };
            if !has_room(entry) {
                return;
            }
            let Some(remote) = entry.remote_players.get(&owner) else {
                continue;
            };
            let (Some(channel), Some(component)) = (remote.pawn, remote.character_state_guid)
            else {
                continue;
            };
            if remote
                .vitals_at
                .is_some_and(|at| now.saturating_duration_since(at) < REMOTE_VITALS_INTERVAL)
                || !entry.peer.actor_channel_settled(channel)
            {
                continue;
            }
            let changed: BTreeMap<u32, RepValue> = current
                .iter()
                .filter(|(handle, value)| remote.character_state.get(handle) != Some(value))
                .map(|(handle, value)| (*handle, value.clone()))
                .collect();
            if changed.is_empty() {
                continue;
            }
            let order = entry.peer.connection_byte_order();
            let composed = compose_character_state_update(plan, component, &changed, order);
            let Some(entry) = self.peers.get_mut(&viewer) else {
                return;
            };
            let sent = composed
                .and_then(|payload| entry.peer.reliable_actor_bunch_datagrams(channel, payload));
            if let Err(error) = &sent
                && transport_capacity_can_drain(entry, error, channel)
            {
                return;
            }
            // The time also paces retries after an error; only values that were
            // queued count as sent.
            if let Some(remote) = entry.remote_players.get_mut(&owner) {
                remote.vitals_at = Some(now);
                if sent.is_ok() {
                    remote.character_state.extend(changed);
                }
            }
            match sent {
                Ok(sent) => {
                    entry.ack_pending = false;
                    bump(&mut self.stats.remote_players.vitals_sent);
                    self.send_all(&sent, viewer);
                }
                Err(_) => {
                    bump(&mut self.stats.remote_players.errors);
                    if entry.peer.is_failed() {
                        self.remove_peer(viewer);
                        bump(&mut self.stats.peers_failed);
                        return;
                    }
                }
            }
        }
    }

    /// Send `viewer` every other player's changed movement: unreliable, one
    /// packet each, only once the pawn's open is ACKed; a vitals update still
    /// on its way does not hold it back.
    fn send_remote_movement(
        &mut self,
        viewer: SocketAddrV4,
        ready: &[(u32, SocketAddrV4)],
        now: Instant,
    ) {
        for (owner, owner_address) in self.waiting_players(viewer, ready, |r| r.movement_at) {
            let Some(movement) = self
                .peers
                .get(&owner_address)
                .and_then(|source| self.remote_pose(source))
                .and_then(|(location, yaw)| remote_pawn_movement(location, yaw).ok())
            else {
                continue;
            };
            let Some((plan, _, _)) = &self.pawn_open else {
                return;
            };
            let Some(entry) = self.peers.get_mut(&viewer) else {
                return;
            };
            if !has_room(entry) {
                return;
            }
            let Some(remote) = entry.remote_players.get(&owner) else {
                continue;
            };
            let Some(channel) = remote.pawn else {
                continue;
            };
            if remote.movement.as_ref() == Some(&movement)
                || remote
                    .movement_at
                    .is_some_and(|at| now.saturating_duration_since(at) < REMOTE_MOVEMENT_INTERVAL)
                || !remote.settled
            {
                continue;
            }
            let order = entry.peer.connection_byte_order();
            let sent = compose_remote_pawn_movement_update(plan, movement.clone(), order)
                .and_then(|payload| entry.peer.actor_update_datagrams(channel, payload));
            let datagrams = match sent {
                Ok(datagrams) => datagrams,
                Err(_) => {
                    bump(&mut self.stats.remote_players.errors);
                    if entry.peer.is_failed() {
                        self.remove_peer(viewer);
                        bump(&mut self.stats.peers_failed);
                        return;
                    }
                    continue;
                }
            };
            entry.ack_pending = false;
            if let Some(remote) = entry.remote_players.get_mut(&owner) {
                remote.movement = Some(movement);
                remote.movement_packet = datagrams.last().map(|(_, packet)| *packet);
                remote.movement_at = Some(now);
            }
            bump(&mut self.stats.remote_players.movements_sent);
            for (datagram, _) in datagrams {
                self.send(&datagram, viewer);
            }
        }
    }
}

/// The PlayerState values the owner's connection has received since its open
/// that other players also get: the character profile and its identity.
fn remote_published(source: &PeerEntry) -> Result<BTreeMap<u32, RepValue>> {
    let user = login_user_id(source.login_unique_id.as_ref().context("no login ID")?);
    let slot = source.profiles.character_slot.context("no profile slot")?;
    let identity = profile_exchange::player_character_id(&user, slot)?;
    let character = source.profiles.character_values.iter().cloned();
    Ok((PS_CHARACTER_HANDLE..)
        .zip(character)
        .chain((PS_CHARACTER_ID_HANDLE..).zip(identity))
        .collect())
}
