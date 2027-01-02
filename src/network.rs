//! EXPERIMENTAL opt-in session layer for `icarus-server run`.
//!
//! When `[network] enabled = true`, the production run binds one IPv4
//! loopback UDP socket before any world state is opened and installs the
//! loopback peer lab ([`PeerLab`] + [`PeerLabPlugin`]) with game admission
//! enabled: handshake, Hello/Challenge, Login/Welcome and Join against the
//! inferred admission model, nothing more. No replication, gameplay or
//! identity verification runs, and nothing here demonstrates compatibility
//! with any ICARUS client. Status records carry counts only.
//!
//! With `[network] release_profile` set, the release TOML is loaded and
//! validated before the socket binds and its network checksum becomes the
//! lab's local Hello version: a differing Hello gets Upgrade and the peer is
//! removed (`upgrades_sent`, `closed_by_reply`). Unset, any version is accepted.
//! When the profile carries `[player_controller]` identifiers (written in
//! the release file, F-780), every successful Join is answered with the
//! PlayerController open on actor channel 2 (F-778, F-779): exports, spawn at
//! [`SPAWN_LOCATION`], roles, references and component blocks; with `[pawn]`
//! identifiers the player's pawn follows on channel 3 (F-797: captured roles
//! and references, component bools, [`pawn_content`]: with the official
//! data tables a fresh player's vitals and empty inventories, F-836; no
//! stats);
//! with `[game_state]` identifiers the world's GameState on channel 4 (F-794:
//! [`game_state_values`], plus a preserved world's prospect and game mode
//! record, [`saved_game_state`], whose `TimeOfDay` then advances at the
//! constant rate of its saved `SecondsPerGameDay`, F-806); with
//! `[player_state]` identifiers the referenced PlayerState on channel 5
//! (F-784: PlayerId from 256, the Login name and unique net id, `bIsHost`
//! for a player joining with no other joined player, F-913). Each open takes as many datagrams as it
//! needs. Once a connection acks the GameState open, its world time, level
//! clock, time of day and `ServerFPS` (this server's frame rate over its
//! poll intervals) follow as property updates (F-805), and with a loaded
//! world and the official data tables its `LockedMissions` (F-834); with
//! [`apply_server_settings`], `TimeBetweenSaves` and a locally saving
//! server's `NetworkingStatus` listing the joined players (F-810). With
//! `[network] connected_player_records` on (the default) and a release that
//! names the record class, each finalised player's connected-player record
//! and the `ConnectedPlayers` array follow in one reliable GameState bunch
//! (F-1077). With `[network] controller_possession_properties` on (the
//! default), each pawn open is followed by one reliable PlayerController
//! property update naming that pawn as `Pawn` and `IcarusPlayerCharacter`
//! (F-1074). With `[network] server_frozen_movement_release` on (the
//! default) and records sent, the pawn, opened with movement frozen, is
//! released by one unreliable pawn property update setting
//! `bServerFrozenMovement` false, sent again if NAKed,
//! `server_frozen_movement_release_delay_ms` after the player's own record
//! creation is ACKed, as the original does (F-1099; the client's freeze
//! rule, F-1100). With `[network] pawn_move_acks` on (default off), each
//! client's packed moves are decoded and the newest is acknowledged at most
//! every 100 ms (F-1127, F-1128). Corrections for refused positions and
//! returning players have separate opt-ins. With `[network.spawn]`
//! points, each joining player's controller and pawn open at the next point
//! round-robin instead of [`SPAWN_LOCATION`] (F-1139, F-1140). Level
//! visibility actors (dispatching the client's field-82 level visibility
//! reports and opening each newly visible level's world-settings actors) are
//! gated: `[network] level_visibility_actors = true` is refused, and only
//! the bounded join probe enables them through the lab. Independently authored
//! checkpoint objects use the session bridge without visibility reports.
//!
//! Ordering: the lab polls at most `PACKETS_PER_UPDATE` datagrams once per
//! app update in `RunFixedMainLoopSystems::BeforeFixedMainLoop`, so network
//! input is processed before every `SimulationSet` of that update's fixed
//! ticks. Shutdown first stops admission ([`stop_admission`]), then sends
//! every session the original's shutdown notice (Failure "Host closed the
//! connection.", then the control channel close; F-782), removes them all and
//! drops the socket ([`teardown`]); both are idempotent.
pub(crate) mod shared_objects;

use std::{
    collections::BTreeMap,
    net::{SocketAddr, SocketAddrV4},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use bevy::prelude::{App, Resource, World};
#[cfg(test)]
use rustix::fs::FlockOperation;
use sha2::{Digest, Sha256};

use crate::{
    config::{NetworkConfig, read_configuration},
    data_pak::DataTables,
    experimental::{
        admission::AdmissionPolicy,
        control_messages::ArchiveText,
        game_state_open::{
            GAME_STATE_CHANNEL_INDEX, GameStateManagers, GameStateOpenState, LockedMission,
            MATCH_STATE_IN_PROGRESS, NetworkingStatus, active_prospect_values, handle,
            saved_game_mode_values, session_flags_value,
        },
        inventory_restore::{
            InventoryInfo, InventoryRestoreTables, InventoryRole, ItemInfo, ItemWeight,
            WEIGHT_STAT_SUFFIX,
        },
        inventory_weight::{
            AUTHORITY_LOCAL_ROLE, DEFAULT_CDO_CURRENT_WEIGHT, DYNAMIC_PROP_ASSOCIATED_INVENTORY_ID,
            DYNAMIC_PROP_FILLABLE_UNITS, DYNAMIC_PROP_ITEMABLE_STACK, ItemWeightInput,
            RestoredContainerInventory, recalculate_inventory_weight,
        },
        manager_open::{ManagerOpenPlan, ManagerSlot},
        modifier_restore::{ModifierRestoreTables, ModifierRow},
        pawn_open::{
            CharacterVitals, FastArrayContent, InventorySlot, PAWN_CHANNEL_INDEX, PawnContent,
            PawnInventory, PawnOpenPlan, SlotItem,
        },
        peer_lab::{
            ControllerReceiveDiagnostics, PawnReceiveDiagnostics, PeerLab, PeerLabAdmission,
            PeerLabConfig, PeerLabPlugin, SessionCounts,
        },
        prospect_info::{
            MissionHistoryRecord, PlayerHistoryEntry, SavedContainerManager, SavedItem,
            SavedQuestManager,
        },
        quest_open::{StitchedQuest, quest_table_rows, stitch_saved_quests},
        release::{ReleasePin, ReleaseProfile},
        rep_layout::{DYNAMIC_ITEM_PROPERTIES_MAX_VALUE, NetworkName, RepValue},
        server_fps::{DEFAULT_SAMPLES, ServerFpsMeter},
        session_open::ActorKey,
        stat_restore::{ItemStatInfo, SetBonus, StatRestoreTables},
        time_of_day::{RateCurve, TimeOfDayClock},
    },
    preservation::PreservedSection,
};

mod installed_catalog;

use installed_catalog::{
    InstalledCatalog, installation_present, open_configured_data_pak, open_installed_catalog,
};
pub(crate) use installed_catalog::{
    InstalledCatalogKind, RUNTIME_ROW_TABLES, prepare_official_directories,
    validate_official_profile,
};
pub use installed_catalog::{
    OFFICIAL_DATA_PAK, OFFICIAL_DIR, OFFICIAL_ROW_CATALOG, OFFICIAL_SERVER_APP_ID,
    publish_official_row_catalog, write_install_record,
};

#[cfg(test)]
use installed_catalog::{lock_official_data, open_installed_data_pak};

/// The data table whose row order `SessionFlags` indices follow.
pub const SESSION_FLAGS_TABLE: &str = "D_SessionFlags";
/// The data table whose row order `LockedMissions` rows follow (F-834).
pub const FACTION_MISSIONS_TABLE: &str = "D_FactionMissions";
/// The data table whose rows map `C019` quest actors to their row handles and
/// Blueprint classes (`F-934`).
pub const QUESTS_TABLE: &str = "D_Quests";
/// The `D_FactionMissions` field a row clears to never lock (F-834); a row
/// that omits it keeps the struct default, set.
pub const RETRY_TIMEOUT_FIELD: &str = "bUseOpenWorldRetryTimeout";

/// Spectator slots granted beside `max_players` (the lab's default policy).
pub const SPECTATOR_SLOTS: u32 = 2;
/// Lab choice: the PlayerController and pawn spawn location when no
/// `[network.spawn]` point applies (no world geometry or PlayerStart is
/// consulted; F-1139).
pub const SPAWN_LOCATION: [f32; 3] = [0.0, 0.0, 0.0];

/// The first channel of the world manager opens, after the PlayerState's.
pub const MANAGER_FIRST_CHANNEL: u32 = 6;

/// The session layer's key for the world's one GameState.
pub const GAME_STATE_KEY: ActorKey = ActorKey::Session(0);

/// The GameState values `run` opens every connection with: play has begun,
/// the match is in progress (as captured, F-794) and this run's
/// `RichPresenceGUID` (F-912); the lab adds the world time, and a loaded
/// save its state ([`saved_game_state`]).
pub fn game_state_values() -> Result<GameStateOpenState> {
    Ok(GameStateOpenState {
        key: GAME_STATE_KEY,
        managers: GameStateManagers::default(),
        values: BTreeMap::from([
            (handle::HAS_BEGUN_PLAY, RepValue::Bool(true)),
            (
                handle::MATCH_STATE,
                RepValue::NetworkName(NetworkName::String {
                    text: ArchiveText::text(MATCH_STATE_IN_PROGRESS)?,
                    number: 0,
                }),
            ),
            (
                handle::RICH_PRESENCE_GUID,
                RepValue::Str(ArchiveText::text(&rich_presence_guid()?)?),
            ),
        ]),
        weather: Vec::new(),
    })
}

/// A fresh `RichPresenceGUID` (F-912): the original's GameState sets it at
/// `BeginPlay` to `FGuid::NewGuid().ToString(EGuidFormats::Digits)`, 32
/// uppercase hex digits, once per server run.
pub fn rich_presence_guid() -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("system randomness: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02X}")).collect())
}

/// The lab vitals a pawn opens with when no data tables are loaded; they
/// are not ICARUS balance values.
const LAB_VITALS: CharacterVitals = CharacterVitals {
    health: 100,
    max_health: 100,
    stamina: 100,
    max_stamina: 100,
    oxygen: 100,
    max_oxygen: 100,
    water: 100,
    max_water: 100,
    food: 100,
    max_food: 100,
    biome_row: 0,
    growth_row: 0,
};

/// The pawn content `run` opens every player's pawn with: movement frozen
/// at open (as captured, F-797). With authored gameplay input a
/// fresh player's vitals, empty inventories and replicated stats come from
/// them ([`fresh_player_vitals`], [`player_inventories`], F-836;
/// [`crate::pawn_stats::fresh_player_stats`], F-839); without, lab vitals,
/// no inventories and no stats. No `IcarusUID` or tags are sent: they need
/// imported or catalogued content.
pub fn pawn_content(tables: Option<&mut DataTables>) -> Result<PawnContent> {
    let (vitals, inventories, stats) = match tables {
        Some(tables) => (
            fresh_player_vitals(tables)?,
            player_inventories(tables)?,
            Some(crate::pawn_stats::fresh_player_stats(
                tables,
                STARTING_STATS_TABLE,
                STARTING_STATS_ROW,
            )?),
        ),
        None => (LAB_VITALS, Vec::new(), None),
    };
    Ok(PawnContent {
        frozen_movement: true,
        character_state: vitals.values(),
        stats,
        inventories,
        ..PawnContent::default()
    })
}

/// The data tables a fresh player's pawn content comes from (F-836).
pub const INVENTORY_TABLE: &str = "D_Inventory";
pub const INVENTORY_INFO_TABLE: &str = "D_InventoryInfo";
pub const TAG_QUERIES_TABLE: &str = "D_TagQueries";
pub const ITEMS_STATIC_TABLE: &str = "D_ItemsStatic";
/// The item trait table whose `Weight` feeds ticked container `CurrentWeight`
/// (`F-933`).
pub const ITEMABLE_TABLE: &str = "D_Itemable";
pub const STARTING_STATS_TABLE: &str = "D_CharacterStartingStats";
pub const CHARACTER_GROWTH_TABLE: &str = "D_CharacterGrowth";
/// The player's rows in `D_Inventory`, `D_CharacterStartingStats` and
/// `D_CharacterGrowth`.
pub const PLAYER_INVENTORY_ROW: &str = "Player";
pub const STARTING_STATS_ROW: &str = "Base_Stats";
pub const PLAYER_GROWTH_ROW: &str = "Player";
/// The slot arrays' replication key at open, as captured (F-799).
pub const INVENTORY_SLOTS_REPLICATION_KEY: i32 = 2;
/// The `D_TagQueries` row `UInventoryItemLibrary::GetItemWeight` evaluates
/// before adding dynamic fillable units (`10`) (`F-933`).
const WEIGHABLE_RESOURCE_CONTAINER_QUERY: &str = "Any_Weighable_Resource_Container";

/// The row named by a `{"RowName": ...}` handle.
fn row_name(value: &serde_json::Value) -> Option<&str> {
    value.get("RowName")?.as_str()
}

/// Tags listed in `D_TagQueries`'s `Any_Weighable_Resource_Container` when
/// its `QueryTokenStream` is an `AnyTagsMatch` (`[0, 1, 1, N, 0..N]`).
fn weighable_resource_tags(tables: &mut DataTables) -> Result<Vec<String>> {
    let row = tables
        .row(TAG_QUERIES_TABLE, WEIGHABLE_RESOURCE_CONTAINER_QUERY)?
        .with_context(|| {
            format!("{TAG_QUERIES_TABLE} lacks {WEIGHABLE_RESOURCE_CONTAINER_QUERY}")
        })?;
    let query = row
        .get("Query")
        .and_then(serde_json::Value::as_object)
        .with_context(|| format!("{WEIGHABLE_RESOURCE_CONTAINER_QUERY} has no Query object"))?;
    let tags: Vec<String> = query
        .get("TagDictionary")
        .and_then(serde_json::Value::as_array)
        .with_context(|| format!("{WEIGHABLE_RESOURCE_CONTAINER_QUERY} has no TagDictionary"))?
        .iter()
        .map(|entry| {
            entry
                .get("TagName")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .with_context(|| {
                    format!(
                        "{WEIGHABLE_RESOURCE_CONTAINER_QUERY} TagDictionary entry has no TagName"
                    )
                })
        })
        .collect::<Result<_>>()?;
    let stream: Vec<i64> = query
        .get("QueryTokenStream")
        .and_then(serde_json::Value::as_array)
        .with_context(|| format!("{WEIGHABLE_RESOURCE_CONTAINER_QUERY} has no QueryTokenStream"))?
        .iter()
        .map(|token| {
            token.as_i64().with_context(|| {
                format!("{WEIGHABLE_RESOURCE_CONTAINER_QUERY} has a non-integer token")
            })
        })
        .collect::<Result<_>>()?;
    let count = i64::try_from(tags.len())?;
    let expected: Vec<i64> = [0, 1, 1, count].into_iter().chain(0..count).collect();
    ensure!(
        stream == expected,
        "{WEIGHABLE_RESOURCE_CONTAINER_QUERY} uses an unsupported QueryTokenStream"
    );
    Ok(tags)
}

