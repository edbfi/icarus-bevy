//! An independently authored gameplay profile (`network.authored_gameplay`,
//! F-993) that lets a fresh player's pawn open carry replicated stats
//! (F-839) over the official server's row catalog (protocol identity, F-830).
//! Every gameplay value comes from [`FreshPlayerValues`]. The generator uses
//! the catalog to check table presence, row names and row order.
use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

use crate::data_pak::{DataPak, ProtocolRowCatalog};
use crate::experimental::stat_restore::OVERBURDENED_WEIGHT_PER_CAPACITY;
use crate::network::{
    FACTION_MISSIONS_TABLE, INVENTORY_TABLE, MODIFIER_STATES_TABLE, PLAYER_INVENTORY_ROW,
    QUESTS_TABLE, STARTING_STATS_ROW, STARTING_STATS_TABLE,
};
use crate::pawn_stats::{REPLICATED_FIELD, STATS_TABLE};

/// The authored gameplay schema `DataTables::runtime` reads.
pub const SCHEMA_VERSION: u32 = 2;

/// The tables the generator includes for a fresh player with no starting
/// inventories. The first four are required. When the catalog contains them,
/// it also includes quests for startup and modifier states for legacy pawn
/// restore. Fresh hosted CLI and native checkpoint sessions can omit modifier
/// states from their authored profiles.
pub const FRESH_JOIN_TABLES: [&str; 6] = [
    FACTION_MISSIONS_TABLE,
    STATS_TABLE,
    STARTING_STATS_TABLE,
    INVENTORY_TABLE,
    QUESTS_TABLE,
    MODIFIER_STATES_TABLE,
];

/// The tables a fresh join cannot do without.
const REQUIRED_TABLES: [&str; 4] = [
    FACTION_MISSIONS_TABLE,
    STATS_TABLE,
    STARTING_STATS_TABLE,
    INVENTORY_TABLE,
];

/// The weight capacity's base stat.
const WEIGHT_CAPACITY_BASE: &str = "BaseWeightCapacity_+";

/// A fresh player's starting values, chosen by the operator (lab defaults
/// are round numbers, not ICARUS balance values). Speeds are cm/s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreshPlayerValues {
    pub walk_speed: i32,
    pub sprint_speed: i32,
    pub crouch_speed: i32,
    pub swim_speed: i32,
    pub swim_sprint_speed: i32,
    pub max_health: i32,
    pub max_stamina: i32,
    pub max_oxygen: i32,
    pub max_water: i32,
    pub max_food: i32,
    pub weight_capacity: i32,
}

impl Default for FreshPlayerValues {
    fn default() -> Self {
        Self {
            walk_speed: 600,
            sprint_speed: 900,
            crouch_speed: 300,
            swim_speed: 300,
            swim_sprint_speed: 450,
            max_health: 100,
            max_stamina: 100,
            max_oxygen: 100,
            max_water: 100,
            max_food: 100,
            weight_capacity: 1_000_000,
        }
    }
}

/// The most any one value may be: well inside the formulas' 32-bit
/// arithmetic.
pub const MAX_VALUE: i32 = 10_000_000;

/// The most the weight capacity may be: a returning pawn's restore compares
/// `WeightCapacity_+` times [`OVERBURDENED_WEIGHT_PER_CAPACITY`] with its
/// carried weight in 32-bit arithmetic (F-986), which no larger value fits.
pub const MAX_WEIGHT_CAPACITY: i32 = i32::MAX / OVERBURDENED_WEIGHT_PER_CAPACITY;

/// How many leading [`FreshPlayerValues::grants`] are the five movement
/// speeds. Their derived stats (IDs 58, 61, 65, 69 and 73 in the release's
/// catalog, F-1153) are the only stats a fresh profile replicates: walking
/// needs no other (F-1164, F-1165), and the client rescales health and
/// stamina by a replicated maximum stat it receives (stats 0 and 3), dividing
/// by zero while the character state's maximum is still 0 (F-1166).
pub const SPEED_GRANTS: usize = 5;

/// The stat IDs whose client handlers divide by the character state's
/// maximum health or stamina (F-1166); a fresh profile never replicates them.
pub const CLIENT_RESCALED_STATS: [usize; 2] = [0, 3];

