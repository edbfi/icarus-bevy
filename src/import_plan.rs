//! Native import planning for a supplied prospect: decide, before anything is
//! written, whether the save could be imported into a native world, and if not,
//! report exactly which fields block it.
//!
//! The plan applies the importer acceptance conditions of the prospect-loading
//! spec. It stages and validates the full schema (`F-403`, `F-715` .. `F-738`),
//! checks effective prospect enum mappings, keeps each recorder's `Validate`
//! decision, types recorder values losslessly, reads shared base recorder
//! fields, and resolves content references through a native [`ContentCatalog`].
//! Unmapped content is an incompatibility. The plan never writes and redacts
//! source values from its report.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::data_pak::MAX_TABLE_ROWS;
use crate::experimental::prospect_info::{
    INVENTORY_CONTAINER_TYPE, INVENTORY_CONTAINERS, SavedQuestManager, saved_actor_inventories,
    saved_actor_modifiers, saved_container_items, saved_container_positions,
    saved_container_wants_tick, saved_inventory_containers, saved_struct_array,
};
use crate::experimental::recorders::{
    CONTROLLER_RECORDER, ControllerAssignment, StagedProspectSaveState, StagedRecorderDecision,
    StagedRootEnumField, recorder_class_label,
};
use crate::experimental::release::ReleaseProfile;
use crate::experimental::restore_rules::{DynamicItemPropertyKind, OwnerResolvePolicy};
use crate::experimental::tagged::{
    MAX_HEADER_STRING_UNITS, TagKind, TagProfile, is_name, read_framed_header,
};
use crate::experimental::typed_value::{Item, Scalar, TypedProperty, TypedTree, Value};
use crate::import_candidate::DecodedImportCandidate;
use crate::native_world::CompiledNativeCatalog;
use crate::network::{
    ContainerItemGap, INVENTORY_ID_TABLE, MAX_STARTING_SLOTS, PROSPECT_LIST_TABLE,
    RUNTIME_ROW_TABLES, container_item_gaps, installed_row_catalog,
};
use crate::prospect::EnvelopeInspection;

mod container_inventories;
mod container_links;
mod container_stacks;
mod inventory_replay;
pub(crate) use inventory_replay::{AssignedDestination, InventoryMove, move_inventory_stack};
mod owner_targets;
mod recorder_rows;
mod world_catalog;
pub use container_inventories::{
    ContainerCapacity, ContainerInventoryTypes, PreparedContainerInventories,
    PreparedContainerInventory, PreparedContainerItem, PreparedContainerManager,
};
pub use container_links::{
    CharacterContainerLink, CharacterContainerTarget, ContainerLinkPlan,
    PreparedCharacterContainerLinks,
};
pub use container_stacks::{
    ContainerInventoryBinding, ContainerItemBinding, PreparedContainerSlots,
    PreparedContainerStacks,
};
pub use inventory_replay::{
    AssignedInventories, AssignedItemBalance, InventoryReplayReceipt, MAX_INVENTORY_REPLAY_BYTES,
    SavedInventories, inspect_inventory_checkpoint, open_inventory_players,
    prepare_inventory_player_snapshot, with_assigned_inventories, with_saved_containers,
    with_saved_inventories,
};
pub use owner_targets::{
    AssignedControllerLinks, C001PreparationPlan, ControllerLinks, ControllerTarget,
    ControllerTargetRole, NativeOwnerLink, NativeOwnerTarget, NativeOwnerTargetPlan,
    PreparedControllerLinks, RestoredControllerTarget, SavedControllerTarget,
    prepare_assigned_controller_links, prepare_controller_links, prepare_controller_target_restore,
    prepare_restored_controller_links, prepare_saved_controller_links,
};
use recorder_rows::{RecorderRowScope, RecorderRowTable, RecorderRowTablesFile, RecorderRows};
use world_catalog::{WorldCatalog, WorldCatalogFile};

/// Base recorder fields: the policy, class and path every class saves, the
/// sub-level flag, and the actor transform of `UActorStateRecorderComponent`
/// classes (`C001` and its subclasses).
const OWNER_POLICY: &str = "OwnerResolvePolicy";
const ACTOR_CLASS: &str = "ActorClassName";
const ACTOR_PATH: &str = "ActorPathName";
const MOVED_TO_SUBLEVEL: &str = "bWasMovedToSubLevel";
const ACTOR_TRANSFORM: &str = "ActorTransform";
const CONTAINER_MANAGER: &str = "/Script/Icarus.IcarusContainerManagerRecorderComponent";
const STOMACH_CONTENTS: &str = "StomachContents";
const STOMACH_ENTRY: &str = "StomachContentSaveData";
const STOMACH_MODIFIER: &str = "ModifierName";
const CHARACTER_ROW_LISTS: [(&str, &str, RecorderRowScope); 2] = [
    (
        STOMACH_CONTENTS,
        STOMACH_ENTRY,
        RecorderRowScope::StomachEntry,
    ),
    (
        "Modifiers",
        "ModifierStateSaveData",
        RecorderRowScope::Modifier,
    ),
];
/// `UActorStateRecorderComponent::ObjectFName` (recorder `+0x148`): the
/// owner's object name at record time (F-897).
const OBJECT_NAME: &str = "ObjectFName";
/// The name field of the actor variable records that `UpdateOwnerVariables`
/// applies to the owner class's `SaveGame` properties by name (F-817).
const VARIABLE_NAME: &str = "VariableName";
/// The authored C001 bool and i32 readers require a NameProperty identity (N-035).
const ACTOR_VARIABLE_NAME_RECORDS: [&str; 2] =
    ["ActorBoolVariableRecord", "ActorIntVariableRecord"];
/// Other actor variable records whose class-variable role is established.
const OTHER_ACTOR_VARIABLE_RECORDS: [&str; 3] = [
    "ActorNameVariableRecord",
    "ActorTextVariableRecord",
    "LinearColorVariableRecord",
];
/// Fields whose role a static read of their recorder's record and restore
/// established, as `(property, enclosing struct, role)`; `None` is a
/// recorder's top level.
const READ_FIELD_ROLES: [(&str, Option<&str>, ContentRole); 15] = [
    // Item stat records name stat rows (F-660).
    ("Stat", Some("ItemRecordStatData"), ContentRole::DataRow),
    // The container manager saves each inventory's info row name (F-651).
    (
        "InventoryInfo",
        Some(INVENTORY_CONTAINER_TYPE),
        ContentRole::DataRow,
    ),
    // The world boss recorder writes name i into boss i's row handle (F-654).
    ("RecordedWorldBossTableNames", None, ContentRole::DataRow),
    // The sign recorder saves the sign's icon row name (F-677).
    ("SignIconRecord", None, ContentRole::DataRow),
    // The tree recorder saves the tree's prefab class (F-656).
    ("TreePrefabClassName", None, ContentRole::ActorClass),
    // Restores that turn each name into a row handle with the table's
    // `FromName` (F-820): crop seeds, stomach modifiers, mount and juvenile
    // lineages and genetic values, quests, faction missions, dynamic
    // mission prospects, prebuilt structures and session flags.
    ("Seed", Some("CultivationSaveData"), ContentRole::DataRow),
    (STOMACH_MODIFIER, Some(STOMACH_ENTRY), ContentRole::DataRow),
    ("Lineage", None, ContentRole::DataRow),
    (
        "GeneticValueName",
        Some("MountGeneticsSaveData"),
        ContentRole::DataRow,
    ),
    ("QuestName", None, ContentRole::DataRow),
    ("FactionMissionName", None, ContentRole::DataRow),
    ("DynamicMissionProspectName", None, ContentRole::DataRow),
    ("PrebuiltStructureName", None, ContentRole::DataRow),
    (
        "SessionFlagRecords",
        Some("GameModeRecord"),
        ContentRole::DataRow,
    ),
    // The FLOD tile recorder finds its tile among the level's tiles by this
    // name or respawns one under it (F-820).
    (
        "TileName",
        Some("FLODTileRecorderRecord"),
        ContentRole::WorldTile,
    ),
];

/// Largest accepted content catalog file.
pub const MAX_CATALOG_BYTES: u64 = 4 * 1024 * 1024;
/// Largest accepted catalog reference, in UTF-16 units.
pub const MAX_CATALOG_REFERENCE_UNITS: usize = 1024;

/// Independently authored content and verified installed row identities the
/// importer can resolve by role. Each unresolved reference blocks import.
#[derive(Clone, Default)]
pub struct ContentCatalog {
    /// Flat references that resolve in every role ([`Self::from_references`]).
    any: BTreeSet<Vec<u16>>,
    by_role: BTreeMap<ContentRole, BTreeSet<Vec<u16>>>,
    /// Row names from the installed survey, ASCII-lowercased for generic
    /// [`ContentRole::DataRow`] lookups.
    data_rows: BTreeSet<Vec<u16>>,
    /// Installed rows from the unique D_ProspectList table.
    prospect_rows: BTreeSet<Vec<u16>>,
    /// A surveyed empty table rules out every index. An absent table supplies no bound.
    inventory_id_rows: Option<(usize, [u8; 32])>,
    /// Ordered membership for recorder fields with dedicated tables.
    recorder_rows: RecorderRows,
    /// Format-2 declarations resolve world references in their owning context.
    world: Option<WorldCatalog>,
    /// Optional independently authored definitions for explicit owner bindings.
    native_world: Option<Arc<CompiledNativeCatalog>>,
}

impl std::fmt::Debug for ContentCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // References may come from supplied saves; print only the count.
        f.debug_struct("ContentCatalog")
            .field("references", &self.len())
            .finish()
    }
}

/// Format 1 lists references by role. Format 2 adds scoped world declarations
/// instead of the flat world-role lists. Either format can declare ordered
/// recorder row tables. Optional format-2 owner bindings verify placements.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogFile {
    format: u32,
    #[serde(default)]
    references: CatalogReferences,
    #[serde(default)]
    row_tables: RecorderRowTablesFile,
    world: Option<WorldCatalogFile>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogReferences {
    #[serde(default)]
    actor_class: Vec<String>,
    #[serde(default)]
    actor_path: Vec<String>,
    #[serde(default)]
    data_row: Vec<String>,
    #[serde(default)]
    asset_path: Vec<String>,
    #[serde(default)]
    world_tile: Vec<String>,
    #[serde(default)]
    class_variable: Vec<String>,
    #[serde(default)]
    unclassified: Vec<String>,
}

pub(crate) fn valid_inventory_name(name: &[u16]) -> bool {
    !name.is_empty()
        && !name.contains(&0)
        && char::decode_utf16(name.iter().copied()).all(|c| c.is_ok())
}

