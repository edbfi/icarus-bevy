//! A save's `ProspectInfo`, typed (`F-726`, `F-738`).
//!
//! `FProspectInfo` has 17 properties, `FAssociatedMemberInfo` 8 and
//! `FCustomGameSetting` 2, in the declaration order both the tagged save and
//! the replicated layout follow (`F-738`). A tagged stream omits properties
//! at their defaults, so a missing property reads as its default; a present
//! one must have its declared kind. Enumerators are stored by name and map to
//! their values (client descriptors, `M-780`). Values are the caller's data;
//! nothing here reports them.
use anyhow::{Context, Result, bail, ensure};

use super::tagged::{TagKind, TagProfile, is_name, read_framed_header};
use super::typed_value::{FixedStruct, Scalar, TypedProperty, TypedTree, Value};

/// `EProspectState` enumerators, by value.
pub const PROSPECT_STATES: [&str; 5] = [
    "Unclaimed",
    "Claimed",
    "Active",
    "Ended",
    "MaxProspectStates",
];
/// `EProspectLocation` enumerators, by value.
pub const PROSPECT_LOCATIONS: [&str; 13] = [
    "Unknown",
    "Hab",
    "Prospect_Conifer",
    "Prospect_Arctic",
    "Prospect_Cave",
    "Prospect_Desert",
    "Prospect_Grasslands",
    "Prospect_Volcanic",
    "Prospect_Swamp",
    "Prospect_Geothermal",
    "Prospect_Tundra",
    "Prospect_Coastal",
    "Prospect_Jungle",
];
/// `EMissionDifficulty` enumerators, by value.
pub const MISSION_DIFFICULTIES: [&str; 5] = ["None", "Easy", "Medium", "Hard", "Extreme"];

/// One `FAssociatedMemberInfo`; `Debug` shows no values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AssociatedMember {
    pub account_name: Vec<u16>,
    pub character_name: Vec<u16>,
    pub user_id: Vec<u16>,
    pub chr_slot: i32,
    pub experience: i32,
    /// `EProspectLocation` value.
    pub status: u8,
    pub settled: bool,
    pub is_currently_playing: bool,
}

/// Caller-owned character/account values for an explicitly completed spawn
/// (F-946). No account identity or character values are inferred by this type.
/// Debug deliberately omits private values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SpawnedProspectMember {
    pub account_name: Vec<u16>,
    pub character_name: Vec<u16>,
    pub user_id: Vec<u16>,
    pub chr_slot: i32,
    pub experience: i32,
}

impl std::fmt::Debug for SpawnedProspectMember {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SpawnedProspectMember")
    }
}

/// One `FCustomGameSetting`; `Debug` shows no values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CustomGameSetting {
    pub setting_row_name: Vec<u16>,
    pub setting_value: i32,
}

/// One `FProspectInfo`; strings are UTF-16 units without the terminator.
/// `Debug` shows only the member and setting counts.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProspectInfo {
    pub prospect_id: Vec<u16>,
    pub claimed_account_id: Vec<u16>,
    pub claimed_account_character: i32,
    pub prospect_dt_key: Vec<u16>,
    pub faction_mission_dt_key: Vec<u16>,
    pub lobby_name: Vec<u16>,
    pub expire_time: i64,
    /// `EProspectState` value.
    pub prospect_state: u8,
    pub associated_members: Vec<AssociatedMember>,
    pub cost: i32,
    pub reward: i32,
    /// `EMissionDifficulty` value.
    pub difficulty: u8,
    pub insurance: bool,
    pub no_respawns: bool,
    pub elapsed_time: i32,
    pub selected_drop_point: i32,
    pub custom_settings: Vec<CustomGameSetting>,
}

impl std::fmt::Debug for AssociatedMember {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AssociatedMember")
    }
}

impl std::fmt::Debug for CustomGameSetting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CustomGameSetting")
    }
}

impl std::fmt::Debug for ProspectInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProspectInfo")
            .field("associated_members", &self.associated_members.len())
            .field("custom_settings", &self.custom_settings.len())
            .finish_non_exhaustive()
    }
}

/// Typed access to one tagged struct's properties by name.
struct Fields<'a> {
    tree: &'a TypedTree,
    what: &'static str,
}

