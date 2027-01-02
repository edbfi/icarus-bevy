//! Candidate first open for a fixed, independently placed door (F-1748).
//! The operator supplies the association between the three row identities.
//! No stock-client prompt or behaviour assignment has been verified.
use anyhow::{Context, Result};
use std::collections::BTreeMap;

use super::{
    actor_open::{
        Block, BlockContent, BlockProperties, ComponentActorOpen, OpenComponent, OpenSubobject,
        Reference, compose_oriented_open,
    },
    archive::ByteOrder,
    release::{ReleaseProfile, ReleaseSubobject, session_segments},
    rep_layout::{
        RepCommand, RepValue, RowHandle, actor_component_rep_layout, bp_door_rep_layout,
        interactable_behaviour_rep_layout, trait_component_rep_layout,
    },
    session_open::{ActorKey, ConnectionExports, NetGuidCache, PathSegment},
};
use crate::simulation::DoorState;

const WORLD_PRESS: u32 = 1;
const PLACED_CONTEXT: u32 = 5;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DoorPlan {
    pub open: ComponentActorOpen,
    pub primitive: ReleaseSubobject,
    pub rotation: Option<super::actor_channel::CompressedRotator>,
}

#[derive(Clone, Copy)]
pub(crate) struct DoorRows {
    pub item: u16,
    pub interactable: u8,
    pub interaction: u8,
}

fn block(
    layout: Vec<RepCommand>,
    values: &[(u32, RepValue)],
    references: &[(u32, Reference)],
) -> Block {
    Block::Composed(BlockProperties {
        layout,
        values: values.iter().cloned().collect(),
        references: references.iter().cloned().collect(),
        fields: Vec::new(),
        field_bound: 0,
    })
}

impl DoorPlan {
    pub fn new(
        profile: &ReleaseProfile,
        id: u64,
        location: [f32; 3],
        level: &[PathSegment],
        rows: DoorRows,
        yaw: u16,
    ) -> Result<Self> {
        let door = profile
            .door
            .as_ref()
            .context("shared door requires release section [door]")?;
        door.validate_tables(&profile.row_handles)?;
        let component = |part: &ReleaseSubobject, block: Block| OpenComponent {
            name: part.name.clone(),
            checksum: part.checksum,
            block: Some(block),
        };
        let active = (2, RepValue::Bool(true));
        let mut layout = bp_door_rep_layout(profile.tags.tag_encoding());
        profile.apply_row_handle_profile(&mut layout)?;
        let mut trait_layout = trait_component_rep_layout();
        profile.apply_row_handle_profile(&mut trait_layout)?;
        let row = RowHandle {
            table_index: door.interactable_table,
            row_index: Some(rows.interactable.into()),
        };
        let open = ComponentActorOpen {
            key: ActorKey::World(id),
            archetype: session_segments(&door.archetype),
            level: level.to_vec(),
            location: Some(location),
            layout,
            references: BTreeMap::from([
                (16, Reference::Component(0)),
                (17, Reference::Component(1)),
            ]),
            values: BTreeMap::from([
                (5, RepValue::Byte(1)),
                (14, RepValue::Byte(3)),
                (20, RepValue::UInt16(rows.item)),
                (40, RepValue::Enum(PLACED_CONTEXT)),
            ]),
            components: vec![
                component(&door.stat_container, BlockContent::create_only().into()),
                component(&door.actor_state, BlockContent::create_only().into()),
                component(
                    &door.shelter,
                    block(
                        actor_component_rep_layout(),
                        std::slice::from_ref(&active),
                        &[],
                    ),
                ),
            ],
            subobjects: vec![
                OpenSubobject {
                    class: session_segments(&door.interaction_class),
                    block: block(trait_layout, &[active, (3, RepValue::RowHandle(row))], &[]),
                },
                // One press offer, index zero, no required tag. The last two
                // values are omitted against their predicted defaults.
                OpenSubobject {
                    class: session_segments(&door.behaviour_class),
                    block: block(
                        interactable_behaviour_rep_layout(),
                        &[
                            (4, RepValue::Enum(WORLD_PRESS)),
                            (7, RepValue::Byte(rows.interaction)),
                        ],
                        &[(3, Reference::EarlierSubobject(0))],
                    ),
                },
            ],
            engine_net_version: profile.engine_network_version,
        };
        Ok(Self {
            open,
            primitive: door.primitive.clone(),
            rotation: (yaw != 0)
                .then(|| super::actor_channel::CompressedRotator::from_degrees(0., yaw.into(), 0.))
                .transpose()?,
        })
    }

