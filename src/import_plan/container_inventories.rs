//! Resolve the rows and original slots of every retained C016, including
//! containers that no character references. This creates no live inventories.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};

use super::{
    CONTAINER_MANAGER, ContainerTopology, ContentCatalog, MAX_CATALOG_REFERENCE_UNITS,
    RecorderRowScope, container_links::saved_int, valid_inventory_name,
};
use crate::{
    experimental::{
        prospect_info::{
            INVENTORY_CONTAINER_TYPE, SavedItem, saved_container_items, saved_container_wants_tick,
            saved_inventory_containers,
        },
        tagged::is_name,
        typed_value::{Scalar, TypedTree, Value},
    },
    import_candidate::DecodedImportCandidate,
    native_player_inventory::InventoryShape,
    network::{MAX_STARTING_SLOTS, check_container_item},
};

/// Use `SavedInventoryContainerData` for `inventories` and
/// `InventorySlotSaveData` for `slots`. Supply the four metadata array types.
pub use crate::native_player_inventory::CharacterInventoryTypes as ContainerInventoryTypes;

/// An independently supplied initial capacity for one exact D_InventoryInfo row.
pub struct ContainerCapacity<'a> {
    pub name: &'a [u16],
    pub expected_row: u8,
    pub slots: u16,
}

pub struct PreparedContainerInventories<'a> {
    source: &'a DecodedImportCandidate,
    catalog: &'a ContentCatalog,
    managers: Vec<PreparedContainerManager>,
}

impl<'a> PreparedContainerInventories<'a> {
    pub fn source(&self) -> &'a DecodedImportCandidate {
        self.source
    }

    /// Row indices in this batch refer to this catalog's ordering.
    pub fn catalog(&self) -> &'a ContentCatalog {
        self.catalog
    }

    pub fn managers(&self) -> &[PreparedContainerManager] {
        &self.managers
    }
}

pub struct PreparedContainerManager {
    pub recorder_index: usize,
    /// Includes gaps. Only occupied positions have entries in `containers`.
    pub count: i32,
    pub containers: Vec<PreparedContainerInventory>,
}

pub struct PreparedContainerInventory {
    pub index: i32,
    /// Nested InventoryID, independent of the sparse InventoryIndex.
    pub inventory_id: Option<i32>,
    pub info_row: u8,
    pub capacity: u16,
    pub wants_tick: bool,
    /// In saved array order. Each item's location selects its slot.
    pub items: Vec<PreparedContainerItem>,
}

pub struct PreparedContainerItem {
    pub item_row: u16,
    pub saved: SavedItem,
}

// Unlike the diagnostic lookup, never match malformed UTF-16 to a replacement
// character. Container names and items both require exact spelling (F-1442).
pub(super) fn row(
    catalog: &ContentCatalog,
    scope: RecorderRowScope,
    name: &[u16],
) -> Result<usize> {
    ensure!(
        name.len() <= MAX_CATALOG_REFERENCE_UNITS && valid_inventory_name(name),
        "invalid container row name"
    );
    catalog
        .recorder_rows
        .index(scope, name)
        .map_err(|_| anyhow::anyhow!("conflicting container row table"))?
        .context("unresolved container row")
}

fn qualify_container(container: &TypedTree, shape: &mut InventoryShape) -> Result<Option<i32>> {
    InventoryShape::check_fields(
        container,
        &[
            "InventoryIndex",
            "InventoryInfo",
            "bInventoryWantsTick",
            "InventorySaveData",
        ],
    )?;
    let Some(data) = container.get("InventorySaveData") else {
        return Ok(None);
    };
    let Value::TaggedStruct { type_name, tree } = &data.value else {
        anyhow::bail!("invalid saved container inventory");
    };
    ensure!(
        is_name(type_name, "InventorySaveData"),
        "invalid saved container inventory type"
    );
    shape.observe_inventory(tree)?;
    saved_int(tree, "InventoryID")
        .map_err(|_| anyhow::anyhow!("invalid saved container inventory ID"))
}