impl<'a> Fields<'a> {
    fn scalar(&self, name: &str) -> Option<&'a Scalar> {
        match self.tree.get(name).map(|property| &property.value) {
            Some(Value::Scalar(scalar)) => Some(scalar),
            _ => None,
        }
    }

    fn present(&self, name: &str) -> bool {
        self.tree.get(name).is_some()
    }

    fn string(&self, name: &str) -> Result<Vec<u16>> {
        match self.scalar(name) {
            Some(Scalar::Str(units)) => Ok(units.clone()),
            None if !self.present(name) => Ok(Vec::new()),
            _ => bail!("{}.{name} is not a StrProperty", self.what),
        }
    }

    fn int(&self, name: &str) -> Result<i32> {
        match self.scalar(name) {
            Some(Scalar::Int(value)) => Ok(*value),
            None if !self.present(name) => Ok(0),
            _ => bail!("{}.{name} is not an IntProperty", self.what),
        }
    }

    fn float(&self, name: &str) -> Result<f32> {
        match self.scalar(name) {
            Some(Scalar::Float(value)) => Ok(*value),
            None if !self.present(name) => Ok(0.0),
            _ => bail!("{}.{name} is not a FloatProperty", self.what),
        }
    }

    /// A tagged struct's fields; missing reads as an empty struct.
    fn tagged(&self, name: &str, what: &'static str) -> Result<Option<Fields<'a>>> {
        match self.tree.get(name).map(|property| &property.value) {
            Some(Value::TaggedStruct { tree, .. }) => Ok(Some(Fields { tree, what })),
            None => Ok(None),
            _ => bail!("{}.{name} is not a tagged struct", self.what),
        }
    }

    /// A fixed-width float struct (`Vector`, `Quat`, `Rotator`); missing
    /// reads as `default`.
    fn fixed_f32<const N: usize>(&self, name: &str, default: [f32; N]) -> Result<[f32; N]> {
        match self.tree.get(name).map(|property| &property.value) {
            Some(Value::FixedStruct {
                value: FixedStruct::F32(items),
                ..
            }) => items
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("{}.{name} does not hold {N} floats", self.what)),
            None => Ok(default),
            _ => bail!("{}.{name} is not a float fixed struct", self.what),
        }
    }

    fn name(&self, name: &str) -> Result<Vec<u16>> {
        match self.scalar(name) {
            Some(Scalar::Name(units)) => Ok(units.clone()),
            None if !self.present(name) => Ok(Vec::new()),
            _ => bail!("{}.{name} is not a NameProperty", self.what),
        }
    }

    fn int64(&self, name: &str) -> Result<i64> {
        match self.scalar(name) {
            Some(Scalar::Int64(value)) => Ok(*value),
            None if !self.present(name) => Ok(0),
            _ => bail!("{}.{name} is not an Int64Property", self.what),
        }
    }

    fn bool(&self, name: &str) -> Result<bool> {
        match self.scalar(name) {
            Some(Scalar::Bool(value)) => Ok(*value),
            None if !self.present(name) => Ok(false),
            _ => bail!("{}.{name} is not a BoolProperty", self.what),
        }
    }

    /// An enumerator by `Enum::Name` or bare name, or a raw byte, as its
    /// value in `names`.
    fn enumerator(&self, name: &str, enum_name: &str, names: &[&str]) -> Result<u8> {
        let value = match self.scalar(name) {
            Some(Scalar::Enum(units)) => {
                let text = String::from_utf16(units)
                    .with_context(|| format!("{}.{name} enumerator", self.what))?;
                let short = text
                    .strip_prefix(enum_name)
                    .and_then(|rest| rest.strip_prefix("::"))
                    .unwrap_or(&text);
                names
                    .iter()
                    .position(|candidate| *candidate == short)
                    .with_context(|| {
                        format!("{}.{name} names no {enum_name} enumerator", self.what)
                    })?
            }
            Some(Scalar::Byte(value)) => usize::from(*value),
            None if !self.present(name) => 0,
            _ => bail!("{}.{name} is not an {enum_name}", self.what),
        };
        ensure!(
            value < names.len(),
            "{}.{name} is outside {enum_name}",
            self.what
        );
        Ok(u8::try_from(value)?)
    }

    /// A name array's elements; missing reads as empty.
    fn names(&self, name: &str) -> Result<Vec<Vec<u16>>> {
        match self.tree.get(name).map(|property| &property.value) {
            Some(Value::ScalarArray {
                inner: TagKind::Name,
                items,
            }) => items
                .iter()
                .map(|item| match item {
                    Scalar::Name(units) => Ok(units.clone()),
                    _ => bail!("{}.{name} holds a non-name item", self.what),
                })
                .collect(),
            None => Ok(Vec::new()),
            _ => bail!("{}.{name} is not a name array", self.what),
        }
    }

    /// A tagged struct array's elements; missing reads as empty.
    fn structs(&self, name: &str) -> Result<&'a [TypedTree]> {
        match self
            .tree
            .get(name)
            .map(|property| (property.kind, &property.value))
        {
            Some((TagKind::Array, Value::StructArray { elements, .. })) => Ok(elements),
            None => Ok(&[]),
            _ => bail!("{}.{name} is not a struct array", self.what),
        }
    }
}

impl AssociatedMember {
    fn from_tree(tree: &TypedTree) -> Result<Self> {
        let fields = Fields {
            tree,
            what: "AssociatedMemberInfo",
        };
        Ok(Self {
            account_name: fields.string("AccountName")?,
            character_name: fields.string("CharacterName")?,
            user_id: fields.string("UserID")?,
            chr_slot: fields.int("ChrSlot")?,
            experience: fields.int("Experience")?,
            status: fields.enumerator("Status", "EProspectLocation", &PROSPECT_LOCATIONS)?,
            settled: fields.bool("Settled")?,
            is_currently_playing: fields.bool("IsCurrentlyPlaying")?,
        })
    }
}

