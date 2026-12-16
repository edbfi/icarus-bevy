//! Row identities and order for recorder fields with a dedicated table.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use serde::Deserialize;

use crate::data_pak::MAX_TABLE_ROWS;
use crate::experimental::rep_layout::ICARUS_ROW_HANDLE_NONE;
use crate::experimental::tagged::is_name;
use crate::network::{
    FACTION_MISSIONS_TABLE, INVENTORY_INFO_TABLE, ITEMS_STATIC_TABLE, MODIFIER_STATES_TABLE,
    QUESTS_TABLE,
};

use super::{MAX_CATALOG_REFERENCE_UNITS, ascii_lower_unit, fold_case};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecorderRowTablesFile {
    #[serde(rename = "D_Quests")]
    quests: Option<Vec<String>>,
    #[serde(rename = "D_FactionMissions")]
    faction_missions: Option<Vec<String>>,
    #[serde(rename = "D_ItemsStatic")]
    items_static: Option<Vec<String>>,
    #[serde(rename = "D_InventoryInfo")]
    inventory_info: Option<Vec<String>>,
    #[serde(rename = "D_ModifierStates")]
    modifier_states: Option<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RecorderRowTable {
    Quests,
    FactionMissions,
    ItemsStatic,
    InventoryInfo,
    ModifierStates,
}

/// The recorder or direct array element that owns a table-specific reference.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RecorderRowScope {
    Quest,
    FactionMission,
    Character,
    InventoryInfo,
    StomachEntry,
    Modifier,
    CharacterSlot,
    ContainerSlot,
}

impl RecorderRowScope {
    pub(super) fn for_recorder(class_label: &str, class_units: &[u16]) -> Option<Self> {
        match class_label {
            "C019" => Some(Self::Quest),
            "C018" => Some(Self::FactionMission),
            "C026" if is_name(class_units, "/Script/Icarus.PlayerStateRecorderComponent") => {
                Some(Self::Character)
            }
            _ => None,
        }
    }

    pub(super) fn table(self) -> RecorderRowTable {
        match self {
            Self::Quest => RecorderRowTable::Quests,
            Self::FactionMission => RecorderRowTable::FactionMissions,
            Self::Character | Self::StomachEntry | Self::CharacterSlot | Self::ContainerSlot => {
                RecorderRowTable::ItemsStatic
            }
            Self::InventoryInfo => RecorderRowTable::InventoryInfo,
            Self::Modifier => RecorderRowTable::ModifierStates,
        }
    }

    pub(super) fn field(self) -> &'static str {
        match self {
            Self::Quest => "QuestName",
            Self::FactionMission => "FactionMissionName",
            Self::Character => "CosmeticArmourOverrides",
            Self::InventoryInfo => "InventoryInfo",
            Self::StomachEntry => "FoodRowName",
            Self::Modifier => "RowName",
            Self::CharacterSlot | Self::ContainerSlot => "ItemStaticData",
        }
    }

    pub(super) fn diagnostic_field(self) -> &'static str {
        match self {
            Self::Quest => "row.quests",
            Self::FactionMission => "row.faction_missions",
            Self::Character => "row.cosmetic_armour_overrides",
            Self::InventoryInfo => "row.inventory_info",
            Self::StomachEntry => "row.stomach_food",
            Self::Modifier => "row.modifier_state",
            Self::CharacterSlot | Self::ContainerSlot => "row.slot_item",
        }
    }

    fn index_fits(self, index: usize) -> bool {
        match self {
            Self::Quest | Self::Character | Self::StomachEntry => {
                index < usize::from(ICARUS_ROW_HANDLE_NONE)
            }
            // Both saved slot readers and modifier_restore_tables use the full u16 range.
            Self::CharacterSlot | Self::ContainerSlot | Self::Modifier => {
                u16::try_from(index).is_ok()
            }
            Self::FactionMission | Self::InventoryInfo => u8::try_from(index).is_ok(),
        }
    }
}

