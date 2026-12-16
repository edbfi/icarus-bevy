use anyhow::Context;
use serde::Serialize;

use crate::experimental::prospect_info::{
    SavedContainerManager, saved_container_manager, saved_inventory_containers, saved_struct_array,
    saved_struct_array_header,
};
use crate::experimental::restore_rules::DynamicItemPropertyKind;
use crate::experimental::tagged::{TagKind, TagProfile, is_name, read_framed_header};
use crate::experimental::typed_value::{Scalar, TypedProperty, TypedTree, Value};
use crate::import_candidate::{DecodedImportCandidate, DecodedRecorder};

use super::{CONTAINER_MANAGER, ContainerTopology};

const CHARACTER: &str = "/Script/Icarus.PlayerStateRecorderComponent";
const PROFILE: TagProfile = TagProfile::MemoryArchive522;
const LINKED_INVENTORY: DynamicItemPropertyKind =
    DynamicItemPropertyKind::InventoryContainerLinkedInventoryId;

/// Counts of saved item records, plus scopes whose items could not be assessed.
/// Items without a property-13 entry do not contribute to the counts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ContainerLinkPlan {
    /// The explicit property-13 value was -1.
    pub no_link: usize,
    /// The value identified a saved entry within the single manager's list.
    pub occupied: usize,
    /// The value fell within that list at an omitted position.
    pub unoccupied: usize,
    /// The value was nonnegative and beyond that list.
    pub out_of_range: usize,
    /// The item's property-13 data or the nonnegative target could not be qualified.
    pub unknown_items: usize,
    /// The recorder or its saved inventory array could not be assessed.
    pub unknown_recorders: usize,
    /// The inventory's slots could not be assessed.
    pub unknown_inventories: usize,
}

/// A saved C026 item occurrence. Ordinals describe array order, independent
/// of InventoryID and Location.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CharacterContainerLink {
    pub recorder_index: usize,
    pub inventory_ordinal: usize,
    pub slot_ordinal: usize,
    pub target: CharacterContainerTarget,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CharacterContainerTarget {
    Omitted,
    ExplicitNoLink,
    Linked {
        manager_index: usize,
        inventory_index: i32,
        container_ordinal: usize,
    },
}

/// Structural links within a single saved prospect. No live owner is inferred.
pub struct PreparedCharacterContainerLinks<'a> {
    source: &'a DecodedImportCandidate,
    manager: Option<SavedContainerManager>,
    items: Vec<CharacterContainerLink>,
}

impl PreparedCharacterContainerLinks<'_> {
    pub fn source(&self) -> &DecodedImportCandidate {
        self.source
    }

    /// Present only when an item references a container. Use the linked
    /// container ordinal to index the saved entries, even for sparse lists.
    pub fn manager(&self) -> Option<&SavedContainerManager> {
        self.manager.as_ref()
    }

    pub fn items(&self) -> &[CharacterContainerLink] {
        &self.items
    }
}

impl DecodedImportCandidate {
    /// Resolve explicit property 13 against sparse C016 positions (F-651,
    /// F-1066). Require distinct targets for this projection only.
    pub fn prepare_character_container_links(
        &self,
    ) -> anyhow::Result<PreparedCharacterContainerLinks<'_>> {
        let mut items = Vec::new();
        let mut manager = None;
        for (recorder_index, inventories) in character_inventories(self.recorders()) {
            let inventories = inventories.context("unreadable character inventories")?;
            for (inventory_ordinal, inventory) in inventories.iter().enumerate() {
                let slots = slots(inventory).context("unreadable character slots")?;
                for (slot_ordinal, item) in slots.iter().enumerate() {
                    items.push(CharacterContainerLink {
                        recorder_index,
                        inventory_ordinal,
                        slot_ordinal,
                        target: resolve(item, self.recorders(), &mut manager)?,
                    });
                }
            }
        }
        Ok(PreparedCharacterContainerLinks {
            source: self,
            manager: manager.map(|m| m.saved),
            items,
        })
    }
}

struct Manager {
    index: usize,
    topology: ContainerTopology,
    saved: SavedContainerManager,
}

fn resolve(
    item: &TypedTree,
    recorders: &[DecodedRecorder],
    manager: &mut Option<Manager>,
) -> anyhow::Result<CharacterContainerTarget> {
    let inventory_index = match associated_position(item, Some(0)) {
        Ok(None) => return Ok(CharacterContainerTarget::Omitted),
        Ok(Some(-1)) => return Ok(CharacterContainerTarget::ExplicitNoLink),
        Ok(Some(index)) if index >= 0 => index,
        _ => anyhow::bail!("invalid character container selector"),
    };
    if manager.is_none() {
        *manager = single_manager(recorders);
    }
    let manager = manager
        .as_mut()
        .context("expected one readable container manager")?;
    // Removing the position also rejects a second claim.
    let container_ordinal = manager
        .topology
        .occupied
        .remove(&inventory_index)
        .context("missing or repeated container target")?;
    Ok(CharacterContainerTarget::Linked {
        manager_index: manager.index,
        inventory_index,
        container_ordinal,
    })
}