impl ProspectInfo {
    /// Build the F-946 addition without changing existing members or other
    /// prospect fields. Native identity policy matches ASCII case-insensitively
    /// plus exact slot, as member refresh does; the original's case rule remains
    /// unqualified. A duplicate leaves even its cached names/experience intact.
    /// The candidate still requires release codec/resource validation before
    /// publication. This helper grants no spawn, persistence or timing authority.
    pub(crate) fn with_spawned_member(&self, member: SpawnedProspectMember) -> (Self, bool) {
        let mut candidate = self.clone();
        if candidate.associated_members.iter().any(|existing| {
            existing.chr_slot == member.chr_slot
                && super::restore_rules::names_match(&existing.user_id, &member.user_id)
        }) {
            return (candidate, false);
        }
        candidate.associated_members.push(AssociatedMember {
            account_name: member.account_name,
            character_name: member.character_name,
            user_id: member.user_id,
            chr_slot: member.chr_slot,
            experience: member.experience,
            status: 2,
            settled: false,
            is_currently_playing: false,
        });
        (candidate, true)
    }

    /// Check caller-authored enum values against the qualified descriptors.
    /// Integer field types already retain their declared signed widths.
    pub fn validate_enumerators(&self) -> Result<()> {
        ensure!(
            usize::from(self.prospect_state) < PROSPECT_STATES.len(),
            "ProspectInfo.ProspectState is outside EProspectState"
        );
        ensure!(
            usize::from(self.difficulty) < MISSION_DIFFICULTIES.len(),
            "ProspectInfo.Difficulty is outside EMissionDifficulty"
        );
        ensure!(
            self.associated_members
                .iter()
                .all(|member| usize::from(member.status) < PROSPECT_LOCATIONS.len()),
            "AssociatedMemberInfo.Status is outside EProspectLocation"
        );
        Ok(())
    }

    /// The active prospect as a running server replicates it: `ElapsedTime`
    /// is the level clock, and only `playing` members are currently playing
    /// (the M-707 server showed the save's recorded `LevelTimeElapsedSec`
    /// and no member playing).
    pub fn for_session(
        &self,
        level_time_elapsed_sec: i32,
        playing: impl Fn(&AssociatedMember) -> bool,
    ) -> Self {
        let mut info = self.clone();
        info.elapsed_time = level_time_elapsed_sec;
        for member in &mut info.associated_members {
            member.is_currently_playing = playing(member);
        }
        info
    }

    /// Type the `ProspectInfo` struct's tagged stream.
    pub fn from_tree(tree: &TypedTree) -> Result<Self> {
        let fields = Fields {
            tree,
            what: "ProspectInfo",
        };
        Ok(Self {
            prospect_id: fields.string("ProspectID")?,
            claimed_account_id: fields.string("ClaimedAccountID")?,
            claimed_account_character: fields.int("ClaimedAccountCharacter")?,
            prospect_dt_key: fields.string("ProspectDTKey")?,
            faction_mission_dt_key: fields.string("FactionMissionDTKey")?,
            lobby_name: fields.string("LobbyName")?,
            expire_time: fields.int64("ExpireTime")?,
            prospect_state: fields.enumerator(
                "ProspectState",
                "EProspectState",
                &PROSPECT_STATES,
            )?,
            associated_members: fields
                .structs("AssociatedMembers")?
                .iter()
                .map(AssociatedMember::from_tree)
                .collect::<Result<_>>()?,
            cost: fields.int("Cost")?,
            reward: fields.int("Reward")?,
            difficulty: fields.enumerator(
                "Difficulty",
                "EMissionDifficulty",
                &MISSION_DIFFICULTIES,
            )?,
            insurance: fields.bool("Insurance")?,
            no_respawns: fields.bool("NoRespawns")?,
            elapsed_time: fields.int("ElapsedTime")?,
            selected_drop_point: fields.int("SelectedDropPoint")?,
            custom_settings: fields
                .structs("CustomSettings")?
                .iter()
                .map(|tree| {
                    let fields = Fields {
                        tree,
                        what: "CustomGameSetting",
                    };
                    Ok(CustomGameSetting {
                        setting_row_name: fields.string("SettingRowName")?,
                        setting_value: fields.int("SettingValue")?,
                    })
                })
                .collect::<Result<_>>()?,
        })
    }
}