impl ContentCatalog {
    pub(crate) fn require_character_item_table(&self) -> Result<()> {
        let present = self
            .recorder_rows
            .has_table(RecorderRowScope::CharacterSlot)
            .map_err(|_| anyhow::anyhow!("conflicting character item table"))?;
        ensure!(present, "missing character item table");
        Ok(())
    }

    pub(crate) fn character_item_index(&self, name: &[u16]) -> Option<u16> {
        let index = self
            .recorder_rows
            .index(RecorderRowScope::CharacterSlot, name)
            .ok()??;
        u16::try_from(index).ok()
    }

    pub(crate) fn inventory_id_limit(&self) -> usize {
        self.inventory_id_rows
            .map_or(MAX_TABLE_ROWS, |(len, _)| len)
    }

    /// Supply the compiled world used by the catalog's explicit owner bindings.
    /// The plan checks the exact source map, catalog identity and placements.
    pub fn with_native_world_catalog(
        mut self,
        native_world: CompiledNativeCatalog,
    ) -> Result<Self> {
        ensure!(
            self.world
                .as_ref()
                .is_some_and(WorldCatalog::has_native_owner_bindings),
            "native world catalog requires format-2 native owner bindings"
        );
        self.native_world = Some(Arc::new(native_world));
        Ok(self)
    }

    /// Exact format-2 root-map declaration only; no runtime URL equivalence.
    pub(crate) fn declares_session_map(&self, map: &[u16]) -> bool {
        self.world
            .as_ref()
            .is_some_and(|world| world.contains_map(map))
    }

    /// Dedicated D_ProspectList membership only, using the existing
    /// ASCII-folded row set. Generic authored DataRow lists do not count.
    pub(crate) fn contains_protocol_prospect(&self, row: &[u16]) -> bool {
        self.prospect_rows.contains(&fold_case(row))
    }

    pub fn empty() -> Self {
        Self::default()
    }

    /// Flat references that resolve in every role. Recorder fields with a
    /// qualified table require an authored or installed ordered list.
    pub fn from_references<'a>(references: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            any: references
                .into_iter()
                .map(|reference| reference.encode_utf16().collect())
                .collect(),
            ..Self::default()
        }
    }

    /// Parse a catalog file's text (see [`Self::load`]). Errors name the
    /// role and position only, never a reference.
    pub fn parse(text: &str) -> Result<Self> {
        ensure!(
            text.len() as u64 <= MAX_CATALOG_BYTES,
            "content catalog exceeds 4 MiB limit"
        );
        let file: CatalogFile = toml::from_str(text).map_err(|error| {
            // The 1-based line holding the error's start (0 when unknown).
            let line = error.span().map_or(0, |span| {
                1 + text.as_bytes()[..span.start.min(text.len())]
                    .iter()
                    .filter(|byte| **byte == b'\n')
                    .count()
            });
            anyhow::anyhow!("invalid content catalog near line {line}")
        })?;
        ensure!(
            matches!(file.format, 1 | 2),
            "unsupported content catalog format"
        );
        ensure!(
            (file.format == 2) == file.world.is_some(),
            "content catalog format 2 requires world declarations; format 1 forbids them"
        );
        let lists = file.references;
        if file.format == 2 {
            ensure!(
                lists.actor_class.is_empty()
                    && lists.actor_path.is_empty()
                    && lists.world_tile.is_empty()
                    && lists.class_variable.is_empty(),
                "content catalog format 2 requires scoped world roles, not flat role lists"
            );
        }
        let mut catalog = Self {
            world: file.world.map(WorldCatalog::compile).transpose()?,
            recorder_rows: RecorderRows::compile(file.row_tables)?,
            ..Self::default()
        };
        for (role, list) in [
            (ContentRole::ActorClass, lists.actor_class),
            (ContentRole::ActorPath, lists.actor_path),
            (ContentRole::DataRow, lists.data_row),
            (ContentRole::AssetPath, lists.asset_path),
            (ContentRole::WorldTile, lists.world_tile),
            (ContentRole::ClassVariable, lists.class_variable),
            (ContentRole::Unclassified, lists.unclassified),
        ] {
            let entries = catalog.by_role.entry(role).or_default();
            for reference in list {
                let units: Vec<u16> = reference.encode_utf16().collect();
                ensure!(
                    !units.is_empty() && units.len() <= MAX_CATALOG_REFERENCE_UNITS,
                    "content catalog {role:?} reference must be 1..={MAX_CATALOG_REFERENCE_UNITS} UTF-16 units"
                );
                ensure!(
                    entries.insert(units),
                    "content catalog {role:?} lists a reference twice"
                );
            }
        }
        catalog.by_role.retain(|_, entries| !entries.is_empty());
        Ok(catalog)
    }

    /// Load a catalog file: a regular file of at most [`MAX_CATALOG_BYTES`],
    /// opened without blocking so a FIFO cannot stall the importer.
    pub fn load(path: &std::path::Path) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(crate::nonblocking_flag())
            .open(path)
            .context("open content catalog")?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "content catalog must be a regular file");
        ensure!(
            metadata.len() <= MAX_CATALOG_BYTES,
            "content catalog exceeds 4 MiB limit"
        );
        let mut bytes = Vec::new();
        file.take(MAX_CATALOG_BYTES + 1).read_to_end(&mut bytes)?;
        // The metadata bound alone does not cover growth after the check.
        ensure!(
            bytes.len() as u64 <= MAX_CATALOG_BYTES,
            "content catalog exceeds 4 MiB limit"
        );
        let text = std::str::from_utf8(&bytes).context("content catalog is not UTF-8")?;
        Self::parse(text)
    }

    /// Distinct authored reference spellings across every role, plus table row
    /// names not already represented by an authored reference. Table row names
    /// are deduplicated across tables and compared to authored references with
    /// ASCII case folding. Distinct authored spellings are counted separately.
    pub fn len(&self) -> usize {
        let mut all: BTreeSet<&[u16]> = self.any.iter().map(Vec::as_slice).collect();
        for entries in self.by_role.values() {
            all.extend(entries.iter().map(Vec::as_slice));
        }
        if let Some(world) = &self.world {
            all.extend(world.references());
        }
        all.extend(self.recorder_rows.authored_references());
        let authored_rows: BTreeSet<Vec<u16>> = all.iter().map(|units| fold_case(units)).collect();
        all.len() + self.data_rows.difference(&authored_rows).count()
    }

    pub fn is_empty(&self) -> bool {
        self.any.is_empty()
            && self.by_role.is_empty()
            && self.data_rows.is_empty()
            && self.recorder_rows.authored_references().next().is_none()
            && self
                .world
                .as_ref()
                .is_none_or(|world| world.references().next().is_none())
    }

    /// Use the receipt-verified installation for this release (F-1334). Source
    /// coverage is limited to the installer's runtime survey. Surveyed
    /// absence leaves authored mappings available.
    pub fn with_installed_row_catalog(
        mut self,
        data_dir: &Path,
        profile: &ReleaseProfile,
    ) -> Result<Self> {
        let installed = installed_row_catalog(data_dir, profile)?;
        self.data_rows.clear();
        self.prospect_rows.clear();
        self.inventory_id_rows = None;
        self.recorder_rows.clear_installed();
        for &table in RUNTIME_ROW_TABLES {
            if !installed.has_table(table) {
                continue;
            }
            let rows = installed.rows(table)?;
            let folded = rows
                .iter()
                .map(|row| row.encode_utf16().map(ascii_lower_unit).collect::<Vec<_>>());
            self.data_rows.extend(folded.clone());
            if table == PROSPECT_LIST_TABLE {
                self.prospect_rows.extend(folded);
            } else if table == INVENTORY_ID_TABLE {
                self.inventory_id_rows = Some((rows.len(), inventory_replay::inventory_ids(rows)?));
            }
            if let Some(scope) = RecorderRowTable::for_table_name(table) {
                self.recorder_rows.attach(scope, rows);
            }
        }
        Ok(self)
    }

    fn contains_prospect(&self, units: &[u16]) -> bool {
        self.any.contains(units)
            || self
                .by_role
                .get(&ContentRole::DataRow)
                .is_some_and(|entries| entries.contains(units))
            || self.prospect_rows.contains(&fold_case(units))
    }

    /// Whether `units` resolves in `role`.
    fn contains(&self, role: ContentRole, units: &[u16]) -> bool {
        self.any.contains(units)
            || self
                .by_role
                .get(&role)
                .is_some_and(|entries| entries.contains(units))
            || (role == ContentRole::DataRow && self.data_rows.contains(&fold_case(units)))
    }

    /// A format-2 declaration is authoritative for world roles. No legacy
    /// list or table row can satisfy a reference from the wrong map/class.
    fn contains_in_world(
        &self,
        role: ContentRole,
        units: &[u16],
        map: &[u16],
        owner_class: Option<&[u16]>,
    ) -> bool {
        let Some(world) = &self.world else {
            return self.contains(role, units);
        };
        match role {
            ContentRole::WorldMap => world.contains_map(units),
            ContentRole::ActorClass => world.contains_class(units),
            ContentRole::ActorPath => {
                owner_class.is_some_and(|class| world.contains_actor(map, units, class))
            }
            ContentRole::WorldTile => world.contains_tile(map, units),
            ContentRole::ClassVariable => {
                owner_class.is_some_and(|class| world.contains_variable(class, units))
            }
            _ => self.contains(role, units),
        }
    }
}

/// `units` with ASCII letters lowercased.
fn fold_case(units: &[u16]) -> Vec<u16> {
    units.iter().copied().map(ascii_lower_unit).collect()
}

fn ascii_lower_unit(unit: u16) -> u16 {
    match u8::try_from(unit) {
        Ok(byte) => u16::from(byte.to_ascii_lowercase()),
        Err(_) => unit,
    }
}