impl FreshPlayerValues {
    /// Each value as the starting grant of a base stat, with the stat the
    /// formulas derive from it (F-838): with no percentage or coefficient
    /// granted, the derived stat equals its base.
    pub fn grants(&self) -> [(&'static str, &'static str, i32); 11] {
        [
            ("BaseMovementSpeed_+", "MovementSpeed_+", self.walk_speed),
            ("BaseSprintSpeed_+", "SprintSpeed_+", self.sprint_speed),
            ("BaseCrouchSpeed_+", "CrouchSpeed_+", self.crouch_speed),
            ("BaseSwimSpeed_+", "SwimSpeed_+", self.swim_speed),
            (
                "BaseSwimSprintSpeed_+",
                "SwimSprintSpeed_+",
                self.swim_sprint_speed,
            ),
            ("BaseMaximumHealth_+", "MaximumHealth_+", self.max_health),
            ("BaseMaximumStamina_+", "MaximumStamina_+", self.max_stamina),
            ("BaseMaximumOxygen_+", "MaximumOxygen_+", self.max_oxygen),
            ("BaseMaximumWater_+", "MaximumWater_+", self.max_water),
            ("BaseMaximumFood_+", "MaximumFood_+", self.max_food),
            (
                WEIGHT_CAPACITY_BASE,
                "WeightCapacity_+",
                self.weight_capacity,
            ),
        ]
    }

    /// Every value positive and at most [`MAX_VALUE`] (the weight capacity
    /// at most [`MAX_WEIGHT_CAPACITY`]): a zero speed or maximum is what
    /// leaves a character unable to move (or dead).
    pub fn validate(&self) -> Result<()> {
        for (base, _, value) in self.grants() {
            let most = if base == WEIGHT_CAPACITY_BASE {
                MAX_WEIGHT_CAPACITY
            } else {
                MAX_VALUE
            };
            ensure!((1..=most).contains(&value), "{base} must be 1..={most}");
        }
        Ok(())
    }
}

enum ProfileCatalog<'a> {
    Pak(&'a mut DataPak),
    Projection(&'a ProtocolRowCatalog),
}

impl ProfileCatalog<'_> {
    fn has_table(&self, table: &str) -> bool {
        match self {
            Self::Pak(pak) => pak.has(&format!("{table}.json")),
            Self::Projection(catalog) => catalog.has_table(table),
        }
    }

    /// The table's rows as names-only objects, in catalog order.
    fn names_only(&mut self, table: &str) -> Result<Vec<Map<String, Value>>> {
        let names = match self {
            Self::Pak(pak) => pak.table_rows(table),
            Self::Projection(catalog) => catalog.rows(table).map(<[String]>::to_vec),
        }
        .with_context(|| format!("read the {table} catalog"))?;
        Ok(names
            .into_iter()
            .map(|name| Map::from_iter([("Name".to_owned(), Value::String(name))]))
            .collect())
    }

    fn require_table(&self, table: &str) -> Result<()> {
        if self.has_table(table) {
            return Ok(());
        }
        match self {
            Self::Pak(_) => anyhow::bail!("the data pak has no {table} table"),
            Self::Projection(catalog) => {
                catalog.rows(table)?;
                Ok(())
            }
        }
    }
}

/// The position of the row named `name` in `rows`, which the catalog must
/// list.
fn row_index(rows: &[Map<String, Value>], table: &str, name: &str) -> Result<usize> {
    rows.iter()
        .position(|row| row.get("Name").and_then(Value::as_str) == Some(name))
        .with_context(|| format!("the {table} catalog has no {name} row"))
}

/// A names-only skeleton of `tables` over `pak`'s catalog, as
/// `{"schema_version": 1, "tables": {...}}`: each table's rows in catalog
/// order with only their `Name`, for the operator to author values into.
/// Every listed table must be in the pak.
pub fn catalog_skeleton(pak: &mut DataPak, tables: &[&str]) -> Result<Value> {
    skeleton(ProfileCatalog::Pak(pak), tables)
}

/// A names-only skeleton of surveyed tables in an installed projection.
pub fn catalog_skeleton_from_catalog(
    catalog: &ProtocolRowCatalog,
    tables: &[&str],
) -> Result<Value> {
    skeleton(ProfileCatalog::Projection(catalog), tables)
}