/// The game mode recorder's values the GameState restores from (`C015`,
/// `F-650`): `GameModeRecord`'s seed, time of day, prospect game time, day
/// length and level clock, and the top-level `DynamicQuestSeed` and
/// `MissionHistory`. Missing properties read as their defaults; `Debug`
/// shows no values.
#[derive(Clone, Default, PartialEq)]
pub struct SavedGameMode {
    pub game_state_seed: i32,
    pub time_of_day: f32,
    pub prospect_game_time: f32,
    pub seconds_per_game_day: i32,
    pub level_time_elapsed_sec: i32,
    pub dynamic_quest_seed: i32,
    /// `GameModeRecord.SessionFlagRecords`: `D_SessionFlags` row names, in
    /// saved order, that the restore turns into row handles (F-820).
    pub session_flags: Vec<Vec<u16>>,
    /// The top-level `MissionHistory`, in saved order: the source of the
    /// GameState's `LockedMissions` (F-834).
    pub mission_history: Vec<MissionHistoryRecord>,
}

/// One saved `MissionHistoryRecord`: a mission's row name, its status and
/// its end time in level seconds (negative while it is not finished).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct MissionHistoryRecord {
    pub mission: Vec<u16>,
    pub status: i32,
    pub end_time: i32,
}

impl std::fmt::Debug for MissionHistoryRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MissionHistoryRecord")
    }
}

impl std::fmt::Debug for SavedGameMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SavedGameMode")
    }
}

impl SavedGameMode {
    /// Type a `C015` component's tagged properties.
    pub fn from_tree(tree: &TypedTree) -> Result<Self> {
        let fields = Fields {
            tree,
            what: "GameModeStateRecorderComponent",
        };
        let dynamic_quest_seed = fields.int("DynamicQuestSeed")?;
        let mission_history = fields
            .structs("MissionHistory")?
            .iter()
            .map(|tree| {
                let fields = Fields {
                    tree,
                    what: "MissionHistoryRecord",
                };
                Ok(MissionHistoryRecord {
                    mission: fields.string("Mission")?,
                    status: fields.int("Status")?,
                    end_time: fields.int("MissionEndTime")?,
                })
            })
            .collect::<Result<_>>()?;
        let Some(record) = fields.tagged("GameModeRecord", "GameModeRecord")? else {
            return Ok(Self {
                dynamic_quest_seed,
                mission_history,
                ..Self::default()
            });
        };
        Ok(Self {
            game_state_seed: record.int("GameStateSeed")?,
            time_of_day: record.float("TimeOfDay")?,
            prospect_game_time: record.float("ProspectGameTime")?,
            seconds_per_game_day: record.int("SecondsPerGameDay")?,
            level_time_elapsed_sec: record.int("LevelTimeElapsedSec")?,
            dynamic_quest_seed,
            session_flags: record.names("SessionFlagRecords")?,
            mission_history,
        })
    }
}

/// The quest manager recorder's values (`C018`, F-650) its replicated
/// state restores from: the faction mission's row name, the initial quest
/// and the relevant persistent actors and characters, linked by Icarus
/// actor GUID. Missing properties read as their defaults; `Debug` shows no
/// values.
#[derive(Clone, Default, PartialEq)]
pub struct SavedQuestManager {
    pub faction_mission: Vec<u16>,
    /// `InitialQuestRecord.RelevantActorIcarusUID`: the initial quest
    /// actor's `IcarusActorGUID` (its `C019` record's), if positive.
    pub initial_quest: Option<i32>,
    /// `InitialQuestRecord.QuestActorName`: class name `C018::StitchingOperation`
    /// checks when binding `InitialQuest` (`F-934`).
    pub initial_quest_class: Vec<u16>,
    pub mission_complete: bool,
    pub run_quests: bool,
    pub dynamic_quest_difficulty: u8,
    pub dynamic_quest_delay: f32,
    pub persistent_actors: Vec<RelevantQuestActor>,
    pub persistent_characters: Vec<RelevantQuestActor>,
}

/// One saved `RelevantQuestActorRecord`: the key the quests look the actor
/// up by and the actor's Icarus actor GUID.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RelevantQuestActor {
    pub key: Vec<u16>,
    pub icarus_uid: i32,
}

impl std::fmt::Debug for SavedQuestManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SavedQuestManager")
    }
}

impl std::fmt::Debug for RelevantQuestActor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RelevantQuestActor")
    }
}

fn relevant_quest_actor(tree: &TypedTree) -> Result<RelevantQuestActor> {
    let fields = Fields {
        tree,
        what: "RelevantQuestActorRecord",
    };
    Ok(RelevantQuestActor {
        key: fields.string("Key")?,
        icarus_uid: fields.int("RelevantActorIcarusUID")?,
    })
}

fn relevant_quest_actors(fields: &Fields<'_>, name: &str) -> Result<Vec<RelevantQuestActor>> {
    fields
        .structs(name)?
        .iter()
        .map(relevant_quest_actor)
        .collect()
}