impl RecorderRowTable {
    pub(super) fn for_table_name(name: &str) -> Option<Self> {
        match name {
            QUESTS_TABLE => Some(Self::Quests),
            FACTION_MISSIONS_TABLE => Some(Self::FactionMissions),
            ITEMS_STATIC_TABLE => Some(Self::ItemsStatic),
            INVENTORY_INFO_TABLE => Some(Self::InventoryInfo),
            MODIFIER_STATES_TABLE => Some(Self::ModifierStates),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Quests => QUESTS_TABLE,
            Self::FactionMissions => FACTION_MISSIONS_TABLE,
            Self::ItemsStatic => ITEMS_STATIC_TABLE,
            Self::InventoryInfo => INVENTORY_INFO_TABLE,
            Self::ModifierStates => MODIFIER_STATES_TABLE,
        }
    }

    fn row_key(self, name: &[u16]) -> Vec<u16> {
        match self {
            Self::Quests | Self::ItemsStatic | Self::ModifierStates => fold_case(name),
            Self::FactionMissions | Self::InventoryInfo => name.to_vec(),
        }
    }

    fn same_row_name(self, left: &[u16], right: &[u16]) -> bool {
        match self {
            Self::Quests | Self::ItemsStatic | Self::ModifierStates => left
                .iter()
                .copied()
                .map(ascii_lower_unit)
                .eq(right.iter().copied().map(ascii_lower_unit)),
            Self::FactionMissions | Self::InventoryInfo => left == right,
        }
    }
}

pub(super) struct ConflictingTable;

#[derive(Clone, Default)]
pub(super) struct RecorderRows {
    tables: BTreeMap<RecorderRowTable, OrderedRows>,
    conflicts: BTreeSet<RecorderRowTable>,
    exact_items_conflict: bool,
}

#[derive(Clone)]
struct OrderedRows {
    authored: bool,
    names: Vec<Vec<u16>>,
    first_indices: BTreeMap<Vec<u16>, usize>,
    // Container slots use exact item names. Index the same strings in
    // spelling order, keeping equal names in their original row order.
    exact_items: Vec<usize>,
}

impl OrderedRows {
    fn new(table: RecorderRowTable, names: Vec<Vec<u16>>, authored: bool) -> Self {
        let mut first_indices = BTreeMap::new();
        for (index, name) in names.iter().enumerate() {
            first_indices.entry(table.row_key(name)).or_insert(index);
        }
        let mut exact_items = Vec::new();
        if table == RecorderRowTable::ItemsStatic {
            exact_items.extend(0..names.len());
            exact_items.sort_by_key(|&index| &names[index]);
        }
        Self {
            authored,
            names,
            first_indices,
            exact_items,
        }
    }
}

impl RecorderRows {
    pub(super) fn compile(tables: RecorderRowTablesFile) -> Result<Self> {
        let mut compiled = Self::default();
        for (table, names) in [
            (RecorderRowTable::Quests, tables.quests),
            (RecorderRowTable::FactionMissions, tables.faction_missions),
            (RecorderRowTable::ItemsStatic, tables.items_static),
            (RecorderRowTable::InventoryInfo, tables.inventory_info),
            (RecorderRowTable::ModifierStates, tables.modifier_states),
        ] {
            let Some(names) = names else { continue };
            let table_name = table.name();
            ensure!(
                names.len() <= MAX_TABLE_ROWS,
                "content catalog {table_name} has too many rows"
            );
            let names: Vec<Vec<u16>> = names
                .into_iter()
                .map(|name| name.encode_utf16().collect())
                .collect();
            for (index, name) in names.iter().enumerate() {
                ensure!(
                    !name.is_empty() && name.len() <= MAX_CATALOG_REFERENCE_UNITS,
                    "content catalog {table_name} row {index} must be 1..={MAX_CATALOG_REFERENCE_UNITS} UTF-16 units"
                );
            }
            compiled
                .tables
                .insert(table, OrderedRows::new(table, names, true));
        }
        Ok(compiled)
    }