fn prepare_entry(
    entry: &TypedTree,
    catalog: &ContentCatalog,
    limits: &BTreeMap<u8, u16>,
    shape: &mut InventoryShape,
) -> Result<PreparedContainerInventory> {
    let inventory_id = qualify_container(entry, shape)?;
    let index = saved_int(entry, "InventoryIndex")
        .map_err(|_| anyhow::anyhow!("invalid container position"))?
        .unwrap_or(0);
    let Some(Value::Scalar(Scalar::Name(info))) = entry.get("InventoryInfo").map(|p| &p.value)
    else {
        anyhow::bail!("missing or invalid container inventory name");
    };
    let info_row = u8::try_from(row(catalog, RecorderRowScope::InventoryInfo, info)?)?;
    let capacity = *limits
        .get(&info_row)
        .context("missing container capacity")?;
    let wants_tick = saved_container_wants_tick(entry)?;
    let slots = saved_container_items(entry)?;
    ensure!(
        slots.len() <= usize::from(capacity),
        "container exceeds capacity"
    );
    let mut occupied = BTreeSet::new();
    let mut items = Vec::with_capacity(slots.len());
    for item in slots {
        let item = item?;
        ensure!(
            (0..i32::from(capacity)).contains(&item.location) && occupied.insert(item.location),
            "invalid or repeated container slot"
        );
        check_container_item(&item, wants_tick)?;
        ensure!(
            item.stats
                .iter()
                .all(|(_, name, _)| valid_inventory_name(name)),
            "invalid container stat name"
        );
        let item_row = u16::try_from(row(
            catalog,
            RecorderRowScope::ContainerSlot,
            &item.row_name,
        )?)?;
        items.push(PreparedContainerItem {
            item_row,
            saved: item,
        });
    }
    Ok(PreparedContainerInventory {
        index,
        inventory_id,
        info_row,
        capacity,
        wants_tick,
        items,
    })
}

impl DecodedImportCandidate {
    /// Prepare all managers in recorder order. Each manager has a separate
    /// sparse position space. Capacity and row checks establish no ownership.
    pub fn prepare_container_inventories<'a>(
        &'a self,
        catalog: &'a ContentCatalog,
        types: &ContainerInventoryTypes<&str>,
        capacities: &[ContainerCapacity<'_>],
    ) -> Result<PreparedContainerInventories<'a>> {
        ensure!(
            types.inventories == INVENTORY_CONTAINER_TYPE && types.slots == "InventorySlotSaveData",
            "invalid container array types"
        );
        let mut shape = InventoryShape::default();
        // Check the declarations before walking any managers. The final
        // check also compares them against all observed array headers.
        let check_layout = |shape: &InventoryShape| {
            shape
                .check(types)
                .map_err(|_| anyhow::anyhow!("invalid container inventory layout"))
        };
        check_layout(&shape)?;
        ensure!(
            capacities.len() <= usize::from(u8::MAX) + 1,
            "too many container capacities"
        );
        for scope in [
            RecorderRowScope::InventoryInfo,
            RecorderRowScope::ContainerSlot,
        ] {
            let present = catalog
                .recorder_rows
                .has_table(scope)
                .map_err(|_| anyhow::anyhow!("conflicting container row table"))?;
            ensure!(present, "missing container row table");
        }
        let mut limits = BTreeMap::new();
        for binding in capacities {
            ensure!(
                i32::from(binding.slots) <= MAX_STARTING_SLOTS
                    && row(catalog, RecorderRowScope::InventoryInfo, binding.name)?
                        == usize::from(binding.expected_row)
                    && limits.insert(binding.expected_row, binding.slots).is_none(),
                "invalid container capacity binding"
            );
        }
        let mut managers = Vec::new();
        for recorder in self
            .recorders()
            .iter()
            .filter(|r| r.decision().retained && is_name(r.class_units(), CONTAINER_MANAGER))
        {
            let tree = &recorder
                .typing()
                .lossless()
                .context("unreadable container manager")?
                .0
                .tree;
            let count = ContainerTopology::from_tree(tree)
                .context("invalid container positions")?
                .length;
            let entries = saved_inventory_containers(tree)?;
            let mut containers = Vec::with_capacity(entries.len());
            for entry in entries {
                containers.push(prepare_entry(entry, catalog, &limits, &mut shape)?);
            }
            managers.push(PreparedContainerManager {
                recorder_index: recorder.source_index(),
                count,
                containers,
            });
        }
        check_layout(&shape)?;
        Ok(PreparedContainerInventories {
            source: self,
            catalog,
            managers,
        })
    }
}
