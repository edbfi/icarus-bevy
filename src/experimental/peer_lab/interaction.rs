//! Reliable survival-pawn interaction fields (F-1747, F-1748). Decoding
//! never grants gameplay authority or adds names to the package map.
use super::super::{
    actor_channel::{ActorChannelCodec, DEFAULT_GUID, read_guid_ref},
    release::ReleaseSubobject,
    rep_layout::{VectorPacking, read_field, read_vector},
    rep_rpc::FieldHeader,
};
use crate::{
    native_players::PlayerKey,
    simulation::{DomainId, DoorState},
};
use anyhow::{Context, Result, ensure};

pub(super) const USE: u32 = 73;
pub(super) const HIT: u32 = 74;

pub(super) struct Mapping {
    pub actor: u32,
    /// Last sequence of the channel open, excluding later state updates.
    pub opened_through: u32,
    pub components: Vec<u32>,
    pub primitive: ReleaseSubobject,
    /// Latest unsent state only. Dropped with the actor mapping.
    pub pending: Option<(DoorState, super::super::packet::Payload)>,
}

/// One reliable pawn stream. The target persists across presses. The first
/// press waiting for a fixed step keeps the target it saw in stream order.
#[derive(Clone, Copy, Default)]
pub(super) struct Input {
    target: Option<u32>,
    pending: Option<u32>,
}

impl Input {
    pub(super) fn receive(&mut self, request: Option<&Request>) {
        match request {
            Some(Request::Use(1)) if self.pending.is_none() => self.pending = self.target,
            Some(Request::Use(_)) => (),
            Some(Request::Hit { actor, .. }) => self.target = Some(*actor),
            _ => self.target = None,
        }
    }

    /// Drain the press even if the pawn is still waiting for activation.
    /// The hit remains usable after activation, unless the peer is leaving.
    fn take_press(&mut self, leaving: bool) -> Option<u32> {
        if leaving {
            self.target = None;
        }
        self.pending.take()
    }