    pub fn at_state(&self, state: DoorState) -> ComponentActorOpen {
        let mut open = self.open.clone();
        // Include the current value even on a closed initial channel.
        open.values.insert(51, wire_state(state));
        open
    }

    pub fn export_bits(&self, channel: u32) -> Result<usize> {
        let mut bits = 0;
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let (composed, _) = compose_oriented_open(
                &mut NetGuidCache::for_packet_budget(),
                &mut ConnectionExports::new(),
                &self.at_state(DoorState::Closed),
                channel,
                order,
                self.rotation,
            )?;
            let prefix = composed.exports.context("cold door open lacks exports")?;
            bits = bits.max(prefix.bit_len());
        }
        Ok(bits)
    }
}

pub(super) fn wire_state(state: DoorState) -> RepValue {
    RepValue::Byte(match state {
        DoorState::Closed => 0,
        DoorState::OpenA => 1,
        DoorState::OpenB => 2,
    })
}

pub(super) fn update(
    plan: &DoorPlan,
    value: RepValue,
    order: ByteOrder,
) -> Result<super::packet::Payload> {
    use super::{
        actor_channel::{ActorBunchBody, BlockTarget, ContentBlock, encode_actor_bunch_body},
        rep_layout::{PropertyStream, RepLayoutCodec, encode_rep_properties},
        session_open::{actor_codec, entry},
    };
    let codec = RepLayoutCodec {
        actor: actor_codec(plan.open.engine_net_version, order),
        checksums: false,
        limits: Default::default(),
    };
    let stream = PropertyStream {
        entries: vec![entry(51, value)],
        terminator_checksum: None,
    };
    let block = ContentBlock {
        has_rep_layout: true,
        target: BlockTarget::Actor,
        payload: encode_rep_properties(&stream, &plan.open.layout, &codec)?,
    };
    encode_actor_bunch_body(
        &ActorBunchBody {
            spawn: None,
            blocks: vec![block],
        },
        &codec.actor,
    )
}

#[test]
fn door_behaviour_must_reference_an_earlier_block_before_guid_assignment() {
    let profile = ReleaseProfile::parse(include_str!("../../config/release.toml")).unwrap();
    let level = super::session_open::map_level_chain("/Authored/Maps/Workshop").unwrap();
    let mut open = DoorPlan::new(
        &profile,
        1,
        [0.; 3],
        &level,
        DoorRows {
            item: 1,
            interactable: 1,
            interaction: 1,
        },
        0,
    )
    .unwrap()
    .at_state(DoorState::Closed);
    let Block::Composed(behaviour) = &mut open.subobjects[1].block else {
        panic!()
    };
    behaviour
        .references
        .insert(3, Reference::EarlierSubobject(1));
    let mut cache = NetGuidCache::new();
    assert!(
        super::actor_open::compose_component_actor_open(
            &mut cache,
            &mut ConnectionExports::new(),
            &open,
            10,
            ByteOrder::Little,
        )
        .is_err()
    );
    assert_eq!(cache.keyed_count(), 0);
    assert_eq!(cache.static_count(), 0);
}

#[test]
fn door_table_indices_follow_the_release_widths_and_wire_profile() {
    let source = include_str!("../../config/release.toml");
    for (old, new) in [
        ("item_table = 137", "item_table = 125"),
        ("interactable_table = 254", "interactable_table = 297"),
        ("interaction_table = 125", "interaction_table = 254"),
        ("interaction_table = 125", "interaction_table = 137"),
    ] {
        assert!(ReleaseProfile::parse(&source.replace(old, new)).is_err());
    }
    let profile = ReleaseProfile::parse(
        &source
            .replace("interactable_table = 254", "interactable_table = 125")
            .replace("interaction_table = 125", "interaction_table = 254"),
    )
    .unwrap();
    let level = super::session_open::map_level_chain("/Authored/Maps/Workshop").unwrap();
    let plan = DoorPlan::new(
        &profile,
        1,
        [0.; 3],
        &level,
        DoorRows {
            item: 1,
            interactable: 1,
            interaction: 1,
        },
        0,
    )
    .unwrap();
    let Block::Composed(properties) = &plan.open.subobjects[0].block else {
        panic!()
    };
    assert_eq!(
        properties.values[&3],
        RepValue::RowHandle(RowHandle {
            table_index: 125,
            row_index: Some(1)
        })
    );
}