    pub(super) fn clear_installed(&mut self) {
        self.tables.retain(|_, rows| rows.authored);
        self.conflicts.clear();
        self.exact_items_conflict = false;
    }

    /// Reconcile one verified table with its existing ordered declaration.
    pub(super) fn attach(&mut self, table: RecorderRowTable, rows: &[String]) {
        let names = rows
            .iter()
            .map(|name| name.encode_utf16().collect())
            .collect();
        self.attach_names(table, names);
    }

    pub(super) fn attach_names(&mut self, table: RecorderRowTable, names: Vec<Vec<u16>>) {
        if let Some(existing) = self.tables.get(&table) {
            if table == RecorderRowTable::ItemsStatic && existing.names != names {
                self.exact_items_conflict = true;
            }
            if existing.names.len() != names.len()
                || !existing
                    .names
                    .iter()
                    .zip(&names)
                    .all(|(left, right)| table.same_row_name(left, right))
            {
                self.conflicts.insert(table);
            }
        } else {
            self.tables
                .insert(table, OrderedRows::new(table, names, false));
        }
    }

    fn table_for(&self, scope: RecorderRowScope) -> Result<Option<&OrderedRows>, ConflictingTable> {
        let table = scope.table();
        if self.conflicts.contains(&table)
            || (scope == RecorderRowScope::ContainerSlot && self.exact_items_conflict)
        {
            return Err(ConflictingTable);
        }
        Ok(self.tables.get(&table))
    }

    pub(super) fn has_table(&self, scope: RecorderRowScope) -> Result<bool, ConflictingTable> {
        Ok(self.table_for(scope)?.is_some())
    }

    pub(super) fn ordered_names(&self, scope: RecorderRowScope) -> Option<&[Vec<u16>]> {
        Some(&self.table_for(scope).ok()??.names)
    }

    pub(super) fn index(
        &self,
        scope: RecorderRowScope,
        name: &[u16],
    ) -> Result<Option<usize>, ConflictingTable> {
        let Some(rows) = self.table_for(scope)? else {
            return Ok(None);
        };
        let table = scope.table();
        if scope == RecorderRowScope::ContainerSlot {
            // Match DataTables::row_index without scanning the item table per slot.
            let key: Vec<_> = String::from_utf16_lossy(name).encode_utf16().collect();
            let first = rows.exact_items.partition_point(|&i| rows.names[i] < key);
            return Ok(rows
                .exact_items
                .get(first)
                .copied()
                .filter(|&i| rows.names[i] == key && scope.index_fits(i)));
        }
        let key = match table {
            // info_inventory requires valid UTF-16 even after finding the row.
            // Compare the original units exactly against the UTF-8 catalog.
            RecorderRowTable::InventoryInfo | RecorderRowTable::Quests => table.row_key(name),
            // DataTables::row_index compares the lossy conversion exactly.
            RecorderRowTable::FactionMissions => {
                String::from_utf16_lossy(name).encode_utf16().collect()
            }
            // Pawn and modifier restore fold ASCII after lossy conversion.
            // Historical restore evidence is scoped to 3.0.32 (F-1063, F-980).
            RecorderRowTable::ItemsStatic | RecorderRowTable::ModifierStates => {
                String::from_utf16_lossy(name)
                    .encode_utf16()
                    .map(ascii_lower_unit)
                    .collect()
            }
        };
        Ok(rows
            .first_indices
            .get(&key)
            .copied()
            .filter(|&index| scope.index_fits(index)))
    }

    pub(super) fn authored_references(&self) -> impl Iterator<Item = &[u16]> {
        self.tables
            .values()
            .filter(|rows| rows.authored)
            .flat_map(|rows| rows.names.iter().map(Vec::as_slice))
    }
}