impl SavedQuestManager {
    /// Type a `C018` component's tagged properties.
    pub fn from_tree(tree: &TypedTree) -> Result<Self> {
        let fields = Fields {
            tree,
            what: "IcarusQuestManagerRecorderComponent",
        };
        let (initial_quest, initial_quest_class) =
            match fields.tagged("InitialQuestRecord", "InitialQuestRecord")? {
                Some(record) => (
                    Some(record.int("RelevantActorIcarusUID")?).filter(|uid| *uid > 0),
                    record.string("QuestActorName")?,
                ),
                None => (None, Vec::new()),
            };
        let difficulty = match fields.scalar("DynamicQuestDifficulty") {
            Some(Scalar::Int(value)) => u8::try_from(*value).ok(),
            Some(Scalar::Byte(value)) => Some(*value),
            None if !fields.present("DynamicQuestDifficulty") => Some(0),
            _ => None,
        }
        .context("IcarusQuestManagerRecorderComponent.DynamicQuestDifficulty is not a byte")?;
        Ok(Self {
            faction_mission: fields.name("FactionMissionName")?,
            initial_quest,
            initial_quest_class,
            mission_complete: fields.bool("bMissionComplete")?,
            run_quests: fields.bool("bRunQuests")?,
            dynamic_quest_difficulty: difficulty,
            dynamic_quest_delay: fields.float("DynamicQuestDelay")?,
            persistent_actors: relevant_quest_actors(&fields, "RelevantPersistentActorRecords")?,
            persistent_characters: relevant_quest_actors(
                &fields,
                "RelevantPersistentCharacterRecords",
            )?,
        })
    }
}

/// One saved `SubQuestRecord` (`C019`, `F-934`): child quest class name,
/// `D_Quests` row name and child `IcarusActorGUID`. `Debug` shows no values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SavedSubQuest {
    pub class_name: Vec<u16>,
    pub row_name: Vec<u16>,
    pub icarus_uid: i32,
}

impl std::fmt::Debug for SavedSubQuest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SavedSubQuest")
    }
}

/// One saved `QuestVariableRecord` (`C019`, `F-934`): variable name and its
/// bool, float and int slots. `Debug` shows no values.
#[derive(Clone, Default, PartialEq)]
pub struct SavedQuestVariable {
    pub name: Vec<u16>,
    pub bool_value: bool,
    pub float_value: f32,
    pub int_value: i32,
}

impl std::fmt::Debug for SavedQuestVariable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SavedQuestVariable")
    }
}

/// One saved quest actor (`C019`, `UIcarusQuestRecorderComponent`, `F-934`):
/// its `IcarusActorGUID`, class name, transform, `D_Quests` row name,
/// subquest links, quest variables, relevant actor/character links and count
/// of non-empty base-recorder collections (`Modifiers`, `SavedInventories`,
/// `*Variables`). `Debug` shows no values.
#[derive(Clone, Default, PartialEq)]
pub struct SavedQuestActor {
    pub icarus_guid: i32,
    pub class_name: Vec<u16>,
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale_3d: [f32; 3],
    pub quest_name: Vec<u16>,
    pub subquests: Vec<SavedSubQuest>,
    pub variables: Vec<SavedQuestVariable>,
    pub relevant_actors: Vec<RelevantQuestActor>,
    pub relevant_characters: Vec<RelevantQuestActor>,
    pub base_extras: usize,
}

impl std::fmt::Debug for SavedQuestActor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SavedQuestActor")
    }
}

fn quest_fields(tree: &TypedTree) -> Fields<'_> {
    Fields {
        tree,
        what: "IcarusQuestRecorderComponent",
    }
}

pub(crate) fn saved_quest_references<'a>(
    tree: &'a TypedTree,
    name: &str,
) -> Result<impl Iterator<Item = Result<RelevantQuestActor>> + 'a> {
    Ok(quest_fields(tree)
        .structs(name)?
        .iter()
        .map(relevant_quest_actor))
}

pub(crate) fn saved_quest_variables(
    tree: &TypedTree,
) -> Result<impl Iterator<Item = Result<SavedQuestVariable>> + '_> {
    Ok(quest_fields(tree)
        .structs("VariableRecords")?
        .iter()
        .map(|tree| {
            let fields = Fields {
                tree,
                what: "QuestVariableRecord",
            };
            Ok(SavedQuestVariable {
                name: fields.string("VariableName")?,
                bool_value: fields.bool("bVariable")?,
                float_value: fields.float("fVariable")?,
                int_value: fields.int("iVariable")?,
            })
        }))
}

pub(crate) fn quest_base_extras(tree: &TypedTree) -> usize {
    [
        "Modifiers",
        "SavedInventories",
        "IntVariables",
        "BoolVariables",
        "NameVariables",
        "TextVariables",
        "LinearColorVariables",
    ]
    .into_iter()
    .filter(
        |name| match tree.get(name).map(|property| &property.value) {
            None => false,
            Some(Value::StructArray { elements, .. }) => !elements.is_empty(),
            Some(Value::ScalarArray { items, .. }) => !items.is_empty(),
            Some(_) => true,
        },
    )
    .count()
}