fn skeleton(mut catalog: ProfileCatalog<'_>, tables: &[&str]) -> Result<Value> {
    let mut out = BTreeMap::new();
    for table in tables {
        out.insert((*table).to_owned(), catalog.names_only(table)?);
    }
    Ok(json!({"schema_version": 1, "tables": out}))
}

/// A complete profile for a fresh join over `pak`'s catalog:
/// [`FRESH_JOIN_TABLES`] the pak holds, with only value-bearing rows authored
/// by name in stable order. Empty tables explicitly select parser defaults.
/// `D_CharacterStartingStats`'s `Base_Stats` grants
/// each base stat of [`FreshPlayerValues::grants`] (every base and derived
/// stat must be in the catalog); `D_Stats` replicates only the five speeds
/// derived from them ([`SPEED_GRANTS`]), so a fresh pawn carries 5 stats,
/// never a [`CLIENT_RESCALED_STATS`] one; `D_Inventory`'s `Player` lists no
/// inventories. Every other row and field is omitted, so the native parser's
/// defaults apply. The maxima still reach the character state's vitals
/// (`network::fresh_player_vitals`).
pub fn fresh_player_profile(pak: &mut DataPak, values: &FreshPlayerValues) -> Result<Value> {
    fresh_profile(ProfileCatalog::Pak(pak), values)
}

/// A complete fresh-player profile using the installed projection's row names.
pub fn fresh_player_profile_from_catalog(
    catalog: &ProtocolRowCatalog,
    values: &FreshPlayerValues,
) -> Result<Value> {
    fresh_profile(ProfileCatalog::Projection(catalog), values)
}

fn fresh_profile(mut catalog: ProfileCatalog<'_>, values: &FreshPlayerValues) -> Result<Value> {
    values.validate()?;
    for table in REQUIRED_TABLES {
        catalog.require_table(table)?;
    }
    let present: Vec<&str> = FRESH_JOIN_TABLES
        .into_iter()
        .filter(|table| catalog.has_table(table))
        .collect();
    let mut tables = BTreeMap::new();
    for table in &present {
        tables.insert(*table, Vec::new());
    }
    let catalog_stats = catalog.names_only(STATS_TABLE)?;
    let stats = tables.get_mut(STATS_TABLE).context("stats table")?;
    for (grant, (base, derived, _)) in values.grants().into_iter().enumerate() {
        row_index(&catalog_stats, STATS_TABLE, base)?;
        let id = row_index(&catalog_stats, STATS_TABLE, derived)?;
        if grant < SPEED_GRANTS {
            ensure!(
                !CLIENT_RESCALED_STATS.contains(&id),
                "the {STATS_TABLE} catalog puts {derived} at stat {id}, which the client rescales health or stamina by"
            );
            stats.push(Map::from_iter([
                ("Name".to_owned(), derived.into()),
                (REPLICATED_FIELD.to_owned(), true.into()),
            ]));
        }
    }
    let granted: Map<String, Value> = values
        .grants()
        .iter()
        .map(|(base, _, value)| (format!("(Value=\"{base}\")"), Value::from(*value)))
        .collect();
    row_index(
        &catalog.names_only(STARTING_STATS_TABLE)?,
        STARTING_STATS_TABLE,
        STARTING_STATS_ROW,
    )?;
    let starting = tables
        .get_mut(STARTING_STATS_TABLE)
        .context("starting stats table")?;
    starting.push(Map::from_iter([
        ("Name".to_owned(), STARTING_STATS_ROW.into()),
        ("StatsGranted".to_owned(), Value::Object(granted)),
    ]));
    row_index(
        &catalog.names_only(INVENTORY_TABLE)?,
        INVENTORY_TABLE,
        PLAYER_INVENTORY_ROW,
    )?;
    let inventory = tables.get_mut(INVENTORY_TABLE).context("inventory table")?;
    inventory.push(Map::from_iter([
        ("Name".to_owned(), PLAYER_INVENTORY_ROW.into()),
        ("Inventories".to_owned(), Value::Array(Vec::new())),
    ]));
    Ok(json!({"schema_version": SCHEMA_VERSION, "tables": tables}))
}