fn item_matches_any_tag(
    static_row: &serde_json::Map<String, serde_json::Value>,
    query_tags: &[String],
) -> Result<bool> {
    for container_key in ["Manual_Tags", "Generated_Tags"] {
        let Some(container) = static_row.get(container_key) else {
            continue;
        };
        let container = container
            .as_object()
            .with_context(|| format!("an item's {container_key} is not an object"))?;
        for array_key in ["GameplayTags", "ParentTags"] {
            let Some(entries) = container.get(array_key) else {
                continue;
            };
            let entries = entries.as_array().with_context(|| {
                format!("an item's {container_key}.{array_key} is not an array")
            })?;
            for entry in entries {
                let tag = entry
                    .get("TagName")
                    .and_then(serde_json::Value::as_str)
                    .with_context(|| {
                        format!("an item's {container_key}.{array_key} entry has no TagName")
                    })?;
                if query_tags.iter().any(|target| {
                    tag == target
                        || tag
                            .strip_prefix(target.as_str())
                            .is_some_and(|rest| rest.starts_with('.'))
                }) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn ticked_item_restrictions(
    item: &SavedItem,
) -> impl Iterator<Item = (ContainerItemGap, &'static str)> {
    let nested = item.dynamic.iter().any(|&(property, value)| {
        property == i32::from(DYNAMIC_PROP_ASSOCIATED_INVENTORY_ID) && value >= 0
    });
    [
        (!item.stats.is_empty()).then_some((
            ContainerItemGap::TickedStats,
            "a ticked container item carries custom stats",
        )),
        nested.then_some((
            ContainerItemGap::TickedInventory,
            "a ticked container item carries a nested inventory",
        )),
    ]
    .into_iter()
    .flatten()
}

fn ticked_item_name(item: &SavedItem) -> Result<String> {
    if let Some((_, reason)) = ticked_item_restrictions(item).next() {
        bail!(reason);
    }
    String::from_utf16(&item.row_name).context("saved item row name")
}

fn ticked_item_weight_input(
    tables: &mut DataTables,
    item: &SavedItem,
    weighable_tags: &[String],
) -> Result<ItemWeightInput> {
    let item_name = ticked_item_name(item)?;
    let static_row = tables
        .row(ITEMS_STATIC_TABLE, &item_name)?
        .with_context(|| format!("{ITEMS_STATIC_TABLE} lacks a saved item"))?;
    if let Some(additional) = static_row.get("AdditionalStats") {
        let map = additional
            .as_object()
            .context("an item's AdditionalStats is not a map")?;
        if map.keys().any(|key| key.contains("Weight_+")) {
            bail!("a ticked container item's static row grants a weight stat");
        }
    }
    let Some(itemable_name) = static_row
        .get("Itemable")
        .and_then(row_name)
        .filter(|name| *name != "None")
    else {
        return Ok(ItemWeightInput {
            has_valid_itemable: false,
            weight_stat: 0,
            matches_weighable_resource_container: false,
            fillable_units: None,
            itemable_stack: None,
            matching_carry_weight_stat_pct: 0,
        });
    };
    let itemable_row = tables
        .row(ITEMABLE_TABLE, itemable_name)?
        .with_context(|| format!("{ITEMABLE_TABLE} lacks an itemable row"))?;
    let weight_stat = match itemable_row.get("Weight") {
        None => 0,
        Some(value) => value
            .as_i64()
            .and_then(|weight| i32::try_from(weight).ok())
            .context("an itemable Weight is out of range")?,
    };
    let matches_weighable_resource_container = item_matches_any_tag(&static_row, weighable_tags)?;
    let dynamic_value = |target: u8| {
        item.dynamic
            .iter()
            .find(|&&(property, _)| property == i32::from(target))
            .map(|&(_, value)| value)
    };
    Ok(ItemWeightInput {
        has_valid_itemable: true,
        weight_stat,
        matches_weighable_resource_container,
        fillable_units: dynamic_value(DYNAMIC_PROP_FILLABLE_UNITS),
        itemable_stack: dynamic_value(DYNAMIC_PROP_ITEMABLE_STACK),
        matching_carry_weight_stat_pct: 0,
    })
}

/// A fresh player's inventories (F-836), in the order `D_Inventory`'s
/// `Player` row lists them: each one's `D_InventoryInfo` row and its
/// `StartingSlots` empty slots (none when omitted), slot `i` querying the
/// `SlotOverrides` entry at `Location` `i`, else the `SlotTemplate`, as a
/// `D_TagQueries` row.
pub fn player_inventories(tables: &mut DataTables) -> Result<Vec<PawnInventory>> {
    let player = tables
        .row(INVENTORY_TABLE, PLAYER_INVENTORY_ROW)?
        .with_context(|| format!("{INVENTORY_TABLE} has no {PLAYER_INVENTORY_ROW} row"))?;
    let listed = player
        .get("Inventories")
        .and_then(serde_json::Value::as_array)
        .context("the player's Inventories is not an array")?;
    listed
        .iter()
        .map(|handle| {
            let name = row_name(handle).context("an inventory names no row")?;
            info_inventory(tables, &name.encode_utf16().collect::<Vec<u16>>())
        })
        .collect()
}

/// The `D_InventoryID` table: an inventory's `InventoryID` is its row index.
pub const INVENTORY_ID_TABLE: &str = "D_InventoryID";

/// The tables [`inventory_restore_tables`] reads besides the pawn content's.
pub const INVENTORY_RESTORE_TABLES: [&str; 6] = [
    ITEMS_STATIC_TABLE,
    TAG_QUERIES_TABLE,
    INVENTORY_ID_TABLE,
    "D_Decayable",
    "D_Equippable",
    "D_Armour",
];

/// The `D_ModifierStates` table: a modifier's row handle is its row index.
pub const MODIFIER_STATES_TABLE: &str = "D_ModifierStates";

/// What a returning pawn's modifier restore reads of `D_ModifierStates`
/// (F-980): each row's `SaveToDatabase`, `Behaviour` class and
/// `ModifierEffectivenessAffectors` stats.
pub fn modifier_restore_tables(tables: &mut DataTables) -> Result<ModifierRestoreTables> {
    let mut restore = ModifierRestoreTables::default();
    for (index, row) in tables.objects(MODIFIER_STATES_TABLE)?.iter().enumerate() {
        let index = u16::try_from(index).context("too many modifier rows")?;
        if let Some(name) = row.get("Name").and_then(serde_json::Value::as_str) {
            restore
                .row_index
                .entry(name.to_ascii_lowercase())
                .or_insert(index);
        }
        restore.rows.push(ModifierRow {
            saves: row
                .get("SaveToDatabase")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true),
            behaviour: row
                .get("Behaviour")
                .and_then(serde_json::Value::as_str)
                .filter(|path| !path.is_empty() && *path != "None")
                .map(str::to_owned),
            effectiveness_affectors: row
                .get("ModifierEffectivenessAffectors")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|stat| stat.get("Value")?.as_str())
                .filter(|stat| *stat != "None")
                .map(str::to_owned)
                .collect(),
        });
    }
    Ok(restore)
}

/// The tables [`stat_restore_tables`] reads besides the item rows.
pub const STAT_RESTORE_TABLES: [&str; 7] = [
    crate::pawn_stats::STATS_TABLE,
    STARTING_STATS_TABLE,
    "D_Armour",
    "D_ArmourSets",
    "D_ArmourSetBonus",
    "D_Alterations",
    MODIFIER_STATES_TABLE,
];

/// Each carrying stat's `D_TagQueries` row (F-987).
const CARRYING_QUERIES: [(&str, &str); 5] = [
    ("Any_Tool", "IsCarryingTool_?"),
    ("Any_AnimalCorpse", "IsCarryingAnimal_?"),
    ("Any_Radar", "IsCarryingRadar_?"),
    ("Any_Exotic", "IsCarryingExotic_?"),
    ("Any_Extractor", "IsCarryingExtractor_?"),
];

/// A stat map field (`StatsGranted`, `Stats`, `GrantedStats`) of `row` by
/// stat name; entries that are not `(Value="<stat>")` to an int are skipped.
fn stat_map(
    row: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> BTreeMap<String, i32> {
    row.get(field)
        .and_then(serde_json::Value::as_object)
        .map(|stats| {
            stats
                .iter()
                .filter_map(|(key, value)| {
                    Some((
                        granted_stat_name(key)?.to_owned(),
                        i32::try_from(value.as_i64()?).ok()?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The data tables a returning pawn's stat restore reads (F-983 to F-987):
/// the stat rows, the starting grants, every item row's armour set and
/// attachment stats, the set bonuses, every modifier's grants, the
/// `Overburdened` row and the carrying queries.
pub fn stat_restore_tables(tables: &mut DataTables) -> Result<StatRestoreTables> {
    use crate::pawn_stats::{REPLICATED_FIELD, STATS_TABLE};
    let names = tables.rows(STATS_TABLE)?.to_vec();
    let replicated = (0..names.len())
        .map(|row| Ok(tables.row_bool(STATS_TABLE, REPLICATED_FIELD, row)? == Some(true)))
        .collect::<Result<Vec<_>>>()?;
    let starting = stat_map(
        &tables
            .row(STARTING_STATS_TABLE, STARTING_STATS_ROW)?
            .with_context(|| format!("{STARTING_STATS_TABLE} has no {STARTING_STATS_ROW} row"))?,
        "StatsGranted",
    );
    let by_name = |tables: &mut DataTables,
                   table: &str|
     -> Result<BTreeMap<String, serde_json::Map<String, serde_json::Value>>> {
        Ok(tables
            .objects(table)?
            .iter()
            .filter_map(|row| Some((row.get("Name")?.as_str()?.to_owned(), row.clone())))
            .collect())
    };
    let armour = by_name(tables, "D_Armour")?;
    let alterations = by_name(tables, "D_Alterations")?;
    let bonuses = by_name(tables, "D_ArmourSetBonus")?;
    let mut set_bonuses = BTreeMap::new();
    for (set, row) in by_name(tables, "D_ArmourSets")? {
        let rows = row
            .get("SetBonus")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(row_name)
            .filter_map(|name| bonuses.get(name))
            .map(|bonus| {
                let required = bonus
                    .get("RequiredGear")
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|count| i32::try_from(count).ok())
                    .unwrap_or(0);
                SetBonus {
                    required,
                    grants: stat_map(bonus, "StatsGranted"),
                }
            })
            .collect();
        set_bonuses.insert(set, rows);
    }
    let items = tables
        .objects(ITEMS_STATIC_TABLE)?
        .iter()
        .map(|row| ItemStatInfo {
            armour_set: names_row(row, "Armour")
                .and_then(|name| armour.get(&name))
                .and_then(|armour| names_row(armour, "ArmourSet")),
            attachment: names_row(row, "Attachments")
                .and_then(|name| alterations.get(&name))
                .map(|alteration| stat_map(alteration, "Stats"))
                .unwrap_or_default(),
        })
        .collect();
    let modifiers = tables.objects(MODIFIER_STATES_TABLE)?.to_vec();
    let modifier_grants = modifiers
        .iter()
        .map(|row| stat_map(row, "GrantedStats"))
        .collect();
    let overburdened = modifiers
        .iter()
        .position(|row| row.get("Name").and_then(serde_json::Value::as_str) == Some("Overburdened"))
        .context("D_ModifierStates has no Overburdened row")?;
    let carrying = CARRYING_QUERIES
        .iter()
        .map(|(query, stat)| {
            let row = tables
                .row(TAG_QUERIES_TABLE, query)?
                .with_context(|| format!("{TAG_QUERIES_TABLE} lacks {query}"))?;
            Ok((
                crate::experimental::tag_query::TagQuery::from_row(&serde_json::Value::Object(
                    row,
                ))?,
                (*stat).to_owned(),
            ))
        })
        .collect::<Result<_>>()?;
    Ok(StatRestoreTables {
        names,
        replicated,
        starting,
        items,
        set_bonuses,
        modifier_grants,
        overburdened: u16::try_from(overburdened)?,
        carrying,
    })
}

/// A `Base<X>_+` stat name in a `GrantedStats`/`ArmourStats` key
/// (`(Value="<name>")`).
fn granted_stat_name(key: &str) -> Option<&str> {
    key.strip_prefix("(Value=\"")?.strip_suffix("\")")
}

/// The `D_TagQueries` row whose items bind a linked inventory as a child
/// bag, whose weight adds to its inventory's (F-933).
const BAG_QUERY: &str = "Any_Bag";

/// What item weights read besides the item row.
struct Weighing {
    /// `Itemable` row name to its `Weight`; `None` when out of range.
    weights: BTreeMap<String, Option<i32>>,
    resource_tags: Vec<String>,
    bag_query: crate::experimental::tag_query::TagQuery,
}

/// An item row's weight in `RecalculateWeight` (F-933) given its tags with
/// parents: unmodelled without `weighing` or when its `AdditionalStats`
/// names a weight stat.
fn item_weight(
    row: &serde_json::Map<String, serde_json::Value>,
    tags: &std::collections::BTreeSet<String>,
    weighing: Option<&Weighing>,
) -> Result<ItemWeight> {
    let Some(weighing) = weighing else {
        return Ok(ItemWeight::Unmodelled);
    };
    if row
        .get("AdditionalStats")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|stats| stats.keys().any(|key| key.contains(WEIGHT_STAT_SUFFIX)))
    {
        return Ok(ItemWeight::Unmodelled);
    }
    let Some(itemable) = names_row(row, "Itemable") else {
        return Ok(ItemWeight::Weightless);
    };
    Ok(match weighing.weights.get(&itemable).copied().flatten() {
        Some(weight) => ItemWeight::Unit {
            weight,
            resource_container: item_matches_any_tag(row, &weighing.resource_tags)?,
            bag: weighing.bag_query.matches(tags),
        },
        None => ItemWeight::Unmodelled,
    })
}

/// A row handle field that names a row (not `None`).
fn names_row(row: &serde_json::Map<String, serde_json::Value>, field: &str) -> Option<String> {
    row.get(field)
        .and_then(row_name)
        .filter(|name| !name.is_empty() && *name != "None")
        .map(str::to_owned)
}

/// The data tables a returning pawn's inventory restore reads (F-969 to
/// F-971, F-976): every item row's tags, `VerifyItem` traits and equipped
/// grants, every slot query, and the pawn's `inventories` (as opened, in
/// the `D_Inventory` `Player` order) with their IDs, roles, starting slots
/// and slot templates.
pub fn inventory_restore_tables(
    tables: &mut DataTables,
    inventories: &[PawnInventory],
) -> Result<InventoryRestoreTables> {
    let spoil_times: BTreeMap<String, f64> = tables
        .objects("D_Decayable")?
        .iter()
        .filter_map(|row| {
            Some((
                row.get("Name")?.as_str()?.to_owned(),
                row.get("SpoilTime")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0),
            ))
        })
        .collect();
    let grants_of = |tables: &mut DataTables,
                     table: &str,
                     field: &str|
     -> Result<BTreeMap<String, BTreeMap<String, i32>>> {
        Ok(tables
            .objects(table)?
            .iter()
            .filter_map(|row| {
                let name = row.get("Name")?.as_str()?.to_owned();
                let grants = row
                    .get(field)
                    .and_then(serde_json::Value::as_object)
                    .map(|stats| {
                        stats
                            .iter()
                            .filter_map(|(key, value)| {
                                Some((
                                    granted_stat_name(key)?.to_owned(),
                                    i32::try_from(value.as_i64()?).ok()?,
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some((name, grants))
            })
            .collect())
    };
    let equippable = grants_of(tables, "D_Equippable", "GrantedStats")?;
    let armour = grants_of(tables, "D_Armour", "ArmourStats")?;
    let tag_names = |row: &serde_json::Map<String, serde_json::Value>| {
        let generated = row.get("Generated_Tags");
        ["GameplayTags", "ParentTags"]
            .into_iter()
            .filter_map(|list| generated?.get(list)?.as_array())
            .flatten()
            .filter_map(|tag| tag.get("TagName")?.as_str())
            // A container holds each tag's parents too, as the engine's
            // explicit-and-parent tag set does.
            .flat_map(|tag| {
                tag.match_indices('.')
                    .map(|(at, _)| tag[..at].to_owned())
                    .chain(std::iter::once(tag.to_owned()))
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    // Weights need every Itemable row's weight, the weighable resource
    // container query and the bag query (F-933); without them no weight is
    // modelled.
    let bag_query = tables
        .row(TAG_QUERIES_TABLE, BAG_QUERY)?
        .map(|row| {
            crate::experimental::tag_query::TagQuery::from_row(&serde_json::Value::Object(row))
        })
        .transpose()?;
    let weighing = if let Some(bag_query) = bag_query
        && tables.has_table(ITEMABLE_TABLE)
        && tables
            .row(TAG_QUERIES_TABLE, WEIGHABLE_RESOURCE_CONTAINER_QUERY)?
            .is_some()
    {
        let weights: BTreeMap<String, Option<i32>> = tables
            .objects(ITEMABLE_TABLE)?
            .iter()
            .filter_map(|row| {
                let weight = match row.get("Weight") {
                    None => Some(0),
                    Some(value) => value.as_i64().and_then(|weight| i32::try_from(weight).ok()),
                };
                Some((row.get("Name")?.as_str()?.to_owned(), weight))
            })
            .collect();
        Some(Weighing {
            weights,
            resource_tags: weighable_resource_tags(tables)?,
            bag_query,
        })
    } else {
        None
    };
    let mut items = Vec::new();
    let mut item_rows = BTreeMap::new();
    for (index, row) in tables.objects(ITEMS_STATIC_TABLE)?.iter().enumerate() {
        let index = u16::try_from(index).context("too many item rows")?;
        if let Some(name) = row.get("Name").and_then(serde_json::Value::as_str) {
            item_rows.entry(name.to_ascii_lowercase()).or_insert(index);
        }
        let mut grants: BTreeMap<String, i32> = BTreeMap::new();
        for (field, source) in [("Equippable", &equippable), ("Armour", &armour)] {
            if let Some(stats) = names_row(row, field).and_then(|name| source.get(&name)) {
                for (stat, value) in stats {
                    let total = grants.entry(stat.clone()).or_default();
                    *total = total.wrapping_add(*value);
                }
            }
        }
        let has = |field: &str| names_row(row, field).is_some();
        let tags = tag_names(row);
        let weight = item_weight(row, &tags, weighing.as_ref())?;
        items.push(ItemInfo {
            tags,
            traits: crate::experimental::inventory_restore::ItemTraits {
                actionable: has("Actionable"),
                combustible: has("Combustible"),
                transmutable: has("Transmutable"),
                itemable: has("Itemable"),
                fillable: has("Fillable"),
                durable: has("Durable"),
                decaying: names_row(row, "Decayable")
                    .and_then(|name| spoil_times.get(&name))
                    .is_some_and(|time| *time > 0.0),
                inventory_container: has("InventoryContainer"),
                living: has("LivingItem"),
            },
            grants,
            weight,
        });
    }
    let queries = tables
        .objects(TAG_QUERIES_TABLE)?
        .iter()
        .map(|row| {
            crate::experimental::tag_query::TagQuery::from_row(&serde_json::Value::Object(
                row.clone(),
            ))
            .ok()
        })
        .collect();
    let query_row = |tables: &mut DataTables, name: &str| -> Result<u16> {
        let index = tables
            .row_index(
                TAG_QUERIES_TABLE,
                &name.encode_utf16().collect::<Vec<u16>>(),
            )?
            .with_context(|| format!("{TAG_QUERIES_TABLE} lacks {name}"))?;
        Ok(u16::try_from(index)?)
    };
    let suit_queries = [
        query_row(tables, "Any_Oxygen")?,
        query_row(tables, "Any_Food")?,
        query_row(tables, "Any_Water")?,
    ];
    let info_rows = tables.objects(INVENTORY_INFO_TABLE)?.to_vec();
    let mut restore_inventories = Vec::with_capacity(inventories.len());
    for inventory in inventories {
        let info = info_rows
            .get(usize::from(inventory.info_row))
            .context("an inventory's info row is missing")?;
        let id_name = info
            .get("InventoryID")
            .and_then(|id| id.get("Value"))
            .and_then(serde_json::Value::as_str)
            .context("an inventory info row has no InventoryID")?;
        let inventory_id = tables
            .row_index(
                INVENTORY_ID_TABLE,
                &id_name.encode_utf16().collect::<Vec<u16>>(),
            )?
            .with_context(|| format!("{INVENTORY_ID_TABLE} lacks an inventory ID"))?;
        let role = match id_name {
            "Backpack" => InventoryRole::Backpack,
            "Upgrade" => InventoryRole::Upgrade,
            "Suit" => InventoryRole::Suit,
            "Equipment" => InventoryRole::Equipment,
            _ => InventoryRole::Other,
        };
        let starting_slots = match info.get("StartingSlots") {
            None => 0,
            Some(value) => value
                .as_i64()
                .and_then(|slots| i32::try_from(slots).ok())
                .context("an inventory's StartingSlots is not an integer")?,
        };
        let template_query = match info.get("SlotTemplate").and_then(row_name) {
            Some(name) => query_row(tables, name)?,
            None => u16::MAX,
        };
        restore_inventories.push(InventoryInfo {
            inventory_id: i32::try_from(inventory_id)?,
            role,
            starting_slots,
            template_query,
        });
    }
    Ok(InventoryRestoreTables {
        items,
        item_rows,
        queries,
        inventories: restore_inventories,
        suit_queries,
    })
}

/// The inventory a `D_InventoryInfo` row describes, empty: its row and its
/// `StartingSlots` empty slots (none when omitted), slot `i` querying the
/// `SlotOverrides` entry at `Location` `i`, else the `SlotTemplate`, as a
/// `D_TagQueries` row (F-836).
fn info_inventory(tables: &mut DataTables, name: &[u16]) -> Result<PawnInventory> {
    let index = tables
        .row_index(INVENTORY_INFO_TABLE, name)?
        .with_context(|| format!("{INVENTORY_INFO_TABLE} lacks an inventory"))?;
    let info = tables
        .row(INVENTORY_INFO_TABLE, &String::from_utf16(name)?)?
        .context("an inventory info row vanished")?;
    let starting = match info.get("StartingSlots") {
        None => 0,
        Some(value) => value
            .as_i64()
            .and_then(|slots| i32::try_from(slots).ok())
            .filter(|slots| (0..=MAX_STARTING_SLOTS).contains(slots))
            .context("an inventory's StartingSlots is out of range")?,
    };
    let template = info.get("SlotTemplate").and_then(row_name);
    // A malformed override fails, as a changed table shape would
    // otherwise send the template's query for its slot.
    let overrides: Vec<(i64, &str)> = match info.get("SlotOverrides") {
        None => Vec::new(),
        Some(entries) => entries
            .as_array()
            .context("an inventory's SlotOverrides is not an array")?
            .iter()
            .map(|entry| {
                let location = entry.get("Location").and_then(serde_json::Value::as_i64);
                let query = entry.get("Query").and_then(row_name);
                location
                    .zip(query)
                    .context("a slot override lacks its Location or Query row")
            })
            .collect::<Result<_>>()?,
    };
    let queries: Vec<String> = (0..starting)
        .map(|slot| {
            overrides
                .iter()
                .find(|(location, _)| *location == i64::from(slot))
                .map(|(_, query)| *query)
                .or(template)
                .map(str::to_owned)
                .context("an inventory slot has no query")
        })
        .collect::<Result<_>>()?;
    let mut slots = Vec::new();
    for (query, slot) in queries.iter().zip(0..) {
        let query_row = tables
            .row_index(
                TAG_QUERIES_TABLE,
                &query.encode_utf16().collect::<Vec<u16>>(),
            )?
            .and_then(|row| u16::try_from(row).ok())
            .with_context(|| format!("{TAG_QUERIES_TABLE} lacks a slot query"))?;
        slots.push(InventorySlot::empty(query_row, slot));
    }
    Ok(PawnInventory {
        info_row: u8::try_from(index).context("an inventory info row past 255")?,
        current_weight: None,
        slots: FastArrayContent {
            replication_key: INVENTORY_SLOTS_REPLICATION_KEY,
            items: slots,
        },
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ContainerItemGap {
    Guid,
    Owner,
    Alterations,
    LivingSlots,
    DynamicIndex,
    StatIndex,
    TickedStats,
    TickedInventory,
    TickedRowName,
}

fn unsent_container_fields(item: &SavedItem) -> impl Iterator<Item = ContainerItemGap> {
    use ContainerItemGap::*;
    [
        (!item.guid.is_empty()).then_some(Guid),
        (item.owner_lookup_id != -1).then_some(Owner),
        (!item.alterations.is_empty()).then_some(Alterations),
        (item.living_slots != 0).then_some(LivingSlots),
    ]
    .into_iter()
    .flatten()
}

fn check_container_item_fields(item: &SavedItem) -> Result<()> {
    ensure!(
        unsent_container_fields(item).next().is_none(),
        "a saved item carries fields the native server does not send yet"
    );
    Ok(())
}

fn container_property(property: i32) -> Result<u32> {
    u32::try_from(property)
        .ok()
        .filter(|property| i64::from(*property) <= DYNAMIC_ITEM_PROPERTIES_MAX_VALUE)
        .context("a saved dynamic item property is out of range")
}

fn check_stat_index(index: i32) -> Result<()> {
    ensure!(index == -1, "a saved item stat is indexed, not named");
    Ok(())
}

fn container_stat(index: i32, name: &[u16]) -> Result<ArchiveText> {
    check_stat_index(index)?;
    ArchiveText::new(name)
}

/// Collect each C016 mapping gap on a decoded item (F-1458). Stat names
/// already passed read_string_frame, which enforces the ArchiveText limits.
pub(crate) fn container_item_gaps(
    item: &SavedItem,
    wants_tick: bool,
) -> impl Iterator<Item = ContainerItemGap> {
    use ContainerItemGap::*;
    let dynamic = item
        .dynamic
        .iter()
        .any(|&(index, _)| container_property(index).is_err());
    let indexed = item
        .stats
        .iter()
        .any(|(index, _, _)| check_stat_index(*index).is_err());
    let tick = wants_tick.then_some(item).into_iter().flat_map(|item| {
        let invalid_name =
            char::decode_utf16(item.row_name.iter().copied()).any(|unit| unit.is_err());
        ticked_item_restrictions(item)
            .map(|(field, _)| field)
            .chain(invalid_name.then_some(TickedRowName))
    });
    unsent_container_fields(item)
        .chain(dynamic.then_some(DynamicIndex))
        .chain(indexed.then_some(StatIndex))
        .chain(tick)
}

/// Check the C016 item fields that can prevent mapping without consulting tables.
pub(crate) fn check_container_item(item: &SavedItem, wants_tick: bool) -> Result<()> {
    check_container_item_fields(item)?;
    for &(property, _) in &item.dynamic {
        container_property(property)?;
    }
    for (index, name, _) in &item.stats {
        container_stat(*index, name)?;
    }
    if wants_tick {
        ticked_item_name(item)?;
    }
    Ok(())
}

/// A saved container manager's inventories (`C016`, F-866, F-933), in list
/// order: each one's [`info_inventory`] with its saved items in their slots,
/// each item's `D_ItemsStatic` row, dynamic data and by-name stats, plus
/// `CurrentWeight` when `bInventoryWantsTick` is set and recalculates
/// non-zero. The slots' replication key counts one more change per item, as
/// captured. Fails on a list with empty positions (F-651; how the original
/// replicates them is unobserved), an item the native server cannot send yet
/// (a GUID, an owner, alterations, living slots or an indexed stat), a ticked
/// container item with custom stats or a nested inventory, a location outside
/// the slots or a row the tables lack.
pub fn container_inventories(
    tables: &mut DataTables,
    saved: &SavedContainerManager,
) -> Result<Vec<PawnInventory>> {
    ensure!(
        usize::try_from(saved.count).ok() == Some(saved.containers.len()),
        "the saved inventory list has empty positions"
    );
    let mut weighable_tags: Option<Vec<String>> = None;
    saved
        .containers
        .iter()
        .zip(0..)
        .map(|(container, expected)| {
            ensure!(
                container.index == expected,
                "the saved inventory list has empty positions"
            );
            let mut inventory = info_inventory(tables, &container.info)?;
            for item in &container.items {
                check_container_item_fields(item)?;
                let row = tables
                    .row_index(ITEMS_STATIC_TABLE, &item.row_name)?
                    .and_then(|row| u16::try_from(row).ok())
                    .with_context(|| format!("{ITEMS_STATIC_TABLE} lacks a saved item"))?;
                let dynamic = item
                    .dynamic
                    .iter()
                    .map(|&(property, value)| Ok((container_property(property)?, value)))
                    .collect::<Result<_>>()?;
                let stats = item
                    .stats
                    .iter()
                    .map(|(index, name, value)| Ok((container_stat(*index, name)?, *value)))
                    .collect::<Result<_>>()?;
                let slot = usize::try_from(item.location)
                    .ok()
                    .and_then(|location| inventory.slots.items.get_mut(location))
                    .context("a saved item lies outside its inventory's slots")?;
                ensure!(slot.item.is_none(), "two saved items share a slot");
                slot.item = Some(SlotItem {
                    dynamic,
                    stats,
                    ..SlotItem::new(row)?
                });
                inventory.slots.replication_key += 1;
            }
            let mut restored = RestoredContainerInventory::from_c016_restore(
                Some(AUTHORITY_LOCAL_ROLE),
                container.wants_tick,
            );
            if container.wants_tick {
                let tags = match &weighable_tags {
                    Some(tags) => tags,
                    None => weighable_tags.insert(weighable_resource_tags(tables)?),
                };
                let mut ordered_items: Vec<&SavedItem> = container.items.iter().collect();
                ordered_items.sort_unstable_by_key(|item| item.location);
                let slot_inputs: Vec<ItemWeightInput> = ordered_items
                    .into_iter()
                    .map(|item| ticked_item_weight_input(tables, item, tags))
                    .collect::<Result<_>>()?;
                let weight = recalculate_inventory_weight(
                    DEFAULT_CDO_CURRENT_WEIGHT,
                    true,
                    true,
                    false,
                    false,
                    &slot_inputs,
                    &[],
                )
                .context("container manager owner is ineligible")?
                .current_weight;
                restored.tick_if_enabled(|| weight);
            }
            inventory.current_weight = restored.initial_open_weight();
            Ok(inventory)
        })
        .collect()
}

/// The most starting slots one inventory may list.
pub(crate) const MAX_STARTING_SLOTS: i32 = 1_024;

/// A fresh player's vitals (F-836): full at the maxima the starting stats
/// grant (`BaseMaximum{Health,Stamina,Oxygen,Water,Food}_+`), the growth
/// row `Player` and biome row 0.
pub fn fresh_player_vitals(tables: &mut DataTables) -> Result<CharacterVitals> {
    let row = tables
        .row(STARTING_STATS_TABLE, STARTING_STATS_ROW)?
        .with_context(|| format!("{STARTING_STATS_TABLE} has no {STARTING_STATS_ROW} row"))?;
    let granted = row
        .get("StatsGranted")
        .and_then(serde_json::Value::as_object)
        .context("the starting stats grant no map")?;
    // Keys are exported as `(Value="<stat row>")`.
    let stat = |name: &str| -> Result<i32> {
        granted
            .get(&format!("(Value=\"{name}\")"))
            .and_then(serde_json::Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .with_context(|| format!("the starting stats grant no {name}"))
    };
    let (health, stamina, oxygen, water, food) = (
        stat("BaseMaximumHealth_+")?,
        stat("BaseMaximumStamina_+")?,
        stat("BaseMaximumOxygen_+")?,
        stat("BaseMaximumWater_+")?,
        stat("BaseMaximumFood_+")?,
    );
    let growth = tables
        .row_index(
            CHARACTER_GROWTH_TABLE,
            &PLAYER_GROWTH_ROW.encode_utf16().collect::<Vec<u16>>(),
        )?
        .with_context(|| format!("{CHARACTER_GROWTH_TABLE} has no {PLAYER_GROWTH_ROW} row"))?;
    Ok(CharacterVitals {
        health,
        max_health: health,
        stamina,
        max_stamina: stamina,
        oxygen,
        max_oxygen: oxygen,
        water,
        max_water: water,
        food,
        max_food: food,
        biome_row: 0,
        growth_row: u8::try_from(growth).context("the growth row past 255")?,
    })
}

/// What a loaded world's preserved prospect adds to the GameState open: its
/// `ReplicatedActiveProspect` from the save's `ProspectInfo`, with
/// `ElapsedTime` from the recorded level clock and no member playing (no
/// connection is matched to a member), as the original showed for its
/// loaded save (F-801); the game mode record's values; and the restored
/// level clock (F-803); and a time-of-day clock from the saved `TimeOfDay`
/// (F-806). The original's rate curve is world data and out of scope: the
/// clock runs at the constant rate whose day lasts the saved positive
/// `SecondsPerGameDay`.
pub struct SavedGameState {
    pub values: BTreeMap<u32, RepValue>,
    /// The active prospect the values replicate (no member playing), which
    /// a member's Join refreshes ([`PeerLab::enable_member_refresh`]).
    pub prospect: crate::experimental::prospect_info::ProspectInfo,
    pub level_time_elapsed_sec: Option<i32>,
    pub time_of_day: Option<TimeOfDayClock>,
    /// Saved session flags that the data tables do not list (or all of
    /// them without tables); they are not replicated.
    pub unmapped_session_flags: usize,
    /// The saved missions `LockedMissions` lists while their locks last
    /// ([`locked_missions`]); empty without tables.
    pub locked_missions: Vec<LockedMission>,
    /// Stitched quest actors (`C019`, `F-934`, `F-935`) in channel-open order,
    /// ready to compose with a release's `QuestOpenBasePlan`; empty when the
    /// save has no `C019` records or when quest stitching was skipped.
    pub quests: Vec<StitchedQuest>,
    /// Saved `C019` quest actors that could not be stitched or opened, with
    /// the reason; when present, any saved `QuestManager` (`C018`) is also
    /// skipped so `InitialQuest` never points to an unopened quest actor.
    pub skipped_quests: Option<(usize, String)>,
    /// The saved quest manager state (`C018`) and its faction mission's
    /// `D_FactionMissions` row (F-861); `None` without the record, without
    /// tables or when the table lacks the mission (a skipped manager).
    pub quest_manager: Option<(SavedQuestManager, u8)>,
    /// The saved player history (`C024`), when the save has the record
    /// (F-862).
    pub player_history: Option<Vec<PlayerHistoryEntry>>,
    /// The saved FLOD tile count (`C013`), when the save has the record
    /// (F-914).
    pub flod_tiles: Option<i32>,
    /// The saved container inventories (`C016`, F-866) as sendable
    /// inventories; `None` without the record or without tables (as the
    /// QuestManager, without a skip reason).
    pub inventory_containers: Option<Vec<PawnInventory>>,
    /// Managers whose saved state the native server cannot send yet, with
    /// the reason; they stay closed.
    pub skipped_managers: Vec<(ManagerSlot, String)>,
}

/// The saved missions `AIcarusGameModeSurvival::UpdateLockedMissions`
/// keeps (F-834), in saved order: those whose status (its low byte) is
/// neither 2 nor 3 and whose `D_FactionMissions` row does not clear
/// [`RETRY_TIMEOUT_FIELD`]. Missions the table lacks are skipped, as by the
/// original; so are rows past 255, which no 1-byte enumerator names.
pub fn locked_missions(
    history: &[MissionHistoryRecord],
    tables: &mut DataTables,
) -> Result<Vec<LockedMission>> {
    let mut missions = Vec::new();
    for record in history {
        if matches!(record.status.to_le_bytes()[0], 2 | 3) {
            continue;
        }
        let Some(index) = tables.row_index(FACTION_MISSIONS_TABLE, &record.mission)? else {
            continue;
        };
        if tables.row_bool(FACTION_MISSIONS_TABLE, RETRY_TIMEOUT_FIELD, index)? == Some(false) {
            continue;
        }
        if let Ok(row) = u8::try_from(index) {
            missions.push(LockedMission {
                row,
                end_time: record.end_time,
            });
        }
    }
    Ok(missions)
}

/// `D_ProspectList`: a prospect row's `WorldStatList` names the
/// `D_ProspectStats` rows whose `WorldStats` the world starts with.
pub const PROSPECT_LIST_TABLE: &str = "D_ProspectList";
pub const PROSPECT_STATS_TABLE: &str = "D_ProspectStats";
/// The world stats `AIcarusGameStateSurvival::UpdateIsOpenWorldProspect`
/// reads for `bIsOpenWorldProspect` and `bIsOutpostProspect` (F-911).
const OPEN_WORLD_STAT: &str = "WorldIsOpenWorldProspect_?";
const OUTPOST_STAT: &str = "WorldIsOutpostProspect_?";

/// The GameState's `bIsOpenWorldProspect` and `bIsOutpostProspect` for the
/// prospect row `prospect` (F-911): each is set when the `WorldStats` of
/// the row's `WorldStatList` entries grant its stat a positive total, as
/// the original sets them from the world's stats. Without either table, or
/// for a prospect the table lacks, neither is set; a malformed entry fails.
pub fn prospect_world_flags(tables: &mut DataTables, prospect: &[u16]) -> Result<[bool; 2]> {
    if !tables.has_table(PROSPECT_LIST_TABLE) || !tables.has_table(PROSPECT_STATS_TABLE) {
        return Ok([false; 2]);
    }
    let Some(row) = tables.row(PROSPECT_LIST_TABLE, &String::from_utf16_lossy(prospect))? else {
        return Ok([false; 2]);
    };
    let listed: Vec<String> = match row.get("WorldStatList") {
        None => Vec::new(),
        Some(list) => list
            .as_array()
            .context("a prospect's WorldStatList is not an array")?
            .iter()
            .map(|entry| row_name(entry).map(str::to_owned))
            .collect::<Option<_>>()
            .context("a WorldStatList entry names no row")?,
    };
    let mut totals = [0_i64; 2];
    for name in listed {
        let Some(stats) = tables.row(PROSPECT_STATS_TABLE, &name)? else {
            continue;
        };
        let Some(granted) = stats.get("WorldStats") else {
            continue;
        };
        let granted = granted
            .as_object()
            .context("a prospect stats row's WorldStats is not a map")?;
        // Keys are exported as `(Value="<stat row>")`.
        for (total, stat) in totals.iter_mut().zip([OPEN_WORLD_STAT, OUTPOST_STAT]) {
            if let Some(value) = granted.get(&format!("(Value=\"{stat}\")")) {
                *total += value
                    .as_i64()
                    .context("a world stat grant is not an integer")?;
            }
        }
    }
    Ok(totals.map(|total| total > 0))
}

/// With the official server's data tables (F-828), the saved session flags
/// also replicate as `SessionFlags` row indices in saved order (F-830), the
/// saved mission history yields the [`locked_missions`] (F-834), the
/// prospect's row sets the open-world and outpost flags
/// ([`prospect_world_flags`], F-911), and `D_Quests` stitches any saved
/// `C019` quest actors (`F-934`, `F-935`).
pub fn saved_game_state(
    section: &PreservedSection,
    mut tables: Option<&mut DataTables>,
) -> Result<SavedGameState> {
    let payload = section.verified_payload()?;
    let saved = crate::prospect::saved_prospect_from_payload(&payload)?;
    let level_time = saved
        .game_mode
        .as_ref()
        .map(|mode| mode.level_time_elapsed_sec);
    let prospect = saved
        .info
        .for_session(level_time.unwrap_or(saved.info.elapsed_time), |_| false);
    let mut values = active_prospect_values(&prospect)?;
    let mut unmapped_session_flags = 0;
    let mut locked = Vec::new();
    if let Some(mode) = &saved.game_mode {
        values.extend(saved_game_mode_values(mode));
        let mut indices = Vec::new();
        match tables.as_deref_mut() {
            Some(tables) => {
                locked = locked_missions(&mode.mission_history, tables)?;
                for name in &mode.session_flags {
                    match tables
                        .row_index(SESSION_FLAGS_TABLE, name)?
                        .and_then(|index| u8::try_from(index).ok())
                    {
                        Some(index) => indices.push(index),
                        None => unmapped_session_flags += 1,
                    }
                }
            }
            None => unmapped_session_flags = mode.session_flags.len(),
        }
        if !indices.is_empty() {
            values.insert(handle::SESSION_FLAGS, session_flags_value(&indices));
        }
    }
    if let Some(tables) = tables.as_deref_mut() {
        let [open_world, outpost] = prospect_world_flags(tables, &saved.info.prospect_dt_key)?;
        for (handle, set) in [
            (handle::IS_OPEN_WORLD_PROSPECT, open_world),
            (handle::IS_OUTPOST_PROSPECT, outpost),
        ] {
            if set {
                values.insert(handle, RepValue::Bool(true));
            }
        }
    }
    let time_of_day = saved
        .game_mode
        .as_ref()
        .filter(|mode| mode.seconds_per_game_day > 0)
        .map(|mode| {
            RateCurve::for_seconds_per_game_day(mode.seconds_per_game_day)
                .map(|curve| TimeOfDayClock::new(curve, mode.time_of_day))
        })
        .transpose()?;
    let mut skipped_managers = Vec::new();
    let inventory_containers = match (&saved.inventory_containers, tables.as_deref_mut()) {
        (Some(containers), Some(tables)) => match container_inventories(tables, containers) {
            Ok(inventories) => Some(inventories),
            Err(error) => {
                skipped_managers.push((ManagerSlot::InventoryContainer, format!("{error:#}")));
                None
            }
        },
        _ => None,
    };
    let session_flags = saved
        .game_mode
        .as_ref()
        .map_or(&[][..], |mode| mode.session_flags.as_slice());
    let mut quests = Vec::new();
    let mut skipped_quests = None;
    let effective_quest_manager = match tables.as_deref_mut() {
        Some(tables) if tables.has_table(QUESTS_TABLE) => {
            let quest_rows = quest_table_rows(tables.objects(QUESTS_TABLE)?)?;
            match stitch_saved_quests(
                &saved.quests,
                saved.quest_manager.as_ref(),
                session_flags,
                &quest_rows,
            ) {
                Ok(stitched) => {
                    quests = stitched.quests;
                    stitched.quest_manager
                }
                Err(error) => {
                    let reason = format!("{error:#}");
                    skipped_quests = Some((saved.quests.len(), reason.clone()));
                    if saved.quest_manager.is_some() {
                        skipped_managers.push((ManagerSlot::Quest, reason));
                    }
                    None
                }
            }
        }
        other_tables if !saved.quests.is_empty() => {
            let reason = format!("saved C019 quest actors require {QUESTS_TABLE}");
            skipped_quests = Some((saved.quests.len(), reason.clone()));
            if saved.quest_manager.is_some() && other_tables.is_some() {
                skipped_managers.push((ManagerSlot::Quest, reason));
            }
            None
        }
        // Even without D_Quests, an empty batch must clear the manager's
        // stale initial link. Stitching needs no rows for this case (F-934).
        Some(_) => {
            stitch_saved_quests(&[], saved.quest_manager.as_ref(), session_flags, &[])?
                .quest_manager
        }
        None => None,
    };
    let quest_manager = match (effective_quest_manager, tables) {
        (Some(quest), Some(tables)) => {
            let row = tables
                .row_index(FACTION_MISSIONS_TABLE, &quest.faction_mission)?
                .and_then(|index| u8::try_from(index).ok());
            if row.is_none() {
                let reason = format!(
                    "the saved faction mission is not a 1-byte {FACTION_MISSIONS_TABLE} row"
                );
                if !quests.is_empty() {
                    skipped_quests = Some((quests.len(), reason.clone()));
                    quests.clear();
                }
                skipped_managers.push((ManagerSlot::Quest, reason));
            }
            row.map(|row| (quest, row))
        }
        _ => None,
    };
    Ok(SavedGameState {
        values,
        prospect,
        level_time_elapsed_sec: level_time,
        time_of_day,
        unmapped_session_flags,
        locked_missions: locked,
        quests,
        skipped_quests,
        quest_manager,
        player_history: saved.player_history,
        flod_tiles: saved.flod_tiles,
        inventory_containers,
        skipped_managers,
    })
}

/// Add this server's save settings to `lab`'s GameState (F-810): its
/// autosave interval as `TimeBetweenSaves` and as the state-save interval
/// of a locally saving server's `NetworkingStatus`, which then lists the
/// joined players.
pub fn apply_server_settings(lab: &mut PeerLab, autosave_seconds: u64) -> Result<()> {
    let interval = autosave_seconds as f32;
    lab.extend_game_state_values(BTreeMap::from([(
        handle::TIME_BETWEEN_SAVES,
        RepValue::Float(interval.to_bits()),
    )]))?;
    lab.enable_networking_status(NetworkingStatus::local(interval))
}

/// What [`apply_saved_game_state`] replicated beyond the values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedGameState {
    /// Saved session flags that could not be replicated.
    pub unmapped_session_flags: usize,
    /// Missions `LockedMissions` lists while their locks last.
    pub locked_missions: usize,
    /// Channels opened for the save's stitched `C019` quest actors, in
    /// opening order (`F-934`).
    pub quest_channels: Vec<u32>,
    /// Saved `C019` quest actors that could not be opened, with the reason.
    pub skipped_quests: Option<(usize, String)>,
    /// The managers the save's state opened, with their channels, in
    /// opening order (F-861, F-862, F-866).
    pub saved_managers: Vec<(ManagerSlot, u32)>,
    /// Managers whose saved state could not be sent, with the reason.
    pub skipped_managers: Vec<(ManagerSlot, String)>,
}

/// Add a loaded world's [`saved_game_state`] to `lab`'s GameState open,
/// open any stitched `C019` quest actors (`F-934`), and open those of
/// `saved_managers` (the release's plans) whose state the save supplies after
/// the other managers: the QuestManager with the saved quest state (F-861),
/// the InventoryContainerManager with the saved container inventories (F-866),
/// the PlayerHistoryTracker with the saved history (F-862) and the FLOD
/// manager with the saved tile count (F-914). A Join naming a saved
/// associated member refreshes the active prospect (F-822, F-945).
pub fn apply_saved_game_state(
    lab: &mut PeerLab,
    section: &PreservedSection,
    tables: Option<&mut DataTables>,
    saved_managers: Vec<(ManagerSlot, ManagerOpenPlan)>,
) -> Result<AppliedGameState> {
    let mut saved = saved_game_state(section, tables)?;
    // The container inventories a returning pawn's items link (F-985).
    if let Some(inventories) = &saved.inventory_containers {
        lab.set_linked_inventories(
            inventories
                .iter()
                .zip(0_i32..)
                .map(|(inventory, index)| {
                    (
                        index,
                        inventory
                            .slots
                            .items
                            .iter()
                            .filter_map(|slot| slot.item.as_ref().map(|item| item.row))
                            .collect(),
                    )
                })
                .collect(),
        )?;
    }
    let mut quest_plans = Vec::new();
    if !saved.quests.is_empty() {
        let built = match lab.quest_open_base() {
            Some(base) => saved
                .quests
                .iter()
                .map(|quest| base.quest_plan(quest))
                .collect::<Result<Vec<_>>>(),
            None => Err(anyhow::anyhow!(
                "the release profile has no qualified quest open plan"
            )),
        };
        match built {
            Ok(plans) => quest_plans = plans,
            Err(error) => {
                let reason = format!("{error:#}");
                saved.skipped_quests = Some((saved.quests.len(), reason.clone()));
                if saved.quest_manager.take().is_some() {
                    saved.skipped_managers.push((ManagerSlot::Quest, reason));
                }
            }
        }
    }
    // The managers join last, after every other step that can fail.
    let mut quest_manager_plan = None;
    let mut manager_plans = Vec::new();
    for (slot, plan) in saved_managers {
        match slot {
            ManagerSlot::Quest => match &saved.quest_manager {
                Some((quest, row)) => match plan.with_quest_state(quest, *row) {
                    Ok(plan) => quest_manager_plan = Some((slot, plan)),
                    Err(error) => {
                        let reason = format!("{error:#}");
                        if !quest_plans.is_empty() {
                            saved.skipped_quests = Some((quest_plans.len(), reason.clone()));
                            quest_plans.clear();
                        }
                        saved.skipped_managers.push((slot, reason));
                    }
                },
                None => continue,
            },
            ManagerSlot::InventoryContainer => match &saved.inventory_containers {
                Some(inventories) => match plan.with_container_inventories(inventories.clone()) {
                    Ok(plan) => manager_plans.push((slot, plan)),
                    Err(error) => saved.skipped_managers.push((slot, format!("{error:#}"))),
                },
                None => continue,
            },
            ManagerSlot::PlayerHistory => match &saved.player_history {
                Some(history) => match plan.with_player_history(history) {
                    Ok(plan) => manager_plans.push((slot, plan)),
                    Err(error) => saved.skipped_managers.push((slot, format!("{error:#}"))),
                },
                None => continue,
            },
            ManagerSlot::Flod => match saved.flod_tiles {
                Some(count) => match plan.with_flod_tiles(count) {
                    Ok(plan) => manager_plans.push((slot, plan)),
                    Err(error) => saved.skipped_managers.push((slot, format!("{error:#}"))),
                },
                None => continue,
            },
            _ => continue,
        }
    }
    if saved.quest_manager.is_some()
        && quest_manager_plan.is_none()
        && !saved
            .skipped_managers
            .iter()
            .any(|(slot, _)| *slot == ManagerSlot::Quest)
    {
        let reason = "the release profile has no QuestManager open plan".to_owned();
        if !quest_plans.is_empty() {
            saved.skipped_quests = Some((quest_plans.len(), reason.clone()));
            quest_plans.clear();
        }
        saved.skipped_managers.push((ManagerSlot::Quest, reason));
    }
    lab.extend_game_state_values(saved.values)?;
    lab.enable_member_refresh(saved.prospect)?;
    let locked_missions = saved.locked_missions.len();
    if let Some(level_time) = saved.level_time_elapsed_sec {
        lab.set_game_state_level_time(level_time)?;
        if locked_missions > 0 {
            lab.enable_locked_missions(saved.locked_missions)?;
        }
    }
    if let Some(clock) = saved.time_of_day {
        lab.enable_time_of_day(clock)?;
    }
    let quest_count = quest_plans.len();
    let quest_manager_slot = quest_manager_plan.as_ref().map(|(slot, _)| *slot);
    let mut opened_managers = Vec::new();
    let quest_channels = match lab.add_quest_opens_with_manager(quest_plans, quest_manager_plan) {
        Ok((channels, opened_channel)) => {
            if let (Some(slot), Some(channel)) = (quest_manager_slot, opened_channel) {
                opened_managers.push((slot, channel));
            }
            channels
        }
        Err(error) => {
            let reason = format!("{error:#}");
            if quest_count > 0 {
                saved.skipped_quests = Some((quest_count, reason.clone()));
            }
            if quest_manager_slot.is_some() {
                saved.skipped_managers.push((ManagerSlot::Quest, reason));
            }
            Vec::new()
        }
    };
    for (slot, plan) in manager_plans {
        match lab.add_manager_open(slot, plan) {
            Ok(channel) => opened_managers.push((slot, channel)),
            Err(error) => saved.skipped_managers.push((slot, format!("{error:#}"))),
        }
    }
    Ok(AppliedGameState {
        unmapped_session_flags: saved.unmapped_session_flags,
        locked_missions,
        quest_channels,
        skipped_quests: saved.skipped_quests,
        saved_managers: opened_managers,
        skipped_managers: saved.skipped_managers,
    })
}

/// Session counts kept after [`teardown`] so a repeated call and the final
/// record report the same values.
#[derive(Resource, Clone, Debug)]
struct ClosedSessions {
    sessions: SessionCounts,
    controller_receive: ControllerReceiveDiagnostics,
    pawn_receive: PawnReceiveDiagnostics,
}

/// Peer-lab parameters for `network`: admission enabled with `max_players`
/// as the occupancy limit. The peer table holds twice the admitted slots so
/// sessions beyond capacity can still complete a handshake and receive the
/// admission Failure instead of silence.
pub fn peer_lab_config(network: &NetworkConfig) -> PeerLabConfig {
    let defaults = PeerLabAdmission::default();
    let max_players = i32::try_from(network.max_players).unwrap_or(i32::MAX);
    let admission = PeerLabAdmission {
        policy: AdmissionPolicy {
            max_players,
            max_spectators: SPECTATOR_SLOTS as i32,
            join_password: network.join_password,
            ..defaults.policy
        },
        ..defaults
    };
    PeerLabConfig {
        max_peers: 2 * (network.max_players + SPECTATOR_SLOTS) as usize,
        idle_timeout: network.session_timeout(),
        begin_timeout: network.begin_timeout(),
        admission: Some(admission),
        ..PeerLabConfig::default()
    }
}

/// A bound session socket and the server's own release pin its Hello
/// version check uses, if one is configured.
pub struct BoundNetwork {
    pub lab: PeerLab,
    pub release: Option<ReleasePin>,
    /// Protocol row identities and independently authored gameplay values.
    pub tables: Option<DataTables>,
    /// The release's plans of the managers that open only with a save's
    /// state ([`apply_saved_game_state`]).
    pub saved_managers: Vec<(ManagerSlot, ManagerOpenPlan)>,
    /// Bound to the same release/version/level as this host's controller plan.
    /// Kept private so an authored declaration cannot replace session identity.
    authored_session: Option<crate::session_replication::SessionReplication>,
    declaration: Option<crate::native_replication::AuthoredReplication>,
    shared_objects: Vec<crate::config::SharedObjectConfig>,
    shared_object_bounds: Vec<crate::config::SharedObjectBounds>,
    player_body: Option<crate::config::PlayerBody>,
    player_context: Option<crate::native_players::PlayerContext>,
}

/// Load and validate the configured release profile (bounded regular-file
/// read), or `None` when `release_profile` is unset.
pub fn release_profile(network: &NetworkConfig) -> Result<Option<ReleaseProfile>> {
    network
        .release_profile
        .as_deref()
        .map(|path| {
            read_configuration(path)
                .and_then(|text| ReleaseProfile::parse(&text))
                .with_context(|| format!("load network.release_profile {}", path.display()))
        })
        .transpose()
}

fn validate_runtime_tables(tables: &mut DataTables) -> Result<()> {
    tables.rows(SESSION_FLAGS_TABLE)?;
    tables.rows(FACTION_MISSIONS_TABLE)?;
    tables.row_bool(FACTION_MISSIONS_TABLE, RETRY_TIMEOUT_FIELD, 0)?;
    if tables.has_table(QUESTS_TABLE) {
        quest_table_rows(tables.objects(QUESTS_TABLE)?)?;
    }
    pawn_content(Some(tables))?;
    Ok(())
}

/// `network.data_pak`'s row identities bound to `network.authored_gameplay`'s
/// values, loaded and checked as [`bind`] does before its socket binds (so
/// a caller can preflight them); `None` when neither is configured. The two
/// are configured together or not at all.
pub fn data_tables(network: &NetworkConfig) -> Result<Option<DataTables>> {
    data_tables_with_pin(network, None, || {
        Ok(release_profile(network)?.map(|profile| profile.pin))
    })
}

fn data_tables_with_pin(
    network: &NetworkConfig,
    official: Option<&Path>,
    release_pin: impl FnOnce() -> Result<Option<ReleasePin>>,
) -> Result<Option<DataTables>> {
    ensure!(
        !network.installed_row_catalog,
        "network.installed_row_catalog requires startup with a server data directory"
    );
    ensure!(
        network.data_pak.is_some() == network.authored_gameplay.is_some(),
        "network.data_pak and network.authored_gameplay must be configured together; packaged gameplay values are not runtime inputs"
    );
    network
        .data_pak
        .as_deref()
        .map(|path| {
            let gameplay = network
                .authored_gameplay
                .as_deref()
                .expect("validated pair");
            let catalog_context = || format!("load network.data_pak {}", path.display());
            let mut tables = DataTables::runtime_with_catalog(gameplay, || {
                open_configured_data_pak(path, official, release_pin)
            })
            .with_context(catalog_context)?;
            validate_runtime_tables(&mut tables).with_context(catalog_context)?;
            Ok(tables)
        })
        .transpose()
}

/// Read only the installed row projection named by the receipt for this release.
/// The data directory is the same one used by the native server.
pub fn installed_row_catalog(
    data_dir: &Path,
    profile: &ReleaseProfile,
) -> Result<crate::data_pak::ProtocolRowCatalog> {
    let official = data_dir.join(OFFICIAL_DIR);
    match open_installed_catalog(&official, profile, true)? {
        InstalledCatalog::Rows(catalog) => Ok(catalog),
        InstalledCatalog::Pak(_) => bail!("expected an installed row identity catalog"),
    }
}

/// Validate authored gameplay against a row projection using the same table
/// checks as native startup.
pub fn data_tables_from_row_catalog(
    catalog: crate::data_pak::ProtocolRowCatalog,
    gameplay: &Path,
) -> Result<DataTables> {
    let bytes = read_gameplay_bytes(gameplay)?;
    let mut tables = DataTables::runtime_catalog_bytes(catalog, &bytes)?;
    validate_runtime_tables(&mut tables)?;
    Ok(tables)
}

fn installed_runtime_tables(
    official: &Path,
    profile: &ReleaseProfile,
    projection_required: bool,
    gameplay: &[u8],
) -> Result<(DataTables, InstalledCatalogKind)> {
    let load = || -> Result<_> {
        let (mut tables, kind) = open_installed_catalog(official, profile, projection_required)?
            .into_tables(gameplay)?;
        validate_runtime_tables(&mut tables)?;
        Ok((tables, kind))
    };
    load().with_context(|| {
        format!(
            "load installed official data from {}. Verify or refresh it with install-official-data",
            official.display()
        )
    })
}

/// Everything the pawn open takes from the data tables: its content and the
/// restore tables a returning pawn needs. [`bind`] composes it before its
/// socket binds, so a profile lacking a table those read fails first.
pub struct PawnTables {
    content: PawnContent,
    item_rows: Option<Vec<String>>,
    inventory_restore: Option<InventoryRestoreTables>,
    modifier_restore: Option<ModifierRestoreTables>,
    stat_restore: Option<StatRestoreTables>,
}

/// [`PawnTables`] from `tables`: the [`pawn_content`], and with
/// `D_ItemsStatic` the item rows plus each restore whose tables the pak
/// holds (inventories and stats only for a pawn with inventories); an
/// authored profile lacking a table one of them reads is refused here.
pub fn pawn_tables(mut tables: Option<&mut DataTables>) -> Result<PawnTables> {
    let mut out = PawnTables::opening(tables.as_deref_mut())?;
    let Some(tables) = tables.filter(|tables| tables.has_table(ITEMS_STATIC_TABLE)) else {
        return Ok(out);
    };
    out.item_rows = Some(tables.rows(ITEMS_STATIC_TABLE)?.to_vec());
    // A data.pak without the item trait and query tables leaves saved
    // inventories unrestored; one with them must build.
    let inventories = !out.content.inventories.is_empty();
    if inventories
        && INVENTORY_RESTORE_TABLES
            .iter()
            .all(|table| tables.has_table(table))
    {
        out.inventory_restore = Some(
            inventory_restore_tables(tables, &out.content.inventories)
                .context("build the inventory restore tables")?,
        );
    }
    if tables.has_table(MODIFIER_STATES_TABLE) {
        out.modifier_restore =
            Some(modifier_restore_tables(tables).context("build the modifier restore tables")?);
    }
    // Stats follow the inventories, so they need the inventory restore's
    // tables as well as their own.
    if inventories
        && INVENTORY_RESTORE_TABLES
            .iter()
            .chain(&STAT_RESTORE_TABLES)
            .all(|table| tables.has_table(table))
    {
        out.stat_restore =
            Some(stat_restore_tables(tables).context("build the stat restore tables")?);
    }
    Ok(out)
}

impl PawnTables {
    fn opening(tables: Option<&mut DataTables>) -> Result<Self> {
        Ok(Self {
            content: pawn_content(tables)?,
            item_rows: None,
            inventory_restore: None,
            modifier_restore: None,
            stat_restore: None,
        })
    }

    /// How many stat pairs the pawn open carries: 0 without tables.
    pub fn stat_count(&self) -> usize {
        self.content
            .stats
            .as_ref()
            .map_or(0, |stats| stats.items.len())
    }

    /// Enable `pawn`'s open with this content and these restores.
    fn install(self, lab: &mut PeerLab, pawn: PawnOpenPlan) -> Result<()> {
        lab.enable_pawn_open(pawn, PAWN_CHANNEL_INDEX, self.content)?;
        if let Some(rows) = &self.item_rows {
            lab.enable_pawn_restore_item_rows(rows)?;
        }
        if let Some(tables) = self.inventory_restore {
            lab.enable_inventory_restore(tables)?;
        }
        if let Some(tables) = self.modifier_restore {
            lab.enable_modifier_restore(tables)?;
        }
        if let Some(tables) = self.stat_restore {
            lab.enable_stat_restore(tables)?;
        }
        Ok(())
    }
}

/// How many stat pairs a fresh player's pawn open carries with `tables`
/// ([`pawn_content`]): 0 without tables. Composes all of [`pawn_tables`], so
/// a caller can preflight every table the pawn open reads before
/// networking.
pub fn fresh_pawn_stat_count(tables: Option<&mut DataTables>) -> Result<usize> {
    Ok(pawn_tables(tables)?.stat_count())
}

/// Validate `network`, load its release profile and only then bind its
/// socket, or return `None` when disabled.
pub fn bind(network: &NetworkConfig) -> Result<Option<BoundNetwork>> {
    if !network.enabled {
        return Ok(None);
    }
    network.validate()?;
    bind_with_parameters(network, peer_lab_config(network))
}

/// Bind with explicit authored lab transport/admission parameters. This shares
/// the production release/session planning path; limits and map come from the
/// caller rather than a second test-only installation path.
pub fn bind_with_parameters(
    network: &NetworkConfig,
    config: PeerLabConfig,
) -> Result<Option<BoundNetwork>> {
    bind_session(network, config, None)
}

/// Connected research with explicit admission parameters, including the map
/// shared by Welcome and every release-specific actor-open plan.
pub fn bind_authenticated_with_parameters(
    network: &NetworkConfig,
    config: PeerLabConfig,
    address: SocketAddrV4,
    authenticator: crate::steam_service::AuthClient,
) -> Result<Option<BoundNetwork>> {
    ensure!(
        network.release_profile.is_some(),
        "authenticated listener requires a release profile"
    );
    bind_session(network, config, Some((address, authenticator)))
}

/// Owned, transport-free session. All lab installation uses the same validators
/// as a live listener, without opening a temporary or production socket.
pub struct PreparedSession {
    network: NetworkConfig,
    bound: BoundNetwork,
    pub(crate) installed_catalog: Option<InstalledCatalogKind>,
    player_context_prepared: bool,
    clock_prepared: bool,
}

impl PreparedSession {
    pub fn prepare_runtime(&mut self, autosave_seconds: u64) -> Result<()> {
        validate_live_session(&self.bound, &self.network)?;
        if self.bound.lab.has_game_state_open() {
            apply_server_settings(&mut self.bound.lab, autosave_seconds)?;
        }
        // Fresh hosts need a tracker even before any saved history exists.
        if self.network.hosting.is_some()
            && let Some((_, plan)) = self
                .bound
                .saved_managers
                .iter()
                .find(|(slot, _)| *slot == ManagerSlot::PlayerHistory)
        {
            self.bound
                .lab
                .add_manager_open(ManagerSlot::PlayerHistory, plan.clone())?;
        }
        validate_static_installation(&mut self.bound, &self.network)
    }
    /// Validate and install world-dependent authored replication while the
    /// session still owns no listener. The declaration was read at preflight.
    pub fn prepare_app(&mut self, app: &mut App) -> Result<()> {
        self.player_context_prepared = false;
        self.clock_prepared = false;
        ensure!(
            !app.world().contains_resource::<PeerLab>() && !app.is_plugin_added::<PeerLabPlugin>(),
            "network lab or plugin already installed"
        );
        // Check shared objects before changing the registry's live limit.
        // Player stores cannot install a native world declaration.
        prepare_installation(app, &mut self.bound, &self.network)?;
        if let Some(context) = &self.bound.player_context {
            crate::native_player_runtime::install(
                app.world_mut(),
                context,
                self.network.max_players as usize,
            )?;
        }
        self.player_context_prepared = self.bound.player_context.is_some();
        self.clock_prepared = self.bound.lab.authored_clock_plan().is_some();
        Ok(())
    }

    pub fn session_mut(&mut self) -> &mut BoundNetwork {
        &mut self.bound
    }

    pub fn bind(mut self) -> Result<BoundNetwork> {
        ensure!(
            self.bound.lab.authored_clock_plan().is_none() || self.clock_prepared,
            "authored clock must be prepared against the restored player world before binding"
        );
        ensure!(
            self.network.hosting.is_none(),
            "hosting requires authenticated binding"
        );
        self.validate_bind_session()?;
        self.bound.lab.attach_listener(
            SocketAddrV4::new(self.network.bind, self.network.port),
            None,
        )?;
        Ok(self.bound)
    }

    pub fn bind_authenticated(
        mut self,
        address: SocketAddrV4,
        client: crate::steam_service::AuthClient,
    ) -> Result<BoundNetwork> {
        self.validate_authenticated_bind(address)?;
        self.bound.lab.attach_listener(address, Some(client))?;
        Ok(self.bound)
    }

    /// Reserve the configured game listener before starting the hosting backend.
    /// The listener stays reserved and is attached only with its authenticator.
    pub fn bind_hosted<T>(
        mut self,
        start_backend: impl FnOnce() -> Result<(crate::steam_service::AuthClient, T)>,
    ) -> Result<(BoundNetwork, T)> {
        ensure!(self.network.hosting.is_some(), "hosting is not configured");
        let address = SocketAddrV4::new(self.network.bind, self.network.port);
        self.validate_authenticated_bind(address)?;
        let hosting = self
            .bound
            .lab
            .attach_hosted_listener(address, start_backend)?;
        Ok((self.bound, hosting))
    }

    fn validate_authenticated_bind(&mut self, address: SocketAddrV4) -> Result<()> {
        ensure!(
            self.bound.lab.authored_clock_plan().is_none() || self.clock_prepared,
            "authored clock must be prepared against the restored player world before binding"
        );
        ensure!(
            self.bound.player_context.is_none() || self.player_context_prepared,
            "player context must be prepared against the player schema before authenticated binding"
        );
        ensure!(
            self.network.hosting.is_none()
                || address == SocketAddrV4::new(self.network.bind, self.network.port),
            "hosting game address changed after preflight"
        );
        ensure!(
            self.bound.release.is_some(),
            "authenticated listener requires a release profile"
        );
        self.validate_bind_session()
    }

    fn validate_bind_session(&mut self) -> Result<()> {
        // A host can replace the lab or the entire session after prepare_app.
        validate_live_session(&self.bound, &self.network)?;
        if !self.network.shared_object_bounds.is_empty() {
            validate_static_installation(&mut self.bound, &self.network)?;
        }
        Ok(())
    }
}

fn bind_session(
    network: &NetworkConfig,
    config: PeerLabConfig,
    authentication: Option<(SocketAddrV4, crate::steam_service::AuthClient)>,
) -> Result<Option<BoundNetwork>> {
    prepare_session(network, config)?
        .map(|prepared| match authentication {
            Some((address, client)) => prepared.bind_authenticated(address, client),
            None => prepared.bind(),
        })
        .transpose()
}

fn session_map_url<'a>(network: &'a NetworkConfig, admission: &'a PeerLabAdmission) -> &'a str {
    // Offline player-store preflight has no hosting declaration.
    network
        .hosting
        .as_ref()
        .map(|hosting| hosting.map_url.as_str())
        .or_else(|| {
            network
                .player_persistence
                .as_ref()
                .map(|players| players.map_url.as_str())
        })
        .unwrap_or(admission.map_url)
}

pub fn prepare_session(
    network: &NetworkConfig,
    config: PeerLabConfig,
) -> Result<Option<PreparedSession>> {
    prepare_session_with_catalog(network, config, None, PawnRestore::Legacy)
}

fn prepare_session_with_catalog(
    network: &NetworkConfig,
    config: PeerLabConfig,
    official: Option<&Path>,
    pawn_restore: PawnRestore,
) -> Result<Option<PreparedSession>> {
    ensure!(
        !network.authored_controller_leave,
        "network.authored_controller_leave requires prepare_run with player checkpoints"
    );
    if !network.enabled {
        return Ok(None);
    }
    network.validate()?;
    let profile = release_profile(network)?;
    // The tables run reads are loaded here, so a pak without them fails
    // before the socket binds rather than at the first apply.
    let (tables, installed_catalog) = if let Some(official) =
        default_installed_catalog(network, official)?
    {
        let gameplay_path = network.authored_gameplay.as_deref().context(
            "network.data_pak and network.authored_gameplay must be configured together; installed row identities also require authored gameplay",
        )?;
        let bytes = read_gameplay_bytes(gameplay_path).with_context(|| {
            format!("load network.authored_gameplay {}", gameplay_path.display())
        })?;
        let profile = profile
            .as_ref()
            .context("installed official data requires network.release_profile")?;
        let (tables, kind) =
            installed_runtime_tables(official, profile, network.installed_row_catalog, &bytes)?;
        (Some(tables), Some(kind))
    } else {
        (
            data_tables_with_pin(network, official, || {
                Ok(profile.as_ref().map(|profile| profile.pin.clone()))
            })?,
            None,
        )
    };
    ensure!(
        network.player_persistence.is_none(),
        "player persistence requires prepare_run, which prepares the player store"
    );
    let mut session = prepare_session_inputs(network, config, profile, tables, pawn_restore)?;
    if let Some(session) = &mut session {
        session.installed_catalog = installed_catalog;
    }
    Ok(session)
}

/// Immutable startup result prepared from the same owned bytes used to parse
/// gameplay. It remains available for offline player-store reopen validation.
#[derive(Clone)]
pub struct PreparedPlayers {
    pub context: crate::native_players::PlayerContext,
    pub initial_vitals: CharacterVitals,
    pub inventory: Option<crate::native_player_inventory::CompiledPlayerInventoryRecipe>,
    pub inventory_mode: crate::native_player_inventory::PlayerInventoryMode,
    /// The active release, recorded in the store as provenance only.
    pub release: crate::experimental::release::ReleasePin,
}

/// Seed the foundation records only for a new store. A load must use the
/// stored positions, even at tick zero.
pub fn fresh_configured_snapshot(
    players: Option<&PreparedPlayers>,
    network: &NetworkConfig,
) -> Result<crate::simulation::WorldSnapshot> {
    ensure!(
        network.player_persistence.is_none() || players.is_some(),
        "missing prepared players"
    );
    shared_objects::validate_context(players.map(|p| &p.context), network)?;
    let mut snapshot = fresh_player_snapshot(players);
    if !network.shared_objects.is_empty() {
        snapshot.entities = network
            .shared_objects
            .iter()
            .map(shared_objects::record)
            .collect();
        crate::persistence::SnapshotStore::preflight(&snapshot)?;
    }
    Ok(snapshot)
}

pub fn fresh_player_snapshot(
    players: Option<&PreparedPlayers>,
) -> crate::simulation::WorldSnapshot {
    match players {
        Some(players) => crate::simulation::WorldSnapshot {
            schema_version: if players.inventory.is_some() {
                players.inventory_mode.snapshot_schema()
            } else {
                crate::simulation::SNAPSHOT_SCHEMA_PLAYERS
            },
            player_inventory: players
                .inventory
                .as_ref()
                .map(|i| match players.inventory_mode {
                    crate::native_player_inventory::PlayerInventoryMode::LocalV1 => {
                        i.empty().into()
                    }
                    crate::native_player_inventory::PlayerInventoryMode::TransfersV2 => {
                        i.empty_v2().into()
                    }
                    crate::native_player_inventory::PlayerInventoryMode::AssignmentsV3 => {
                        i.empty_v3().into()
                    }
                }),
            // prepare_run validated this release; were it invalid, the missing
            // checkpoints would fail snapshot validation before any state opens.
            native_players: crate::native_players::PlayerSnapshot::fresh(
                players.context.clone(),
                &players.release,
            )
            .ok(),
            ..Default::default()
        },
        None => crate::simulation::WorldSnapshot::default(),
    }
}

/// Explicit feature/context match, before any listener or Steam operation:
/// [`crate::native_players::PlayerSnapshot::open`] checks the world and
/// authored inputs, resolves stored rows by name and records the current
/// release as provenance. Returns the release the store was last written
/// under. Existing foundation stores are deliberately not promoted.
pub fn open_player_snapshot(
    snapshot: &mut crate::simulation::WorldSnapshot,
    players: Option<&PreparedPlayers>,
) -> Result<Option<crate::experimental::release::ReleasePin>> {
    let schema = if players.is_some_and(|p| p.inventory.is_some()) {
        players
            .expect("inventory configured")
            .inventory_mode
            .snapshot_schema()
    } else {
        crate::simulation::SNAPSHOT_SCHEMA_PLAYERS
    };
    ensure!(
        match (
            players.and_then(|p| p.inventory.as_ref()),
            snapshot.player_inventory.as_ref()
        ) {
            (None, None) => true,
            (Some(recipe), Some(stored)) => recipe.identity() == stored.recipe_id(),
            _ => false,
        },
        "network.player_inventory differs from stored recipe"
    );
    if let (Some(prepared), Some(stored)) = (players, snapshot.player_inventory.as_ref()) {
        ensure!(
            prepared.inventory_mode == stored.mode(),
            "network.player_persistence / network.player_inventory_transfers / network.player_inventory_assignments differs from stored policy"
        );
    }
    snapshot.validate()?;
    match (players, snapshot.native_players.as_mut()) {
        (Some(prepared), Some(stored)) => {
            ensure!(
                snapshot.schema_version == schema,
                "player persistence requires schema {schema}"
            );
            crate::simulation::validate_doors(&snapshot.entities, &prepared.context.door_ids)?;
            Ok(stored.open(&prepared.context, &prepared.release)?)
        }
        (None, None) => {
            ensure!(
                snapshot.schema_version != schema,
                "schema {schema} requires configured player persistence context"
            );
            Ok(None)
        }
        _ => {
            bail!("player persistence requires a fresh schema-{schema} store and matching context")
        }
    }
}

/// [`open_player_snapshot`] on a copy, leaving `snapshot` unchanged.
pub fn validate_player_snapshot(
    snapshot: &crate::simulation::WorldSnapshot,
    players: Option<&PreparedPlayers>,
) -> Result<()> {
    open_player_snapshot(&mut snapshot.clone(), players).map(drop)
}

pub fn install_player_registry(
    world: &mut World,
    players: Option<&PreparedPlayers>,
    network: &NetworkConfig,
) -> Result<()> {
    crate::simulation::check_shared_declaration(world, network)?;
    shared_objects::validate_context(players.map(|p| &p.context), network)?;
    if !network.shared_objects.is_empty() {
        shared_objects::resolve(world, network)?;
    }
    if let Some(players) = players {
        let registry = world
            .get_resource::<crate::native_player_runtime::PlayerRegistry>()
            .context("player registry missing")?;
        ensure!(
            registry.inventory_recipe_id()
                == players.inventory.as_ref().map(|recipe| recipe.identity()),
            "network.player_inventory differs from registry activation"
        );
        ensure!(
            registry.inventory_mode() == players.inventory.as_ref().map(|_| players.inventory_mode),
            "network.player_persistence / network.player_inventory_transfers / network.player_inventory_assignments differs from registry activation"
        );
        crate::native_player_runtime::install(
            world,
            &players.context,
            network.max_players as usize,
        )?;
    }
    Ok(())
}

/// Transient guard; the durable phase is exclusively SimulationClock.tick.
#[derive(Resource)]
pub(crate) struct AuthoredClockRuntime {
    plan: crate::authored_world_bootstrap::AuthoredClockPlan,
    failed: bool,
}

pub(crate) fn authored_clock_can_finish(
    state: Option<bevy::prelude::Res<AuthoredClockRuntime>>,
) -> bool {
    state.is_none_or(|state| !state.failed)
}

pub fn authored_clock_runtime_health(world: &World) -> Result<()> {
    let Some(runtime) = world.get_resource::<AuthoredClockRuntime>() else {
        ensure!(
            world
                .get_resource::<PeerLab>()
                .is_none_or(|lab| lab.authored_clock_plan().is_none()),
            "authored clock runtime owner missing"
        );
        return Ok(());
    };
    ensure!(!runtime.failed, "authored clock runtime failed");
    ensure!(
        world.contains_resource::<crate::simulation::SimulationClock>(),
        "authored clock requires SimulationClock"
    );
    let expected = std::time::Duration::from_secs_f64(1.0 / f64::from(runtime.plan.tick_hz()));
    ensure!(
        world
            .get_resource::<bevy::prelude::Time<bevy::prelude::Fixed>>()
            .is_some_and(|fixed| fixed.timestep() == expected),
        "authored clock fixed timestep mismatch or missing"
    );
    Ok(())
}

pub(crate) fn install_authored_clock_runtime(
    app: &mut App,
    config: Option<&crate::authored_world_bootstrap::AuthoredClockConfig>,
    actual_tick_hz: u32,
) -> Result<()> {
    let Some(config) = config else {
        return Ok(());
    };
    let plan = config.prepare()?;
    ensure!(
        !app.world().contains_resource::<AuthoredClockRuntime>(),
        "authored clock already installed"
    );
    app.insert_resource(AuthoredClockRuntime {
        plan,
        failed: false,
    });
    crate::simulation::install_authored_preloop_guard(app);
    if plan.tick_hz() != actual_tick_hz {
        app.world_mut()
            .resource_mut::<AuthoredClockRuntime>()
            .failed = true;
        stop_admission(app.world_mut());
        bail!("authored clock tick_hz differs from actual simulation rate");
    }
    reconcile_authored_clock(app.world_mut())?;
    use bevy::prelude::{FixedUpdate, IntoScheduleConfigs};
    app.add_systems(
        FixedUpdate,
        (|world: &mut World| {
            let _ = reconcile_authored_clock(world);
        })
        .after(crate::simulation::SimulationSet::Gameplay)
        .before(crate::simulation::SimulationSet::Finish),
    );
    Ok(())
}

/// Validate/latch before any debit or network publication; sampling is idempotent.
pub(crate) fn reconcile_authored_clock(world: &mut World) -> Result<()> {
    if !world.contains_resource::<AuthoredClockRuntime>()
        && let Some(plan) = world
            .get_resource::<PeerLab>()
            .and_then(PeerLab::authored_clock_plan)
    {
        world.insert_resource(AuthoredClockRuntime { plan, failed: true });
    }
    if let Err(error) = authored_clock_runtime_health(world) {
        if let Some(mut runtime) = world.get_resource_mut::<AuthoredClockRuntime>() {
            runtime.failed = true;
        }
        if let Some(mut lab) = world.get_resource_mut::<PeerLab>() {
            lab.shutdown();
        }
        return Err(error);
    }
    let Some(plan) = world
        .get_resource::<AuthoredClockRuntime>()
        .map(|runtime| runtime.plan)
    else {
        return Ok(());
    };
    let tick = world.resource::<crate::simulation::SimulationClock>().tick;
    let owner_differs = if let Some(mut lab) = world.get_resource_mut::<PeerLab>() {
        let installed = lab.authored_clock_plan();
        if !installed.is_some_and(|bound| {
            bound.tick_hz() == plan.tick_hz()
                && bound.seconds_per_day() == plan.seconds_per_day()
                && bound.sample(0).to_bits() == plan.sample(0).to_bits()
        }) {
            lab.shutdown();
            true
        } else {
            lab.sample_authored_time_of_day(tick);
            false
        }
    } else {
        false
    };
    if owner_differs {
        world.resource_mut::<AuthoredClockRuntime>().failed = true;
        bail!("authored clock owner differs from network plan");
    }
    Ok(())
}

/// Drain already queued authentication outcomes and detach stale authority only.
/// This eligibility cut never refreshes projections, activates or publishes players.
pub fn reconcile_player_authority(world: &mut World) -> Result<()> {
    if !world.contains_resource::<PeerLab>() {
        return Ok(());
    }
    world.resource_scope(|world, mut lab: bevy::prelude::Mut<PeerLab>| {
        let mut registry = world
            .get_resource_mut::<crate::native_player_runtime::PlayerRegistry>()
            .context("player authority registry missing")?;
        lab.reconcile_player_authority(&mut registry);
        Ok(())
    })
}

/// Check once per runner frame, after replication and membership reporting.
/// Both can remove a peer after the leave bridge. Include those disconnected
/// cutoffs even when a periodic save falls due before the next poll (N-175).
pub fn checkpoint_save_needed(world: &mut World, now: std::time::Instant) -> bool {
    use crate::native_player_runtime::PlayerRegistry;
    world
        .try_resource_scope(|world, mut registry: bevy::prelude::Mut<PlayerRegistry>| {
            if let Some(lab) = world.get_resource::<PeerLab>()
                && lab.has_authored_controller_leave()
            {
                lab.detach_disconnected_leaves(&mut registry);
            }
            registry.checkpoint_save_needed(now)
        })
        .unwrap_or(false)
}

/// Finish the bounded authored bridge before removing the network owner.
/// Committed state lives in PlayerRegistry and survives lab destruction.
pub fn drain_player_bridge(world: &mut World) {
    if authored_clock_runtime_health(world).is_err()
        || crate::native_player_runtime::consumption_runtime_health(world).is_err()
    {
        return;
    }
    if world.contains_resource::<PeerLab>()
        && world.contains_resource::<crate::native_player_runtime::PlayerRegistry>()
    {
        world.resource_scope(|world, mut lab: bevy::prelude::Mut<PeerLab>| {
            lab.bridge_world_checkpoints(world);
            let failed = crate::native_player_runtime::drain_inventory_activations(world);
            lab.finish_inventory_activations(
                world.resource::<crate::native_player_runtime::PlayerRegistry>(),
                &failed,
            );
        });
    }
}

/// Prepare player context and optional session before storage/Steam/listeners.
pub fn prepare_run(
    network: &NetworkConfig,
    config: PeerLabConfig,
) -> Result<(Option<PreparedSession>, Option<PreparedPlayers>)> {
    if network.authored_controller_leave {
        network.validate()?;
    }
    ensure!(
        network.player_consumption.is_none()
            && network.player_depletion_damage.is_none()
            && network
                .authored_world
                .as_ref()
                .and_then(|world| world.clock.as_ref())
                .is_none(),
        "authored clock, consumption or depletion damage requires explicit simulation rate preparation"
    );
    if network.player_persistence.is_none() {
        return Ok((prepare_session(network, config)?, None));
    }
    prepare_run_with_tick_hz(network, config, 30)
}

/// Pure preparation uses the actual configured fixed rate before storage or services.
pub fn prepare_run_with_tick_hz(
    network: &NetworkConfig,
    config: PeerLabConfig,
    tick_hz: u32,
) -> Result<(Option<PreparedSession>, Option<PreparedPlayers>)> {
    prepare_run_with_catalog(network, config, tick_hz, None, PawnRestore::Legacy)
}

/// Prepare the runtime without binding listeners or writing stores. An
/// explicit pak path takes precedence. An installed catalog is selected
/// automatically for ordinary network sessions, or explicitly for hosting and
/// persistence with `network.installed_row_catalog`.
pub fn prepare_run_in_data_dir(
    network: &NetworkConfig,
    config: PeerLabConfig,
    tick_hz: u32,
    data_dir: &Path,
) -> Result<(Option<PreparedSession>, Option<PreparedPlayers>)> {
    let official = data_dir.join(OFFICIAL_DIR);
    prepare_run_with_catalog(
        network,
        config,
        tick_hz,
        Some(&official),
        PawnRestore::Legacy,
    )
}

/// Prepare CLI startup or entry preflight. The CLI refuses preserved worlds
/// when hosting, so those sessions only need the pawn opening tables.
pub fn prepare_cli_run_in_data_dir(
    network: &NetworkConfig,
    config: PeerLabConfig,
    tick_hz: u32,
    data_dir: &Path,
) -> Result<(Option<PreparedSession>, Option<PreparedPlayers>)> {
    let official = data_dir.join(OFFICIAL_DIR);
    let pawn_restore = if network.hosting.is_some() {
        PawnRestore::OpeningOnly
    } else {
        PawnRestore::Legacy
    };
    prepare_run_with_catalog(network, config, tick_hz, Some(&official), pawn_restore)
}

enum PawnRestore {
    Legacy,
    OpeningOnly,
}

fn default_installed_catalog<'a>(
    network: &NetworkConfig,
    official: Option<&'a Path>,
) -> Result<Option<&'a Path>> {
    if let Some(official) = official
        && network.data_pak.is_none()
        && (network.installed_row_catalog || (network.enabled && installation_present(official)?))
    {
        return Ok(Some(official));
    }
    Ok(None)
}

fn prepare_run_with_catalog(
    network: &NetworkConfig,
    config: PeerLabConfig,
    tick_hz: u32,
    official: Option<&Path>,
    pawn_restore: PawnRestore,
) -> Result<(Option<PreparedSession>, Option<PreparedPlayers>)> {
    ensure!(
        (1..=240).contains(&tick_hz),
        "invalid authored simulation rate"
    );
    network.validate()?;
    ensure!(
        !network.installed_row_catalog || official.is_some(),
        "network.installed_row_catalog requires startup with a server data directory"
    );
    let inventory = network
        .player_inventory
        .as_deref()
        .map(crate::native_player_inventory::CompiledPlayerInventoryRecipe::load)
        .transpose()?;
    if let Some(clock) = network
        .authored_world
        .as_ref()
        .and_then(|world| world.clock.as_ref())
    {
        ensure!(
            clock.prepare()?.tick_hz() == tick_hz,
            "authored clock tick_hz differs from actual simulation rate"
        );
    }
    if network.player_persistence.is_none() {
        return Ok((
            prepare_session_with_catalog(network, config, official, pawn_restore)?,
            None,
        ));
    }
    let release_path = network
        .release_profile
        .as_deref()
        .context("player release missing")?;
    let release_context = || format!("load network.release_profile {}", release_path.display());
    let release_text = read_configuration(release_path).with_context(release_context)?;
    let profile = ReleaseProfile::parse(&release_text).with_context(release_context)?;
    // Validate the requested protocol binding even for offline store reopen.
    // No codec declaration implicitly enables dispatch, and no storage,
    // listener or Steam service is acquired during this preparation.
    let controller_leave = if network.authored_controller_leave {
        let leave = profile
            .controller_leave_plan()?
            .context("network.authored_controller_leave requires qualified controller codecs")?;
        let players = network
            .player_persistence
            .as_ref()
            .context("player context missing")?;
        let controller = profile
            .player_controller_open_plan(&players.map_url, SPAWN_LOCATION)?
            .context("network.authored_controller_leave requires a controller open plan")?;
        leave.validate_controller_open(&controller)?;
        Some(leave)
    } else {
        None
    };
    let gameplay_path = network
        .authored_gameplay
        .as_deref()
        .context("player recipe missing")?;
    let bytes = read_gameplay_bytes(gameplay_path)
        .with_context(|| format!("load network.authored_gameplay {}", gameplay_path.display()))?;
    let (mut tables, installed_catalog) =
        if let Some(official) = default_installed_catalog(network, official)? {
            let (tables, kind) = installed_runtime_tables(official, &profile, true, &bytes)?;
            (tables, Some(kind))
        } else {
            let catalog_path = network
                .data_pak
                .as_deref()
                .context("player protocol catalog missing")?;
            let catalog_context = || format!("load network.data_pak {}", catalog_path.display());
            let mut tables = DataTables::runtime_with_catalog_bytes(&bytes, || {
                open_configured_data_pak(catalog_path, official, || Ok(Some(profile.pin.clone())))
            })
            .with_context(catalog_context)?;
            validate_runtime_tables(&mut tables).with_context(catalog_context)?;
            (tables, None)
        };
    // Session-only: validated for offline reopen too, bound into no digest.
    let projection = player_inventory_projection(network, inventory.as_ref(), &mut tables)?;
    let initial_vitals = fresh_player_vitals(&mut tables)?;
    crate::native_players::PlayerCheckpoint {
        location_cm: [0.0; 3],
        vitals: initial_vitals,
    }
    .validate()?;
    let declaration = network
        .player_persistence
        .as_ref()
        .context("player context missing")?;
    // Stored checkpoints name their growth row; its installed index may move
    // between game releases. Authored JSON may omit the growth catalog.
    let growth_rows = tables.rows(CHARACTER_GROWTH_TABLE)?.to_vec();
    crate::native_players::check_installed_growth_rows(&growth_rows)?;
    let growth_row = growth_rows
        .get(usize::from(initial_vitals.growth_row))
        .context("the growth row is not installed")?;
    // Bind the resolved initial values by row name, not index.
    let resolved_values = (
        [
            initial_vitals.health,
            initial_vitals.max_health,
            initial_vitals.stamina,
            initial_vitals.max_stamina,
            initial_vitals.oxygen,
            initial_vitals.max_oxygen,
            initial_vitals.water,
            initial_vitals.max_water,
            initial_vitals.food,
            initial_vitals.max_food,
        ],
        CHARACTER_GROWTH_TABLE,
        growth_row,
    );
    let inputs = player_inputs(network, declaration, &bytes, &resolved_values, tick_hz)?;
    let mut context = crate::native_players::PlayerContext::new(
        declaration.prospect_id.encode_utf16().collect(),
        declaration.map_url.clone(),
        inputs,
        growth_rows,
    )?;
    context.requires_shared_objects = !network.shared_objects.is_empty();
    context.door_ids = network
        .shared_objects
        .iter()
        .filter(|o| o.door.is_some())
        .map(|o| o.id)
        .collect();
    crate::native_players::PlayerSnapshot::fresh(context.clone(), &profile.pin)?;
    let inventory_mode = inventory_mode(network);
    if let Some(recipe) = &inventory {
        use crate::native_player_inventory::PlayerInventoryMode;
        match inventory_mode {
            PlayerInventoryMode::LocalV1 => (),
            PlayerInventoryMode::TransfersV2 => {
                crate::native_inventory::player_inventory_v2_charge(&recipe.empty_v2(), 8)?
            }
            PlayerInventoryMode::AssignmentsV3 => {
                crate::native_inventory::player_inventory_v3_charge(&recipe.empty_v3(), 8)?
            }
        }
    }
    let players = PreparedPlayers {
        inventory_mode,
        context,
        initial_vitals,
        inventory,
        release: profile.pin.clone(),
    };
    let session = if network.enabled || !network.shared_objects.is_empty() {
        // Checkpoint sessions rejoin from the native registry. They skip
        // legacy returning-pawn restore when finalising the player.
        let mut session = prepare_session_inputs(
            network,
            config,
            Some(profile),
            Some(tables),
            PawnRestore::OpeningOnly,
        )?
        .context("player session missing")?;
        // Offline stores must pass the same static path and packet checks
        // before pinning objects. No listener is acquired during preparation.
        if !network.enabled {
            return Ok((None, Some(players)));
        }
        session.installed_catalog = installed_catalog;
        session
            .bound
            .lab
            .enable_player_checkpoints(initial_vitals)?;
        if network.checkpoint_pawn_before_identity {
            session.bound.lab.enable_checkpoint_early_pawn()?;
        }
        // Both need move reading, enabled with the pawn above.
        if network.checkpoint_saved_locations {
            session
                .bound
                .lab
                .enable_checkpoint_saved_locations()
                .context("network.checkpoint_saved_locations")?;
        }
        if network.checkpoint_location_correction {
            session
                .bound
                .lab
                .enable_checkpoint_location_correction()
                .context("network.checkpoint_location_correction")?;
        }
        if let Some(projection) = projection {
            session
                .bound
                .lab
                .enable_player_inventory_projection(projection)
                .context("network.player_inventory_projection")?;
        }
        if let Some(plan) = controller_leave {
            session.bound.lab.enable_authored_controller_leave(plan)?;
        }
        session.bound.player_context = Some(players.context.clone());
        Some(session)
    } else {
        None
    };
    Ok((session, Some(players)))
}

/// `network.player_inventory_projection` compiled against the bag recipe, the
/// configured pak's row names (identities only, F-830, F-993) and the
/// inventories the authored profile already opens; `None` when absent. A
/// table the binding resolves must be in the pak.
fn player_inventory_projection(
    network: &NetworkConfig,
    recipe: Option<&crate::native_player_inventory::CompiledPlayerInventoryRecipe>,
    tables: &mut DataTables,
) -> Result<Option<crate::player_inventory_projection::PlayerInventoryProjection>> {
    use crate::player_inventory_projection::{
        PlayerInventoryProjection, PlayerInventoryProjectionBinding, ProjectionCatalog,
    };
    let Some(path) = network.player_inventory_projection.as_deref() else {
        return Ok(None);
    };
    let recipe =
        recipe.context("network.player_inventory_projection requires network.player_inventory")?;
    let binding = PlayerInventoryProjectionBinding::load(path).with_context(|| {
        format!(
            "load network.player_inventory_projection {}",
            path.display()
        )
    })?;
    let opened: Vec<u8> = pawn_content(Some(tables))?
        .inventories
        .iter()
        .map(|inventory| inventory.info_row)
        .collect();
    let mut rows = |table: &str| -> Result<Vec<String>> {
        ensure!(
            tables.has_table(table),
            "network.player_inventory_projection: the data.pak has no {table} table"
        );
        Ok(tables.rows(table)?.to_vec())
    };
    let (items_static, inventory_info, tag_queries) = (
        rows(ITEMS_STATIC_TABLE)?,
        rows(INVENTORY_INFO_TABLE)?,
        rows(TAG_QUERIES_TABLE)?,
    );
    PlayerInventoryProjection::compile(
        &binding,
        recipe,
        ProjectionCatalog {
            items_static: &items_static,
            inventory_info: &inventory_info,
            tag_queries: &tag_queries,
        },
        &opened,
    )
    .map(Some)
}

/// One digest per authored input, so a reopen refusal names the input that
/// changed. The release file is provenance, not an input: a store reopens
/// under a new game release. Session ordering options such as
/// `controller_startup` and `checkpoint_pawn_before_identity` are not inputs,
/// nor are `checkpoint_saved_locations` (it changes the stored location's
/// value over time, as edits change vitals, not its meaning) and
/// `checkpoint_location_correction` or `refused_walk_correction`.
fn player_inputs(
    network: &NetworkConfig,
    declaration: &crate::config::PlayerPersistenceConfig,
    gameplay: &[u8],
    initial_values: &impl serde::Serialize,
    tick_hz: u32,
) -> Result<crate::native_players::PlayerInputs> {
    let digest = |part: &[u8]| -> [u8; 32] { Sha256::digest(part).into() };
    Ok(crate::native_players::PlayerInputs {
        authored_gameplay: digest(gameplay),
        spawn: spawn_digest(network)?,
        authored_world: shared_objects::world_digest(network)?,
        declaration: crate::native_player_runtime::player_inventory_declaration_digest(
            declaration,
            network.player_consumption,
            network.player_depletion_damage,
            tick_hz,
            inventory_mode(network),
        )?,
        initial_values: digest(&serde_json::to_vec(initial_values)?),
    })
}

fn inventory_mode(network: &NetworkConfig) -> crate::native_player_inventory::PlayerInventoryMode {
    use crate::native_player_inventory::PlayerInventoryMode;
    if network.player_inventory_assignments {
        PlayerInventoryMode::AssignmentsV3
    } else if network.player_inventory_transfers {
        PlayerInventoryMode::TransfersV2
    } else {
        PlayerInventoryMode::LocalV1
    }
}

fn spawn_digest(network: &NetworkConfig) -> Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(&network.spawn)?).into())
}

fn read_gameplay_bytes(path: &std::path::Path) -> Result<Vec<u8>> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(crate::nonblocking_flag())
        .open(path)
        .context("open authored player recipe")?;
    let limit = crate::data_pak::MAX_GAMEPLAY_BYTES;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "invalid authored player recipe size"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "authored player recipe byte limit"
    );
    Ok(bytes)
}

fn prepare_session_inputs(
    network: &NetworkConfig,
    mut config: PeerLabConfig,
    profile: Option<ReleaseProfile>,
    mut tables: Option<DataTables>,
    pawn_restore: PawnRestore,
) -> Result<Option<PreparedSession>> {
    if let Some(profile) = &profile {
        config = config.with_release_profile(profile);
    }
    let plan = match (&profile, &config.admission) {
        (Some(profile), Some(admission)) => profile
            .player_controller_open_plan(session_map_url(network, admission), SPAWN_LOCATION)
            .context("compose the PlayerController open plan")?,
        _ => None,
    };
    // Spawn points place the controller and pawn opens; refuse them before
    // the socket binds rather than ignore them.
    ensure!(
        network.spawn.is_empty() || plan.is_some(),
        "network.spawn requires a release profile with the PlayerController open"
    );
    let authored_world = network
        .authored_world
        .as_ref()
        .map(|world| {
            plan.as_ref()
                .context("authored world requires a controller plan")?;
            let profile = profile
                .as_ref()
                .context("authored world requires a release profile")?;
            let admission = config
                .admission
                .as_ref()
                .context("authored world requires admission")?;
            world.plan(profile, session_map_url(network, admission))
        })
        .transpose()?;
    let mut authored_session =
        if network.authored_replication.is_some() || !network.shared_objects.is_empty() {
            let plan = plan
                .as_ref()
                .context("authored native replication requires a release session plan")?;
            Some(crate::session_replication::SessionReplication::new(
                plan.profile.level.clone(),
                plan.engine_net_version,
                MANAGER_FIRST_CHANNEL,
                plan.spawn_location,
            )?)
        } else {
            None
        };
    if let Some(session) = &mut authored_session {
        shared_objects::prepare_doors(network, profile.as_ref(), tables.as_mut(), session)?;
    }
    let startup_pawn = if !network.controller_startup.is_empty() {
        let profile = profile
            .as_ref()
            .context("controller startup requires a release profile")?;
        let controller = plan
            .as_ref()
            .context("controller startup requires a controller plan")?;
        let admission = config
            .admission
            .as_ref()
            .context("controller startup requires admission")?;
        let pawn = profile.pawn_open_plan(session_map_url(network, admission))?;
        crate::experimental::peer_lab::validate_controller_startup(
            profile,
            &network.controller_startup,
            controller,
            pawn.is_some(),
        )?;
        Some(pawn)
    } else {
        None
    };
    // The pawn open (with the controller's) and everything it takes from the
    // data tables, composed before the socket binds so that a profile lacking
    // a table they read fails first.
    let pawn = match (&plan, startup_pawn, &profile, &config.admission) {
        (None, ..) => None,
        (Some(_), Some(pawn), ..) => pawn,
        (Some(_), None, Some(profile), Some(admission)) => profile
            .pawn_open_plan(session_map_url(network, admission))
            .context("compose the pawn open plan")?,
        _ => None,
    }
    .map(|pawn| {
        let tables = match pawn_restore {
            PawnRestore::Legacy => pawn_tables(tables.as_mut())?,
            PawnRestore::OpeningOnly => PawnTables::opening(tables.as_mut())?,
        };
        anyhow::Ok((pawn, tables))
    })
    .transpose()?;
    // Prepare release plans before acquiring the session socket.
    let player_state = match (&profile, &config.admission) {
        (Some(profile), Some(admission)) if plan.is_some() => profile
            .player_state_open_plan(session_map_url(network, admission))
            .context("compose the PlayerState open plan")?,
        _ => None,
    };
    let game_state = match (&profile, &config.admission) {
        (Some(profile), Some(admission)) if plan.is_some() => profile
            .game_state_open_plan(session_map_url(network, admission))
            .context("compose the GameState open plan")?,
        _ => None,
    };
    let mut lab = PeerLab::prepare(config)?;
    let mut saved_managers = Vec::new();
    if let Some(plan) = plan {
        lab.enable_player_controller_open(plan)?;
        let has_pawn = pawn.is_some();
        if let Some((pawn, pawn_tables)) = pawn {
            pawn_tables.install(&mut lab, pawn)?;
            // Authored deterministic PRNG seed; actor allocation is unrelated
            // to the cryptographic randomness used for handshake cookies.
            lab.enable_actor_uids(crate::actor_uids::ActorUidLibrary::new(1))?;
        }
        if let Some(game_state) = game_state {
            lab.enable_game_state_open(game_state, game_state_values()?, GAME_STATE_CHANNEL_INDEX)?;
            // The server's own frame rate, measured as the original does.
            lab.enable_server_fps(ServerFpsMeter::new(DEFAULT_SAMPLES)?)?;
        }
        let has_player_state = player_state.is_some();
        if let Some(player_state) = player_state {
            lab.enable_player_state_open(player_state)?;
        }
        // Connected-player records (F-1077, Mode A) whenever finalisation runs with every open a record
        // references; the release must name the record class.
        if network.connected_player_records
            && has_pawn
            && has_player_state
            && lab.has_game_state_open()
            && let Some(profile) = &profile
            && let Some(records) = profile
                .connected_players_plan()
                .context("compose the connected-player record plan")?
        {
            lab.enable_connected_player_records(records)?;
        }
        // Controller possession properties (F-1074) after every pawn open;
        // the controller plan is present in this branch.
        if network.controller_possession_properties && has_pawn {
            lab.enable_controller_possession_properties()?;
        }
        // The frozen-movement release follows the player's own record ACK,
        // so it needs records (and so the pawn open).
        if network.server_frozen_movement_release && lab.has_connected_player_records() {
            lab.enable_frozen_movement_release(network.server_frozen_movement_release_delay())?;
        }
        // Move acknowledgements (F-1127) answer the client on its pawn.
        if network.pawn_move_acks && has_pawn {
            lab.enable_pawn_move_acks()?;
        }
        if network.authoritative_movement {
            anyhow::ensure!(
                has_pawn,
                "network.authoritative_movement requires a configured pawn open"
            );
            lab.enable_authoritative_movement()?;
        }
        // Operator spawn points (F-1139); none keeps SPAWN_LOCATION.
        lab.enable_spawn_points(&network.spawn)?;
        // Level visibility actors are gated and never enabled here:
        // `network.validate()` refuses `level_visibility_actors = true`, and a
        // release's `[level_actors]` identities enable nothing by themselves.
        // Only the bounded join probe calls the lab API.
        // The GameState's managers, after the PlayerState (F-859).
        if lab.has_game_state_open()
            && let (Some(profile), Some(admission)) = (&profile, &config.admission)
        {
            let managers = profile
                .manager_open_plans(session_map_url(network, admission))
                .context("compose the manager open plans")?;
            if !managers.is_empty() {
                lab.enable_manager_opens(managers, MANAGER_FIRST_CHANNEL)?;
                if let Some(quest_base) = profile
                    .quest_open_base_plan(session_map_url(network, admission))
                    .context("compose the quest open base plan")?
                {
                    lab.enable_quest_opens(quest_base)?;
                }
                saved_managers = profile
                    .saved_manager_open_plans(session_map_url(network, admission))
                    .context("compose the saved manager open plans")?;
            }
        }
    }
    // Outside the controller branch: without its opens this is refused, not
    // silently ignored.
    if network.refused_walk_correction {
        lab.enable_refused_walk_correction()?;
    }
    if network.remote_player_pawns {
        lab.enable_remote_player_pawns()
            .context("network.remote_player_pawns")?;
    }
    if let Some((values, flod)) = authored_world {
        lab.extend_game_state_values(values)?;
        lab.add_manager_open(ManagerSlot::Flod, flod)?;
    }
    if let Some(clock) = network
        .authored_world
        .as_ref()
        .and_then(|world| world.clock.as_ref())
    {
        lab.enable_authored_time_of_day(clock.prepare()?, 0)?;
    }
    if !network.controller_startup.is_empty() {
        lab.enable_controller_startup(
            profile
                .as_ref()
                .context("controller startup release missing")?,
            network.controller_startup.clone(),
        )?;
    }
    if let Some(hosting) = &network.hosting {
        lab.set_authored_map_url(hosting.map_url.clone())?;
        let tables = tables
            .as_mut()
            .context("hosting protocol catalog missing")?;
        ensure!(
            tables
                .validated_rows(PROSPECT_LIST_TABLE)?
                .contains(&hosting.prospect_row),
            "authored hosting prospect row absent from protocol catalog"
        );
        lab.refresh_active_prospect(&hosting.prospect())?;
    }
    let declaration = network
        .authored_replication
        .as_deref()
        .map(crate::native_replication::AuthoredReplication::load)
        .transpose()?;
    let mut prepared = PreparedSession {
        network: network.clone(),
        installed_catalog: None,
        player_context_prepared: false,
        clock_prepared: false,
        bound: BoundNetwork {
            declaration,
            player_context: None,
            shared_objects: network.shared_objects.clone(),
            shared_object_bounds: network.shared_object_bounds.clone(),
            player_body: network.player_body,
            lab,
            release: profile.map(|profile| profile.pin),
            tables,
            saved_managers,
            authored_session,
        },
    };
    validate_static_installation(&mut prepared.bound, network)?;
    Ok(Some(prepared))
}

/// Install a bound lab and return its local address. Worlds with shared
/// object bounds require the session and world checks in [`install_configured`].
/// So does a lab prepared with bounds, which only a host with the same bounds
/// can install.
pub fn install(app: &mut App, lab: PeerLab) -> Result<SocketAddr> {
    ensure!(
        !lab.requires_shared_object_bounds()
            && crate::simulation::shared_object_declaration(app.world())
                .is_none_or(|layout| layout.bounds.is_empty()),
        "shared object bounds require install_configured with the same bounds"
    );
    install_lab(app, lab)
}

fn install_lab(app: &mut App, lab: PeerLab) -> Result<SocketAddr> {
    let address = lab.local_addr().context("network session socket address")?;
    app.insert_resource(lab).add_plugins(PeerLabPlugin);
    Ok(address)
}

/// Production installation path used by `run`, including optional authored
/// native replication. All preparation precedes plugin/resource publication.
pub fn install_configured(
    app: &mut App,
    mut bound: BoundNetwork,
    network: &NetworkConfig,
) -> Result<SocketAddr> {
    ensure!(
        !app.world().contains_resource::<PeerLab>() && !app.is_plugin_added::<PeerLabPlugin>(),
        "network lab or plugin already installed"
    );
    if let Some(objects) = prepare_installation(app, &mut bound, network)? {
        bound
            .lab
            .local_addr()
            .context("shared object listener missing")?;
        objects.install(app);
    }
    install_lab(app, bound.lab)
}

// Static validation also runs before checkpoint setup and for offline stores.
// Check replacements before pinning the lab or acquiring a listener.
fn validate_live_session(bound: &BoundNetwork, network: &NetworkConfig) -> Result<()> {
    ensure!(
        bound.player_body == network.player_body,
        "network.player_body changed after preparation"
    );
    ensure!(
        bound.shared_objects == network.shared_objects
            && bound.shared_object_bounds == network.shared_object_bounds,
        "shared objects or bounds changed after preparation"
    );
    let lab = &bound.lab;
    ensure!(
        lab.has_refused_walk_correction() == network.refused_walk_correction,
        "network.refused_walk_correction changed after preparation"
    );
    if network.shared_object_bounds.is_empty() {
        ensure!(
            !lab.requires_shared_object_bounds(),
            "pinned lab requires shared object bounds"
        );
        return Ok(());
    }
    ensure!(
        lab.has_player_checkpoints(),
        "shared object bounds require player checkpoints"
    );
    ensure!(
        lab.has_checkpoint_early_pawn() == network.checkpoint_pawn_before_identity,
        "network.checkpoint_pawn_before_identity changed after preparation"
    );
    ensure!(
        lab.has_checkpoint_location_correction() == network.checkpoint_location_correction,
        "network.checkpoint_location_correction changed after preparation"
    );
    // Both early pawns and fresh identity-first players use the fallback.
    ensure!(
        !network.spawn.is_empty() || lab.default_spawn_location() == Some(SPAWN_LOCATION),
        "default spawn location changed after preparation"
    );
    Ok(())
}

fn prepare_installation(
    app: &mut App,
    bound: &mut BoundNetwork,
    network: &NetworkConfig,
) -> Result<Option<shared_objects::Bindings>> {
    validate_live_session(bound, network)?;
    validate_static_installation(bound, network)?;
    crate::simulation::check_shared_declaration(app.world(), network)?;
    reconcile_authored_clock(app.world_mut())?;
    if let Some(plan) = bound.lab.authored_clock_plan() {
        let runtime = app
            .world()
            .get_resource::<AuthoredClockRuntime>()
            .context("authored clock owner missing from app")?;
        ensure!(
            runtime.plan.tick_hz() == plan.tick_hz()
                && runtime.plan.seconds_per_day() == plan.seconds_per_day()
                && runtime.plan.sample(0).to_bits() == plan.sample(0).to_bits(),
            "authored clock owner plan mismatch"
        );
        let tick = app
            .world()
            .get_resource::<crate::simulation::SimulationClock>()
            .context("authored clock requires SimulationClock")?
            .tick;
        bound.lab.sample_authored_time_of_day(tick);
    }
    if !bound.shared_objects.is_empty() {
        ensure!(
            network.enabled,
            "shared object installation requires networking"
        );
        return shared_objects::prepare(app, bound, network).map(Some);
    }
    if let Some(declaration) = bound.declaration.take() {
        let session = bound
            .authored_session
            .take()
            .context("authored native replication session plan missing")?;
        let plan = crate::native_replication::prepare(
            app.world_mut(),
            declaration,
            session,
            bound.lab.config().packet.packet.limits.max_channels,
        )?;
        crate::native_replication::install(app, plan)?;
    }
    Ok(None)
}

fn validate_static_installation(bound: &mut BoundNetwork, network: &NetworkConfig) -> Result<()> {
    if !bound.shared_objects.is_empty() {
        return shared_objects::validate_session(bound, network);
    }
    let saved_managers = bound.saved_managers.iter().map(|(_, plan)| plan);
    if bound.declaration.is_some() {
        ensure!(
            network.enabled,
            "authored native replication requires enabled networking"
        );
        let declaration = bound
            .declaration
            .as_ref()
            .context("prepared replication declaration missing")?;
        let session = bound
            .authored_session
            .as_mut()
            .context("authored native replication session plan missing")?;
        let release = bound
            .release
            .as_ref()
            .context("authored native replication release pin missing")?;
        let admission = bound
            .lab
            .config()
            .admission
            .as_ref()
            .context("authored native replication admission plan missing")?;
        ensure!(
            bound.lab.config().local_network_version == Some(release.network_checksum)
                && session.level
                    == crate::experimental::session_open::map_level_chain(session_map_url(
                        network, admission
                    ))?,
            "authored native replication release or level binding changed"
        );
        // This production host installs managers consecutively from 6 and
        // appends saved manager/quest plans consecutively. Reserve the entire
        // configured range, including opens that encounter transient pressure.
        // PeerLab still chooses the actual free channel on every connection.
        let additional = bound
            .lab
            .manager_open_count()
            .checked_add(bound.lab.quest_open_count())
            .and_then(|count| u32::try_from(count).ok())
            .context("native replication reserved channel overflow")?;
        session.first_channel = MANAGER_FIRST_CHANNEL
            .checked_add(additional)
            .context("native replication reserved channel overflow")?;
        let authored_paths: Vec<Vec<_>> = declaration
            .bindings
            .iter()
            .map(|binding| {
                binding
                    .archetype
                    .iter()
                    .map(|segment| {
                        crate::experimental::session_open::PathSegment::new(
                            &segment.path,
                            segment.checksum,
                            segment.no_load,
                        )
                    })
                    .collect()
            })
            .collect();
        bound.lab.validate_static_paths(
            std::iter::once(session.level.as_slice())
                .chain(authored_paths.iter().map(Vec::as_slice)),
            saved_managers,
        )?;
        ensure!(
            declaration.first_channel >= session.first_channel
                && declaration.first_channel < bound.lab.config().packet.packet.limits.max_channels,
            "native replication channel floor invalid or reserved"
        );
    } else {
        // Normal hosted entry also shares one static GUID cache across opens.
        bound.lab.validate_static_paths([], saved_managers)?;
    }
    Ok(())
}

/// Current counts, the counts kept by [`teardown`], or `None` when the
/// session layer was never installed.
pub fn session_counts(world: &World) -> Option<SessionCounts> {
    world
        .get_resource::<PeerLab>()
        .map(PeerLab::session_counts)
        .or_else(|| {
            world
                .get_resource::<ClosedSessions>()
                .map(|closed| closed.sessions.clone())
        })
}

/// Since-bind allowlisted controller metadata, retained through teardown.
/// None means the network layer was never installed, not zero received traffic.
pub fn controller_receive_diagnostics(world: &World) -> Option<ControllerReceiveDiagnostics> {
    world
        .get_resource::<PeerLab>()
        .map(PeerLab::controller_receive_diagnostics)
        .or_else(|| {
            world
                .get_resource::<ClosedSessions>()
                .map(|closed| closed.controller_receive.clone())
        })
}

/// Since-bind pawn-channel receive metadata, retained through teardown.
/// None means the network layer was never installed, not zero received traffic.
pub fn pawn_receive_diagnostics(world: &World) -> Option<PawnReceiveDiagnostics> {
    world
        .get_resource::<PeerLab>()
        .map(PeerLab::pawn_receive_diagnostics)
        .or_else(|| {
            world
                .get_resource::<ClosedSessions>()
                .map(|closed| closed.pawn_receive.clone())
        })
}

/// Stop admitting new sessions; live sessions are kept. Idempotent.
pub fn stop_admission(world: &mut World) {
    if let Some(mut lab) = world.get_resource_mut::<PeerLab>() {
        lab.stop_admission();
    }
}

/// Stop admission, notify and remove every session and drop the socket.
/// Idempotent: a repeated call returns the same final counts.
pub fn teardown(world: &mut World) -> Option<SessionCounts> {
    let entities: Vec<_> = {
        let mut query = world.query::<(bevy::prelude::Entity, &crate::simulation::PlayerEpoch)>();
        query.iter(world).map(|(entity, _)| entity).collect()
    };
    for entity in entities {
        world.despawn(entity);
    }
    if let Some(mut lab) = world.remove_resource::<PeerLab>() {
        // Saved locations (default off): each session's latest, before it closes.
        lab.flush_saved_locations(world);
        lab.shutdown();
        let counts = lab.session_counts();
        let controller_receive = lab.controller_receive_diagnostics();
        let pawn_receive = lab.pawn_receive_diagnostics();
        drop(lab);
        world.insert_resource(ClosedSessions {
            sessions: counts,
            controller_receive,
            pawn_receive,
        });
    }
    if let Some(mut registry) =
        world.get_resource_mut::<crate::native_player_runtime::PlayerRegistry>()
    {
        for epoch in registry.active_epochs() {
            registry.detach(epoch);
        }
    }
    crate::native_replication::teardown(world);
    shared_objects::teardown(world);
    crate::session_replication::clear_viewers(world);
    world
        .get_resource::<ClosedSessions>()
        .map(|closed| closed.sessions.clone())
}

#[cfg(test)]
mod authored_preparation_tests {
    use super::*;
    use crate::{
        authored_world_bootstrap::AuthoredClockConfig,
        config::ServerConfig,
        simulation::{SimulationClock, WorldSnapshot, build_app},
    };

    fn prepared() -> PreparedSession {
        let network = NetworkConfig {
            enabled: true,
            port: 0,
            release_profile: Some(ReleaseProfile::fixture_path("3.0.35")),
            ..Default::default()
        };
        let mut prepared = prepare_session(&network, peer_lab_config(&network))
            .unwrap()
            .unwrap();
        prepared
            .bound
            .lab
            .enable_authored_time_of_day(clock().prepare().unwrap(), 0)
            .unwrap();
        prepared
    }
    fn clock() -> AuthoredClockConfig {
        AuthoredClockConfig {
            initial_minute: 480,
            seconds_per_day: 3600,
            tick_hz: 30,
        }
    }

    #[test]
    fn sampled_clock_requires_app_preparation_on_both_binding_routes() {
        assert!(prepared().bind().is_err());
        let (client, _backend) = crate::steam_service::AuthClient::test_bridge(8);
        assert!(
            prepared()
                .bind_authenticated(SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0), client)
                .is_err()
        );
    }

    #[test]
    fn early_checkpoint_pawn_is_no_player_input_and_requires_persistence() {
        let declaration = crate::config::PlayerPersistenceConfig {
            prospect_id: "authored".into(),
            map_url: "/Authored/Map".into(),
            prospect_row: "AuthoredRow".into(),
            difficulty: 2,
        };
        let mut network = NetworkConfig {
            player_persistence: Some(declaration.clone()),
            ..Default::default()
        };
        let inputs = |network: &NetworkConfig| {
            player_inputs(
                network,
                &declaration,
                b"authored",
                &([100; 10], "Growth"),
                30,
            )
            .unwrap()
        };
        let before = inputs(&network);
        network.checkpoint_pawn_before_identity = true;
        assert!(
            inputs(&network) == before,
            "session ordering never binds a player store"
        );
        network.player_persistence = None;
        assert!(
            network
                .validate()
                .unwrap_err()
                .to_string()
                .contains("checkpoint_pawn_before_identity requires player persistence")
        );
    }

    /// Offline preparation over an authored pak: the consumables example
    /// recipe, `fresh_player_profile` and a binding naming authored rows.
    fn projection_inputs(items_static: bool) -> (tempfile::TempDir, NetworkConfig) {
        use crate::pak_writer::{fresh_join_pak_with, table_json};
        let directory = tempfile::tempdir().unwrap();
        let pak = directory.path().join("authored.pak");
        let extra: Vec<(&str, Vec<u8>)> = if items_static {
            vec![(
                "Items/D_ItemsStatic.json",
                table_json(&["ItemZero", "AuthoredWater", "Twice", "Twice"]),
            )]
        } else {
            Vec::new()
        };
        std::fs::write(&pak, fresh_join_pak_with(&extra)).unwrap();
        let gameplay = directory.path().join("authored.json");
        let profile = crate::gameplay_profile::fresh_player_profile(
            &mut crate::data_pak::DataPak::open(&pak).unwrap(),
            &crate::gameplay_profile::FreshPlayerValues::default(),
        )
        .unwrap();
        std::fs::write(&gameplay, serde_json::to_vec(&profile).unwrap()).unwrap();
        let network = NetworkConfig {
            player_persistence: Some(crate::config::PlayerPersistenceConfig {
                prospect_id: "authored-projection".into(),
                map_url: "/Authored/Maps/Workshop".into(),
                prospect_row: "AuthoredWorkshop".into(),
                difficulty: 2,
            }),
            player_inventory: Some(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("config/player-inventory-consumables.example.json"),
            ),
            release_profile: Some(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml"),
            ),
            data_pak: Some(pak),
            authored_gameplay: Some(gameplay),
            authored_world: Some(crate::authored_world_bootstrap::AuthoredWorldBootstrap {
                seed: 42,
                seed_initialised: true,
                flod_tile_count: 0,
                clock: None,
            }),
            ..Default::default()
        };
        (directory, network)
    }

    fn write_binding(directory: &tempfile::TempDir, info: &str, item: &str) -> std::path::PathBuf {
        let path = directory.path().join("binding.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "format": 1,
                "inventories": [{"inventory": "bag", "info_row": info, "slot_queries": ["Any"]}],
                "items": [{"item": "authored-water", "row": item, "count_property": true,
                           "dynamic": []}],
            }))
            .unwrap(),
        )
        .unwrap();
        path
    }

    #[test]
    fn inventory_projection_is_session_only_and_refuses_unbound_rows_at_startup() {
        let (directory, mut network) = projection_inputs(true);
        let prepare = |network: &NetworkConfig| {
            prepare_run_with_tick_hz(network, peer_lab_config(network), 30).map(
                |(session, players)| {
                    assert!(session.is_none(), "offline preparation binds nothing");
                    players.unwrap()
                },
            )
        };
        let without = prepare(&network).unwrap();
        network.player_inventory_projection =
            Some(write_binding(&directory, "Unused", "AuthoredWater"));
        let with = prepare(&network).unwrap();
        assert!(
            with.context == without.context && with.inventory == without.inventory,
            "the binding enters no player input or recipe digest"
        );
        for (info, item, message) in [
            (
                "Missing",
                "AuthoredWater",
                "has no D_InventoryInfo row \"Missing\"",
            ),
            ("Unused", "Missing", "has no D_ItemsStatic row \"Missing\""),
            (
                "Unused",
                "Twice",
                "lists D_ItemsStatic row \"Twice\" more than once",
            ),
        ] {
            network.player_inventory_projection = Some(write_binding(&directory, info, item));
            let error = format!("{:#}", prepare(&network).err().unwrap());
            assert!(error.contains(message), "{message}: {error}");
        }
        // A pak without the item table cannot resolve any item row.
        let (directory, mut network) = projection_inputs(false);
        network.player_inventory_projection =
            Some(write_binding(&directory, "Unused", "AuthoredWater"));
        let error = format!("{:#}", prepare(&network).err().unwrap());
        assert!(
            error.contains("the data.pak has no D_ItemsStatic table"),
            "{error}"
        );
        // Unparseable or missing binding files refuse naming the option.
        std::fs::write(directory.path().join("binding.json"), b"{}").unwrap();
        let error = format!("{:#}", prepare(&network).err().unwrap());
        assert!(
            error.contains("network.player_inventory_projection"),
            "{error}"
        );
        network.player_inventory_projection = Some(directory.path().join("absent.json"));
        assert!(prepare(&network).is_err());
    }

    fn hosted_projection_inputs(port: u16) -> (tempfile::TempDir, NetworkConfig) {
        use crate::pak_writer::{fresh_join_pak_with, table_json};
        let (directory, mut network) = projection_inputs(true);
        // Hosting also resolves the declared prospect row.
        std::fs::write(
            network.data_pak.as_ref().unwrap(),
            fresh_join_pak_with(&[
                (
                    "Items/D_ItemsStatic.json",
                    table_json(&["ItemZero", "AuthoredWater", "Twice", "Twice", ""]),
                ),
                (
                    "Prospects/D_ProspectList.json",
                    table_json(&["AuthoredWorkshop"]),
                ),
                (
                    "Modifiers/D_ModifierStates.json",
                    table_json(&["Overburdened"]),
                ),
            ]),
        )
        .unwrap();
        network.enabled = true;
        network.port = port;
        let declaration = network.player_persistence.clone().unwrap();
        network.hosting = Some(crate::native_hosting::HostingConfig {
            query_bind: "127.0.0.1".parse().unwrap(),
            query_port: if network.port == 27015 { 27016 } else { 27015 },
            private_ip: "127.0.0.1".parse().unwrap(),
            seconds: 60,
            name: "Authored workshop".into(),
            map_url: declaration.map_url.clone(),
            prospect_id: declaration.prospect_id.clone(),
            prospect_row: declaration.prospect_row.clone(),
            lobby_name: "Workshop".into(),
            difficulty: declaration.difficulty,
        });
        (directory, network)
    }

    /// Live preparation opens checkpoints and the pawn before enabling
    /// projection, even with row identities for unused modifier restore.
    #[test]
    fn inventory_projection_reaches_the_lab_through_live_preparation() {
        let occupied = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (directory, mut network) =
            hosted_projection_inputs(occupied.local_addr().unwrap().port());
        let binding = write_binding(&directory, "Unused", "AuthoredWater");
        for enabled in [false, true] {
            network.player_inventory_projection = enabled.then(|| binding.clone());
            let (session, players) =
                prepare_run_with_tick_hz(&network, peer_lab_config(&network), 30).unwrap();
            assert!(players.is_some());
            let mut session = session.unwrap();
            let lab = &session.session_mut().lab;
            assert_eq!(lab.has_player_inventory_projection(), enabled);
            // Pure preparation: the occupied game port is never bound.
            assert!(lab.local_addr().is_err());
        }
        // The configured table has exactly one empty name. It cannot
        // identify an item even when the binding repeats it.
        network.player_inventory_projection = Some(write_binding(&directory, "Unused", ""));
        let error = prepare_run_with_tick_hz(&network, peer_lab_config(&network), 30)
            .err()
            .expect("an unnamed item must not get a row handle");
        assert!(
            error.to_string().contains("empty D_ItemsStatic row name"),
            "{error:#}"
        );
    }

    #[test]
    fn hosted_game_listener_is_reserved_before_backend_start_and_retained_through_installation() {
        use crate::steam_service::AuthClient;
        use std::{io::ErrorKind, net::UdpSocket};

        let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = occupied.local_addr().unwrap();
        let (_directory, network) = hosted_projection_inputs(address.port());
        let config = ServerConfig {
            network,
            ..Default::default()
        };
        let prepare = || {
            let (session, players) = prepare_run_with_tick_hz(
                &config.network,
                peer_lab_config(&config.network),
                config.tick_hz,
            )
            .unwrap();
            let mut session = session.unwrap();
            session.prepare_runtime(config.autosave_seconds).unwrap();
            let snapshot = fresh_player_snapshot(players.as_ref());
            let mut app = build_app(&config, &snapshot).unwrap();
            session.prepare_app(&mut app).unwrap();
            assert!(session.session_mut().lab.local_addr().is_err());
            (session, app)
        };
        let assert_occupied = || {
            assert_eq!(
                UdpSocket::bind(address).unwrap_err().kind(),
                ErrorKind::AddrInUse
            );
        };

        let (busy, _) = prepare();
        let (failed, _) = prepare();
        let (ready, mut app) = prepare();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let error = busy
            .bind_hosted::<()>(|| panic!("started authored backend despite occupied game port"))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "bind session listener");
        drop(occupied);

        let error = failed
            .bind_hosted::<()>(|| {
                assert_occupied();
                anyhow::bail!("authored backend startup failed")
            })
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "authored backend startup failed");
        drop(UdpSocket::bind(address).expect("game port released after backend failure"));

        let (bound, _backend) = ready
            .bind_hosted(|| {
                assert_occupied();
                // This packet must still be queued when the app takes over the listener.
                sender
                    .send_to(b"authored listener handoff", address)
                    .unwrap();
                Ok(AuthClient::test_bridge(8))
            })
            .unwrap();
        assert_eq!(
            install_configured(&mut app, bound, &config.network).unwrap(),
            address
        );
        assert_occupied();
        assert_eq!(app.world().resource::<PeerLab>().stats().received, 0);
        app.update();
        assert_eq!(app.world().resource::<PeerLab>().stats().received, 1);

        teardown(app.world_mut()).unwrap();
        drop(UdpSocket::bind(address).expect("game port released on teardown"));
    }

    /// Neither location option binds a player store: the player inputs and
    /// the offline-prepared context are identical with them on, so a store
    /// written with either reopens without it and the reverse.
    #[test]
    fn saved_locations_and_correction_are_no_player_inputs() {
        let declaration = crate::config::PlayerPersistenceConfig {
            prospect_id: "authored".into(),
            map_url: "/Authored/Map".into(),
            prospect_row: "AuthoredRow".into(),
            difficulty: 2,
        };
        let mut network = NetworkConfig {
            player_persistence: Some(declaration.clone()),
            pawn_move_acks: true,
            checkpoint_pawn_before_identity: true,
            ..Default::default()
        };
        let inputs = |network: &NetworkConfig| {
            player_inputs(
                network,
                &declaration,
                b"authored",
                &([100; 10], "Growth"),
                30,
            )
            .unwrap()
        };
        let before = inputs(&network);
        network.checkpoint_saved_locations = true;
        network.checkpoint_location_correction = true;
        network.authoritative_movement = true;
        network.refused_walk_correction = true;
        assert!(inputs(&network) == before, "no player input");
        let (_directory, mut network) = projection_inputs(true);
        network.pawn_move_acks = true;
        network.checkpoint_pawn_before_identity = true;
        network.authoritative_movement = true;
        let prepare = |network: &NetworkConfig| {
            let (session, players) =
                prepare_run_with_tick_hz(network, peer_lab_config(network), 30).unwrap();
            assert!(session.is_none(), "offline preparation binds nothing");
            players.unwrap()
        };
        let without = prepare(&network);
        network.checkpoint_saved_locations = true;
        network.checkpoint_location_correction = true;
        network.refused_walk_correction = true;
        let with = prepare(&network);
        assert!(with.context == without.context && with.inventory == without.inventory);
        assert_eq!(
            with.context.declaration_digest(),
            without.context.declaration_digest()
        );
    }

    #[test]
    fn failed_repeat_preparation_clears_previous_clock_binding_permission() {
        let mut session = prepared();
        let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
        install_authored_clock_runtime(&mut app, Some(&clock()), 30).unwrap();
        app.world_mut().resource_mut::<SimulationClock>().tick = 27_000;
        session.prepare_app(&mut app).unwrap();
        assert!(session.clock_prepared);
        app.world_mut().remove_resource::<SimulationClock>();
        assert!(session.prepare_app(&mut app).is_err());
        assert!(!session.clock_prepared);
        assert!(session.bind().is_err());
    }

    #[test]
    fn installed_catalog_publication_keeps_old_pair_until_locked_rename() {
        use crate::steam_fetch::{
            assemble::{AssemblyLimits, assemble_with_publish_guard},
            chunk::{ChunkSpec, adler32_seed0},
            manifest::ManifestFile,
        };
        use sha1::Sha1;

        let root = tempfile::tempdir().unwrap();
        let official = root.path().join(OFFICIAL_DIR);
        let target = official.join(OFFICIAL_DATA_PAK);
        let parent = target.parent().unwrap();
        std::fs::create_dir_all(parent).unwrap();
        let catalog_bytes = |row| {
            let table = crate::pak_writer::table_json(&[row]);
            crate::pak_writer::write_pak(&[("Flags/D_SessionFlags.json", &table, false)])
        };
        let old = catalog_bytes("Old");
        std::fs::write(&target, &old).unwrap();
        let profile = ReleaseProfile::parse(include_str!("../config/release.toml")).unwrap();
        let old_record = crate::pak_writer::official_install_record(&old, &profile.pin);
        write_install_record(&official, &old_record).unwrap();

        let new = catalog_bytes("New");
        assert_eq!(old.len(), new.len());
        let hash = Sha1::digest(&new);
        let manifest = ManifestFile {
            path: OFFICIAL_DATA_PAK.into(),
            size: new.len() as u64,
            flags: 0,
            sha_content: hash.to_vec(),
            chunks: vec![ChunkSpec {
                id: hash.into(),
                checksum: adler32_seed0(&new),
                offset: 0,
                original_len: new.len().try_into().unwrap(),
                compressed_len: 0,
            }],
        };
        let download = |check_old_pair: bool| {
            assemble_with_publish_guard(
                &official,
                &manifest,
                &AssemblyLimits::default(),
                1,
                |_| {
                    if check_old_pair {
                        let mut catalog = open_installed_data_pak(&official, &profile)?;
                        assert_eq!(catalog.table_rows(SESSION_FLAGS_TABLE)?, ["Old"]);
                    }
                    Ok(new.clone())
                },
                || lock_official_data(&official, FlockOperation::NonBlockingLockExclusive),
            )
        };

        let shared = lock_official_data(&official, FlockOperation::NonBlockingLockShared).unwrap();
        let error = download(true).unwrap_err();
        assert!(error.to_string().contains("lock official data directory"));
        assert_eq!(std::fs::read(&target).unwrap(), old);
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
        drop(shared);

        let (written, exclusive) = download(true).unwrap();
        let new_record = crate::pak_writer::official_install_record(&new, &profile.pin);
        assert_eq!(written.sha256, new_record["sha256"].as_str().unwrap());
        let error = open_installed_data_pak(&official, &profile).unwrap_err();
        assert!(error.to_string().contains("lock official data directory"));
        // An interrupted installer releases its lock with new bytes and the old receipt.
        drop(exclusive);
        let error = open_installed_data_pak(&official, &profile).unwrap_err();
        assert!(format!("{error:#}").contains("data pak SHA-256 differs from install.json"));

        let (retried, exclusive) = download(false).unwrap();
        assert_eq!(retried.sha256, written.sha256);
        write_install_record(&official, &new_record).unwrap();
        drop(exclusive);
        assert_eq!(std::fs::read(&target).unwrap(), new);
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
        let mut catalog = open_installed_data_pak(&official, &profile).unwrap();
        assert_eq!(catalog.table_rows(SESSION_FLAGS_TABLE).unwrap(), ["New"]);
    }
}