/// Read C019 links in saved order so planning can check one at a time (F-934).
pub(crate) fn saved_subquests(
    tree: &TypedTree,
) -> Result<impl Iterator<Item = Result<SavedSubQuest>> + '_> {
    let fields = quest_fields(tree);
    Ok(fields.structs("SubQuestRecords")?.iter().map(|tree| {
        let fields = Fields {
            tree,
            what: "SubQuestRecord",
        };
        Ok(SavedSubQuest {
            class_name: fields.string("SubQuestName")?,
            row_name: fields.name("SubQuestRowName")?,
            icarus_uid: fields.int("RelevantActorIcarusUID")?,
        })
    }))
}

impl SavedQuestActor {
    /// Type a `C019` (`UIcarusQuestRecorderComponent`) component's tagged
    /// properties.
    pub fn from_tree(tree: &TypedTree) -> Result<Self> {
        let fields = quest_fields(tree);
        let (translation, rotation, scale_3d) =
            match fields.tagged("ActorTransform", "Transform")? {
                Some(transform) => (
                    transform.fixed_f32("Translation", [0.0, 0.0, 0.0])?,
                    transform.fixed_f32("Rotation", [0.0, 0.0, 0.0, 1.0])?,
                    transform.fixed_f32("Scale3D", [1.0, 1.0, 1.0])?,
                ),
                None => ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0]),
            };
        let subquests = saved_subquests(tree)?.collect::<Result<_>>()?;
        let variables = saved_quest_variables(tree)?.collect::<Result<_>>()?;
        let base_extras = quest_base_extras(tree);
        Ok(Self {
            icarus_guid: fields.int("IcarusActorGUID")?,
            class_name: fields.name("ActorClassName")?,
            translation,
            rotation,
            scale_3d,
            quest_name: fields.name("QuestName")?,
            subquests,
            variables,
            relevant_actors: saved_quest_references(tree, "RelevantActorRecords")?
                .collect::<Result<_>>()?,
            relevant_characters: saved_quest_references(tree, "RelevantCharacterRecords")?
                .collect::<Result<_>>()?,
            base_extras,
        })
    }
}

/// One saved `PlayerHistoryEntryRecord` (`C024`): a player who joined the
/// world, as the PlayerHistoryTracker's `History` replicates it. `Debug`
/// shows no values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct PlayerHistoryEntry {
    pub user_id: Vec<u16>,
    pub chr_slot: i32,
    pub cached_character_name: Vec<u16>,
}

impl std::fmt::Debug for PlayerHistoryEntry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PlayerHistoryEntry")
    }
}

/// Type a `C024` (`PlayerHistoryRecorderComponent`) component's
/// `SavedHistoryData`, in saved order; missing reads as empty.
pub fn saved_player_history(tree: &TypedTree) -> Result<Vec<PlayerHistoryEntry>> {
    let fields = Fields {
        tree,
        what: "PlayerHistoryRecorderComponent",
    };
    fields
        .structs("SavedHistoryData")?
        .iter()
        .map(|tree| {
            let fields = Fields {
                tree,
                what: "PlayerHistoryEntryRecord",
            };
            Ok(PlayerHistoryEntry {
                user_id: fields.string("UserID")?,
                chr_slot: fields.int("ChrSlot")?,
                cached_character_name: fields.string("CachedCharacterName")?,
            })
        })
        .collect()
}

/// One saved item (`InventorySlotSaveData`): its slot `Location`, its
/// `D_ItemsStatic` row name, its `DynamicData` (property index, value)
/// pairs, its `AdditionalStats` (stat index, name, value) triples, its
/// `ItemGuid` and `ItemOwnerLookupId`, its `Alterations` names and how many
/// `LivingItemSlots` it has. `Debug` shows no values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SavedItem {
    pub location: i32,
    pub row_name: Vec<u16>,
    pub dynamic: Vec<(i32, i32)>,
    pub stats: Vec<(i32, Vec<u16>, i32)>,
    pub guid: Vec<u16>,
    pub owner_lookup_id: i32,
    pub alterations: Vec<Vec<u16>>,
    pub living_slots: usize,
}

impl std::fmt::Debug for SavedItem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SavedItem")
    }
}

/// One saved inventory container (`SavedInventoryContainerData`, `C016`):
/// its `InventoryIndex`, `D_InventoryInfo` row name, whether its component
/// tick was enabled (`bInventoryWantsTick`, U-075) and its saved items.
/// `Debug` shows no values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SavedInventoryContainer {
    pub index: i32,
    pub info: Vec<u16>,
    pub wants_tick: bool,
    pub items: Vec<SavedItem>,
}

impl std::fmt::Debug for SavedInventoryContainer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SavedInventoryContainer")
    }
}

/// A saved container manager (`C016`, F-651): the list length
/// (`NumInventories`) and the present containers, each at its list
/// position, empty positions skipped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedContainerManager {
    pub count: i32,
    pub containers: Vec<SavedInventoryContainer>,
}

pub(crate) const INVENTORY_CONTAINERS: &str = "SavedInventoryContainers";
pub(crate) const INVENTORY_CONTAINER_TYPE: &str = "SavedInventoryContainerData";
const INVENTORY_INDEX: &str = "InventoryIndex";