/// Why the plan cannot import. Details contain only counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "blocker", rename_all = "snake_case")]
pub enum ImportBlocker {
    /// Scoped world declarations need an explicit saved map identity.
    MissingWorldMap,
    /// At least one effective `ProspectInfo` enum has no known mapping.
    UnresolvedProspectInfoEnums,
    /// A prospect without any recorder that survives `Validate` would import
    /// as an empty world, which the acceptance conditions forbid.
    NoRetainedRecorders,
    /// Retained recorder bodies that did not frame, type or re-encode exactly.
    UntypedRecorders { recorders: usize },
    /// Leaves without a typed, exactly re-encoding value.
    UninterpretedValues { leaves: usize },
    /// Content references the native catalog does not define.
    UnmappedContent { distinct: usize, references: usize },
    /// Unmapped recorder row references whose authored and installed tables disagree.
    ConflictingRecorderRowTables { references: usize },
    /// Missing required row names, or malformed scoped row fields and arrays.
    UnexpectedRecorderRowFieldTypes { fields: usize },
    /// C025 assignments with a tag other than `IntProperty`.
    UnexpectedControllerFieldTypes { fields: usize },
    /// Nonzero saved assignments without a unique retained actor.
    UnresolvedControllerTargets { fields: usize },
    /// Present character fields that the native restore reader cannot read.
    UnexpectedCharacterFieldTypes { fields: usize },
    /// Retained player characters without a positive saved actor ID.
    InvalidCharacterActorGuids { recorders: usize },
    /// Characters with saved items in an inventory whose ID cannot be a row index.
    InvalidCharacterInventoryIds { recorders: usize },
    /// Characters whose saved items prevent a returning inventory update.
    UnsupportedCharacterItems { recorders: usize },
    /// Unreadable tick flags and item collections, counted once each per manager.
    UnexpectedContainerFieldTypes { fields: usize },
    /// Managers with a repeated or impossible item slot within a container.
    InvalidContainerItemLocations { recorders: usize },
    /// Managers with decoded item state the native container mapping cannot send.
    UnsupportedContainerItems { recorders: usize },
    /// Retained quest actors without a unique positive integer GUID.
    InvalidQuestActorGuids { recorders: usize },
    /// Retained C019 recorders with state that decoding or stitching rejects.
    InvalidQuestActorStates { recorders: usize },
    /// Retained quest actors with unreadable or inconsistent child links.
    InvalidQuestLinks { recorders: usize },
    /// Retained quest managers that are repeated, unreadable or cannot link their initial actor.
    InvalidQuestManagers { recorders: usize },
    /// Present actor variable identities that could not be read as names.
    UnexpectedClassVariableFieldTypes { fields: usize },
    /// Actor transforms with a non-finite component.
    NonFiniteTransforms { recorders: usize },
    /// Present actor transforms with an unexpected struct identity or shape.
    MalformedTransforms { recorders: usize },
    /// Base recorder fields under an unexpected wire type, whose references
    /// and policies the plan could not read.
    UnexpectedBaseFieldTypes { fields: usize },
    /// Typed container manager recorders whose list positions cannot be planned.
    InvalidContainerPositions { recorders: usize },
    /// The selected source map or pinned native catalog could not be verified.
    NativeOwnerTargetContext,
    /// Retained actor recorders without an unambiguous placement association.
    UnresolvedNativeOwnerTargets { recorders: usize },
    /// Category of the first rejection during opted-in inert C001 preparation.
    C001InertPreparation {
        category: crate::native_import::SemanticImportCategory,
    },
}

/// Fixed categories for redacted field-level diagnostics. Values and source
/// names never cross this boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportIssueCategory {
    MissingWorldMap,
    UnresolvedProspectInfoEnums,
    DroppedRecorder,
    UntypedRecorder,
    UninterpretedValues,
    UnmappedContent,
    ConflictingRecorderRowTable,
    UnexpectedRecorderRowFieldType,
    UnexpectedControllerFieldType,
    UnresolvedControllerTarget,
    UnexpectedCharacterFieldType,
    InvalidCharacterActorGuid,
    InvalidCharacterInventoryId,
    UnsupportedCharacterItem,
    InvalidCharacterProjection,
    UnexpectedContainerFieldType,
    InvalidContainerItemLocation,
    UnsupportedContainerItem,
    InvalidQuestActorGuid,
    InvalidQuestActorState,
    InvalidQuestLink,
    InvalidQuestManager,
    UnexpectedClassVariableFieldType,
    UnexpectedBaseFieldType,
    NonFiniteTransform,
    MalformedTransform,
    InvalidContainerPosition,
    MissingNativeOwnerMapBinding,
    MissingNativeOwnerCatalog,
    NativeOwnerCatalogMismatch,
    UnresolvedNativeOwnerMap,
    InvalidNativeOwnerIdentity,
    ConflictingNativeOwnerIdentity,
    MissingNativeOwnerBinding,
    ConflictingNativeOwnerPlacement,
    UnsupportedNativeOwnerPolicy,
    UnresolvedNativeOwnerTarget,
    C001InertPreparation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImportIssue {
    pub recorder_index: Option<usize>,
    /// Zero-based ordinal in the source AssociatedMembers array.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_index: Option<usize>,
    pub field: &'static str,
    pub category: ImportIssueCategory,
}

pub(crate) fn prospect_enum_diagnostic_field(field: StagedRootEnumField) -> &'static str {
    match field {
        StagedRootEnumField::ProspectState => "root.prospect_info.prospect_state",
        StagedRootEnumField::Difficulty => "root.prospect_info.difficulty",
        StagedRootEnumField::AssociatedMemberStatus(_) => {
            "root.prospect_info.associated_members.status"
        }
    }
}

/// The planner is bounded even when a supplied save contains many repeated
/// failures. Aggregate blockers retain the complete counts after this report
/// reaches its cap.
pub const MAX_IMPORT_ISSUES: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ImportIssueReport {
    pub issues: Vec<ImportIssue>,
    pub omitted: usize,
    /// Retained records outside the selected inert adapter, including omitted issues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported_c001_inert_recorders: Option<NonZeroUsize>,
}

impl ImportIssueReport {
    pub fn is_empty(&self) -> bool {
        self.issues.is_empty()
            && self.omitted == 0
            && self.unsupported_c001_inert_recorders.is_none()
    }
}

#[derive(Default)]
struct IssueCollector {
    report: ImportIssueReport,
}

impl IssueCollector {
    fn push(
        &mut self,
        recorder_index: Option<usize>,
        field: &'static str,
        category: ImportIssueCategory,
    ) {
        self.record(ImportIssue {
            recorder_index,
            member_index: None,
            field,
            category,
        });
    }

