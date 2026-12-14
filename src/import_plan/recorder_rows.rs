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
            Self::Character | Self::StomachEntry => RecorderRowTable::ItemsStatic,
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

    fn index_fits(self, index: usize) -> bool {
        match self {
            Self::Quests | Self::ItemsStatic => index < usize::from(ICARUS_ROW_HANDLE_NONE),
            // modifier_restore_tables keeps the full u16 index.
            Self::ModifierStates => u16::try_from(index).is_ok(),
            Self::FactionMissions | Self::InventoryInfo => u8::try_from(index).is_ok(),
        }
    }
}

pub(super) struct ConflictingTable;

#[derive(Clone, Default)]
pub(super) struct RecorderRows {
    tables: BTreeMap<RecorderRowTable, OrderedRows>,
    conflicts: BTreeSet<RecorderRowTable>,
}

#[derive(Clone)]
struct OrderedRows {
    authored: bool,
    names: Vec<Vec<u16>>,
    first_indices: BTreeMap<Vec<u16>, usize>,
}

impl OrderedRows {
    fn new(table: RecorderRowTable, names: Vec<Vec<u16>>, authored: bool) -> Self {
        let mut first_indices = BTreeMap::new();
        for (index, name) in names.iter().enumerate() {
            first_indices.entry(table.row_key(name)).or_insert(index);
        }
        Self {
            authored,
            names,
            first_indices,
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
    }

    /// Reconcile one verified table with its existing ordered declaration.
    pub(super) fn attach(&mut self, table: RecorderRowTable, rows: &[String]) {
        let names: Vec<Vec<u16>> = rows
            .iter()
            .map(|name| name.encode_utf16().collect())
            .collect();
        if let Some(existing) = self.tables.get(&table) {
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

    pub(super) fn contains(
        &self,
        table: RecorderRowTable,
        name: &[u16],
    ) -> Result<bool, ConflictingTable> {
        if self.conflicts.contains(&table) {
            return Err(ConflictingTable);
        }
        let Some(rows) = self.tables.get(&table) else {
            return Ok(false);
        };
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
            .is_some_and(|&index| table.index_fits(index)))
    }

    pub(super) fn authored_references(&self) -> impl Iterator<Item = &[u16]> {
        self.tables
            .values()
            .filter(|rows| rows.authored)
            .flat_map(|rows| rows.names.iter().map(Vec::as_slice))
    }
}