fn container_manager_fields(tree: &TypedTree) -> Fields<'_> {
    Fields {
        tree,
        what: "IcarusContainerManagerRecorderComponent",
    }
}

/// Qualify the array and shared element headers for position and row planning.
pub(crate) fn saved_struct_array<'a>(
    property: &'a TypedProperty,
    name: &str,
    element_type: &str,
) -> Result<(&'a [u16], &'a [TypedTree])> {
    let (type_name, elements) = saved_struct_array_header(property, name)?;
    ensure!(
        is_name(type_name, element_type),
        "{name} has an unexpected shared struct header"
    );
    Ok((type_name, elements))
}

/// Check framing while retaining the original type label as UTF-16 units.
pub(crate) fn saved_struct_array_header<'a>(
    property: &'a TypedProperty,
    name: &str,
) -> Result<(&'a [u16], &'a [TypedTree])> {
    let profile = TagProfile::MemoryArchive522;
    let Value::StructArray {
        type_name,
        shared_header,
        elements,
        ..
    } = &property.value
    else {
        bail!("{name} is not a struct array");
    };
    let outer = read_framed_header(&property.header, profile)?;
    ensure!(
        outer.kind == TagKind::Array
            && outer
                .extra
                .as_deref()
                .is_some_and(|kind| is_name(kind, "StructProperty")),
        "{name} must declare StructProperty elements"
    );
    let shared = read_framed_header(shared_header, profile)?;
    ensure!(
        shared.kind == TagKind::Struct
            && is_name(&shared.name, name)
            && shared.index == 0
            && shared.extra.as_deref() == Some(type_name.as_slice()),
        "{name} has an unexpected shared struct header"
    );
    Ok((type_name, elements))
}

/// Only inspect container fields under the same array header as positions.
pub(crate) fn saved_inventory_containers(tree: &TypedTree) -> Result<&[TypedTree]> {
    match tree.get(INVENTORY_CONTAINERS) {
        Some(property) => {
            Ok(saved_struct_array(property, INVENTORY_CONTAINERS, INVENTORY_CONTAINER_TYPE)?.1)
        }
        None => Ok(&[]),
    }
}

/// Borrow the typed inputs for native position planning. Omitted integers
/// read as zero and an omitted container array reads as empty.
pub(crate) fn saved_container_positions(
    tree: &TypedTree,
) -> Result<(i32, impl Iterator<Item = Result<i32>> + '_)> {
    let count = container_manager_fields(tree).int("NumInventories")?;
    let profile = TagProfile::MemoryArchive522;
    let positions = saved_inventory_containers(tree)?.iter().map(move |tree| {
        let mut indices = tree
            .properties
            .iter()
            .filter(|property| is_name(&property.name, INVENTORY_INDEX));
        let Some(property) = indices.next() else {
            return Ok(0);
        };
        ensure!(
            indices.next().is_none(),
            "duplicate {INVENTORY_INDEX} property"
        );
        let header = read_framed_header(&property.header, profile)?;
        match (header.kind, header.index, &property.value) {
            (TagKind::Int, 0, Value::Scalar(Scalar::Int(value))) => Ok(*value),
            _ => bail!("{INVENTORY_INDEX} must be an index-zero IntProperty"),
        }
    });
    Ok((count, positions))
}

fn container_fields(tree: &TypedTree) -> Fields<'_> {
    Fields {
        tree,
        what: INVENTORY_CONTAINER_TYPE,
    }
}

pub(crate) fn saved_container_wants_tick(tree: &TypedTree) -> Result<bool> {
    container_fields(tree).bool("bInventoryWantsTick")
}

pub(crate) fn saved_container_items(
    tree: &TypedTree,
) -> Result<impl ExactSizeIterator<Item = Result<SavedItem>> + '_> {
    let slots = match container_fields(tree).tagged("InventorySaveData", "InventorySaveData")? {
        Some(data) => data.structs("Slots")?,
        None => &[],
    };
    Ok(slots.iter().map(saved_item))
}

/// Type a `C016` (`IcarusContainerManagerRecorderComponent`) component's
/// `NumInventories` and `SavedInventoryContainers`, in saved order;
/// missing reads as empty.
pub fn saved_container_manager(tree: &TypedTree) -> Result<SavedContainerManager> {
    let fields = container_manager_fields(tree);
    let containers = fields
        .structs(INVENTORY_CONTAINERS)?
        .iter()
        .map(|tree| {
            let fields = container_fields(tree);
            let items = saved_container_items(tree)?.collect::<Result<_>>()?;
            Ok(SavedInventoryContainer {
                index: fields.int(INVENTORY_INDEX)?,
                info: fields.name("InventoryInfo")?,
                wants_tick: saved_container_wants_tick(tree)?,
                items,
            })
        })
        .collect::<Result<_>>()?;
    Ok(SavedContainerManager {
        count: fields.int("NumInventories")?,
        containers,
    })
}