    pub(super) fn close(&mut self, actor: u32) {
        self.target = self.target.filter(|id| *id != actor);
        self.pending = self.pending.filter(|id| *id != actor);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DoorPress {
    pub key: PlayerKey,
    pub epoch: u64,
    pub door: DomainId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DoorRefusal {
    TooFar,
    Obstructed,
    Supporting,
    Occupied,
    BlocksReturn,
    PlayerState,
    Storage,
    Cooldown,
    Unavailable,
}

impl DoorRefusal {
    fn record(self, fields: &mut super::PawnFieldDiagnostics) {
        super::bump(match self {
            Self::TooFar => &mut fields.door_too_far,
            Self::Obstructed => &mut fields.door_obstructed,
            Self::Supporting => &mut fields.door_supporting,
            Self::Occupied => &mut fields.door_occupied,
            Self::BlocksReturn => &mut fields.door_blocks_return,
            Self::PlayerState => &mut fields.door_player_state,
            Self::Storage => &mut fields.door_storage,
            Self::Cooldown => &mut fields.door_cooldown,
            Self::Unavailable => &mut fields.door_unavailable,
        });
    }
}

impl super::PeerEntry {
    /// A poll can run without a fixed tick. Never carry a press across
    /// the leave cutoff or replay one after a cancel or failed save.
    pub(super) fn discard_departing_input(&mut self, lifetime: &mut super::PawnFieldDiagnostics) {
        if self.door_input.take_press(true).is_some() {
            DoorRefusal::PlayerState.record(&mut self.pawn_field_diagnostics);
            DoorRefusal::PlayerState.record(lifetime);
        }
    }
}

fn resolve_press(entry: &super::PeerEntry, actor: u32) -> Result<DoorPress, DoorRefusal> {
    use DoorRefusal::{PlayerState, Unavailable};
    if entry.leave_started()
        || !entry.checkpoint_active
        || !entry.auth_accepted
        || entry.frozen_release.acked_at.is_none()
        || entry.frozen_release.failed
    {
        return Err(PlayerState);
    }
    let (&id, mapping) = entry
        .door_mappings
        .iter()
        .find(|(_, m)| m.actor == actor)
        .ok_or(Unavailable)?;
    let channel = *entry.opened_actors.get(&id).ok_or(Unavailable)?;
    if entry.pending_closes.contains_key(&id)
        || entry
            .peer
            .actor_reliable_pending_through(channel, mapping.opened_through)
    {
        return Err(Unavailable);
    }
    Ok(DoorPress {
        key: PlayerKey::new(
            entry.auth_identity.ok_or(PlayerState)?,
            entry.character_slot.ok_or(PlayerState)?,
        )
        .map_err(|_| PlayerState)?,
        epoch: entry.checkpoint_epoch.ok_or(PlayerState)?,
        door: DomainId(id),
    })
}

impl super::PeerLab {
    pub(crate) fn take_door_presses(&mut self) -> Vec<DoorPress> {
        let mut presses = Vec::new();
        for entry in self.peers.values_mut() {
            let press = entry.door_input.take_press(entry.leave_started());
            if let Some(actor) = press {
                match resolve_press(entry, actor) {
                    Ok(press) => presses.push(press),
                    Err(reason) => {
                        reason.record(&mut entry.pawn_field_diagnostics);
                        reason.record(&mut self.lifetime_pawn_fields);
                    }
                }
            }
        }
        presses.sort_unstable_by_key(|press| (press.key, press.epoch));
        presses
    }

    pub(crate) fn refuse_door_press(&mut self, epoch: u64, reason: DoorRefusal) {
        reason.record(&mut self.lifetime_pawn_fields);
        if let Some(peer) = self
            .peers
            .values_mut()
            .find(|p| p.checkpoint_epoch == Some(epoch))
        {
            reason.record(&mut peer.pawn_field_diagnostics);
        }
    }

    /// The reliable channel owns repair of its in-flight payload. Once
    /// settled, compare its last queued value with the latest domain state.
    pub(crate) fn update_door(
        &mut self,
        connection: u32,
        key: u64,
        plan: &super::super::door::DoorPlan,
        state: DoorState,
    ) {
        use super::super::door;
        let Some((&address, entry)) = self
            .peers
            .iter_mut()
            .find(|(_, e)| e.connection_id == Some(connection))
        else {
            return;
        };
        let Some(mapping) = entry.door_mappings.get_mut(&key) else {
            return;
        };
        let Some(replica) = entry.actor_properties.get(&key) else {
            return;
        };
        let value = door::wire_state(state);
        if replica.sent.get(&51) == Some(&value) || entry.pending_closes.contains_key(&key) {
            mapping.pending = None;
            return;
        }
        if mapping
            .pending
            .as_ref()
            .is_none_or(|(last, _)| *last != state)
        {
            mapping.pending = None;
            let Ok(payload) = door::update(plan, value, entry.peer.connection_byte_order()) else {
                super::bump(&mut self.stats.actor_update_errors);
                return;
            };
            mapping.pending = Some((state, payload));
        }
        self.send_door_update(address, key);
    }

    /// The fixed step can change a door even when replication skips a
    /// viewer. Discard its unsent state immediately. The reliable channel
    /// still owns anything already in flight.
    pub(crate) fn discard_unsent_door_update(&mut self, door: DomainId) {
        for entry in self.peers.values_mut() {
            if let Some(mapping) = entry.door_mappings.get_mut(&door.0) {
                mapping.pending = None;
            }
        }
    }

    /// Use any slots left after higher-priority traffic, including when
    /// that traffic already acknowledged the packet on a zero-tick poll.
    pub(super) fn retry_door_updates(&mut self) {
        let mut pending = Vec::new();
        for (&address, entry) in &self.peers {
            for (&key, mapping) in &entry.door_mappings {
                if mapping.pending.is_some() {
                    pending.push((address, key));
                }
            }
        }
        for (address, key) in pending {
            self.send_door_update(address, key);
        }
    }

    fn send_door_update(&mut self, address: std::net::SocketAddrV4, key: u64) {
        let Some(entry) = self.peers.get_mut(&address) else {
            return;
        };
        let Some(&channel) = entry.opened_actors.get(&key) else {
            return;
        };
        let notify = entry.peer.sequencer().notify();
        if entry.pending_closes.contains_key(&key)
            || !entry.peer.actor_channel_settled(channel)
            || notify.sent_records().len() == notify.sent_capacity()
        {
            return;
        }
        let Some(replica) = entry.actor_properties.get_mut(&key) else {
            return;
        };
        let Some((state, payload)) = entry
            .door_mappings
            .get_mut(&key)
            .and_then(|m| m.pending.take())
        else {
            return;
        };
        match entry.peer.reliable_actor_bunch(channel, payload) {
            Ok(bytes) => {
                replica
                    .sent
                    .insert(51, super::super::door::wire_state(state));
                entry.ack_pending = false;
                self.send(&bytes, address);
            }
            Err(_) => {
                super::bump(&mut self.stats.actor_update_errors);
                if entry.peer.is_failed() {
                    self.remove_peer(address);
                    super::bump(&mut self.stats.peers_failed);
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Request {
    Use(u8),
    ClearHit,
    OtherTarget,
    Hit {
        blocking: bool,
        actor: u32,
        component: Component,
        location_tenths: [i64; 3],
        normal_tenths: [i64; 3],
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Component {
    Null,
    Mapped(u32),
    InlinePrimitive,
    OtherName,
}

pub(super) fn decode<'a>(
    field: &FieldHeader,
    actor: &ActorChannelCodec,
    mut mappings: impl Iterator<Item = &'a Mapping>,
) -> Result<Request> {
    let mut reader = field.payload.reader();
    let present = read_field(&mut reader, 1, "interaction presence")? != 0;
    let request = match field.index {
        USE if present => {
            let action = read_field(&mut reader, 3, "interaction type")? as u8;
            ensure!((1..=4).contains(&action), "unknown interaction type");
            Request::Use(action)
        }
        HIT if !present => Request::ClearHit,
        HIT => {
            let blocking = read_field(&mut reader, 1, "blocking hit")? != 0;
            let mut codec = *actor;
            codec.limits.max_path_units = codec
                .limits
                .max_path_units
                .min(crate::native_replication::MAX_STRING_BYTES + 1);
            let target = read_guid_ref(&mut reader, &codec)?;
            let part = read_guid_ref(&mut reader, &codec)?;
            if target.guid == DEFAULT_GUID {
                ensure!(
                    target
                        .export
                        .as_ref()
                        .and_then(|e| e.path.as_ref())
                        .is_some(),
                    "missing inline actor path"
                );
            }
            let mut mapped_component = false;
            let mapping = mappings.find(|m| {
                mapped_component |= m.components.contains(&part.guid);
                m.actor == target.guid
            });
            // A well-formed hit on terrain or another actor replaces the
            // cached target. Validate all payload bits before classifying it.
            let component = match part.guid {
                0 => Component::Null,
                DEFAULT_GUID => {
                    let export = part.export.context("missing component export")?;
                    let path = export.path.context("missing component path")?;
                    if let Some(mapped) = mapping {
                        ensure!(
                            path.outer.guid == target.guid && path.outer.export.is_none(),
                            "wrong inline component outer"
                        );
                        let units = path.path.units();
                        let mut nonblank = false;
                        for c in char::decode_utf16(units.iter().copied()) {
                            let c = c?;
                            ensure!(
                                !c.is_control() && !matches!(c, '.' | '/' | '\\' | ':'),
                                "invalid inline component name"
                            );
                            nonblank |= !c.is_whitespace();
                        }
                        ensure!(nonblank, "empty inline component name");
                        if units
                            .iter()
                            .copied()
                            .eq(mapped.primitive.name.encode_utf16())
                            && export
                                .checksum
                                .is_none_or(|crc| crc == mapped.primitive.checksum)
                        {
                            Component::InlinePrimitive
                        } else {
                            Component::OtherName
                        }
                    } else {
                        // Other actors can have nested components. Only
                        // the bounded export structure is common to them.
                        Component::OtherName
                    }
                }
                guid => {
                    ensure!(
                        mapping.map_or(!mapped_component, |m| m.components.contains(&guid)),
                        "unknown door component"
                    );
                    Component::Mapped(guid)
                }
            };
            let location_tenths =
                read_vector(&mut reader, VectorPacking::NetQuantize10)?.unbiased();
            let normal_tenths = read_vector(&mut reader, VectorPacking::NetQuantize10)?.unbiased();
            if mapping.is_some() {
                Request::Hit {
                    blocking,
                    actor: target.guid,
                    component,
                    location_tenths,
                    normal_tenths,
                }
            } else {
                Request::OtherTarget
            }
        }
        _ => anyhow::bail!("missing or unknown interaction"),
    };
    ensure!(reader.at_end(), "trailing interaction bits");
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experimental::{
        archive::ByteOrder,
        packet::{BitWriter, Payload},
        session_open::actor_codec,
    };

    #[test]
    fn door_target_is_reusable_but_cannot_survive_a_miss_or_channel_close() {
        let mut input = Input::default();
        let hit = Request::Hit {
            blocking: false,
            actor: 2,
            component: Component::Null,
            location_tenths: [0; 3],
            normal_tenths: [0; 3],
        };
        input.receive(Some(&hit));
        for action in 2..=4 {
            input.receive(Some(&Request::Use(action)));
            assert_eq!(input.pending, None);
        }
        // A press rejected before activation is consumed. The cached hit
        // survives for a fresh press after activation.
        input.receive(Some(&Request::Use(1)));
        assert_eq!(input.take_press(false), Some(2));
        assert_eq!(input.take_press(false), None);
        input.receive(Some(&Request::Use(1)));
        assert_eq!(input.take_press(false), Some(2));
        assert_eq!(input.take_press(true), None);
        input.receive(Some(&Request::Use(1)));
        assert_eq!(input.take_press(false), None);
        for miss in [Some(&Request::ClearHit), Some(&Request::OtherTarget), None] {
            input.receive(Some(&hit));
            input.receive(miss);
            input.receive(Some(&Request::Use(1)));
            assert_eq!(input.pending, None);
        }
        input.receive(Some(&hit));
        input.receive(Some(&Request::Use(1)));
        input.close(4);
        assert_eq!((input.target, input.pending), (Some(2), Some(2)));
        input.close(2);
        assert_eq!((input.target, input.pending), (None, None));
    }

    fn hit(flags: Option<u8>, outer: u32, crc: u32) -> FieldHeader {
        named_hit(flags, outer, crc, b"Latch")
    }

    fn named_hit(flags: Option<u8>, outer: u32, crc: u32, name: &[u8]) -> FieldHeader {
        let mut writer = BitWriter::new();
        writer.write_bits(3, 2);
        writer.write_int_packed(256);
        if let Some(flags) = flags {
            writer.write_int_packed(1);
            writer.write_bits(flags.into(), 8);
            writer.write_int_packed(outer);
            writer.write_u32((name.len() + 1) as u32);
            writer.write_bytes(name);
            writer.write_bits(0, 8);
            if flags & 4 != 0 {
                writer.write_u32(crc);
            }
        } else {
            writer.write_int_packed(outer);
        }
        for (k, components) in [(0, [0, 2, 3]), (3, [16, 6, 16])] {
            writer.write_int_max(k, 24).unwrap();
            for c in components {
                writer.write_bits(c, k + 2);
            }
        }
        FieldHeader {
            index: HIT,
            payload: Payload::from_writer(writer),
        }
    }

    #[test]
    fn hit_requires_a_known_outer_and_counts_other_primitive_identities() {
        let map = Mapping {
            pending: None,
            actor: 256,
            opened_through: 1,
            components: vec![258],
            primitive: ReleaseSubobject {
                name: "Latch".into(),
                checksum: 42,
            },
        };
        let decode = |field: &FieldHeader| {
            decode(
                field,
                &actor_codec(17, ByteOrder::Little),
                [&map].into_iter(),
            )
        };
        for (field, component) in [
            (hit(None, 0, 0), Component::Null),
            (hit(None, 258, 0), Component::Mapped(258)),
            (hit(Some(1), 256, 0), Component::InlinePrimitive),
            (hit(Some(5), 256, 42), Component::InlinePrimitive),
            (hit(Some(3), 256, 42), Component::InlinePrimitive),
            (hit(Some(5), 256, 43), Component::OtherName),
            (
                named_hit(Some(5), 256, 42, b"Panel 2"),
                Component::OtherName,
            ),
        ] {
            assert_eq!(
                decode(&field).unwrap(),
                Request::Hit {
                    blocking: true,
                    actor: 256,
                    component,
                    location_tenths: [-2, 0, 1],
                    normal_tenths: [0, -10, 0]
                }
            );
            for n in 0..field.payload.bit_len() {
                let mut reader = field.payload.reader();
                let mut writer = BitWriter::new();
                for _ in 0..n {
                    writer.write_bit(reader.read_bit());
                }
                assert!(
                    decode(&FieldHeader {
                        index: HIT,
                        payload: Payload::from_writer(writer)
                    })
                    .is_err()
                );
            }
        }
        for field in [
            hit(None, 260, 0),
            hit(Some(1), 2, 0),
            named_hit(Some(1), 256, 42, b""),
            named_hit(Some(1), 256, 42, b"../Latch"),
            named_hit(Some(1), 256, 42, b"Bad\nName"),
            named_hit(Some(1), 256, 42, &[b'A'; 1025]),
            hit(Some(9), 256, 0),
        ] {
            assert!(decode(&field).is_err());
        }
        assert_eq!(
            super::decode(
                &hit(None, 0, 0),
                &actor_codec(17, ByteOrder::Little),
                std::iter::empty()
            )
            .unwrap(),
            Request::OtherTarget
        );
    }

    #[test]
    fn presence_and_three_bit_action_are_exact() {
        let decode = |index, value, width| {
            let mut writer = BitWriter::new();
            writer.write_bits(value, width);
            decode(
                &FieldHeader {
                    index,
                    payload: Payload::from_writer(writer),
                },
                &actor_codec(17, ByteOrder::Little),
                std::iter::empty(),
            )
        };
        assert_eq!(decode(HIT, 0, 1).unwrap(), Request::ClearHit);
        assert!(decode(USE, 0, 1).is_err());
        for action in 0..=7 {
            let bits = action * 2 + 1;
            assert_eq!(
                decode(USE, bits, 4).ok(),
                (1..=4)
                    .contains(&action)
                    .then_some(Request::Use(action as u8))
            );
            assert!(decode(USE, bits, 3).is_err());
            assert!(decode(USE, bits, 5).is_err());
        }
    }
}