    fn record(&mut self, issue: ImportIssue) {
        if self.report.issues.len() < MAX_IMPORT_ISSUES {
            self.report.issues.push(issue);
        } else {
            self.report.omitted = self.report.omitted.saturating_add(1);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RecorderPlan {
    pub parsed: usize,
    pub retained: usize,
    /// Dropped by the original's `Validate` on load; not imported.
    pub dropped_by_validate: usize,
    /// Retained `C033` physics-dynamic trees the original drops on its next save.
    pub physics_dynamic_trees: usize,
    pub typed: usize,
    /// Retained bodies that did not frame, type or re-encode exactly.
    pub untyped: usize,
    pub properties: usize,
    pub uninterpreted_leaves: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BaseFieldPlan {
    pub with_owner_policy: usize,
    pub with_actor_class: usize,
    pub with_actor_path: usize,
    pub with_sublevel_flag: usize,
    /// A base field present under an unexpected wire type.
    pub unexpected_types: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ActorPlan {
    /// Retained recorders of `UActorStateRecorderComponent` classes.
    pub actor_recorders: usize,
    /// Of those, classes whose constructor keeps `bRecordActorTransform` set.
    pub transform_restoring: usize,
    /// Finite transforms with the expected outer and child struct identities.
    pub recorded_transforms: usize,
    /// Actor recorders without an `ActorTransform` property; not a blocker.
    pub missing_transforms: usize,
    /// Present transforms with an unexpected struct identity or shape.
    pub malformed_transforms: usize,
    pub non_finite_transforms: usize,
    /// Retained recorders by how restore finds their owner (`F-741`, `F-752`):
    /// `find_only` owners must already exist in the level.
    pub owner_resolution: BTreeMap<&'static str, usize>,
}

/// Saved and omitted positions in the container managers' declared lists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ContainerPositionPlan {
    pub occupied: u64,
    pub empty: u64,
}

/// What a content reference names, judged only by the property it sits under
/// and the struct enclosing that property.
/// The rules are authored and deliberately narrow; anything else is
/// `Unclassified` rather than guessed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentRole {
    /// Root map identity in a scoped native catalog (format 2).
    WorldMap,
    /// An actor or Blueprint class to spawn (`*ActorClassName`, a tree's
    /// prefab class).
    ActorClass,
    /// A level placement path of an existing actor (`ActorPathName`).
    ActorPath,
    /// A data-table row (`*RowName`, `*Row`, `*StaticData`, `*DTKey`, and
    /// the fields whose restores were read to name rows).
    DataRow,
    /// A packaged asset path (`*AssetPath`).
    AssetPath,
    /// A tile of the world's landscape FLOD grid, named by a FLOD tile
    /// recorder (F-820): resolved against native world data.
    WorldTile,
    /// The owner's object name at record time (`ObjectFName`). Owner
    /// resolution and restore never read it (F-897): it is a saved
    /// instance's identity, with no content coverage requirement. Explicit
    /// native owner bindings check it separately as part of source identity.
    InstanceName,
    /// A `SaveGame` property of the owner's class, named by an actor
    /// variable record (F-817): resolved against the native class schema.
    ClassVariable,
    Unclassified,
}

impl ContentRole {
    /// Whether references in this role are resolved against the catalog
    /// (and so can block import); instance names are not.
    fn resolves_against_catalog(self) -> bool {
        self != Self::InstanceName
    }

    fn diagnostic_field(self) -> &'static str {
        match self {
            Self::WorldMap => "content.world_map",
            Self::ActorClass => "content.actor_class",
            Self::ActorPath => "content.actor_path",
            Self::DataRow => "content.data_row",
            Self::AssetPath => "content.asset_path",
            Self::WorldTile => "content.world_tile",
            Self::InstanceName => "content.instance_name",
            Self::ClassVariable => "content.class_variable",
            Self::Unclassified => "content.unclassified",
        }
    }

    /// The role of a reference under `property`, at a recorder's top level
    /// (`within` is `None`) or inside a struct of type `within` (empty in map
    /// or set items).
    fn of(property: &[u16], within: Option<&[u16]>) -> Self {
        let name = String::from_utf16_lossy(property);
        let enclosing = |owner: Option<&str>| match (owner, within) {
            (None, None) => true,
            (Some(owner), Some(within)) => owner.encode_utf16().eq(within.iter().copied()),
            _ => false,
        };
        if let Some((_, _, role)) = READ_FIELD_ROLES
            .iter()
            .find(|(field, owner, _)| *field == name && enclosing(*owner))
        {
            return *role;
        }
        if name == VARIABLE_NAME
            && ACTOR_VARIABLE_NAME_RECORDS
                .iter()
                .chain(&OTHER_ACTOR_VARIABLE_RECORDS)
                .any(|record| enclosing(Some(record)))
        {
            return Self::ClassVariable;
        }
        if name.ends_with("ActorClassName") {
            Self::ActorClass
        } else if name == ACTOR_PATH {
            Self::ActorPath
        } else if name == OBJECT_NAME {
            Self::InstanceName
        } else if ["RowName", "Row", "StaticData", "DTKey"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
        {
            Self::DataRow
        } else if name.ends_with("AssetPath") {
            Self::AssetPath
        } else {
            Self::Unclassified
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RoleCount {
    pub references: usize,
    pub distinct: usize,
    /// Spellings with at least one unresolved occurrence in this role.
    pub unmapped_distinct: usize,
    /// Unresolved occurrences in this role, including repeated spellings.
    /// Instance names are exempt from catalog lookup and contribute zero.
    pub unmapped_references: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ContentPlan {
    /// Saved name occurrences. Scoped row lookups include explicit empty
    /// and `None` names.
    pub name_references: usize,
    /// String values naming a `/Game/` or `/Script/` package path.
    /// Excludes classified string references without a package prefix.
    pub path_references: usize,
    /// Distinct references resolved against the catalog (every role but
    /// [`ContentRole::InstanceName`]); the `mapped`/`unmapped` counts split them.
    pub distinct: usize,
    pub mapped_distinct: usize,
    pub unmapped_distinct: usize,
    pub unmapped_references: usize,
    pub roles: BTreeMap<ContentRole, RoleCount>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ClassPlan {
    pub retained: usize,
    pub dropped: usize,
    pub untyped: usize,
    pub uninterpreted_leaves: usize,
    pub unmapped_references: usize,
}

#[derive(Debug, Serialize)]
pub struct ImportPlan {
    pub validation: &'static str,
    /// A preserved inner payload has no original envelope metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub envelope: Option<EnvelopeInspection>,
    pub staged: StagedProspectSaveState,
    /// Catalog size under [`ContentCatalog::len`]'s counting rules.
    pub catalog_references: usize,
    pub recorders: RecorderPlan,
    pub base_fields: BaseFieldPlan,
    pub actors: ActorPlan,
    /// List position totals when at least one C016 is retained and every
    /// retained C016 has assessable, consistent topology.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_positions: Option<ContainerPositionPlan>,
    /// Save-local link observations from exact retained C026 recorders.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub character_container_links: Option<ContainerLinkPlan>,
    /// Verified fixed placements for the opt-in format-2 owner bindings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_owner_targets: Option<NativeOwnerTargetPlan>,
    /// In-memory preparation for a selected map with an authored C001 contract.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c001_inert_preparation: Option<C001PreparationPlan>,
    pub content: ContentPlan,
    /// Per class pseudonym.
    pub classes: BTreeMap<String, ClassPlan>,
    pub blockers: Vec<ImportBlocker>,
    /// Redacted field-level reasons for the blockers and dropped records.
    #[serde(skip_serializing_if = "ImportIssueReport::is_empty")]
    pub issues: ImportIssueReport,
    /// This planning pass, including opted-in preparation, has no blockers.
    /// Whole-save publication is still unavailable.
    pub importable: bool,
    pub world_imported: bool,
}

/// Plan the import of one supplied prospect envelope against `catalog`.
/// Fails on staging or candidate resource-policy errors, including exhaustion
/// while typing a dropped recorder. Otherwise returns a plan whose `blockers`
/// list every assessed reason it is not importable.
pub fn plan_import(reader: impl Read, catalog: &ContentCatalog) -> Result<ImportPlan> {
    let candidate = DecodedImportCandidate::decode(reader)?;
    plan_decoded_import(&candidate, catalog)
}

/// Assess an already decoded immutable candidate without rereading its source.
/// Coverage success remains separate from semantic preparation/publication.
pub fn plan_decoded_import(
    candidate: &DecodedImportCandidate,
    catalog: &ContentCatalog,
) -> Result<ImportPlan> {
    let staged = candidate.staged().clone();
    let staged_import = candidate.root_references();
    let mut plan = ImportPlan {
        validation: "native_import_plan_only",
        envelope: candidate.envelope().cloned(),
        staged,
        catalog_references: catalog.len(),
        recorders: RecorderPlan {
            parsed: candidate.recorders().len(),
            ..RecorderPlan::default()
        },
        base_fields: BaseFieldPlan::default(),
        actors: ActorPlan::default(),
        container_positions: None,
        character_container_links: None,
        native_owner_targets: None,
        c001_inert_preparation: None,
        content: ContentPlan::default(),
        classes: BTreeMap::new(),
        blockers: Vec::new(),
        issues: ImportIssueReport::default(),
        importable: false,
        world_imported: false,
    };
    let mut distinct: BTreeMap<Vec<u16>, bool> = BTreeMap::new();
    let mut role_distinct: BTreeMap<(ContentRole, Vec<u16>), bool> = BTreeMap::new();
    let mut issues = IssueCollector::default();
    let mut conflicting_recorder_rows = 0;
    let mut unexpected_recorder_row_types = 0;
    let mut unexpected_controller_types = 0;
    let mut unexpected_character_types = 0;
    let mut invalid_character_guids = 0;
    let mut invalid_inventory_ids = 0;
    let mut unsupported_character_items = 0;
    let mut container_failures = ContainerFailures::default();
    let mut unexpected_class_variable_types = 0;
    let map = staged_import.prospect_map_name.clone();
    let bindings = catalog
        .world
        .as_ref()
        .and_then(|world| world.native_owner_bindings(&map));
    if catalog.world.is_some() && map.is_empty() {
        plan.blockers.push(ImportBlocker::MissingWorldMap);
        issues.push(None, "root.map", ImportIssueCategory::MissingWorldMap);
    }
    let root_values = candidate.root_values();
    if root_values.resolved_prospect_info().is_none() {
        plan.blockers
            .push(ImportBlocker::UnresolvedProspectInfoEnums);
        for value in root_values
            .source_enum_values()
            .iter()
            .filter(|value| value.resolved_value.is_none())
        {
            let member_index = match value.field {
                StagedRootEnumField::AssociatedMemberStatus(index) => Some(index),
                StagedRootEnumField::ProspectState | StagedRootEnumField::Difficulty => None,
            };
            issues.record(ImportIssue {
                recorder_index: None,
                member_index,
                field: prospect_enum_diagnostic_field(value.field),
                category: ImportIssueCategory::UnresolvedProspectInfoEnums,
            });
        }
    }
    // Root content stays outside recorder name/class counts. Only the
    // prospect key has a qualified table identity (F-911); the other row
    // fields follow the same suffix convention as recorder references.
    // Legacy format-1 catalogs retain their unclassified map lookup. Format 2
    // makes the map explicit and scopes placements and tiles to it.
    let mut root_references = vec![
        (
            ContentRole::DataRow,
            staged_import.prospect_dt_key.clone(),
            true,
            "root.prospect_dt_key",
        ),
        (
            if catalog.world.is_some() {
                ContentRole::WorldMap
            } else {
                ContentRole::Unclassified
            },
            map.clone(),
            false,
            "root.map",
        ),
        (
            ContentRole::DataRow,
            staged_import.faction_mission_dt_key.clone(),
            false,
            "root.faction_mission_dt_key",
        ),
    ];
    root_references.extend(
        staged_import
            .setting_row_names
            .iter()
            .cloned()
            .map(|name| (ContentRole::DataRow, name, false, "root.custom_settings")),
    );
    for (role, reference, prospect, field) in root_references {
        if reference.is_empty() {
            continue;
        }
        let mapped = if prospect {
            catalog.contains_prospect(&reference)
        } else {
            catalog.contains_in_world(role, &reference, &map, None)
        };
        let count = plan.content.roles.entry(role).or_default();
        count.references += 1;
        role_distinct
            .entry((role, reference.clone()))
            .and_modify(|all| *all &= mapped)
            .or_insert(mapped);
        distinct
            .entry(reference)
            .and_modify(|all| *all &= mapped)
            .or_insert(mapped);
        if !mapped {
            count.unmapped_references += 1;
            issues.push(None, field, ImportIssueCategory::UnmappedContent);
        }
    }
    let mut container_positions = ContainerPositionPlan::default();
    let mut container_recorders = 0;
    let mut valid_container_recorders = 0;
    let mut invalid_container_recorders = 0;
    let mut container_topology = None;
    let mut quest_guids = BTreeMap::new();
    let mut quest_actors = Vec::new();
    let mut quest_managers = Vec::new();
    let mut invalid_quest_states = 0;
    let mut invalid_quests = BTreeSet::new();
    for (recorder_index, recorder) in candidate.recorders().iter().enumerate() {
        let decision = recorder.decision();
        // A version-0 save drops every recorder unevaluated; its exact class
        // identity remains in the candidate even when it is unregistered.
        let label = recorder_class_label(recorder.class_units())
            .unwrap_or_else(|| "unregistered".to_owned());
        let row_scope = RecorderRowScope::for_recorder(&label, recorder.class_units());
        let class_plan = plan.classes.entry(label).or_default();
        if !decision.retained {
            plan.recorders.dropped_by_validate += 1;
            class_plan.dropped += 1;
            continue;
        }
        let defaults = recorder
            .defaults()
            .context("retained recorder class has no constructor defaults")?;
        plan.recorders.retained += 1;
        class_plan.retained += 1;
        *plan
            .actors
            .owner_resolution
            .entry(owner_resolution(decision))
            .or_default() += 1;
        if decision.physics_dynamic_tree {
            plan.recorders.physics_dynamic_trees += 1;
        }
        let is_container_manager = is_name(recorder.class_units(), CONTAINER_MANAGER);
        container_recorders += usize::from(is_container_manager);
        if row_scope == Some(RecorderRowScope::FactionMission) {
            quest_managers.push(recorder_index);
        }
        // Optional typing failures remain report blockers, not decode errors.
        let Some((typed, summary)) = recorder.typing().lossless() else {
            plan.recorders.untyped += 1;
            class_plan.untyped += 1;
            issues.push(
                Some(recorder_index),
                "recorder.component",
                ImportIssueCategory::UntypedRecorder,
            );
            continue;
        };
        plan.recorders.typed += 1;
        plan.recorders.properties += summary.properties;
        plan.recorders.uninterpreted_leaves += summary.uninterpreted;
        class_plan.uninterpreted_leaves += summary.uninterpreted;
        if summary.uninterpreted > 0 {
            issues.push(
                Some(recorder_index),
                "recorder.value",
                ImportIssueCategory::UninterpretedValues,
            );
        }

        if is_container_manager {
            container_failures.check(&typed.tree, &mut issues, recorder_index);
            if let Some(topology) = ContainerTopology::from_tree(&typed.tree) {
                // The recorder cap (16,384) and i32 list lengths bound both totals.
                let (occupied, empty) = topology.counts();
                container_positions.occupied += occupied;
                container_positions.empty += empty;
                valid_container_recorders += 1;
                if container_recorders == 1 {
                    container_topology = Some(topology);
                }
            } else {
                invalid_container_recorders += 1;
                issues.push(
                    Some(recorder_index),
                    "container.positions",
                    ImportIssueCategory::InvalidContainerPosition,
                );
            }
        }
        base_fields(
            &typed.tree,
            &mut plan.base_fields,
            &mut issues,
            recorder_index,
        );
        if row_scope == Some(RecorderRowScope::Character) {
            let failures = character_fields(
                &typed.tree,
                &mut issues,
                recorder_index,
                catalog.inventory_id_limit(),
            );
            unexpected_character_types += failures.unreadable_fields;
            invalid_inventory_ids += usize::from(failures.invalid_inventory_id);
            unsupported_character_items += usize::from(failures.unsupported_items);
            // restore_returning_pawn_uid needs a positive ID. Wrong wire types
            // already fail character_fields. Restore skips IDs that a live
            // peer holds, so repeated positive IDs remain valid.
            if matches!(
                typed.tree.get("IcarusActorGUID").map(|p| &p.value),
                None | Some(Value::Scalar(Scalar::Int(..=0)))
            ) {
                invalid_character_guids += 1;
                issues.push(
                    Some(recorder_index),
                    "character.actor_guid",
                    ImportIssueCategory::InvalidCharacterActorGuid,
                );
            }
        }
        // stitch_saved_quests indexes C019 actors by positive GUID. A duplicate
        // invalidates every claimant, including the first one.
        if row_scope == Some(RecorderRowScope::Quest) {
            quest_actors.push((recorder_index, &typed.tree));
            match typed.tree.get("IcarusActorGUID").map(|p| &p.value) {
                Some(Value::Scalar(Scalar::Int(id))) if *id > 0 => {
                    if let Some(previous) = quest_guids.insert(*id, recorder_index) {
                        invalid_quests.insert(previous);
                        invalid_quests.insert(recorder_index);
                    }
                }
                _ => {
                    invalid_quests.insert(recorder_index);
                }
            }
        }
        let mut recorded_transform = None;
        if defaults.is_actor_recorder {
            plan.actors.actor_recorders += 1;
            if defaults.b_record_actor_transform == Some(true) {
                plan.actors.transform_restoring += 1;
            }
            match actor_transform(&typed.tree) {
                None if typed.tree.get(ACTOR_TRANSFORM).is_some() => {
                    plan.actors.malformed_transforms += 1;
                    issues.push(
                        Some(recorder_index),
                        "actor.transform",
                        ImportIssueCategory::MalformedTransform,
                    );
                }
                None => plan.actors.missing_transforms += 1,
                Some(parts) if parts.iter().all(|part| part.is_finite()) => {
                    recorded_transform = Some(parts);
                    plan.actors.recorded_transforms += 1;
                }
                Some(_) => {
                    plan.actors.non_finite_transforms += 1;
                    issues.push(
                        Some(recorder_index),
                        "actor.transform",
                        ImportIssueCategory::NonFiniteTransform,
                    );
                }
            }
        }

        if row_scope == Some(RecorderRowScope::Quest)
            && invalid_quest_state(&typed.tree, recorded_transform, &mut issues, recorder_index)
        {
            invalid_quest_states += 1;
        }

        let mut references = References {
            is_container_manager,
            is_controller: is_name(recorder.class_units(), CONTROLLER_RECORDER),
            ..References::default()
        };
        references.tree(&typed.tree, None, row_scope);
        unexpected_controller_types += references.unexpected_controller_fields.len();
        for field in &references.unexpected_controller_fields {
            issues.push(
                Some(recorder_index),
                field,
                ImportIssueCategory::UnexpectedControllerFieldType,
            );
        }
        unexpected_recorder_row_types += references.unexpected_row_fields.len();
        for field in &references.unexpected_row_fields {
            issues.push(
                Some(recorder_index),
                field,
                ImportIssueCategory::UnexpectedRecorderRowFieldType,
            );
        }
        unexpected_class_variable_types += references.unexpected_class_variable_types;
        for _ in 0..references.unexpected_class_variable_types {
            issues.push(
                Some(recorder_index),
                ContentRole::ClassVariable.diagnostic_field(),
                ImportIssueCategory::UnexpectedClassVariableFieldType,
            );
        }
        let owner_class = typed
            .tree
            .get(ACTOR_CLASS)
            .and_then(|property| match &property.value {
                Value::Scalar(Scalar::Name(units)) => Some(units.as_slice()),
                _ => None,
            });
        plan.content.name_references += references.names;
        plan.content.path_references += references.paths;
        for (role, scope, field, reference) in references.values {
            let count = plan.content.roles.entry(role).or_default();
            count.references += 1;
            let mapped = match scope {
                Some(scope) => match catalog.recorder_rows.index(scope, &reference) {
                    Ok(index) => index.is_some(),
                    Err(_) => {
                        conflicting_recorder_rows += 1;
                        issues.push(
                            Some(recorder_index),
                            field,
                            ImportIssueCategory::ConflictingRecorderRowTable,
                        );
                        false
                    }
                },
                None => catalog.contains_in_world(role, &reference, &map, owner_class),
            };
            role_distinct
                .entry((role, reference.clone()))
                .and_modify(|all| *all &= mapped)
                .or_insert(mapped);
            if !role.resolves_against_catalog() {
                continue;
            }
            // A spelling maps only if all of its occurrences resolve.
            distinct
                .entry(reference)
                .and_modify(|all| *all &= mapped)
                .or_insert(mapped);
            if !mapped {
                count.unmapped_references += 1;
                class_plan.unmapped_references += 1;
                issues.push(
                    Some(recorder_index),
                    field,
                    ImportIssueCategory::UnmappedContent,
                );
            }
        }
    }
    for ((role, _), mapped) in &role_distinct {
        let count = plan.content.roles.entry(*role).or_default();
        count.distinct += 1;
        if role.resolves_against_catalog() && !mapped {
            count.unmapped_distinct += 1;
        }
    }
    plan.content.distinct = distinct.len();
    plan.content.mapped_distinct = distinct.values().filter(|mapped| **mapped).count();
    plan.content.unmapped_distinct = plan.content.distinct - plan.content.mapped_distinct;
    plan.content.unmapped_references = plan
        .content
        .roles
        .values()
        .map(|count| count.unmapped_references)
        .sum();

    if plan.recorders.retained == 0 {
        plan.blockers.push(ImportBlocker::NoRetainedRecorders);
    }
    if plan.recorders.untyped > 0 {
        plan.blockers.push(ImportBlocker::UntypedRecorders {
            recorders: plan.recorders.untyped,
        });
    }
    if plan.recorders.uninterpreted_leaves > 0 {
        plan.blockers.push(ImportBlocker::UninterpretedValues {
            leaves: plan.recorders.uninterpreted_leaves,
        });
    }
    if plan.content.unmapped_distinct > 0 {
        plan.blockers.push(ImportBlocker::UnmappedContent {
            distinct: plan.content.unmapped_distinct,
            references: plan.content.unmapped_references,
        });
    }
    if conflicting_recorder_rows > 0 {
        plan.blockers
            .push(ImportBlocker::ConflictingRecorderRowTables {
                references: conflicting_recorder_rows,
            });
    }
    if unexpected_recorder_row_types > 0 {
        plan.blockers
            .push(ImportBlocker::UnexpectedRecorderRowFieldTypes {
                fields: unexpected_recorder_row_types,
            });
    }
    if unexpected_controller_types > 0 {
        plan.blockers
            .push(ImportBlocker::UnexpectedControllerFieldTypes {
                fields: unexpected_controller_types,
            });
    }
    if unexpected_character_types > 0 {
        plan.blockers
            .push(ImportBlocker::UnexpectedCharacterFieldTypes {
                fields: unexpected_character_types,
            });
    }
    if invalid_character_guids > 0 {
        plan.blockers
            .push(ImportBlocker::InvalidCharacterActorGuids {
                recorders: invalid_character_guids,
            });
    }
    if invalid_inventory_ids > 0 {
        plan.blockers
            .push(ImportBlocker::InvalidCharacterInventoryIds {
                recorders: invalid_inventory_ids,
            });
    }
    if unsupported_character_items > 0 {
        plan.blockers
            .push(ImportBlocker::UnsupportedCharacterItems {
                recorders: unsupported_character_items,
            });
    }
    if container_failures.unreadable_fields > 0 {
        plan.blockers
            .push(ImportBlocker::UnexpectedContainerFieldTypes {
                fields: container_failures.unreadable_fields,
            });
    }
    if container_failures.invalid_locations > 0 {
        plan.blockers
            .push(ImportBlocker::InvalidContainerItemLocations {
                recorders: container_failures.invalid_locations,
            });
    }
    if container_failures.unsupported_items > 0 {
        plan.blockers
            .push(ImportBlocker::UnsupportedContainerItems {
                recorders: container_failures.unsupported_items,
            });
    }
    if !invalid_quests.is_empty() {
        plan.blockers.push(ImportBlocker::InvalidQuestActorGuids {
            recorders: invalid_quests.len(),
        });
        for index in invalid_quests {
            issues.push(
                Some(index),
                "quest.actor_guid",
                ImportIssueCategory::InvalidQuestActorGuid,
            );
        }
    }
    if invalid_quest_states > 0 {
        plan.blockers.push(ImportBlocker::InvalidQuestActorStates {
            recorders: invalid_quest_states,
        });
    }
    let retained_quests = plan.classes.get("C019").map_or(0, |class| class.retained);
    if let Some(field) =
        quest_manager_failure(candidate, &quest_managers, &quest_guids, retained_quests)
    {
        plan.blockers.push(ImportBlocker::InvalidQuestManagers {
            recorders: quest_managers.len(),
        });
        for index in quest_managers {
            issues.push(Some(index), field, ImportIssueCategory::InvalidQuestManager);
        }
    }
    let bad_links = invalid_quest_links(&quest_actors, &quest_guids, retained_quests);
    if !bad_links.is_empty() {
        plan.blockers.push(ImportBlocker::InvalidQuestLinks {
            recorders: bad_links.len(),
        });
        for index in bad_links {
            issues.push(
                Some(index),
                "quest.subquests",
                ImportIssueCategory::InvalidQuestLink,
            );
        }
    }
    if unexpected_class_variable_types > 0 {
        plan.blockers
            .push(ImportBlocker::UnexpectedClassVariableFieldTypes {
                fields: unexpected_class_variable_types,
            });
    }
    if plan.base_fields.unexpected_types > 0 {
        plan.blockers.push(ImportBlocker::UnexpectedBaseFieldTypes {
            fields: plan.base_fields.unexpected_types,
        });
    }
    if plan.actors.non_finite_transforms > 0 {
        plan.blockers.push(ImportBlocker::NonFiniteTransforms {
            recorders: plan.actors.non_finite_transforms,
        });
    }
    if plan.actors.malformed_transforms > 0 {
        plan.blockers.push(ImportBlocker::MalformedTransforms {
            recorders: plan.actors.malformed_transforms,
        });
    }
    if invalid_container_recorders > 0 {
        plan.blockers
            .push(ImportBlocker::InvalidContainerPositions {
                recorders: invalid_container_recorders,
            });
    }
    if container_recorders > 0 && valid_container_recorders == container_recorders {
        plan.container_positions = Some(container_positions);
    }
    plan.character_container_links = container_links::assess(
        candidate.recorders(),
        container_topology
            .as_ref()
            .filter(|_| container_recorders == 1),
    );
    if let Some(world) = &catalog.world
        && (bindings.is_some() || (catalog.native_world.is_some() && !world.contains_map(&map)))
    {
        let targets = owner_targets::assess(
            candidate,
            bindings,
            catalog.native_world.as_deref(),
            &mut plan.blockers,
            &mut issues,
        )?;
        if let Some(bindings) = bindings {
            plan.c001_inert_preparation = owner_targets::prepare(
                candidate,
                &map,
                bindings,
                catalog.native_world.as_ref(),
                &targets,
                &mut plan.blockers,
                &mut issues,
            );
        }
        plan.native_owner_targets = Some(targets);
    }
    // Reserve the bounded detail list for blocking fields before adding
    // informational notices in their original source order.
    if plan.recorders.dropped_by_validate != 0 {
        for recorder in candidate
            .recorders()
            .iter()
            .filter(|r| !r.decision().retained)
        {
            issues.push(
                Some(recorder.source_index()),
                "recorder",
                ImportIssueCategory::DroppedRecorder,
            );
        }
    }
    plan.issues = issues.report;
    plan.importable = plan.blockers.is_empty();
    Ok(plan)
}

/// Map each saved position to its element ordinal without allocating the gaps.
struct ContainerTopology {
    length: i32,
    occupied: BTreeMap<i32, usize>,
}

impl ContainerTopology {
    fn from_tree(tree: &TypedTree) -> Option<Self> {
        let (length, positions) = saved_container_positions(tree).ok()?;
        if length < 0 {
            return None;
        }
        let mut occupied = BTreeMap::new();
        for (ordinal, position) in positions.enumerate() {
            let position = position.ok()?;
            if !(0..length).contains(&position) || occupied.insert(position, ordinal).is_some() {
                return None;
            }
        }
        Some(Self { length, occupied })
    }

    fn counts(&self) -> (u64, u64) {
        // Each distinct position passed the range check.
        let occupied = self.occupied.len() as u64;
        (occupied, self.length as u64 - occupied)
    }
}

fn owner_resolution(decision: &StagedRecorderDecision) -> &'static str {
    if decision.skip_default_owner_resolution {
        return "skip_default";
    }
    match decision.owner_resolve_policy {
        OwnerResolvePolicy::FindOnly => "find_only",
        OwnerResolvePolicy::RespawnOnly => "respawn_only",
        OwnerResolvePolicy::FindOrRespawn => "find_or_respawn",
        OwnerResolvePolicy::ManuallyResolved => "manually_resolved",
    }
}

// The generic actor check already reports malformed and non-finite transforms.
fn invalid_quest_state(
    tree: &TypedTree,
    transform: Option<[f32; 10]>,
    issues: &mut IssueCollector,
    index: usize,
) -> bool {
    use crate::experimental::prospect_info::{
        quest_base_extras, saved_quest_references, saved_quest_variables,
    };
    use crate::experimental::quest_open::validate_quest_rotation_scale;

    let mut invalid = false;
    let mut reject = |field| {
        invalid = true;
        issues.push(
            Some(index),
            field,
            ImportIssueCategory::InvalidQuestActorState,
        );
    };
    // Generic class lookup skips empty and None names. Native quest stitching
    // needs a class even when no other quest or manager refers to this actor.
    match tree.get(ACTOR_CLASS).map(|property| &property.value) {
        None => reject("quest.actor_class"),
        Some(Value::Scalar(Scalar::Name(name))) if name.is_empty() || is_none(name) => {
            reject("quest.actor_class");
        }
        _ => {} // Other names use catalog lookup. Mistyped classes fail base.actor_class.
    }
    if !readable(saved_quest_variables(tree)) {
        reject("quest.variables");
    }
    if !readable(saved_quest_references(tree, "RelevantActorRecords")) {
        reject("quest.relevant_actors");
    }
    if !readable(saved_quest_references(tree, "RelevantCharacterRecords")) {
        reject("quest.relevant_characters");
    }
    if quest_base_extras(tree) != 0 {
        reject("quest.base_extras");
    }
    if let Some([_, _, _, x, y, z, w, sx, sy, sz]) = transform
        && validate_quest_rotation_scale([x, y, z, w], [sx, sy, sz]).is_err()
    {
        reject("quest.transform");
    }
    invalid
}

// Check the source links used by stitch_saved_quests (F-934). Child classes
// must match exactly, even when empty. A missing class reads as empty.
fn invalid_quest_links(
    actors: &[(usize, &TypedTree)],
    guids: &BTreeMap<i32, usize>,
    retained: usize,
) -> BTreeSet<usize> {
    use crate::experimental::prospect_info::saved_subquests;

    let classes: BTreeMap<_, _> = actors
        .iter()
        .filter_map(|&(index, tree)| {
            let class = match tree.get(ACTOR_CLASS).map(|p| &p.value) {
                Some(Value::Scalar(Scalar::Name(class))) => class.as_slice(),
                None => &[],
                _ => return None, // Already reported as base.actor_class.
            };
            Some((index, class))
        })
        .collect();
    let mut invalid = BTreeSet::new();
    let mut parents = BTreeMap::new();
    for &(parent, tree) in actors {
        let Ok(links) = saved_subquests(tree) else {
            invalid.insert(parent);
            continue;
        };
        for link in links {
            let Ok(link) = link else {
                invalid.insert(parent);
                continue;
            };
            if link.icarus_uid <= 0 {
                invalid.insert(parent);
                continue;
            }
            // A missing or ambiguous GUID index already blocks import.
            if guids.len() != retained {
                continue;
            }
            let Some(&child) = guids.get(&link.icarus_uid) else {
                invalid.insert(parent);
                continue;
            };
            if parent == child
                || classes
                    .get(&child)
                    .is_some_and(|class| *class != link.class_name.as_slice())
            {
                invalid.insert(parent);
            }
            // A second claim is invalid even from the same parent. Keep a
            // disputed child out of the cycle check, regardless of save order.
            if let Some(previous) = parents.insert(child, Some(parent)) {
                invalid.extend(previous);
                invalid.insert(parent);
                parents.insert(child, None);
            }
        }
    }

    // Consume each parent pointer once. A repeated node on this path starts
    // a cycle. Nodes leading into the cycle are not members.
    let mut path = Vec::new();
    while let Some(&start) = parents.keys().next() {
        path.clear();
        let mut cursor = start;
        while let Some(Some(parent)) = parents.remove(&cursor) {
            path.push(cursor);
            cursor = parent;
        }
        if let Some(first) = path.iter().position(|&index| index == cursor) {
            invalid.extend(path[first..].iter().copied());
        }
    }
    invalid
}

// Apply the native decoder's single-manager rule to retained recorders.
// Stitching checks the initial link only when there are saved quests (F-934).
fn quest_manager_failure(
    candidate: &DecodedImportCandidate,
    managers: &[usize],
    quests: &BTreeMap<i32, usize>,
    retained_quests: usize,
) -> Option<&'static str> {
    let index = match managers {
        [] => return None,
        [index] => *index,
        _ => return Some("quest.manager"),
    };
    let (typed, _) = candidate.recorders()[index].typing().lossless()?;
    // The row walk already reports a mistyped faction mission.
    if let Some(property) = typed.tree.get("FactionMissionName")
        && !matches!(property.value, Value::Scalar(Scalar::Name(_)))
    {
        return None;
    }
    let Ok(manager) = SavedQuestManager::from_tree(&typed.tree) else {
        return Some("quest.manager_state");
    };
    let uid = manager.initial_quest?;
    // With no quests there is no target to validate. Ambiguous or unreadable
    // identities have their own blockers and prevent a reliable link diagnosis.
    if quests.is_empty() || quests.len() != retained_quests {
        return None;
    }
    let Some(&target) = quests.get(&uid) else {
        return Some("quest.initial_actor");
    };
    if manager.initial_quest_class.is_empty() {
        return None;
    }
    let (actor, _) = candidate.recorders()[target].typing().lossless()?;
    match actor.tree.get(ACTOR_CLASS).map(|p| &p.value) {
        None => Some("quest.initial_actor"),
        Some(Value::Scalar(Scalar::Name(class))) => {
            (*class != manager.initial_quest_class).then_some("quest.initial_actor")
        }
        _ => None, // Already reported as base.actor_class.
    }
}

/// Check one entry at a time and stop at the first unreadable entry.
fn readable<T>(entries: Result<impl Iterator<Item = Result<T>>>) -> bool {
    entries.is_ok_and(|mut entries| entries.all(|entry| entry.is_ok()))
}

#[derive(Default)]
struct ContainerFailures {
    unreadable_fields: usize,
    invalid_locations: usize,
    unsupported_items: usize,
}

impl ContainerFailures {
    fn check(&mut self, tree: &TypedTree, issues: &mut IssueCollector, index: usize) {
        let Ok(containers) = saved_inventory_containers(tree) else {
            // Position planning already reports an invalid array header.
            return;
        };
        let mut unreadable_tick = false;
        let mut unreadable = false;
        let mut bad_locations = false;
        let mut unsupported = BTreeSet::new();
        for container in containers {
            let tick = saved_container_wants_tick(container);
            unreadable_tick |= tick.is_err();
            // An unreadable flag already blocks import. Only apply tick-specific
            // restrictions when the saved flag is known to be true.
            let wants_tick = tick.unwrap_or(false);
            let Ok(items) = saved_container_items(container) else {
                unreadable = true;
                continue;
            };
            // container_inventories needs a vacant starting slot. Row identities
            // alone cannot establish the smaller capacity of a particular inventory.
            let mut occupied = BTreeSet::new();
            for item in items {
                let Ok(item) = item else {
                    unreadable = true;
                    continue;
                };
                if !(0..MAX_STARTING_SLOTS).contains(&item.location)
                    || !occupied.insert(item.location)
                {
                    bad_locations = true;
                }
                unsupported.extend(container_item_gaps(&item, wants_tick));
            }
        }
        for (failed, field) in [
            (unreadable_tick, "container.wants_tick"),
            (unreadable, "container.items"),
        ] {
            if failed {
                self.unreadable_fields += 1;
                issues.push(
                    Some(index),
                    field,
                    ImportIssueCategory::UnexpectedContainerFieldType,
                );
            }
        }
        if bad_locations {
            self.invalid_locations += 1;
            issues.push(
                Some(index),
                "container.item_locations",
                ImportIssueCategory::InvalidContainerItemLocation,
            );
        }
        if !unsupported.is_empty() {
            self.unsupported_items += 1;
            let mut report = |field| {
                issues.push(
                    Some(index),
                    field,
                    ImportIssueCategory::UnsupportedContainerItem,
                )
            };
            report("container.item_state");
            for gap in unsupported {
                use ContainerItemGap::*;
                report(match gap {
                    Guid => "container.item.guid",
                    Owner => "container.item.owner",
                    Alterations => "container.item.alterations",
                    LivingSlots => "container.item.living_slots",
                    DynamicIndex => "container.item.dynamic_index",
                    StatIndex => "container.item.stat_index",
                    TickedStats => "container.item.ticked_stats",
                    TickedInventory => "container.item.ticked_inventory",
                    TickedRowName => "container.item.ticked_row_name",
                });
            }
        }
    }
}

/// Unreadable fields and inventory failures on one retained character.
struct CharacterFailures {
    unreadable_fields: usize,
    invalid_inventory_id: bool,
    unsupported_items: bool,
}

fn character_fields(
    tree: &TypedTree,
    issues: &mut IssueCollector,
    index: usize,
    inventory_id_rows: usize,
) -> CharacterFailures {
    fn pose(value: &Value, kind: &str) -> bool {
        matches!(value, Value::FixedStruct { type_name, value }
            if is_name(type_name, kind) && value.floats::<3>().is_some())
    }

    let mut invalid = 0;
    let mut reject = |field| {
        invalid += 1;
        issues.push(
            Some(index),
            field,
            ImportIssueCategory::UnexpectedCharacterFieldType,
        );
    };
    let mut check = |name, field, accepts: fn(&Value) -> bool| {
        if let Some(property) = tree.get(name)
            && !accepts(&property.value)
        {
            reject(field);
        }
    };
    check("Location", "character.location", |value| {
        pose(value, "Vector")
    });
    check("Rotation", "character.rotation", |value| {
        pose(value, "Rotator")
    });
    let flag = |value: &Value| matches!(value, Value::Scalar(Scalar::Bool(_)));
    check("bIsAlive", "character.is_alive", flag);
    check("HasGrantedLoadout", "character.has_granted_loadout", flag);
    for (name, field) in [
        ("Health", "character.health"),
        ("FoodLevel", "character.food"),
        ("WaterLevel", "character.water"),
        ("OxygenLevel", "character.oxygen"),
        ("RadiationLevel", "character.radiation"),
        ("RespawnCount", "character.respawn_count"),
        ("IcarusActorGUID", "character.actor_guid"),
    ] {
        check(name, field, |value| {
            matches!(value, Value::Scalar(Scalar::Int(_)))
        });
    }
    // inventory_restore_tables uses D_InventoryID row indices. A populated
    // inventory missing on the pawn prevents the inventory update (F-1457).
    let mut bad_id = false;
    let mut living = false;
    let mut dynamic = false;
    let mut indexed = false;
    let mut unreadable = false;
    match saved_actor_inventories(tree) {
        Err(_) => unreadable = true,
        Ok(inventories) => {
            for entry in inventories {
                let Ok(inventory) = entry else {
                    unreadable = true;
                    continue;
                };
                if !inventory.items.is_empty()
                    && !usize::try_from(inventory.id).is_ok_and(|id| id < inventory_id_rows)
                {
                    bad_id = true;
                }
                // These restore_item gaps are independent of item traits and
                // slot placement. Character restore uses the index's low byte (F-1459).
                for item in &inventory.items {
                    living |= item.living_slots != 0;
                    dynamic |= item.dynamic.iter().any(|&(index, _)| {
                        DynamicItemPropertyKind::from_saved_index(index).is_none()
                    });
                    indexed |= item.stats.iter().any(|(index, _, _)| *index != -1);
                }
            }
        }
    }
    if unreadable {
        reject("character.inventories");
    }
    if !readable(saved_actor_modifiers(tree)) {
        reject("character.modifiers");
    }
    if bad_id {
        issues.push(
            Some(index),
            "character.inventory_id",
            ImportIssueCategory::InvalidCharacterInventoryId,
        );
    }
    let unsupported = living || dynamic || indexed;
    if unsupported {
        let mut report = |field| {
            issues.push(
                Some(index),
                field,
                ImportIssueCategory::UnsupportedCharacterItem,
            )
        };
        report("character.item_state");
        for (blocked, field) in [
            (living, "character.item.living_slots"),
            (dynamic, "character.item.dynamic_index"),
            (indexed, "character.item.stat_index"),
        ] {
            if blocked {
                report(field);
            }
        }
    }
    CharacterFailures {
        unreadable_fields: invalid,
        invalid_inventory_id: bad_id,
        unsupported_items: unsupported,
    }
}

fn base_fields(
    tree: &TypedTree,
    plan: &mut BaseFieldPlan,
    issues: &mut IssueCollector,
    recorder_index: usize,
) {
    let mut check = |name: &str,
                     field: &'static str,
                     expected: fn(&TypedProperty) -> bool,
                     count: &mut usize| {
        if let Some(property) = tree.get(name) {
            if expected(property) {
                *count += 1;
            } else {
                plan.unexpected_types += 1;
                issues.push(
                    Some(recorder_index),
                    field,
                    ImportIssueCategory::UnexpectedBaseFieldType,
                );
            }
        }
    };
    let mut owner = 0;
    let mut class = 0;
    let mut path = 0;
    let mut sublevel = 0;
    check(
        OWNER_POLICY,
        "base.owner_policy",
        // Staging accepts the enum name or, as a ByteProperty, the raw value.
        |p| {
            matches!(
                p.value,
                Value::Scalar(Scalar::Enum(_)) | Value::Scalar(Scalar::Byte(_))
            )
        },
        &mut owner,
    );
    check(
        ACTOR_CLASS,
        "base.actor_class",
        |p| matches!(p.value, Value::Scalar(Scalar::Name(_))),
        &mut class,
    );
    check(
        ACTOR_PATH,
        "base.actor_path",
        |p| matches!(p.value, Value::Scalar(Scalar::Str(_))),
        &mut path,
    );
    check(
        MOVED_TO_SUBLEVEL,
        "base.sublevel_flag",
        |p| matches!(p.value, Value::Scalar(Scalar::Bool(_))),
        &mut sublevel,
    );
    plan.with_owner_policy += owner;
    plan.with_actor_class += class;
    plan.with_actor_path += path;
    plan.with_sublevel_flag += sublevel;
}

/// The ten transform parts (translation, rotation quaternion, scale) when
/// the actor transform is a tagged `Transform` with exactly one unindexed
/// `Vector` translation, `Quat` rotation and `Vector` scale in any order.
/// Returns `None` for absent or malformed transforms. Callers check finiteness.
pub fn actor_transform(tree: &TypedTree) -> Option<[f32; 10]> {
    let Value::TaggedStruct {
        type_name,
        tree: inner,
    } = &tree.get(ACTOR_TRANSFORM)?.value
    else {
        return None;
    };
    // Each of the three named children is required. With exactly three
    // children, there is no room for duplicates or unhandled fields.
    if !is_name(type_name, "Transform") || inner.properties.len() != 3 {
        return None;
    }
    let part = |name: &str, expected: &str| {
        let property = inner.get(name)?;
        let header = read_framed_header(&property.header, TagProfile::MemoryArchive522).ok()?;
        match &property.value {
            Value::FixedStruct { type_name, value }
                if header.index == 0 && is_name(type_name, expected) =>
            {
                Some(value)
            }
            _ => None,
        }
    };
    let translation = part("Translation", "Vector")?.floats::<3>()?;
    let rotation = part("Rotation", "Quat")?.floats::<4>()?;
    let scale = part("Scale3D", "Vector")?.floats::<3>()?;
    let mut out = [0.0; 10];
    out[..3].copy_from_slice(&translation);
    out[3..7].copy_from_slice(&rotation);
    out[7..].copy_from_slice(&scale);
    Some(out)
}

fn controller_field(field: ControllerAssignment) -> &'static str {
    match field {
        ControllerAssignment::DropshipSpawn => "controller.dropship_spawn",
        ControllerAssignment::Dropship => "controller.dropship",
        ControllerAssignment::Gravestone => "controller.gravestone",
    }
}

/// References with the role of the nearest enclosing property.
#[derive(Default)]
struct References {
    is_container_manager: bool,
    is_controller: bool,
    unexpected_controller_fields: Vec<&'static str>,
    unexpected_row_fields: Vec<&'static str>,
    unexpected_class_variable_types: usize,
    names: usize,
    paths: usize,
    values: Vec<(
        ContentRole,
        Option<RecorderRowScope>,
        &'static str,
        Vec<u16>,
    )>,
}

/// Nested row fields must occur at most once per entry, at index zero.
fn first_at_index_zero(property: &TypedProperty, seen: &mut bool) -> bool {
    let first = !*seen;
    *seen = true;
    first
        && read_framed_header(&property.header, TagProfile::MemoryArchive522)
            .is_ok_and(|header| header.index == 0)
}

impl References {
    /// Walk `tree`: a recorder's top level (`within` is `None`) or a struct
    /// of type `within` (empty when unknown).
    fn tree(
        &mut self,
        tree: &TypedTree,
        within: Option<&[u16]>,
        row_scope: Option<RecorderRowScope>,
    ) {
        let mut seen_row = false;
        let mut seen_modifier = false;
        let mut seen_inventory = false;
        for property in &tree.properties {
            // These C025 fields are signed IDs (F-1465), never content names.
            // Count a wrong tag even if its payload is also uninterpreted.
            if self.is_controller
                && within.is_none()
                && let Some(field) = ControllerAssignment::from_name(&property.name)
            {
                if property.kind != TagKind::Int {
                    self.unexpected_controller_fields
                        .push(controller_field(field));
                }
                continue;
            }
            // Only direct entries in the manager's saved list carry these
            // inventory identities (F-651, F-866). Keep unrelated fields generic.
            if self.is_container_manager
                && within.is_none()
                && is_name(&property.name, INVENTORY_CONTAINERS)
                && let Ok((type_name, elements)) =
                    saved_struct_array(property, INVENTORY_CONTAINERS, INVENTORY_CONTAINER_TYPE)
            {
                for container in elements {
                    self.tree(
                        container,
                        Some(type_name),
                        Some(RecorderRowScope::InventoryInfo),
                    );
                }
                continue;
            }
            // Only qualify slots on the two paths consumed by saved_item.
            // A malformed list blocks import. Keep generic references and
            // the independent unknown counts in container_links.
            if row_scope == Some(RecorderRowScope::Character)
                && is_name(&property.name, "SavedInventories")
            {
                if let Ok((kind, inventories)) =
                    saved_struct_array(property, "SavedInventories", "InventorySaveData")
                {
                    for inventory in inventories {
                        self.inventory(inventory, kind, RecorderRowScope::CharacterSlot);
                    }
                    continue;
                }
                self.unexpected_row_fields.push("row.slot_item");
            }
            if row_scope == Some(RecorderRowScope::InventoryInfo)
                && is_name(&property.name, "InventorySaveData")
            {
                if first_at_index_zero(property, &mut seen_inventory)
                    && let Value::TaggedStruct { type_name, tree } = &property.value
                    && is_name(type_name, "InventorySaveData")
                {
                    self.inventory(tree, type_name, RecorderRowScope::ContainerSlot);
                    continue;
                }
                self.unexpected_row_fields.push("row.slot_item");
            }
            if row_scope == Some(RecorderRowScope::Character)
                && let Some((list, element_type, scope)) = CHARACTER_ROW_LISTS
                    .into_iter()
                    .find(|(name, ..)| is_name(&property.name, name))
            {
                match saved_struct_array(property, list, element_type) {
                    Ok((type_name, entries)) => {
                        for entry in entries {
                            self.tree(entry, Some(type_name), Some(scope));
                        }
                        continue;
                    }
                    // Report the bad list but still count readable generic references.
                    Err(_) => self.unexpected_row_fields.push(scope.diagnostic_field()),
                }
            }
            if let Some(scope) = row_scope.filter(|scope| is_name(&property.name, scope.field())) {
                // Staging already checks uniqueness and index zero at the top level.
                if (within.is_some() && !first_at_index_zero(property, &mut seen_row))
                    || !self.recorder_row(scope, &property.value)
                {
                    self.unexpected_row_fields.push(scope.diagnostic_field());
                    if matches!(
                        scope,
                        RecorderRowScope::CharacterSlot | RecorderRowScope::ContainerSlot
                    ) {
                        self.generic_property(property, within);
                    }
                }
                seen_row = true;
                continue;
            }
            // Apart from food, parse_stomach_contents accepts only a modifier.
            // Keep walking readable references even when the entry is invalid.
            if row_scope == Some(RecorderRowScope::StomachEntry) {
                if !is_name(&property.name, STOMACH_MODIFIER) {
                    self.unexpected_row_fields.push("row.stomach_entry");
                } else if !first_at_index_zero(property, &mut seen_modifier)
                    || !matches!(&property.value, Value::Scalar(Scalar::Name(units)) if units.len() < MAX_HEADER_STRING_UNITS)
                {
                    self.unexpected_row_fields.push("row.stomach_modifier");
                }
            }
            self.generic_property(property, within);
        }
        // A missing quest or mission row can skip the entire quest batch.
        // Even a container with no items needs an inventory row.
        if !seen_row
            && let Some(scope) = row_scope
            && matches!(
                scope,
                RecorderRowScope::Quest
                    | RecorderRowScope::FactionMission
                    | RecorderRowScope::InventoryInfo
                    | RecorderRowScope::CharacterSlot
                    | RecorderRowScope::ContainerSlot
            )
        {
            self.unexpected_row_fields.push(scope.diagnostic_field());
        }
    }

    fn inventory(&mut self, inventory: &TypedTree, kind: &[u16], slot: RecorderRowScope) {
        let mut seen_slots = false;
        for property in &inventory.properties {
            if is_name(&property.name, "Slots") {
                if first_at_index_zero(property, &mut seen_slots)
                    && let Ok((slot_type, items)) =
                        saved_struct_array(property, "Slots", "InventorySlotSaveData")
                {
                    for item in items {
                        self.tree(item, Some(slot_type), Some(slot));
                    }
                    continue;
                }
                self.unexpected_row_fields.push(slot.diagnostic_field());
            }
            self.generic_property(property, Some(kind));
        }
    }

    fn generic_property(&mut self, property: &TypedProperty, within: Option<&[u16]>) {
        let role = ContentRole::of(&property.name, within);
        let field = role.diagnostic_field();
        let needs_name = role == ContentRole::ClassVariable
            && within.is_some_and(|record| {
                ACTOR_VARIABLE_NAME_RECORDS
                    .iter()
                    .any(|name| is_name(record, name))
            });
        if needs_name {
            if let Value::Scalar(name @ Scalar::Name(_)) = &property.value {
                self.scalar(role, None, field, name);
            } else {
                self.unexpected_class_variable_types += 1;
            }
        } else {
            self.value(role, field, &property.value);
        }
    }

    /// Return false without recording references if the field has the wrong shape.
    fn recorder_row(&mut self, scope: RecorderRowScope, value: &Value) -> bool {
        let field = scope.diagnostic_field();
        match (scope, value) {
            (
                RecorderRowScope::Character,
                Value::ScalarArray {
                    inner: TagKind::Name,
                    items,
                },
            ) if items.iter().all(|item| {
                // The native reader's string limit includes the terminator.
                matches!(item, Scalar::Name(units) if units.len() < MAX_HEADER_STRING_UNITS)
            }) =>
            {
                for item in items {
                    self.scalar(ContentRole::DataRow, Some(scope), field, item);
                }
            }
            (RecorderRowScope::StomachEntry, Value::Scalar(name @ Scalar::Name(units)))
                if units.len() < MAX_HEADER_STRING_UNITS =>
            {
                self.scalar(ContentRole::DataRow, Some(scope), field, name);
            }
            (
                RecorderRowScope::Quest
                | RecorderRowScope::FactionMission
                | RecorderRowScope::Modifier
                | RecorderRowScope::CharacterSlot
                | RecorderRowScope::ContainerSlot
                | RecorderRowScope::InventoryInfo,
                Value::Scalar(name @ Scalar::Name(_)),
            ) => self.scalar(ContentRole::DataRow, Some(scope), field, name),
            _ => return false,
        }
        true
    }

    fn value(&mut self, role: ContentRole, field: &'static str, value: &Value) {
        match value {
            Value::Scalar(scalar) => self.scalar(role, None, field, scalar),
            Value::ScalarArray { inner, items } => {
                if matches!(inner, TagKind::Name | TagKind::String) {
                    items
                        .iter()
                        .for_each(|item| self.scalar(role, None, field, item));
                }
            }
            Value::TaggedStruct { type_name, tree } => self.tree(tree, Some(type_name), None),
            Value::StructArray {
                type_name,
                elements,
                ..
            } => elements
                .iter()
                .for_each(|e| self.tree(e, Some(type_name), None)),
            Value::Map { removed, entries } => {
                removed.iter().for_each(|item| self.item(role, field, item));
                for (key, value) in entries {
                    self.item(role, field, key);
                    self.item(role, field, value);
                }
            }
            Value::Set { removed, elements } => {
                removed
                    .iter()
                    .chain(elements)
                    .for_each(|item| self.item(role, field, item));
            }
            Value::Text(_)
            | Value::FixedStruct { .. }
            | Value::FixedStructArray { .. }
            | Value::Uninterpreted { .. } => {}
        }
    }

    fn item(&mut self, role: ContentRole, field: &'static str, item: &Item) {
        match item {
            Item::Scalar(scalar) => self.scalar(role, None, field, scalar),
            Item::Struct(tree) => self.tree(tree, Some(&[]), None),
            Item::UnnamedStruct(_) => {}
        }
    }

    fn scalar(
        &mut self,
        role: ContentRole,
        scope: Option<RecorderRowScope>,
        field: &'static str,
        scalar: &Scalar,
    ) {
        match scalar {
            Scalar::Name(units) if scope.is_some() || (!units.is_empty() && !is_none(units)) => {
                self.names += 1;
                self.values.push((role, scope, field, units.clone()));
            }
            Scalar::Str(units) if !units.is_empty() && !is_none(units) => {
                let package_path = is_package_path(units);
                if package_path {
                    self.paths += 1;
                }
                if package_path || role != ContentRole::Unclassified {
                    self.values.push((role, None, field, units.clone()));
                }
            }
            _ => {}
        }
    }
}

fn is_none(units: &[u16]) -> bool {
    units.iter().copied().eq("None".encode_utf16())
}

fn is_package_path(units: &[u16]) -> bool {
    ["/Game/", "/Script/"].iter().any(|prefix| {
        let prefix: Vec<u16> = prefix.encode_utf16().collect();
        units.starts_with(&prefix)
    })
}

/// One retained actor recorder with a finite recorded transform. Holds private
/// supplied-save values, so it deliberately implements neither `Debug` nor
/// `Serialize`; callers report aggregates only.
pub struct PlannedActor {
    /// Zero-based index in the source recorder list, including skipped recorders.
    pub source_index: usize,
    /// Class pseudonym (`C001..C038`, `N001..N027`).
    pub class_label: String,
    /// How restore finds the owner; see [`ActorPlan::owner_resolution`].
    pub owner_resolution: &'static str,
    pub translation: [f32; 3],
    /// Quaternion `x, y, z, w` in serialized order.
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

/// The retained actor recorders of a supplied prospect with finite recorded
/// transforms, in recorder order, after the same staging, `Validate` and
/// lossless typing as [`plan_import`]. Positions are recorded values only; no
/// world frame or gameplay meaning is implied.
pub fn planned_actors(reader: impl Read) -> Result<Vec<PlannedActor>> {
    let candidate = DecodedImportCandidate::decode(reader)?;
    planned_actors_from_candidate(&candidate)
}

/// Recorded actor poses from the same decoded input used for assessment.
/// This remains a lab projection, not a prepared world or semantic acceptance.
pub fn planned_actors_from_candidate(
    candidate: &DecodedImportCandidate,
) -> Result<Vec<PlannedActor>> {
    let mut actors = Vec::new();
    for recorder in candidate.recorders() {
        let decision = recorder.decision();
        if !decision.retained {
            continue;
        }
        let defaults = recorder
            .defaults()
            .context("staged recorder class has no constructor defaults")?;
        if !defaults.is_actor_recorder {
            continue;
        }
        let (typed, _) = recorder
            .typing()
            .lossless()
            .context("retained actor recorder lacks lossless component typing")?;
        let Some(parts) = actor_transform(&typed.tree) else {
            continue;
        };
        if !parts.iter().all(|part| part.is_finite()) {
            continue;
        }
        let label = recorder_class_label(recorder.class_units())
            .context("staged recorder class is not registered")?;
        actors.push(PlannedActor {
            source_index: recorder.source_index(),
            class_label: label,
            owner_resolution: owner_resolution(decision),
            translation: [parts[0], parts[1], parts[2]],
            rotation: [parts[3], parts[4], parts[5], parts[6]],
            scale: [parts[7], parts[8], parts[9]],
        });
    }
    Ok(actors)
}