fn saved_item(tree: &TypedTree) -> Result<SavedItem> {
    let fields = Fields {
        tree,
        what: "InventorySlotSaveData",
    };
    let elements = |name, what| -> Result<Vec<Fields<'_>>> {
        Ok(fields
            .structs(name)?
            .iter()
            .map(|tree| Fields { tree, what })
            .collect())
    };
    let dynamic = elements("DynamicData", "InventorySlotDynamicData")?
        .iter()
        .map(|entry| Ok((entry.int("Index")?, entry.int("Value")?)))
        .collect::<Result<_>>()?;
    let stats = elements("AdditionalStats", "InventorySlotStatData")?
        .iter()
        .map(|entry| {
            Ok((
                entry.int("Index")?,
                entry.string("Name")?,
                entry.int("Value")?,
            ))
        })
        .collect::<Result<_>>()?;
    Ok(SavedItem {
        location: fields.int("Location")?,
        row_name: fields.name("ItemStaticData")?,
        dynamic,
        stats,
        guid: fields.string("ItemGuid")?,
        owner_lookup_id: fields.int("ItemOwnerLookupId")?,
        alterations: fields
            .structs("Alterations")?
            .iter()
            .map(|tree| {
                Fields {
                    tree,
                    what: "InventorySlotAlterationData",
                }
                .string("Name")
            })
            .collect::<Result<_>>()?,
        living_slots: fields.structs("LivingItemSlots")?.len(),
    })
}

/// One owner inventory an actor recorder saved (`InventorySaveData`, the
/// base recorder's `SavedInventories`): its `InventoryID`, a `D_InventoryID`
/// row index the restore matches against the owner's inventories (F-969),
/// and its saved items in saved order. `Debug` shows no values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SavedActorInventory {
    pub id: i32,
    pub items: Vec<SavedItem>,
}

impl std::fmt::Debug for SavedActorInventory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SavedActorInventory")
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

/// One saved modifier (`ModifierStateSaveData`, the base recorder's
/// `Modifiers`): its `D_ModifierStates` row name, remaining time, initial
/// lifetime, duration buff and effectiveness. `Debug` shows no values.
#[derive(Clone, Default, PartialEq)]
pub struct SavedModifierState {
    pub row_name: Vec<u16>,
    pub time_remaining: f32,
    pub initial_lifetime: f32,
    pub duration_buff: f32,
    pub effectiveness: i32,
}

impl std::fmt::Debug for SavedModifierState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SavedModifierState")
    }
}

/// Type a recorder's inherited `SavedInventories` and `Modifiers`, in saved
/// order; missing reads as empty.
pub fn saved_actor_state(
    tree: &TypedTree,
) -> Result<(Vec<SavedActorInventory>, Vec<SavedModifierState>)> {
    Ok((
        saved_actor_inventories(tree)?.collect::<Result<_>>()?,
        saved_actor_modifiers(tree)?.collect::<Result<_>>()?,
    ))
}

// Planning can check each collection independently and discard each decoded
// entry as it goes. Restore collects the same entries in saved order.
pub(crate) fn saved_actor_inventories(
    tree: &TypedTree,
) -> Result<impl Iterator<Item = Result<SavedActorInventory>> + '_> {
    let fields = Fields {
        tree,
        what: "ActorStateRecorderComponent",
    };
    Ok(fields.structs("SavedInventories")?.iter().map(|tree| {
        let fields = Fields {
            tree,
            what: "InventorySaveData",
        };
        Ok(SavedActorInventory {
            id: fields.int("InventoryID")?,
            items: fields
                .structs("Slots")?
                .iter()
                .map(saved_item)
                .collect::<Result<_>>()?,
        })
    }))
}

pub(crate) fn saved_actor_modifiers(
    tree: &TypedTree,
) -> Result<impl Iterator<Item = Result<SavedModifierState>> + '_> {
    let fields = Fields {
        tree,
        what: "ActorStateRecorderComponent",
    };
    Ok(fields.structs("Modifiers")?.iter().map(|tree| {
        let fields = Fields {
            tree,
            what: "ModifierStateSaveData",
        };
        Ok(SavedModifierState {
            row_name: fields.name("RowName")?,
            time_remaining: fields.float("TimeRemaining")?,
            initial_lifetime: fields.float("InitialModifierLifeTime")?,
            duration_buff: fields.float("DurationBuffModifier")?,
            effectiveness: fields.int("ModifierEffectiveness")?,
        })
    }))
}

/// Type a `C013` (`FLODRecorderComponent`) component's `Record.NumTiles`,
/// the FLOD manager's tile count (F-914); missing reads as 0.
pub fn saved_flod_tile_count(tree: &TypedTree) -> Result<i32> {
    let fields = Fields {
        tree,
        what: "FLODRecorderComponent",
    };
    match fields.tagged("Record", "FLODRecorderRecord")? {
        Some(record) => record.int("NumTiles"),
        None => Ok(0),
    }
}