fn single_manager(recorders: &[DecodedRecorder]) -> Option<Manager> {
    let mut managers = recorders.iter().filter(|recorder| {
        recorder.decision().retained && is_name(recorder.class_units(), CONTAINER_MANAGER)
    });
    let manager = managers.next()?;
    if managers.next().is_some() {
        return None;
    }
    // Staging guarantees unique index-zero top-level fields. The general
    // reader alone does not qualify nested inventory and slot headers.
    let tree = &manager.typing().lossless()?.0.tree;
    let topology = ContainerTopology::from_tree(tree)?;
    for container in saved_inventory_containers(tree).ok()? {
        unique_property(container, "InventoryInfo").ok()??;
        unique_property(container, "bInventoryWantsTick").ok()?;
        if let Some(data) = unique_property(container, "InventorySaveData").ok()? {
            let Value::TaggedStruct { type_name, tree } = &data.value else {
                return None;
            };
            if !is_name(type_name, "InventorySaveData") {
                return None;
            }
            for item in slots(tree)? {
                qualify_item(item).ok()?;
            }
        }
    }
    Some(Manager {
        index: manager.source_index(),
        topology,
        saved: saved_container_manager(tree).ok()?,
    })
}

// saved_item reads the first match, so check the fields it consumes before
// exposing the manager. Do not prescribe release-specific metadata type names.
fn qualify_item(item: &TypedTree) -> Result<(), ()> {
    for field in [
        "Location",
        "ItemStaticData",
        "ItemGuid",
        "ItemOwnerLookupId",
    ] {
        unique_property(item, field)?;
    }
    for (name, fields) in [
        ("DynamicData", &["Index", "Value"][..]),
        ("AdditionalStats", &["Index", "Name", "Value"]),
        ("Alterations", &["Name"]),
        ("LivingItemSlots", &[]),
    ] {
        let Some(property) = unique_property(item, name)? else {
            continue;
        };
        let (_, entries) = saved_struct_array_header(property, name).map_err(|_| ())?;
        for entry in entries {
            for field in fields {
                unique_property(entry, field)?;
            }
        }
    }
    Ok(())
}

fn character_inventories(
    recorders: &[DecodedRecorder],
) -> impl Iterator<Item = (usize, Option<&[TypedTree]>)> {
    recorders.iter().filter_map(|recorder| {
        if !recorder.decision().retained || !is_name(recorder.class_units(), CHARACTER) {
            return None;
        }
        let inventories = recorder.typing().lossless().and_then(|(typed, _)| {
            struct_elements(&typed.tree, "SavedInventories", "InventorySaveData").ok()
        });
        Some((recorder.source_index(), inventories))
    })
}

fn slots(inventory: &TypedTree) -> Option<&[TypedTree]> {
    struct_elements(inventory, "Slots", "InventorySlotSaveData").ok()
}

pub(super) fn assess(
    recorders: &[DecodedRecorder],
    topology: Option<&ContainerTopology>,
) -> Option<ContainerLinkPlan> {
    let mut assessment = None;
    for (_, inventories) in character_inventories(recorders) {
        let plan = assessment.get_or_insert_with(ContainerLinkPlan::default);
        let Some(inventories) = inventories else {
            plan.unknown_recorders += 1;
            continue;
        };
        for inventory in inventories {
            let Some(items) = slots(inventory) else {
                plan.unknown_inventories += 1;
                continue;
            };
            for item in items {
                match (associated_position(item, None), topology) {
                    (Ok(None), _) => {}
                    (Ok(Some(-1)), _) => plan.no_link += 1,
                    (Ok(Some(position)), Some(topology)) if position >= 0 => {
                        if position >= topology.length {
                            plan.out_of_range += 1;
                        } else if topology.occupied.contains_key(&position) {
                            plan.occupied += 1;
                        } else {
                            plan.unoccupied += 1;
                        }
                    }
                    _ => plan.unknown_items += 1,
                }
            }
        }
    }
    assessment
}

fn associated_position(item: &TypedTree, default_index: Option<i32>) -> Result<Option<i32>, ()> {
    let mut position = None;
    for entry in struct_elements(item, "DynamicData", "InventorySlotDynamicData")? {
        // The diagnostic requires an explicit index. Preparation follows
        // saved_item's zero default, which cannot designate a container.
        let index = saved_int(entry, "Index")?.or(default_index).ok_or(())?;
        if DynamicItemPropertyKind::from_saved_index(index) == Some(LINKED_INVENTORY) {
            // The restore reader narrows to a byte. Only a single explicit
            // selector 13 is qualified for this observation.
            if index != LINKED_INVENTORY as i32 || position.is_some() {
                return Err(());
            }
            position = Some(saved_int(entry, "Value")?.ok_or(())?);
        }
    }
    Ok(position)
}

fn unique_property<'a>(tree: &'a TypedTree, name: &str) -> Result<Option<&'a TypedProperty>, ()> {
    let mut matching = tree
        .properties
        .iter()
        .filter(|property| is_name(&property.name, name));
    let property = matching.next();
    if matching.next().is_some()
        || property.is_some_and(|p| {
            !read_framed_header(&p.header, PROFILE).is_ok_and(|header| header.index == 0)
        })
    {
        return Err(());
    }
    Ok(property)
}

pub(super) fn saved_int(tree: &TypedTree, name: &str) -> Result<Option<i32>, ()> {
    let Some(property) = unique_property(tree, name)? else {
        return Ok(None);
    };
    match (property.kind, &property.value) {
        (TagKind::Int, Value::Scalar(Scalar::Int(value))) => Ok(Some(*value)),
        _ => Err(()),
    }
}

/// Borrow only the arrays on the path to the item link. The general save
/// readers accept a typed array by name without qualifying its shared header.
fn struct_elements<'a>(
    tree: &'a TypedTree,
    name: &str,
    element_type: &str,
) -> Result<&'a [TypedTree], ()> {
    let Some(property) = unique_property(tree, name)? else {
        return Ok(&[]);
    };
    saved_struct_array(property, name, element_type)
        .map(|(_, elements)| elements)
        .map_err(|_| ())
}
