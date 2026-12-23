#[path = "import_plan/character_inventory.rs"]
mod character_inventory;
#[path = "import_plan/container_inventories.rs"]
mod container_inventories;
#[path = "import_plan/inventory_replay.rs"]
mod inventory_replay;
#[path = "import_plan/owner_targets.rs"]
mod owner_targets;
#[path = "pak_writer/mod.rs"]
mod pak_writer;

use std::{fs, io::Write, path::Path, process::Command};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, write::ZlibEncoder};
use icarus_bevy::experimental::pawn_open::CharacterVitals;
use icarus_bevy::experimental::prospect_info::saved_container_manager;
use icarus_bevy::experimental::recorders::{lookup_recorder_ctor_defaults, recorder_class_label};
use icarus_bevy::experimental::release::ReleaseProfile;
use icarus_bevy::import_candidate::{CandidateLimits, DecodedImportCandidate};
use icarus_bevy::import_plan::{
    ContainerLinkPlan, ContentCatalog, ContentRole, ImportBlocker, ImportIssueCategory,
    MAX_IMPORT_ISSUES, RoleCount, plan_decoded_import, plan_import, planned_actors,
    planned_actors_from_candidate,
};
use icarus_bevy::native_players::{PlayerCheckpoint, PlayerContext};
use icarus_bevy::network::{OFFICIAL_DIR, OFFICIAL_ROW_CATALOG};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use tempfile::TempDir;

const ACTOR: &str = "/Script/Icarus.ActorStateRecorderComponent";
const NO_RECORDER: &str = "/Script/Icarus.NoRecorderComponent";
const CONTAINER_MANAGER: &str = "/Script/Icarus.IcarusContainerManagerRecorderComponent";
const CHARACTER: &str = "/Script/Icarus.PlayerStateRecorderComponent";
const CONTAINER_DATA: &str = "SavedInventoryContainerData";
const CONTAINER_LIST: &str = "SavedInventoryContainers";
const QUEST_MANAGER: &str = "/Script/Icarus.IcarusQuestManagerRecorderComponent";
const QUEST: &str = "/Script/Icarus.IcarusQuestRecorderComponent";
const COSMETIC_OVERRIDES: &str = "CosmeticArmourOverrides";
const ROW: &str = "SecretRow_7";
const PATH: &str = "/Game/Secret/Path.Secret_C";

// Authored framing, independent of the readers and the archive encoder.
fn fstring(value: &str) -> Vec<u8> {
    if value.is_empty() {
        return 0_i32.to_le_bytes().to_vec();
    }
    [
        i32::try_from(value.len() + 1)
            .unwrap()
            .to_le_bytes()
            .as_slice(),
        value.as_bytes(),
        &[0],
    ]
    .concat()
}

fn tag(name: &str, kind: &str, extras: &[u8], payload: &[u8]) -> Vec<u8> {
    indexed_tag(name, kind, 0, extras, payload)
}

fn indexed_tag(name: &str, kind: &str, index: i32, extras: &[u8], payload: &[u8]) -> Vec<u8> {
    [
        fstring(name).as_slice(),
        &fstring(kind),
        &i32::try_from(payload.len()).unwrap().to_le_bytes(),
        &index.to_le_bytes(),
        extras,
        payload,
    ]
    .concat()
}

fn struct_tag(name: &str, type_name: &str, payload: &[u8]) -> Vec<u8> {
    tag(
        name,
        "StructProperty",
        &[fstring(type_name), vec![0; 17]].concat(),
        payload,
    )
}

fn struct_array(name: &str, element_type: &str, elements: &[Vec<u8>]) -> Vec<u8> {
    let shared = struct_tag(name, element_type, &elements.concat());
    array_with_header(name, "StructProperty", elements.len(), &shared)
}

fn array_with_header(name: &str, inner_type: &str, count: usize, shared: &[u8]) -> Vec<u8> {
    let count = i32::try_from(count).unwrap().to_le_bytes();
    tag(
        name,
        "ArrayProperty",
        &[fstring(inner_type), vec![0]].concat(),
        &[count.as_slice(), shared].concat(),
    )
}

fn int_tag(name: &str, value: i32) -> Vec<u8> {
    tag(name, "IntProperty", &[0], &value.to_le_bytes())
}

fn end() -> Vec<u8> {
    fstring("None")
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

struct Body {
    translation: [f32; 3],
    gap: bool,
    /// `OwnerResolvePolicy` as a raw ByteProperty value instead of an enum name.
    owner_byte: bool,
    /// `ActorClassName` under an unexpected wire type (IntProperty).
    class_as_int: bool,
    /// Add the fields whose roles static reads established, plus a loose
    /// `Stat` outside its record.
    read_fields: bool,
}

fn transform_children(body: &Body) -> Vec<Vec<u8>> {
    vec![
        struct_tag("Rotation", "Quat", &floats(&[0.0, 0.0, 0.0, 1.0])),
        struct_tag("Translation", "Vector", &floats(&body.translation)),
        struct_tag("Scale3D", "Vector", &floats(&[1.0, 1.0, 1.0])),
    ]
}

fn transform_tag(type_name: &str, mut children: Vec<Vec<u8>>) -> Vec<u8> {
    children.push(end());
    struct_tag("ActorTransform", type_name, &children.concat())
}

fn component(body: &Body, transform: Option<Vec<u8>>) -> Vec<u8> {
    let owner = if body.owner_byte {
        tag(
            "OwnerResolvePolicy",
            "ByteProperty",
            &[fstring("None"), vec![0]].concat(),
            &[2],
        )
    } else {
        tag(
            "OwnerResolvePolicy",
            "EnumProperty",
            &[fstring("EStateRecorderOwnerResolvePolicy"), vec![0]].concat(),
            &fstring("EStateRecorderOwnerResolvePolicy::FindOrRespawn"),
        )
    };
    let class = if body.class_as_int {
        tag("ActorClassName", "IntProperty", &[0], &5_i32.to_le_bytes())
    } else {
        tag("ActorClassName", "NameProperty", &[0], &fstring(ROW))
    };
    let mut fields = vec![
        owner,
        class,
        tag("ActorPathName", "StrProperty", &[0], &fstring(PATH)),
        tag("bWasMovedToSubLevel", "BoolProperty", &[0, 0], &[]),
        tag("Label", "StrProperty", &[0], &fstring("secret plain text")),
        tag("Nothing", "NameProperty", &[0], &fstring("None")),
        tag("ItemStaticData", "NameProperty", &[0], &fstring(ROW)),
        tag("TileName", "NameProperty", &[0], &fstring("SecretTile")),
        tag(
            "ObjectFName",
            "NameProperty",
            &[0],
            &fstring("SecretObject_C_7"),
        ),
        // A class variable record and a quest variable record: only the
        // first names a class property.
        struct_tag(
            "BoolVariables",
            "ActorBoolVariableRecord",
            &[
                tag(
                    "VariableName",
                    "NameProperty",
                    &[0],
                    &fstring("bSecretFlag"),
                ),
                end(),
            ]
            .concat(),
        ),
        struct_tag(
            "QuestVariables",
            "QuestVariableRecord",
            &[
                tag(
                    "VariableName",
                    "NameProperty",
                    &[0],
                    &fstring("SecretQuestVar"),
                ),
                end(),
            ]
            .concat(),
        ),
    ];
    if let Some(transform) = transform {
        fields.insert(4, transform);
    }
    if body.gap {
        fields.push(struct_tag("Mystery", "SecretBlobType", &[1, 2, 3]));
    }
    if body.read_fields {
        let name = |property, value| tag(property, "NameProperty", &[0], &fstring(value));
        let bosses = [
            2_i32.to_le_bytes().to_vec(),
            fstring("SecretBossA"),
            fstring("SecretBossB"),
        ];
        fields.extend([
            struct_tag(
                "Stats",
                "ItemRecordStatData",
                &[name("Stat", "SecretStat"), end()].concat(),
            ),
            name("Stat", "SecretLooseStat"),
            struct_tag(
                "Inventories",
                "SavedInventoryContainerData",
                &[name("InventoryInfo", "SecretInventory"), end()].concat(),
            ),
            tag(
                "RecordedWorldBossTableNames",
                "ArrayProperty",
                &[fstring("NameProperty"), vec![0]].concat(),
                &bosses.concat(),
            ),
            name("SignIconRecord", "SecretIcon"),
            name("TreePrefabClassName", "SecretTree_C"),
            struct_tag(
                "Crops",
                "CultivationSaveData",
                &[name("Seed", "SecretSeed"), end()].concat(),
            ),
            name("QuestName", "SecretQuest"),
            struct_tag(
                "Record",
                "GameModeRecord",
                &[
                    tag(
                        "SessionFlagRecords",
                        "ArrayProperty",
                        &[fstring("NameProperty"), vec![0]].concat(),
                        &[1_i32.to_le_bytes().to_vec(), fstring("SecretFlag")].concat(),
                    ),
                    end(),
                ]
                .concat(),
            ),
            struct_tag(
                "Tile",
                "FLODTileRecorderRecord",
                &[name("TileName", "SecretWorldTile"), end()].concat(),
            ),
            // Top-level fields nested in a named struct or a map item
            // struct stay unclassified.
            struct_tag(
                "Holder",
                "SecretHolder",
                &[name("SignIconRecord", "SecretNestedIcon"), end()].concat(),
            ),
            tag(
                "Items",
                "MapProperty",
                &[fstring("NameProperty"), fstring("StructProperty"), vec![0]].concat(),
                &[
                    0_i32.to_le_bytes().to_vec(),
                    1_i32.to_le_bytes().to_vec(),
                    fstring("SecretKey"),
                    name("TreePrefabClassName", "SecretItemTree_C"),
                    end(),
                ]
                .concat(),
            ),
        ]);
    }
    fields.push(end());
    [fields.concat(), vec![0; 4]].concat()
}

fn recorder(class: &str, body: &Body) -> Vec<u8> {
    recorder_with_transform(
        class,
        body,
        Some(transform_tag("Transform", transform_children(body))),
    )
}

fn recorder_with_transform(class: &str, body: &Body, transform: Option<Vec<u8>>) -> Vec<u8> {
    let bytes = component(body, transform);
    recorder_bytes(class, &bytes)
}

fn recorder_bytes(class: &str, bytes: &[u8]) -> Vec<u8> {
    recorder_with_class_header(class, bytes, &[0])
}

fn recorder_with_class_header(class: &str, bytes: &[u8], header: &[u8]) -> Vec<u8> {
    let count = i32::try_from(bytes.len()).unwrap().to_le_bytes();
    [
        tag("ComponentClassName", "StrProperty", header, &fstring(class)),
        tag(
            "BinaryData",
            "ArrayProperty",
            &[fstring("ByteProperty"), vec![0]].concat(),
            &[count.as_slice(), bytes].concat(),
        ),
        end(),
    ]
    .concat()
}

fn recorder_fields(class: &str, fields: &[Vec<u8>]) -> Vec<u8> {
    let bytes = [fields.concat(), end(), vec![0; 4]].concat();
    recorder_bytes(class, &bytes)
}

fn inventory_count(count: i32) -> Vec<u8> {
    tag("NumInventories", "IntProperty", &[0], &count.to_le_bytes())
}

fn inventory_index(index: i32) -> Vec<u8> {
    tag("InventoryIndex", "IntProperty", &[0], &index.to_le_bytes())
}

fn saved_inventory_containers(element_type: &str, elements: &[Vec<u8>]) -> Vec<u8> {
    struct_array(CONTAINER_LIST, element_type, elements)
}

const BAG_CATALOG: &str = "format = 1\n[row_tables]\nD_InventoryInfo = ['Bag']\n";

fn bag_info() -> Vec<u8> {
    name_field("InventoryInfo", "Bag")
}

fn container_recorder(class: &str, count: Option<i32>, positions: &[Option<i32>]) -> Vec<u8> {
    let mut fields: Vec<_> = count.map(inventory_count).into_iter().collect();
    if !positions.is_empty() {
        let elements: Vec<_> = positions
            .iter()
            .map(|position| {
                let info = if class == CONTAINER_MANAGER {
                    bag_info()
                } else {
                    Vec::new()
                };
                struct_element(&[position.map(inventory_index).unwrap_or_default(), info])
            })
            .collect();
        fields.push(saved_inventory_containers(CONTAINER_DATA, &elements));
    }
    recorder_fields(class, &fields)
}

fn envelope(version: i32, recorders: &[Vec<u8>]) -> Vec<u8> {
    envelope_with_prospect_keys(version, recorders, None, None)
}

fn envelope_with_prospect_keys(
    version: i32,
    recorders: &[Vec<u8>],
    nested: Option<&str>,
    legacy: Option<&str>,
) -> Vec<u8> {
    envelope_with_root_content(version, recorders, nested, legacy, None, None, &[])
}

fn envelope_with_root_content(
    version: i32,
    recorders: &[Vec<u8>],
    nested: Option<&str>,
    legacy: Option<&str>,
    map: Option<&str>,
    faction: Option<&str>,
    settings: &[&str],
) -> Vec<u8> {
    let mut info = vec![tag(
        "ProspectID",
        "StrProperty",
        &[0],
        &fstring("secret-prospect"),
    )];
    if let Some(key) = nested {
        info.push(tag("ProspectDTKey", "StrProperty", &[0], &fstring(key)));
    }
    if let Some(key) = faction {
        info.push(tag(
            "FactionMissionDTKey",
            "StrProperty",
            &[0],
            &fstring(key),
        ));
    }
    if !settings.is_empty() {
        let elements: Vec<u8> = settings
            .iter()
            .flat_map(|key| {
                [
                    tag("SettingRowName", "StrProperty", &[0], &fstring(key)),
                    end(),
                ]
                .concat()
            })
            .collect();
        let shared = struct_tag("CustomSettings", "CustomGameSetting", &elements);
        info.push(tag(
            "CustomSettings",
            "ArrayProperty",
            &[fstring("StructProperty"), vec![0]].concat(),
            &[
                i32::try_from(settings.len())
                    .unwrap()
                    .to_le_bytes()
                    .as_slice(),
                &shared,
            ]
            .concat(),
        ));
    }
    info.push(end());
    envelope_with_prospect_info(version, recorders, &info.concat(), legacy, map)
}

fn envelope_with_prospect_info(
    version: i32,
    recorders: &[Vec<u8>],
    info: &[u8],
    legacy: Option<&str>,
    map: Option<&str>,
) -> Vec<u8> {
    let shared = tag(
        "StateRecorderBlobs",
        "StructProperty",
        &[fstring("StateRecorderBlob"), vec![0; 17]].concat(),
        &recorders.concat(),
    );
    let count = i32::try_from(recorders.len()).unwrap().to_le_bytes();
    let mut roots = vec![
        tag("Version", "IntProperty", &[0], &version.to_le_bytes()),
        struct_tag("ProspectInfo", "ProspectInfo", info),
        tag(
            "StateRecorderBlobs",
            "ArrayProperty",
            &[fstring("StructProperty"), vec![0]].concat(),
            &[count.as_slice(), &shared].concat(),
        ),
    ];
    if let Some(key) = legacy {
        roots.push(tag("ProspectDTKey", "StrProperty", &[0], &fstring(key)));
    }
    if let Some(name) = map {
        roots.push(tag("ProspectMapName", "StrProperty", &[0], &fstring(name)));
    }
    roots.push(end());
    let payload = roots.concat();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&payload).unwrap();
    let compressed = encoder.finish().unwrap();
    let hash = Sha1::digest(&payload)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    serde_json::to_vec(&json!({"ProspectBlob": {
        "Hash": hash, "TotalLength": compressed.len(), "DataLength": 0,
        "UncompressedLength": payload.len(), "BinaryBlob": STANDARD.encode(compressed)
    }}))
    .unwrap()
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

const CLEAN: Body = Body {
    translation: [10.0, -20.0, 30.0],
    gap: false,
    owner_byte: false,
    class_as_int: false,
    read_fields: false,
};

#[test]
fn fixture_classes_are_a_registered_actor_recorder_and_an_always_invalid_one() {
    let actor = lookup_recorder_ctor_defaults(&units(ACTOR)).unwrap();
    assert!(actor.is_actor_recorder);
    assert_eq!(actor.b_record_actor_transform, Some(true));
    assert!(recorder_class_label(&units(NO_RECORDER)).is_some());
}

#[test]
fn empty_catalog_blocks_on_unmapped_content_and_reports_counts_only() {
    let source = envelope(
        2,
        &[
            recorder(ACTOR, &CLEAN),
            recorder(ACTOR, &Body { gap: true, ..CLEAN }),
            recorder(NO_RECORDER, &CLEAN),
        ],
    );
    let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
    assert_eq!(plan.validation, "native_import_plan_only");
    assert_eq!(plan.recorders.parsed, 3);
    assert_eq!(plan.recorders.retained, 2);
    assert_eq!(plan.recorders.dropped_by_validate, 1);
    assert_eq!(plan.recorders.typed, 2);
    assert_eq!(plan.recorders.uninterpreted_leaves, 1);
    assert_eq!(plan.base_fields.with_owner_policy, 2);
    assert_eq!(plan.base_fields.with_actor_class, 2);
    assert_eq!(plan.base_fields.with_actor_path, 2);
    assert_eq!(plan.base_fields.with_sublevel_flag, 2);
    assert_eq!(plan.base_fields.unexpected_types, 0);
    assert_eq!(plan.actors.actor_recorders, 2);
    assert_eq!(plan.actors.transform_restoring, 2);
    assert_eq!(plan.actors.recorded_transforms, 2);
    // Per retained recorder: class, row, tile, object and two variable
    // names and one package path; "None" and plain text are not
    // references, and the object name is an instance identity the catalog
    // never resolves.
    assert_eq!(plan.content.name_references, 12);
    assert_eq!(plan.content.path_references, 2);
    assert_eq!(plan.content.distinct, 5);
    assert_eq!(plan.content.unmapped_distinct, 5);
    assert_eq!(plan.content.unmapped_references, 12);
    let role = |references, distinct| RoleCount {
        references,
        distinct,
        unmapped_distinct: distinct,
        unmapped_references: references,
    };
    assert_eq!(plan.content.roles[&ContentRole::ActorClass], role(2, 1));
    assert_eq!(plan.content.roles[&ContentRole::ActorPath], role(2, 1));
    assert_eq!(plan.content.roles[&ContentRole::DataRow], role(2, 1));
    // The quest variable name stays unclassified beside the tile name.
    assert_eq!(plan.content.roles[&ContentRole::Unclassified], role(4, 2));
    assert_eq!(plan.content.roles[&ContentRole::ClassVariable], role(2, 1));
    assert_eq!(
        plan.content.roles[&ContentRole::InstanceName],
        RoleCount {
            references: 2,
            distinct: 1,
            unmapped_distinct: 0,
            unmapped_references: 0,
        }
    );
    assert!(!plan.content.roles.contains_key(&ContentRole::AssetPath));
    assert_eq!(plan.actors.owner_resolution["find_or_respawn"], 2);
    assert_eq!(plan.actors.owner_resolution.len(), 1);
    assert_eq!(
        plan.blockers,
        vec![
            ImportBlocker::UninterpretedValues { leaves: 1 },
            ImportBlocker::UnmappedContent {
                distinct: 5,
                references: 12
            },
        ]
    );
    assert!(!plan.importable);
    assert!(!plan.world_imported);
    let label = recorder_class_label(&units(ACTOR)).unwrap();
    assert_eq!(plan.classes[&label].retained, 2);
    assert_eq!(plan.classes[&label].unmapped_references, 12);
    let text = serde_json::to_string(&plan).unwrap();
    for private in ["Secret", "secret", "/Game", "ActorState", "NoRecorder"] {
        assert!(!text.contains(private), "{private} leaked");
    }
}

#[test]
fn read_row_and_class_fields_classify_only_inside_their_owners() {
    let body = Body {
        read_fields: true,
        ..CLEAN
    };
    let source = envelope(2, &[recorder(ACTOR, &body)]);
    let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
    let role = |references, distinct| RoleCount {
        references,
        distinct,
        unmapped_distinct: distinct,
        unmapped_references: references,
    };
    // The item static data, stat, inventory, both bosses, the icon, the
    // seed, the quest and the session flag.
    assert_eq!(plan.content.roles[&ContentRole::DataRow], role(9, 9));
    // Only the tile name inside a FLOD tile record names a world tile; the
    // loose top-level tile name stays unclassified.
    assert_eq!(plan.content.roles[&ContentRole::WorldTile], role(1, 1));
    // The actor class and the tree prefab class.
    assert_eq!(plan.content.roles[&ContentRole::ActorClass], role(2, 2));
    // The tile, the quest variable, the stat outside its record, the nested
    // icon, the map key and the map item's prefab class.
    assert_eq!(plan.content.roles[&ContentRole::Unclassified], role(6, 6));
    let text = serde_json::to_string(&plan).unwrap();
    assert!(!text.contains("Secret"), "a reference leaked");
}

#[test]
fn a_catalog_covering_every_reference_makes_a_clean_save_importable() {
    let source = envelope(2, &[recorder(ACTOR, &CLEAN), recorder(ACTOR, &CLEAN)]);
    let catalog =
        ContentCatalog::from_references([ROW, PATH, "SecretTile", "bSecretFlag", "SecretQuestVar"]);
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(plan.catalog_references, 5);
    assert_eq!(plan.content.mapped_distinct, 5);
    assert!(
        plan.content
            .roles
            .values()
            .all(|count| count.unmapped_distinct == 0 && count.unmapped_references == 0)
    );
    assert_eq!(plan.content.unmapped_references, 0);
    assert!(plan.blockers.is_empty());
    assert!(plan.importable);
    assert!(!plan.world_imported);

    let partial = ContentCatalog::from_references([ROW]);
    let plan = plan_import(source.as_slice(), &partial).unwrap();
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnmappedContent {
            distinct: 4,
            references: 8
        }]
    );
}

#[test]
fn version_zero_and_all_invalid_saves_would_import_as_empty_worlds() {
    let catalog =
        ContentCatalog::from_references([ROW, PATH, "SecretTile", "bSecretFlag", "SecretQuestVar"]);
    for source in [
        envelope(0, &[recorder(ACTOR, &CLEAN)]),
        envelope(2, &[recorder(NO_RECORDER, &CLEAN)]),
    ] {
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(plan.recorders.retained, 0);
        assert_eq!(plan.blockers, vec![ImportBlocker::NoRetainedRecorders]);
        assert!(!plan.importable);
    }
}

#[test]
fn container_positions_plan_counts_sparse_and_defaulted_slots() {
    let sparse = container_recorder(CONTAINER_MANAGER, Some(4), &[Some(0), Some(2)]);
    let omitted = container_recorder(CONTAINER_MANAGER, None, &[]);
    let defaulted_index = container_recorder(CONTAINER_MANAGER, Some(1), &[None]);
    let large = container_recorder(CONTAINER_MANAGER, Some(i32::MAX), &[]);
    let source = envelope(
        2,
        &[
            sparse,
            omitted,
            defaulted_index,
            large.clone(),
            large.clone(),
            large,
            // This recorder's fields have the same names but a different owner.
            container_recorder(ACTOR, Some(-1), &[Some(-1)]),
        ],
    );
    let plan = plan_import(
        source.as_slice(),
        &ContentCatalog::parse(BAG_CATALOG).unwrap(),
    )
    .unwrap();
    assert_eq!(plan.recorders.typed, 7);
    assert!(plan.blockers.is_empty(), "{plan:?}");
    assert!(plan.importable);
    assert!(!plan.world_imported);
    let counts = plan.container_positions.unwrap();
    assert_eq!(counts.occupied, 3);
    assert_eq!(counts.empty, 3 * u64::try_from(i32::MAX).unwrap() + 2);
}

#[test]
fn container_state_fields_must_be_readable_before_import() {
    use icarus_bevy::prospect::saved_prospect_from_payload;

    let catalog = ContentCatalog::parse(
        "format = 1\n[references]\ndata_row = ['World', 'Tool']\n[row_tables]\nD_InventoryInfo = ['Bag']\nD_ItemsStatic = ['Tool']\n",
    ).unwrap();
    let check = |tick, value, expected: &[&str]| {
        let dynamic = struct_array(
            "DynamicData",
            "InventorySlotDynamicData",
            &[struct_element(&[int_tag("Index", 7), value])],
        );
        let slot = struct_element(&[
            name_field("ItemStaticData", "Tool"),
            int_tag("ItemOwnerLookupId", -1),
            dynamic,
        ]);
        let inventory = struct_tag(
            "InventorySaveData",
            "InventorySaveData",
            &struct_element(&[struct_array("Slots", "InventorySlotSaveData", &[slot])]),
        );
        let container = struct_element(&[name_field("InventoryInfo", "Bag"), tick, inventory]);
        let manager = recorder_fields(
            CONTAINER_MANAGER,
            &[
                inventory_count(1),
                saved_inventory_containers(CONTAINER_DATA, &[container]),
            ],
        );
        let source = envelope_with_prospect_keys(
            2,
            &[recorder_fields(NO_RECORDER, &[]), manager],
            Some("World"),
            None,
        );
        let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
        let saved = saved_prospect_from_payload(candidate.payload());
        assert_eq!(saved.is_ok(), expected.is_empty());
        if let Ok(saved) = saved {
            let manager = saved.inventory_containers.unwrap();
            assert!(manager.containers[0].wants_tick);
        }
        let report = plan_decoded_import(&candidate, &catalog).unwrap();
        assert_eq!(report.importable, expected.is_empty());
        assert_eq!(report.container_positions.unwrap().occupied, 1);
        assert_eq!(report.content.name_references, 2);
        assert_eq!(report.content.unmapped_references, 0);
        if !expected.is_empty() {
            assert_eq!(
                report.blockers,
                [ImportBlocker::UnexpectedContainerFieldTypes {
                    fields: expected.len(),
                }]
            );
        }
        let fields = report
            .issues
            .issues
            .iter()
            .filter(|issue| issue.category == ImportIssueCategory::UnexpectedContainerFieldType)
            .map(|issue| {
                assert_eq!(issue.recorder_index, Some(1));
                issue.field
            })
            .collect::<Vec<_>>();
        assert_eq!(fields, expected);
    };
    let tick = || tag("bInventoryWantsTick", "BoolProperty", &[1, 0], &[]);
    let bad_tick = || int_tag("bInventoryWantsTick", 1);
    let bad_item = || tag("Value", "UInt32Property", &[0], &4_u32.to_le_bytes());
    check(tick(), int_tag("Value", 4), &[]);
    check(bad_tick(), int_tag("Value", 4), &["container.wants_tick"]);
    check(tick(), bad_item(), &["container.items"]);
    check(
        bad_tick(),
        bad_item(),
        &["container.wants_tick", "container.items"],
    );
}

#[test]
fn container_positions_plan_blocks_unassessable_fields() {
    let invalid_cases = [
        vec![tag("NumInventories", "BoolProperty", &[0, 0], &[])],
        vec![tag(
            "SavedInventoryContainers",
            "IntProperty",
            &[0],
            &0_i32.to_le_bytes(),
        )],
        vec![
            inventory_count(1),
            saved_inventory_containers("OtherContainerData", &[end()]),
        ],
        vec![
            inventory_count(1),
            saved_inventory_containers(
                CONTAINER_DATA,
                &[struct_element(&[
                    tag("InventoryIndex", "BoolProperty", &[0, 0], &[]),
                    bag_info(),
                ])],
            ),
        ],
        vec![
            inventory_count(2),
            saved_inventory_containers(
                CONTAINER_DATA,
                &[struct_element(&[
                    inventory_index(0),
                    inventory_index(1),
                    bag_info(),
                ])],
            ),
        ],
    ];
    let sparse = container_recorder(CONTAINER_MANAGER, Some(4), &[Some(0), Some(2)]);
    for fields in invalid_cases {
        let invalid = recorder_fields(CONTAINER_MANAGER, &fields);
        let source = envelope_with_prospect_keys(
            2,
            &[sparse.clone(), invalid],
            Some("AuthoredUnmappedProspect"),
            None,
        );
        let plan = plan_import(
            source.as_slice(),
            &ContentCatalog::parse(BAG_CATALOG).unwrap(),
        )
        .unwrap();
        assert_eq!(plan.recorders.typed, 2);
        assert_eq!(plan.recorders.uninterpreted_leaves, 0);
        assert_eq!(
            plan.blockers,
            vec![
                ImportBlocker::UnmappedContent {
                    distinct: 1,
                    references: 1,
                },
                ImportBlocker::InvalidContainerPositions { recorders: 1 },
            ]
        );
        assert!(plan.container_positions.is_none());
        assert!(!plan.importable);
        assert!(!plan.world_imported);
    }
}

fn assert_container_header_blocks_plan(array: Vec<u8>, position: i32, case: &str) {
    let record = recorder_fields(CONTAINER_MANAGER, &[inventory_count(2), array]);
    let source = envelope(2, &[record]);
    let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
    let (typed, summary) = candidate.recorders()[0].typing().lossless().unwrap();
    assert_eq!(summary.uninterpreted, 0, "{case}");
    let containers = saved_container_manager(&typed.tree).unwrap().containers;
    assert_eq!(containers.len(), 1, "{case}");
    assert_eq!(containers[0].index, position, "{case}");

    let catalog = ContentCatalog::parse(&format!(
        "{LINK_CATALOG}unclassified = ['AuthoredContainerInfo']\n[row_tables]\nD_InventoryInfo = ['Bag']\n"
    ))
    .unwrap();
    let plan = plan_decoded_import(&candidate, &catalog).unwrap();
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::InvalidContainerPositions { recorders: 1 }],
        "{case}"
    );
    assert!(plan.container_positions.is_none(), "{case}");
    assert!(!plan.importable, "{case}");
}

#[test]
fn container_positions_plan_rejects_unqualified_array_headers() {
    for (case, inner_type, shared_name, shared_index, struct_type) in [
        (
            "outer inner type",
            "IntProperty",
            CONTAINER_LIST,
            0,
            CONTAINER_DATA,
        ),
        (
            "shared name",
            "StructProperty",
            "OtherContainers",
            0,
            CONTAINER_DATA,
        ),
        (
            "shared index",
            "StructProperty",
            CONTAINER_LIST,
            1,
            CONTAINER_DATA,
        ),
        (
            "shared struct type",
            "StructProperty",
            CONTAINER_LIST,
            0,
            "OtherContainerData",
        ),
    ] {
        let shared = indexed_tag(
            shared_name,
            "StructProperty",
            shared_index,
            &[fstring(struct_type), vec![0; 17]].concat(),
            &struct_element(&[name_field("InventoryInfo", "AuthoredContainerInfo")]),
        );
        assert_container_header_blocks_plan(
            array_with_header(CONTAINER_LIST, inner_type, 1, &shared),
            0,
            case,
        );
    }
}

#[test]
fn container_positions_plan_rejects_nonzero_inventory_index_tag_index() {
    let index = indexed_tag(
        "InventoryIndex",
        "IntProperty",
        1,
        &[0],
        &1_i32.to_le_bytes(),
    );
    let array = saved_inventory_containers(CONTAINER_DATA, &[struct_element(&[index, bag_info()])]);
    assert_container_header_blocks_plan(array, 1, "InventoryIndex tag index");
}

#[test]
fn container_positions_cli_keeps_topology_plans_read_only() {
    let root = TempDir::new().unwrap();
    fs::write(root.path().join("catalog.toml"), BAG_CATALOG).unwrap();
    let source_path = root.path().join("authored.json");
    let destination = root.path().join("world");
    fs::create_dir(&destination).unwrap();
    let sentinel = destination.join("sentinel");
    fs::write(&sentinel, b"prior world").unwrap();
    let run = |dry_run: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .current_dir(root.path())
            .args(["import-save", "--catalog", "catalog.toml", "--source"])
            .arg(&source_path)
            .arg("--destination")
            .arg(&destination);
        if dry_run {
            command.arg("--dry-run");
        }
        command.output().unwrap()
    };

    let cases = [
        (2, Some(4), &[Some(0), Some(2)][..], true),
        (2, Some(4), &[Some(2), Some(2)], false),
        (2, Some(4), &[Some(4)], false),
        (2, Some(4), &[Some(-1)], false),
        (2, Some(-1), &[], false),
        (2, None, &[Some(0)], false),
        (0, Some(-1), &[Some(-1)], false),
    ];
    for (version, count, positions, importable) in cases {
        let record = container_recorder(CONTAINER_MANAGER, count, positions);
        let source = envelope(version, &[record]);
        fs::write(&source_path, &source).unwrap();

        let dry = run(true);
        assert!(dry.status.success(), "{:?}", dry.stderr);
        assert!(dry.stderr.is_empty());
        let report: Value = serde_json::from_slice(&dry.stdout).unwrap();
        let blockers = if importable {
            json!([])
        } else if version == 0 {
            json!([{"blocker": "no_retained_recorders"}])
        } else {
            json!([{"blocker": "invalid_container_positions", "recorders": 1}])
        };
        assert_eq!(report["blockers"], blockers, "{count:?}, {positions:?}");
        assert_eq!(report["importable"], importable);
        assert_eq!(report["world_imported"], false);
        assert_eq!(
            report["recorders"]["dropped_by_validate"],
            u32::from(version == 0)
        );
        assert_eq!(report["recorders"]["typed"], u32::from(version != 0));
        if importable {
            assert_eq!(
                report["container_positions"],
                json!({"occupied": 2, "empty": 2})
            );
        } else {
            assert!(report.get("container_positions").is_none());
        }

        let refusal = run(false);
        assert!(!refusal.status.success());
        assert!(refusal.stdout.is_empty());
        let fatal: Value = serde_json::from_slice(&refusal.stderr).unwrap();
        assert_eq!(fatal["event"], "fatal");
        let message = fatal["error"].as_str().unwrap();
        assert!(message.contains("no files were written"));
        if !importable {
            assert!(message.contains(&blockers.to_string()));
        }
        assert_eq!(fs::read(&source_path).unwrap(), source);
        assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    }
}

const LINK_CATALOG: &str = r#"
format = 1
[references]
data_row = ["AuthoredContainerInfo", "AuthoredLinkedItem"]
"#;
const LINK_PLAYER: &str = "AuthoredLinkPlayer";

fn link_catalog() -> ContentCatalog {
    ContentCatalog::parse(&format!(
        "{LINK_CATALOG}[row_tables]\nD_ItemsStatic = ['AuthoredLinkedItem']\nD_InventoryInfo = ['Bag']\n"
    ))
    .unwrap()
}

fn struct_element(fields: &[Vec<u8>]) -> Vec<u8> {
    [fields.concat(), end()].concat()
}

fn link_prospect(version: i32, recorders: &[Vec<u8>]) -> Vec<u8> {
    let members = struct_array(
        "AssociatedMembers",
        "AssociatedMemberInfo",
        &[struct_element(&[
            tag("UserID", "StrProperty", &[0], &fstring(LINK_PLAYER)),
            int_tag("ChrSlot", 3),
        ])],
    );
    let info = struct_element(&[
        tag(
            "ProspectID",
            "StrProperty",
            &[0],
            &fstring("AuthoredLinkProspect"),
        ),
        members,
    ]);
    envelope_with_prospect_info(version, recorders, &info, None, None)
}

fn character_with_inventories(class: &str, version: i32, inventories: Vec<u8>) -> Vec<u8> {
    character_with_fields(class, version, vec![inventories])
}

fn character_with_fields(class: &str, version: i32, mut fields: Vec<Vec<u8>>) -> Vec<u8> {
    fields.push(int_tag("IcarusActorGUID", 1));
    player_state_record(class, version, fields)
}

fn player_state_record(class: &str, version: i32, fields: Vec<Vec<u8>>) -> Vec<u8> {
    let mut component = vec![
        int_tag("PlayerStateRecorderVersion", version),
        struct_tag(
            "PlayerCharacterID",
            "PlayerCharacterID",
            &struct_element(&[
                tag("PlayerID", "StrProperty", &[0], &fstring(LINK_PLAYER)),
                int_tag("ChrSlot", 3),
            ]),
        ),
    ];
    component.extend(fields);
    recorder_fields(class, &component)
}

fn character_inventories(items: &[Vec<u8>]) -> Vec<u8> {
    saved_character_inventories(&[(2, items)])
}

fn saved_character_inventories(inventories: &[(i32, &[Vec<u8>])]) -> Vec<u8> {
    let entries: Vec<_> = inventories
        .iter()
        .map(|&(id, items)| {
            struct_element(&[
                int_tag("InventoryID", id),
                struct_array("Slots", "InventorySlotSaveData", items),
            ])
        })
        .collect();
    struct_array("SavedInventories", "InventorySaveData", &entries)
}

fn link_item(fields: &[Vec<u8>]) -> Vec<u8> {
    let mut item = vec![
        int_tag("Location", 11),
        int_tag("ItemOwnerLookupId", 0),
        tag(
            "ItemStaticData",
            "NameProperty",
            &[0],
            &fstring("AuthoredLinkedItem"),
        ),
        tag(
            "ItemGuid",
            "StrProperty",
            &[0],
            &fstring("AuthoredItemGuid"),
        ),
    ];
    item.extend_from_slice(fields);
    struct_element(&item)
}

fn dynamic_link(value: i32) -> Vec<u8> {
    struct_array(
        "DynamicData",
        "InventorySlotDynamicData",
        &[struct_element(&[
            int_tag("Index", 13),
            int_tag("Value", value),
        ])],
    )
}

fn container_inventory(slots: &[Vec<u8>]) -> Vec<u8> {
    struct_tag(
        "InventorySaveData",
        "InventorySaveData",
        &struct_element(&[struct_array("Slots", "InventorySlotSaveData", slots)]),
    )
}

#[test]
fn container_items_must_fit_the_native_mapping() {
    let catalog =
        ContentCatalog::parse(&format!("{BAG_CATALOG}D_ItemsStatic = ['Tool']\n")).unwrap();
    let plan = |tick: bool, slots: &[Vec<u8>]| {
        let container = struct_element(&[
            bag_info(),
            tag(
                "bInventoryWantsTick",
                "BoolProperty",
                &[u8::from(tick), 0],
                &[],
            ),
            container_inventory(slots),
        ]);
        let manager = recorder_fields(
            CONTAINER_MANAGER,
            &[
                inventory_count(1),
                saved_inventory_containers(CONTAINER_DATA, &[container]),
            ],
        );
        let source = envelope(2, &[recorder_fields(NO_RECORDER, &[]), manager]);
        plan_import(source.as_slice(), &catalog).unwrap()
    };
    let item = || name_field("ItemStaticData", "Tool");
    let unowned = |field| struct_element(&[item(), int_tag("ItemOwnerLookupId", -1), field]);
    let dynamic = |index, value| {
        struct_array(
            "DynamicData",
            "InventorySlotDynamicData",
            &[struct_element(&[
                int_tag("Index", index),
                int_tag("Value", value),
            ])],
        )
    };
    let stat = |index| {
        struct_array(
            "AdditionalStats",
            "InventorySlotStatData",
            &[struct_element(&[int_tag("Index", index)])],
        )
    };
    assert!(plan(false, &[unowned(dynamic(15, -1))]).importable);
    assert!(plan(false, &[unowned(stat(-1))]).importable);
    assert!(plan(false, &[unowned(dynamic(13, 0))]).importable);
    assert!(plan(true, &[unowned(dynamic(13, -1))]).importable);
    let blocked_fields = |tick, slots: &[Vec<u8>]| {
        let report = plan(tick, slots);
        assert_eq!(
            report.blockers,
            [ImportBlocker::UnsupportedContainerItems { recorders: 1 }]
        );
        report
            .issues
            .issues
            .iter()
            .filter(|issue| issue.category == ImportIssueCategory::UnsupportedContainerItem)
            .map(|issue| {
                assert_eq!(issue.recorder_index, Some(1));
                issue.field
            })
            .collect::<Vec<_>>()
    };
    for (tick, slot, field) in [
        (false, struct_element(&[item()]), "container.item.owner"), // Omitted owner defaults to zero.
        (
            false,
            unowned(tag("ItemGuid", "StrProperty", &[0], &fstring("Guid"))),
            "container.item.guid",
        ),
        (
            false,
            unowned(struct_array(
                "Alterations",
                "InventorySlotAlterationData",
                &[end()],
            )),
            "container.item.alterations",
        ),
        (
            false,
            unowned(struct_array(
                "LivingItemSlots",
                "InventorySlotSaveData",
                &[end()],
            )),
            "container.item.living_slots",
        ),
        (
            false,
            unowned(dynamic(-1, 0)),
            "container.item.dynamic_index",
        ),
        (
            false,
            unowned(dynamic(16, 0)),
            "container.item.dynamic_index",
        ),
        (false, unowned(stat(0)), "container.item.stat_index"),
        (true, unowned(stat(-1)), "container.item.ticked_stats"),
        (
            true,
            unowned(dynamic(13, 0)),
            "container.item.ticked_inventory",
        ),
    ] {
        assert_eq!(
            blocked_fields(tick, &[slot]),
            ["container.item_state", field]
        );
    }
    let fields = blocked_fields(
        true,
        &[
            struct_element(&[item(), stat(0), dynamic(13, 0)]),
            struct_element(&[item(), int_tag("Location", 1), dynamic(16, 0)]),
        ],
    );
    assert_eq!(
        fields,
        [
            "container.item_state",
            "container.item.owner",
            "container.item.dynamic_index",
            "container.item.stat_index",
            "container.item.ticked_stats",
            "container.item.ticked_inventory",
        ]
    );
}

#[test]
fn container_slot_locations_must_be_distinct_and_within_native_bounds() {
    let catalog =
        ContentCatalog::parse(&format!("{BAG_CATALOG}D_ItemsStatic = ['Tool']\n")).unwrap();
    let plan = |second: i32| {
        let item = || name_field("ItemStaticData", "Tool");
        let owner = || int_tag("ItemOwnerLookupId", -1);
        let first = struct_element(&[item(), owner()]); // Omitted Location defaults to zero.
        let other = struct_element(&[item(), owner(), int_tag("Location", second)]);
        let containers = [
            struct_element(&[bag_info(), container_inventory(&[first.clone(), other])]),
            struct_element(&[
                inventory_index(1),
                bag_info(),
                container_inventory(&[first]),
            ]),
        ];
        let manager = recorder_fields(
            CONTAINER_MANAGER,
            &[
                inventory_count(2),
                saved_inventory_containers(CONTAINER_DATA, &containers),
            ],
        );
        let source = envelope(2, &[recorder_fields(NO_RECORDER, &[]), manager]);
        plan_import(source.as_slice(), &catalog).unwrap()
    };
    // Both containers can use slot zero. Capacity below the native bound is unknown.
    assert!(plan(1023).importable);
    for location in [0, -1, 1024] {
        let report = plan(location);
        assert!(!report.importable, "location {location}");
        assert_eq!(
            report.blockers,
            [ImportBlocker::InvalidContainerItemLocations { recorders: 1 }]
        );
        assert_eq!(report.container_positions.unwrap().occupied, 2);
        assert_eq!(report.content.name_references, 5);
        assert_eq!(report.content.unmapped_references, 0);
        assert_eq!(report.issues.issues[0].recorder_index, Some(1));
        assert_eq!(report.issues.issues[0].field, "container.item_locations");
        assert_eq!(
            report.issues.issues[0].category,
            ImportIssueCategory::InvalidContainerItemLocation
        );
    }
}

#[test]
fn character_container_links_cli_counts_a_position_and_preserves_paths() {
    let root = TempDir::new().unwrap();
    let source_path = root.path().join("link.json");
    let destination = root.path().join("world");
    let catalog = root.path().join("rows.toml");
    let sentinel = destination.join("sentinel");
    let info = name_field("InventoryInfo", "AuthoredContainerInfo");
    let slot = struct_element(&[
        name_field("ItemStaticData", "AuthoredLinkedItem"),
        int_tag("ItemOwnerLookupId", -1),
    ]);
    let containers = [
        struct_element(&[inventory_index(0), info.clone()]),
        struct_element(&[inventory_index(1), info, container_inventory(&[slot])]),
    ];
    let manager = recorder_fields(
        CONTAINER_MANAGER,
        &[
            inventory_count(2),
            saved_inventory_containers(CONTAINER_DATA, &containers),
        ],
    );
    let character = character_with_inventories(
        CHARACTER,
        1,
        character_inventories(&[link_item(&[dynamic_link(1)])]),
    );
    let source = link_prospect(2, &[character, manager]);
    fs::write(&source_path, &source).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
    command
        .current_dir(root.path())
        .args(["import-save", "--source"])
        .arg(&source_path)
        .arg("--destination")
        .arg(&destination)
        .arg("--catalog")
        .arg(&catalog);
    fs::write(&catalog, LINK_CATALOG).unwrap();
    let refusal = command.output().unwrap();
    assert!(!refusal.status.success());
    let fatal: Value = serde_json::from_slice(&refusal.stderr).unwrap();
    let dry = command.arg("--dry-run").output().unwrap();
    assert!(dry.status.success());
    let blocked: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(blocked["importable"], false);
    assert_eq!(blocked["content"]["unmapped_references"], 4);
    let item_issues = |report: &Value| {
        report["issues"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|issue| issue["field"] == "row.slot_item")
            .map(|issue| issue["recorder_index"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(item_issues(&blocked), [0, 1]);
    assert_eq!(fatal["issues"], blocked["issues"]);
    assert!(!String::from_utf8_lossy(&refusal.stderr).contains("Authored"));
    assert!(!destination.exists());

    let info_rows =
        format!("{LINK_CATALOG}[row_tables]\nD_InventoryInfo = ['AuthoredContainerInfo']\n");
    let rows_for = |name: &str| format!("{info_rows}D_ItemsStatic = ['{name}']\n");
    fs::write(&catalog, rows_for("authoredlinkeditem")).unwrap();
    let folded = command.output().unwrap();
    assert!(folded.status.success());
    let folded: Value = serde_json::from_slice(&folded.stdout).unwrap();
    assert_eq!(folded["content"]["unmapped_references"], 1);
    assert_eq!(item_issues(&folded), [1]);
    let rows = rows_for("AuthoredLinkedItem");
    fs::write(&catalog, &rows).unwrap();
    for existing in [false, true] {
        if existing {
            fs::create_dir(&destination).unwrap();
            fs::write(&sentinel, b"prior world").unwrap();
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert!(output.stderr.is_empty());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["blockers"], json!([]));
        assert_eq!(report["importable"], true);
        assert_eq!(report["world_imported"], false);
        assert_eq!(report["classes"]["C016"]["retained"], 1);
        assert_eq!(report["classes"]["C026"]["retained"], 1);
        assert_eq!(
            report["container_positions"],
            json!({"occupied": 2, "empty": 0})
        );
        assert_eq!(
            report["character_container_links"],
            json!({
                "occupied": 1,
                "no_link": 0,
                "unoccupied": 0,
                "out_of_range": 0,
                "unknown_items": 0,
                "unknown_recorders": 0,
                "unknown_inventories": 0
            })
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Authored"));
        assert_eq!(fs::read(&source_path).unwrap(), source);
        assert_eq!(fs::read(&catalog).unwrap(), rows.as_bytes());
        assert_eq!(destination.exists(), existing);
        if existing {
            assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
            assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
        }
    }
}

#[test]
fn slot_item_rows_reconcile_spelling_per_reader() {
    let install = TempDir::new().unwrap();
    let profile = row_profile();
    publish_rows(
        &install,
        &profile,
        &[("D_ItemsStatic.json", pak_writer::table_json(&["FOOD"]))],
    )
    .unwrap();
    let catalog = ContentCatalog::parse(&format!("{BAG_CATALOG}D_ItemsStatic = ['Food']\n"))
        .unwrap()
        .with_installed_row_catalog(install.path(), &profile)
        .unwrap();
    let plan = |slots: &[Vec<u8>]| {
        let character = character_with_inventories(CHARACTER, 1, character_inventories(slots));
        let container = struct_element(&[bag_info(), container_inventory(slots)]);
        let manager = recorder_fields(
            CONTAINER_MANAGER,
            &[
                inventory_count(1),
                saved_inventory_containers(CONTAINER_DATA, &[container]),
            ],
        );
        let source = link_prospect(2, &[character, manager]);
        plan_import(source.as_slice(), &catalog).unwrap()
    };
    // An empty list has no saved items. A slot carrying state needs an identity.
    assert!(plan(&[]).importable);
    let owner = || int_tag("ItemOwnerLookupId", -1);
    let missing = plan(&[struct_element(&[dynamic_link(0), owner()])]);
    assert!(!missing.importable);
    assert_eq!(
        missing.blockers,
        [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 2 }]
    );
    assert_eq!(missing.content.name_references, 1); // The container's inventory name.
    assert_eq!(missing.content.unmapped_references, 0);
    let issues = &missing.issues.issues;
    assert_eq!(issues.len(), 2);
    for (index, issue) in issues.iter().enumerate() {
        assert_eq!(issue.recorder_index, Some(index));
        assert_eq!(issue.field, "row.slot_item");
        assert_eq!(
            issue.category,
            ImportIssueCategory::UnexpectedRecorderRowFieldType
        );
    }

    let item = name_field("ItemStaticData", "Food");
    let report = plan(&[struct_element(&[item.clone(), owner()])]);
    assert_eq!(report.content.unmapped_references, 1);
    assert!(
        report
            .blockers
            .contains(&ImportBlocker::ConflictingRecorderRowTables { references: 1 })
    );
    assert_eq!(report.issues.issues[0].recorder_index, Some(1));
    assert_eq!(report.issues.issues[0].field, "row.slot_item");

    let slots = [
        end(),
        struct_element(&[item.clone(), item]),
        struct_element(&[indexed_tag(
            "ItemStaticData",
            "NameProperty",
            1,
            &[0],
            &fstring("Food"),
        )]),
        struct_element(&[name_field("ItemStaticData", "")]),
        struct_element(&[name_field("ItemStaticData", "None")]),
        struct_element(&[tag("ItemStaticData", "StrProperty", &[0], &fstring("Food"))]),
    ];
    let source = link_prospect(
        2,
        &[character_with_inventories(
            CHARACTER,
            1,
            character_inventories(&slots),
        )],
    );
    let report = plan_import(source.as_slice(), &catalog).unwrap();
    // Both duplicates, the nonzero index, the two explicit names and the
    // mistyped string remain visible. An omitted name blocks without a reference.
    assert_eq!(report.content.roles[&ContentRole::DataRow].references, 6);
    assert_eq!(report.content.unmapped_references, 2);
    assert!(
        report
            .blockers
            .contains(&ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 4 })
    );
    assert_eq!(
        report
            .issues
            .issues
            .iter()
            .map(|issue| issue.field)
            .collect::<Vec<_>>(),
        [
            "character.inventories",
            "row.slot_item",
            "row.slot_item",
            "row.slot_item",
            "row.slot_item",
            "row.slot_item",
            "row.slot_item"
        ]
    );
}

#[test]
fn container_info_rows_require_exact_byte_indices_in_the_inventory_table() {
    let install = TempDir::new().unwrap();
    let profile = row_profile();
    let names: Vec<_> = (0..=256).map(|i| format!("Bag{i}")).collect();
    let rows: Vec<_> = names.iter().map(String::as_str).collect();
    publish_rows(
        &install,
        &profile,
        &[
            ("D_InventoryInfo.json", pak_writer::table_json(&rows)),
            ("D_ItemsStatic.json", pak_writer::table_json(&["Tool"])),
            (
                "D_Quests.json",
                pak_writer::table_json(&["AuthoredContainerInfo"]),
            ),
        ],
    )
    .unwrap();
    let catalog = ContentCatalog::parse(LINK_CATALOG)
        .unwrap()
        .with_installed_row_catalog(install.path(), &profile)
        .unwrap();
    let info = |name| name_field("InventoryInfo", name);
    let plan = |fields: &[Vec<u8>], catalog: &ContentCatalog| {
        let containers = saved_inventory_containers(CONTAINER_DATA, &[struct_element(fields)]);
        let manager = recorder_fields(CONTAINER_MANAGER, &[inventory_count(1), containers]);
        let source = envelope(2, &[recorder_fields(NO_RECORDER, &[]), manager]);
        plan_import(source.as_slice(), catalog).unwrap()
    };
    for name in ["AuthoredContainerInfo", "Bag256", "bag255", "", "None"] {
        let report = plan(&[info(name)], &catalog);
        assert!(!report.importable, "{name}");
        assert_eq!(report.content.unmapped_references, 1);
        let issue = &report.issues.issues[0];
        assert_eq!(issue.recorder_index, Some(1));
        assert_eq!(issue.field, "row.inventory_info");
        assert_eq!(issue.category, ImportIssueCategory::UnmappedContent);
    }
    assert!(plan(&[info("Bag255")], &catalog).importable);
    // A saved container occupies a position even if it has no items.
    let item = struct_element(&[
        name_field("ItemStaticData", "Tool"),
        int_tag("ItemOwnerLookupId", -1),
    ]);
    for (fields, names) in [(vec![], 0), (vec![container_inventory(&[item])], 1)] {
        let report = plan(&fields, &catalog);
        assert_eq!(
            report.blockers,
            [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 1 }]
        );
        assert_eq!(report.container_positions.unwrap().occupied, 1);
        assert_eq!(report.content.name_references, names);
        assert_eq!(report.content.unmapped_references, 0);
        let issue = &report.issues.issues[0];
        assert_eq!(issue.recorder_index, Some(1));
        assert_eq!(issue.field, "row.inventory_info");
        assert_eq!(
            issue.category,
            ImportIssueCategory::UnexpectedRecorderRowFieldType
        );
    }
    for fields in [
        vec![int_tag("InventoryInfo", 1)],
        vec![indexed_tag(
            "InventoryInfo",
            "NameProperty",
            1,
            &[0],
            &fstring("Bag1"),
        )],
        vec![info("Bag1"), info("Bag2")],
    ] {
        let report = plan(&fields, &catalog);
        assert_eq!(
            report.blockers,
            [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 1 }]
        );
    }
    let conflict = ContentCatalog::parse("format = 1\n[row_tables]\nD_InventoryInfo = ['Bag0']\n")
        .unwrap()
        .with_installed_row_catalog(install.path(), &profile)
        .unwrap();
    assert!(
        plan(&[info("Bag0")], &conflict)
            .blockers
            .contains(&ImportBlocker::ConflictingRecorderRowTables { references: 1 })
    );
}

#[test]
fn character_container_links_distinguish_sparse_positions_and_explicit_no_link() {
    for (positions, expected) in [
        (
            &[Some(1)][..],
            ContainerLinkPlan {
                occupied: 1,
                unoccupied: 1,
                out_of_range: 1,
                no_link: 1,
                unknown_items: 1,
                ..ContainerLinkPlan::default()
            },
        ),
        (
            &[None, Some(1)][..],
            ContainerLinkPlan {
                occupied: 2,
                out_of_range: 1,
                no_link: 1,
                unknown_items: 1,
                ..ContainerLinkPlan::default()
            },
        ),
    ] {
        let mut items = [-1, 0, 1, i32::MAX, -2]
            .map(|value| link_item(&[dynamic_link(value)]))
            .to_vec();
        items.push(link_item(&[]));
        let character = character_with_inventories(CHARACTER, 1, character_inventories(&items));
        let manager = container_recorder(CONTAINER_MANAGER, Some(i32::MAX), positions);
        let source = link_prospect(2, &[manager, character]);
        let plan = plan_import(source.as_slice(), &link_catalog()).unwrap();
        assert!(plan.importable, "{plan:?}");
        assert!(!plan.world_imported);
        assert_eq!(plan.character_container_links, Some(expected));
    }
}

#[test]
fn prepared_links_keep_saved_item_and_sparse_container_ordinals() {
    use icarus_bevy::import_plan::CharacterContainerTarget::{ExplicitNoLink, Linked, Omitted};
    use icarus_bevy::preservation::{PreserveLimits, PreservedSection};

    let items = [
        link_item(&[]),
        link_item(&[dynamic_link(-1)]),
        link_item(&[dynamic_link(0)]),
    ];
    let inventories = struct_array(
        "SavedInventories",
        "InventorySaveData",
        &[
            end(),
            struct_element(&[
                int_tag("InventoryID", 5),
                struct_array("Slots", "InventorySlotSaveData", &items),
            ]),
        ],
    );
    let last = character_inventories(&[link_item(&[dynamic_link(9)])]);
    let input = link_prospect(
        2,
        &[
            character_with_inventories(CHARACTER, 0, last.clone()),
            character_with_inventories(CHARACTER, 1, inventories),
            container_recorder(CONTAINER_MANAGER, Some(i32::MAX), &[Some(9), None]),
            character_with_inventories(CHARACTER, 1, last),
        ],
    );
    let direct = DecodedImportCandidate::decode(&input[..]).unwrap();
    let section =
        PreservedSection::from_inner_payload(direct.payload(), PreserveLimits::default()).unwrap();
    let reopened = DecodedImportCandidate::from_preserved(section.into()).unwrap();
    for candidate in [&direct, &reopened] {
        let links = candidate.prepare_character_container_links().unwrap();
        assert!(std::ptr::eq(links.source(), candidate));
        let manager = links.manager().unwrap();
        assert_eq!(manager.containers.len(), 2);
        assert_eq!(manager.containers[0].index, 9);
        assert_eq!(manager.containers[1].index, 0);
        let linked = |inventory_index, container_ordinal| Linked {
            manager_index: 2,
            inventory_index,
            container_ordinal,
        };
        let positions = links
            .items()
            .iter()
            .map(|item| {
                (
                    item.recorder_index,
                    item.inventory_ordinal,
                    item.slot_ordinal,
                    item.target,
                )
            })
            .collect::<Vec<_>>();
        assert!(
            positions
                == [
                    (1, 1, 0, Omitted),
                    (1, 1, 1, ExplicitNoLink),
                    (1, 1, 2, linked(0, 1)),
                    (3, 0, 0, linked(9, 0)),
                ]
        );
    }
}

#[test]
fn a_bad_last_link_refuses_the_batch_without_changing_diagnostic_counts() {
    let manager = container_recorder(CONTAINER_MANAGER, Some(3), &[None, Some(2)]);
    let character = |field| {
        character_with_inventories(CHARACTER, 1, character_inventories(&[link_item(&[field])]))
    };
    let missing = struct_array(
        "DynamicData",
        "InventorySlotDynamicData",
        &[struct_element(&[int_tag("Index", 13)])],
    );
    let default_index = struct_array(
        "DynamicData",
        "InventorySlotDynamicData",
        &[
            struct_element(&[int_tag("Value", 4)]),
            struct_element(&[int_tag("Index", 13), int_tag("Value", 0)]),
        ],
    );
    let catalog = link_catalog();
    for (field, occupied, accepted) in [
        (dynamic_link(0), 2, true),
        (dynamic_link(2), 2, false),
        (dynamic_link(1), 1, false),
        (dynamic_link(3), 1, false),
        (missing, 1, false),
        (default_index, 1, true), // Unknown to the stricter diagnostic.
    ] {
        let input = link_prospect(
            2,
            &[
                manager.clone(),
                character(dynamic_link(2)),
                character(field),
            ],
        );
        let candidate = DecodedImportCandidate::decode(&input[..]).unwrap();
        let links = candidate.prepare_character_container_links();
        assert_eq!(links.is_ok(), accepted);
        if let Ok(links) = links {
            assert!(matches!(
                links.items()[1].target,
                icarus_bevy::import_plan::CharacterContainerTarget::Linked {
                    inventory_index: 0,
                    ..
                }
            ));
        }
        let plan = plan_decoded_import(&candidate, &catalog).unwrap();
        assert!(plan.importable);
        assert_eq!(plan.character_container_links.unwrap().occupied, occupied);
    }
}

#[test]
fn prepared_links_require_unambiguous_items_in_the_saved_manager() {
    let character = character_with_inventories(
        CHARACTER,
        1,
        character_inventories(&[link_item(&[dynamic_link(0)])]),
    );
    // The metadata type is opaque here. Preserve its unpaired UTF-16 unit.
    let dynamic = |values: &[Vec<u8>]| {
        let label = [(-2_i32).to_le_bytes(), [0, 0xd8, 0, 0]].concat();
        let entry = struct_element(&[int_tag("Index", 7), values.concat()]);
        let shared = tag(
            "DynamicData",
            "StructProperty",
            &[label, vec![0; 17]].concat(),
            &entry,
        );
        array_with_header("DynamicData", "StructProperty", 1, &shared)
    };
    let indexed = indexed_tag("Value", "IntProperty", 1, &[0], &1_i32.to_le_bytes());
    for (fields, valid) in [
        (vec![dynamic(&[int_tag("Value", 1)])], true),
        (vec![int_tag("Location", 3)], false),
        (
            vec![dynamic(&[int_tag("Value", 1), int_tag("Value", 2)])],
            false,
        ),
        (vec![dynamic(&[indexed])], false),
    ] {
        // link_item already writes Location 11. The general reader takes it first.
        let data = container_inventory(&[link_item(&fields)]);
        let containers =
            saved_inventory_containers(CONTAINER_DATA, &[struct_element(&[bag_info(), data])]);
        let manager = recorder_fields(CONTAINER_MANAGER, &[inventory_count(1), containers]);
        let input = link_prospect(2, &[character.clone(), manager]);
        let candidate = DecodedImportCandidate::decode(&input[..]).unwrap();
        let (typed, _) = candidate.recorders()[1].typing().lossless().unwrap();
        let saved = saved_container_manager(&typed.tree).unwrap();
        assert_eq!(saved.containers[0].items[0].location, 11);
        let result = candidate.prepare_character_container_links();
        assert_eq!(result.is_ok(), valid);
        if let Ok(links) = result {
            assert_eq!(links.manager(), Some(&saved));
        }
    }
}

#[test]
fn character_container_links_require_one_assessable_retained_manager() {
    let character = character_with_inventories(
        CHARACTER,
        1,
        character_inventories(&[
            link_item(&[dynamic_link(1)]),
            link_item(&[dynamic_link(-1)]),
        ]),
    );
    let manager = container_recorder(CONTAINER_MANAGER, Some(2), &[Some(1)]);
    let invalid = container_recorder(CONTAINER_MANAGER, Some(2), &[Some(1), Some(1)]);
    let lookalike = container_recorder(ACTOR, Some(2), &[Some(1)]);
    let catalog = link_catalog();
    for (managers, blockers) in [
        (vec![], vec![]),
        (vec![lookalike], vec![]),
        (vec![manager.clone(), manager], vec![]),
        (
            vec![invalid],
            vec![ImportBlocker::InvalidContainerPositions { recorders: 1 }],
        ),
    ] {
        let mut recorders = managers;
        recorders.push(character.clone());
        let source = link_prospect(2, &recorders);
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(plan.blockers, blockers);
        assert_eq!(plan.importable, blockers.is_empty());
        assert!(!plan.world_imported);
        assert_eq!(
            plan.character_container_links,
            Some(ContainerLinkPlan {
                no_link: 1,
                unknown_items: 1,
                ..ContainerLinkPlan::default()
            })
        );
    }
}

#[test]
fn character_container_links_skip_dropped_and_other_recorders() {
    let catalog = link_catalog();
    for (root_version, character_version, class, retained) in
        [(0, 1, CHARACTER, 0), (2, 0, CHARACTER, 1), (2, 1, ACTOR, 2)]
    {
        let character = character_with_inventories(
            class,
            character_version,
            character_inventories(&[link_item(&[dynamic_link(1)])]),
        );
        let manager = container_recorder(CONTAINER_MANAGER, Some(2), &[Some(1)]);
        let source = link_prospect(root_version, &[manager, character]);
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        let report = serde_json::to_value(&plan).unwrap();
        assert_eq!(plan.recorders.retained, retained);
        assert!(report.get("character_container_links").is_none());
        assert!(!plan.world_imported);
    }
}

#[test]
fn populated_character_inventories_need_possible_row_indices() {
    let inventory = |id: i32| {
        let item = struct_element(&[name_field("ItemStaticData", "AuthoredLinkedItem")]);
        struct_element(&[
            int_tag("InventoryID", id),
            struct_array("Slots", "InventorySlotSaveData", &[item]),
        ])
    };
    let plan = |catalog: &ContentCatalog, entries: &[Vec<u8>]| {
        let inventories = struct_array("SavedInventories", "InventorySaveData", entries);
        let source = link_prospect(
            2,
            &[
                recorder_fields(NO_RECORDER, &[]),
                character_with_inventories(CHARACTER, 1, inventories),
            ],
        );
        plan_import(source.as_slice(), catalog).unwrap()
    };
    let empty = struct_element(&[int_tag("InventoryID", -1)]);
    assert!(plan(&link_catalog(), &[empty, inventory(65_535)]).importable);

    let install = TempDir::new().unwrap();
    let profile = row_profile();
    publish_rows(
        &install,
        &profile,
        &[(
            "D_InventoryID.json",
            pak_writer::table_json(&["First", "Last"]),
        )],
    )
    .unwrap();
    let installed = link_catalog()
        .with_installed_row_catalog(install.path(), &profile)
        .unwrap();
    assert!(plan(&installed, &[inventory(1)]).importable);
    for report in [
        plan(&link_catalog(), &[inventory(-1)]),
        plan(&link_catalog(), &[inventory(65_536)]),
        plan(&installed, &[inventory(2), inventory(3)]),
    ] {
        assert_eq!(
            serde_json::to_value(&report.blockers).unwrap(),
            json!([{"blocker":"invalid_character_inventory_ids","recorders":1}])
        );
        let issues: Vec<_> = report
            .issues
            .issues
            .iter()
            .filter(|issue| issue.field == "character.inventory_id")
            .map(|issue| issue.recorder_index)
            .collect();
        assert_eq!(issues, [Some(1)]);
        assert_eq!(report.content.unmapped_references, 0);
    }
}

#[test]
fn character_items_must_fit_returning_inventory_restore() {
    let character =
        |items: &[Vec<u8>]| character_with_inventories(CHARACTER, 1, character_inventories(items));
    let dynamic = |index| {
        struct_array(
            "DynamicData",
            "InventorySlotDynamicData",
            &[struct_element(&[
                int_tag("Index", index),
                int_tag("Value", -1),
            ])],
        )
    };
    let stats = |index| {
        struct_array(
            "AdditionalStats",
            "InventorySlotStatData",
            &[struct_element(&[int_tag("Index", index)])],
        )
    };
    // Character restore narrows dynamic indices to a byte and keeps alterations.
    let valid = character(&[link_item(&[
        dynamic(269),
        stats(-1),
        struct_array("Alterations", "InventorySlotAlterationData", &[end()]),
    ])]);
    let catalog = link_catalog();
    let plan =
        |records: &[Vec<u8>]| plan_import(link_prospect(2, records).as_slice(), &catalog).unwrap();
    assert!(plan(std::slice::from_ref(&valid)).importable);
    let living = struct_array("LivingItemSlots", "InventorySlotSaveData", &[end()]);
    let report = plan(&[
        recorder_fields(NO_RECORDER, &[]),
        character(&[link_item(&[dynamic(270)])]),
        valid,
        character(&[link_item(&[stats(0)])]),
        character(&[link_item(&[living])]),
        character(&[
            link_item(&[dynamic(14)]),
            link_item(&[stats(1), dynamic(270)]),
        ]),
    ]);
    assert_eq!(
        serde_json::to_value(&report.blockers).unwrap(),
        json!([{"blocker":"unsupported_character_items","recorders":4}])
    );
    let fields: Vec<_> = report
        .issues
        .issues
        .iter()
        .filter(|issue| issue.category == ImportIssueCategory::UnsupportedCharacterItem)
        .map(|issue| (issue.recorder_index.unwrap(), issue.field))
        .collect();
    assert_eq!(
        fields,
        [
            (1, "character.item_state"),
            (1, "character.item.dynamic_index"),
            (3, "character.item_state"),
            (3, "character.item.stat_index"),
            (4, "character.item_state"),
            (4, "character.item.living_slots"),
            (5, "character.item_state"),
            (5, "character.item.dynamic_index"),
            (5, "character.item.stat_index"),
        ]
    );
    assert_eq!(report.content.roles[&ContentRole::DataRow].references, 6);
}

#[test]
fn character_inherited_fields_must_be_readable_before_import() {
    use icarus_bevy::prospect::saved_player_characters_from_payload;

    let catalog = link_catalog();
    let check = |fields, expected: &[&str]| {
        let source = link_prospect(
            2,
            &[
                recorder_fields(NO_RECORDER, &[]),
                character_with_fields(CHARACTER, 1, fields),
                container_recorder(CONTAINER_MANAGER, Some(2), &[Some(1)]),
            ],
        );
        let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
        let readable = saved_player_characters_from_payload(candidate.payload()).is_ok();
        assert_eq!(readable, expected.is_empty());
        let plan = plan_decoded_import(&candidate, &catalog).unwrap();
        assert_eq!(plan.importable, readable);
        let issues = plan
            .issues
            .issues
            .iter()
            .filter(|issue| issue.recorder_index == Some(1));
        assert_eq!(
            issues.map(|issue| issue.field).collect::<Vec<_>>(),
            expected
        );
        plan
    };
    let float = |name| tag(name, "FloatProperty", &[0], &1.0_f32.to_le_bytes());
    let modifiers = |time| {
        struct_array(
            "Modifiers",
            "ModifierStateSaveData",
            &[end(), struct_element(&[time])],
        )
    };
    check(
        vec![
            character_inventories(&[]),
            modifiers(float("TimeRemaining")),
        ],
        &[],
    );
    let inventory = struct_array(
        "SavedInventories",
        "InventorySaveData",
        &[struct_element(&[float("InventoryID")])],
    );
    let modifier = modifiers(int_tag("TimeRemaining", 3));
    let both = check(
        vec![inventory, modifier.clone()],
        &["character.inventories", "character.modifiers"],
    );
    assert_eq!(
        both.blockers,
        [ImportBlocker::UnexpectedCharacterFieldTypes { fields: 2 }]
    );
    check(vec![modifier], &["character.modifiers"]);

    // An unsigned link value is still counted as unknown, even when it
    // prevents the native reader from reading the enclosing inventory.
    let link = struct_element(&[
        int_tag("Index", 13),
        tag("Value", "UInt32Property", &[0], &1_u32.to_le_bytes()),
    ]);
    let item = link_item(&[struct_array(
        "DynamicData",
        "InventorySlotDynamicData",
        &[link],
    )]);
    let plan = check(
        vec![character_inventories(&[item])],
        &["character.inventories"],
    );
    assert_eq!(plan.character_container_links.unwrap().unknown_items, 1);
}

#[test]
fn character_container_links_count_unqualified_shapes_as_unknown() {
    let manager = container_recorder(CONTAINER_MANAGER, Some(2), &[Some(0), Some(1)]);
    let dynamic =
        |entries: &[Vec<u8>]| struct_array("DynamicData", "InventorySlotDynamicData", entries);
    let items = [
        link_item(&[dynamic(&[struct_element(&[int_tag("Index", 13)])])]),
        link_item(&[dynamic(&[struct_element(&[int_tag("Value", 0)])])]),
        link_item(&[dynamic(&[struct_element(&[
            int_tag("Index", 269),
            int_tag("Value", 1),
        ])])]),
        link_item(&[dynamic(&[
            struct_element(&[int_tag("Index", 13), int_tag("Value", -1)]),
            struct_element(&[int_tag("Index", 13), int_tag("Value", 1)]),
        ])]),
        link_item(&[dynamic_link(1), dynamic_link(1)]),
        link_item(&[dynamic(&[struct_element(&[
            int_tag("Index", 13),
            indexed_tag("Value", "IntProperty", 1, &[0], &0_i32.to_le_bytes()),
        ])])]),
        link_item(&[struct_array(
            "DynamicData",
            "OtherDynamicData",
            &[struct_element(&[int_tag("Index", 13), int_tag("Value", 1)])],
        )]),
        link_item(&[dynamic_link(1)]),
    ];
    let valid_slots = struct_array("Slots", "InventorySlotSaveData", &items);
    let wrong_slots = struct_array("Slots", "OtherSlots", &[link_item(&[dynamic_link(1)])]);
    let inventories = struct_array(
        "SavedInventories",
        "InventorySaveData",
        &[
            struct_element(&[valid_slots]),
            struct_element(&[wrong_slots]),
        ],
    );
    let character = character_with_inventories(CHARACTER, 1, inventories);
    let unqualified_character = character_with_inventories(
        CHARACTER,
        1,
        struct_array("SavedInventories", "OtherInventoryData", &[end()]),
    );
    let source = link_prospect(2, &[unqualified_character, character, manager]);
    let plan = plan_import(source.as_slice(), &link_catalog()).unwrap();
    assert!(!plan.importable);
    assert_eq!(
        plan.blockers,
        [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 2 }]
    );
    assert_eq!(
        plan.issues
            .issues
            .iter()
            .map(|issue| (issue.recorder_index, issue.field))
            .collect::<Vec<_>>(),
        [(Some(0), "row.slot_item"), (Some(1), "row.slot_item")]
    );
    assert_eq!(
        plan.content.roles[&ContentRole::DataRow].references,
        items.len() + 1 + 2 // Slot names plus the two occupied inventory names.
    );
    assert_eq!(
        plan.character_container_links,
        Some(ContainerLinkPlan {
            occupied: 1,
            unknown_items: items.len() - 1,
            unknown_inventories: 1,
            unknown_recorders: 1,
            ..ContainerLinkPlan::default()
        })
    );
}

#[test]
fn malformed_present_transforms_block_import_and_are_not_planned_actors() {
    let catalog =
        ContentCatalog::from_references([ROW, PATH, "SecretTile", "bSecretFlag", "SecretQuestVar"]);
    let mut cases = vec![
        (
            "wrong outer struct identity".to_owned(),
            transform_tag("AuthoredImpostor", transform_children(&CLEAN)),
        ),
        (
            "wrong outer wire type".to_owned(),
            tag("ActorTransform", "IntProperty", &[0], &0_i32.to_le_bytes()),
        ),
    ];
    let mut extra = transform_children(&CLEAN);
    extra.push(int_tag("SecretTransformField", 123_456));
    cases.push((
        "unexpected typed child".to_owned(),
        transform_tag("Transform", extra),
    ));
    for (index, name, expected, impostor, values) in [
        (
            0,
            "Rotation",
            "Quat",
            "LinearColor",
            vec![0.0, 0.0, 0.0, 1.0],
        ),
        (
            1,
            "Translation",
            "Vector",
            "Rotator",
            CLEAN.translation.to_vec(),
        ),
        (2, "Scale3D", "Vector", "Rotator", vec![1.0, 1.0, 1.0]),
    ] {
        // These impostors type losslessly with the same number of floats.
        let mut children = transform_children(&CLEAN);
        children[index] = struct_tag(name, impostor, &floats(&values));
        cases.push((
            format!("{name} same-width impostor"),
            transform_tag("Transform", children),
        ));

        let mut children = transform_children(&CLEAN);
        children.remove(index);
        cases.push((
            format!("{name} absent"),
            transform_tag("Transform", children),
        ));

        let mut children = transform_children(&CLEAN);
        children[index] = tag(name, "FloatProperty", &[0], &1.0_f32.to_le_bytes());
        cases.push((
            format!("{name} wrong wire type"),
            transform_tag("Transform", children),
        ));
        let mut children = transform_children(&CLEAN);
        children[index] = indexed_tag(
            name,
            "StructProperty",
            1,
            &[fstring(expected), vec![0; 17]].concat(),
            &floats(&values),
        );
        cases.push((
            format!("{name} nonzero index"),
            transform_tag("Transform", children),
        ));

        let other_values = [2.0; 4];
        let duplicate = struct_tag(name, expected, &floats(&other_values[..values.len()]));
        for insert_at in [index, index + 1] {
            let mut children = transform_children(&CLEAN);
            children.insert(insert_at, duplicate.clone());
            cases.push((
                format!("{name} duplicate at child {insert_at}"),
                transform_tag("Transform", children),
            ));
        }
    }
    for (case, transform) in cases {
        let binary = component(&CLEAN, Some(transform));
        let source = envelope(2, &[recorder_bytes(ACTOR, &binary)]);
        let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
        let plan = plan_decoded_import(&candidate, &catalog).unwrap();
        assert_eq!(plan.recorders.typed, 1, "{case}");
        assert_eq!(plan.recorders.uninterpreted_leaves, 0, "{case}");
        assert_eq!(plan.actors.malformed_transforms, 1, "{case}");
        assert_eq!(plan.actors.missing_transforms, 0, "{case}");
        assert_eq!(plan.actors.recorded_transforms, 0, "{case}");
        assert_eq!(plan.actors.non_finite_transforms, 0, "{case}");
        assert_eq!(
            plan.blockers,
            vec![ImportBlocker::MalformedTransforms { recorders: 1 }],
            "{case}"
        );
        assert!(!plan.importable, "{case}");
        assert!(
            planned_actors_from_candidate(&candidate)
                .unwrap()
                .is_empty(),
            "{case}"
        );
        assert_eq!(
            candidate.recorder_binary_data(0),
            Some(binary.as_slice()),
            "{case}"
        );
        let (typed, _) = candidate.recorders()[0].typing().lossless().unwrap();
        assert_eq!(typed.to_bytes().unwrap(), binary, "{case}");
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["actors"]["malformed_transforms"], 1, "{case}");
        assert_eq!(
            json["blockers"][0]["blocker"], "malformed_transforms",
            "{case}"
        );
        assert_eq!(
            json["issues"]["issues"],
            json!([{"recorder_index": 0, "field": "actor.transform", "category": "malformed_transform"}]),
            "{case}"
        );
    }
}

#[test]
fn valid_and_absent_transforms_remain_importable_without_inventing_defaults() {
    let catalog =
        ContentCatalog::from_references([ROW, PATH, "SecretTile", "bSecretFlag", "SecretQuestVar"]);
    let absent = recorder_with_transform(ACTOR, &CLEAN, None);
    let mut children = transform_children(&CLEAN);
    children.reverse();
    let reordered =
        recorder_with_transform(ACTOR, &CLEAN, Some(transform_tag("Transform", children)));
    for recorders in [
        vec![absent.clone()],
        vec![recorder(ACTOR, &CLEAN), absent.clone()],
        vec![reordered, absent],
    ] {
        let source = envelope(2, &recorders);
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(plan.actors.recorded_transforms, recorders.len() - 1);
        assert_eq!(plan.actors.missing_transforms, 1);
        assert_eq!(plan.actors.malformed_transforms, 0);
        assert_eq!(plan.actors.non_finite_transforms, 0);
        assert!(plan.blockers.is_empty());
        assert!(plan.importable);
        let actors = planned_actors(source.as_slice()).unwrap();
        assert_eq!(actors.len(), recorders.len() - 1);
        if let Some(actor) = actors.first() {
            assert_eq!(actor.translation, CLEAN.translation);
            assert_eq!(actor.rotation, [0.0, 0.0, 0.0, 1.0]);
            assert_eq!(actor.scale, [1.0, 1.0, 1.0]);
        }
    }
}

#[test]
fn non_finite_transforms_block_import() {
    let catalog =
        ContentCatalog::from_references([ROW, PATH, "SecretTile", "bSecretFlag", "SecretQuestVar"]);
    let source = envelope(
        2,
        &[recorder(
            ACTOR,
            &Body {
                translation: [f32::NAN, 0.0, f32::INFINITY],
                gap: false,
                ..CLEAN
            },
        )],
    );
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(plan.actors.non_finite_transforms, 1);
    assert_eq!(plan.actors.recorded_transforms, 0);
    assert_eq!(plan.actors.missing_transforms, 0);
    assert_eq!(plan.actors.malformed_transforms, 0);
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::NonFiniteTransforms { recorders: 1 }]
    );
    assert!(!plan.importable);
    assert!(planned_actors(source.as_slice()).unwrap().is_empty());
}

#[test]
fn import_cli_prints_the_plan_on_dry_run_and_refuses_otherwise_without_writing() {
    let root = TempDir::new().unwrap();
    let path = root.path().join("authored.json");
    let destination = root.path().join("world");
    let source = envelope_with_prospect_keys(
        2,
        &[recorder(ACTOR, &CLEAN)],
        Some("SecretProspectRow"),
        None,
    );
    fs::write(&path, &source).unwrap();
    let run = |dry_run: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .current_dir(root.path())
            .args(["import-save", "--source"])
            .arg(&path)
            .arg("--destination")
            .arg(&destination);
        if dry_run {
            command.arg("--dry-run");
        }
        command.output().unwrap()
    };
    let dry = run(true);
    assert!(dry.status.success(), "{:?}", dry.stderr);
    assert!(dry.stderr.is_empty());
    let plan: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(plan["validation"], "native_import_plan_only");
    assert_eq!(plan["importable"], false);
    assert_eq!(plan["blockers"][0]["blocker"], "unmapped_content");
    assert!(!String::from_utf8_lossy(&dry.stdout).contains("Secret"));

    let refused = run(false);
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("import blocked by"));
    assert!(stderr.contains("no files were written"));
    assert!(!stderr.contains("Secret"));
    assert!(!destination.exists());
    assert_eq!(fs::read(&path).unwrap(), source);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);

    let empty = envelope(2, &[]);
    fs::write(&path, &empty).unwrap();
    let dry = run(true);
    let refused = run(false);
    assert!(dry.status.success());
    assert!(!refused.status.success());
    let plan: Value = serde_json::from_slice(&dry.stdout).unwrap();
    let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(
        plan["blockers"],
        json!([{"blocker": "no_retained_recorders"}])
    );
    assert!(plan.get("issues").is_none());
    assert_eq!(fatal["event"], "fatal");
    assert_eq!(fatal.get("issues"), plan.get("issues"));
    assert_eq!(fs::read(&path).unwrap(), empty);
    assert!(!destination.exists());
}

#[test]
fn planned_actors_keep_retained_finite_transforms_in_order() {
    let later_translation = [1.5078125, -0.0, -3.5];
    let source = envelope(
        2,
        &[
            recorder(ACTOR, &CLEAN),
            recorder(NO_RECORDER, &CLEAN),
            recorder(
                ACTOR,
                &Body {
                    translation: [f32::NAN, 0.0, 0.0],
                    gap: false,
                    ..CLEAN
                },
            ),
            recorder(
                ACTOR,
                &Body {
                    translation: later_translation,
                    gap: true,
                    ..CLEAN
                },
            ),
        ],
    );
    let actors = planned_actors(source.as_slice()).unwrap();
    assert_eq!(actors.len(), 2);
    assert_eq!(actors[0].source_index, 0);
    assert_eq!(actors[1].source_index, 3);
    assert_eq!(actors[0].translation, [10.0, -20.0, 30.0]);
    assert_eq!(
        actors[1].translation.map(f32::to_bits),
        later_translation.map(f32::to_bits)
    );
    assert_eq!(actors[0].rotation, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(actors[0].scale, [1.0, 1.0, 1.0]);
    assert_eq!(actors[0].owner_resolution, "find_or_respawn");
    assert_eq!(
        actors[0].class_label,
        recorder_class_label(&units(ACTOR)).unwrap()
    );
}

#[test]
fn byte_owner_policies_count_and_unexpected_base_types_block() {
    let catalog =
        ContentCatalog::from_references([ROW, PATH, "SecretTile", "bSecretFlag", "SecretQuestVar"]);
    let bytes = envelope(
        2,
        &[recorder(
            ACTOR,
            &Body {
                owner_byte: true,
                ..CLEAN
            },
        )],
    );
    let plan = plan_import(bytes.as_slice(), &catalog).unwrap();
    assert_eq!(plan.base_fields.with_owner_policy, 1);
    assert_eq!(plan.base_fields.unexpected_types, 0);
    assert_eq!(plan.actors.owner_resolution["find_or_respawn"], 1);
    assert!(plan.importable);

    let odd = envelope(
        2,
        &[recorder(
            ACTOR,
            &Body {
                class_as_int: true,
                ..CLEAN
            },
        )],
    );
    let plan = plan_import(odd.as_slice(), &catalog).unwrap();
    assert_eq!(plan.base_fields.unexpected_types, 1);
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnexpectedBaseFieldTypes { fields: 1 }]
    );
    assert!(!plan.importable);
}

#[test]
fn catalog_debug_prints_only_its_size() {
    let printed = format!("{:?}", ContentCatalog::from_references([ROW, PATH]));
    assert!(!printed.contains("Secret") && !printed.contains("83"));
    assert!(printed.contains("references: 2"));
}

#[test]
fn version_zero_saves_with_unregistered_classes_still_plan() {
    let source = envelope(
        0,
        &[
            recorder("/Script/Icarus.Unregistered", &CLEAN),
            recorder(ACTOR, &CLEAN),
        ],
    );
    let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
    assert_eq!(plan.recorders.parsed, 2);
    assert_eq!(plan.recorders.dropped_by_validate, 2);
    assert_eq!(plan.classes["unregistered"].dropped, 1);
    assert_eq!(plan.blockers, vec![ImportBlocker::NoRetainedRecorders]);
    assert!(planned_actors(source.as_slice()).unwrap().is_empty());
}

/// A catalog with every reference of [`CLEAN`] in its role except the item
/// row; `extra` lists more TOML lines under `[references]`.
fn clean_catalog(extra: &str) -> String {
    format!(
        "format = 1\n[references]\nactor_class = [\"{ROW}\"]\nactor_path = [\"{PATH}\"]\nclass_variable = [\"bSecretFlag\"]\nunclassified = [\"SecretTile\", \"SecretQuestVar\"]\n{extra}"
    )
}

fn difficulty_source(version: i32, kind: &str, value: &[u8]) -> Vec<u8> {
    let info = [
        tag("ProspectDTKey", "StrProperty", &[0], &fstring(ROW)),
        tag(
            "Difficulty",
            kind,
            &[fstring("EMissionDifficulty"), vec![0]].concat(),
            value,
        ),
        end(),
    ]
    .concat();
    envelope_with_prospect_info(version, &[recorder(ACTOR, &CLEAN)], &info, None, None)
}

#[test]
fn planner_checks_prospect_enums_after_version_migration() {
    use icarus_bevy::experimental::recorders::StagedRootEnumValue;

    let catalog =
        ContentCatalog::parse(&clean_catalog(&format!("data_row = [\"{ROW}\"]\n"))).unwrap();
    for version in [0, 1, 2] {
        for (kind, payload, source_value, resolved) in [
            (
                "EnumProperty",
                fstring("Hard"),
                StagedRootEnumValue::Name(units("Hard")),
                Some(3),
            ),
            (
                "EnumProperty",
                fstring("PrivateUnknownDifficulty"),
                StagedRootEnumValue::Name(units("PrivateUnknownDifficulty")),
                None,
            ),
            (
                "ByteProperty",
                vec![3],
                StagedRootEnumValue::Byte(3),
                Some(3),
            ),
            (
                "ByteProperty",
                vec![237],
                StagedRootEnumValue::Byte(237),
                None,
            ),
        ] {
            let source = difficulty_source(version, kind, &payload);
            let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
            let roots = candidate.root_values();
            assert!(candidate.recorders()[0].typing().lossless().is_some());
            let plan = plan_decoded_import(&candidate, &catalog).unwrap();
            assert_eq!(plan.recorders.untyped, 0);
            assert_eq!(plan.recorders.uninterpreted_leaves, 0);
            assert_eq!(plan.content.unmapped_references, 0);
            assert!(!plan.world_imported);
            let expected = if version == 0 {
                assert_eq!(roots.resolved_prospect_info().unwrap().difficulty, 0);
                assert_eq!(plan.recorders.retained, 0);
                vec![ImportBlocker::NoRetainedRecorders]
            } else {
                assert_eq!(
                    roots.resolved_prospect_info().map(|info| info.difficulty),
                    resolved
                );
                assert_eq!(plan.recorders.typed, 1);
                assert_eq!(plan.content.mapped_distinct, 5);
                if resolved.is_some() {
                    vec![]
                } else {
                    vec![ImportBlocker::UnresolvedProspectInfoEnums]
                }
            };
            assert_eq!(plan.blockers, expected);
            assert_eq!(plan.importable, expected.is_empty());
            let [source_enum] = roots.source_enum_values() else {
                panic!("expected one preserved source enum");
            };
            assert!(source_enum.source_value == source_value);
            assert_eq!(source_enum.resolved_value, resolved);
            assert_eq!(
                candidate
                    .preserved()
                    .decode()
                    .unwrap()
                    .to_inner_payload()
                    .unwrap(),
                candidate.payload()
            );
        }
    }
}

// Minimal authored recorder framing for planning strings; these fixtures make
// no claim about the wire types used by the original game.
fn string_reference_source(fields: &[Vec<u8>]) -> Vec<u8> {
    envelope(2, &[recorder_fields(ACTOR, fields)])
}

#[test]
fn decoded_candidate_outlives_one_source_traversal_and_serves_all_consumers() {
    use std::{
        cell::Cell,
        io::{self, Read},
        rc::Rc,
    };
    struct OnceReader {
        bytes: Vec<u8>,
        offset: usize,
        eof: bool,
        reads: Rc<Cell<usize>>,
    }
    impl Read for OnceReader {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if self.eof {
                return Err(io::Error::other("second traversal"));
            }
            self.reads.set(self.reads.get() + 1);
            let count = output.len().min(7).min(self.bytes.len() - self.offset);
            output[..count].copy_from_slice(&self.bytes[self.offset..self.offset + count]);
            self.offset += count;
            self.eof = count == 0;
            Ok(count)
        }
    }
    let records = vec![recorder(ACTOR, &CLEAN), recorder(NO_RECORDER, &CLEAN)];
    let source = envelope(2, &records);
    let expected = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
    let reads = Rc::new(Cell::new(0));
    let candidate = DecodedImportCandidate::decode(OnceReader {
        bytes: source,
        offset: 0,
        eof: false,
        reads: Rc::clone(&reads),
    })
    .unwrap();
    let traversed = reads.get();
    assert_eq!(candidate.inspection().recorders.total, records.len());
    let plan = plan_decoded_import(&candidate, &ContentCatalog::empty()).unwrap();
    assert_eq!(
        serde_json::to_value(plan).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    let covered = plan_decoded_import(
        &candidate,
        &ContentCatalog::from_references([
            ROW,
            PATH,
            "SecretTile",
            "bSecretFlag",
            "SecretQuestVar",
        ]),
    )
    .unwrap();
    assert_eq!(covered.content.unmapped_distinct, 0);
    assert_eq!(covered.recorders.retained, 1);
    assert_eq!(covered.recorders.typed, 1);
    assert_eq!(planned_actors_from_candidate(&candidate).unwrap().len(), 1);
    assert_eq!(
        candidate
            .preserved()
            .decode()
            .unwrap()
            .to_inner_payload()
            .unwrap(),
        candidate.payload()
    );
    for (index, record) in candidate.recorders().iter().enumerate() {
        assert_eq!(record.source_index(), index);
        assert_eq!(candidate.recorder_bytes(index).unwrap(), records[index]);
        assert!(record.typing().lossless().is_some());
        assert_eq!(
            record.typing().lossless().unwrap().0.to_bytes().unwrap(),
            candidate.recorder_binary_data(index).unwrap()
        );
        assert!(!format!("{record:?}").contains("Secret"));
    }
    assert!(!candidate.recorders()[1].decision().retained);
    assert!(candidate.recorder_bytes(2).is_none());
    assert!(candidate.recorder_class_encoding(2).is_none());
    assert!(candidate.recorder_binary_data(2).is_none());
    assert!(!format!("{candidate:?}").contains("secret"));
    assert_eq!(reads.get(), traversed);
}

#[test]
fn decoded_candidate_keeps_unregistered_utf16_identity_when_version_zero_drops_it() {
    let units = [0xd800_u16, 0x61, 0xdc00];
    let encoded: Vec<u8> = [
        (-4_i32).to_le_bytes().to_vec(),
        units.iter().flat_map(|unit| unit.to_le_bytes()).collect(),
        vec![0, 0],
    ]
    .concat();
    let body = [end(), vec![0; 4]].concat();
    let record = [
        tag("ComponentClassName", "StrProperty", &[0], &encoded),
        tag(
            "BinaryData",
            "ArrayProperty",
            &[fstring("ByteProperty"), vec![0]].concat(),
            &[
                i32::try_from(body.len()).unwrap().to_le_bytes().to_vec(),
                body.clone(),
            ]
            .concat(),
        ),
        end(),
    ]
    .concat();
    let candidate = DecodedImportCandidate::decode(envelope(0, &[record]).as_slice()).unwrap();
    let record = &candidate.recorders()[0];
    assert_eq!(record.class_units(), units);
    assert!(record.defaults().is_none());
    assert!(!record.decision().retained);
    assert_eq!(candidate.recorder_class_encoding(0).unwrap(), encoded);
    assert_eq!(candidate.recorder_binary_data(0).unwrap(), body);
    assert!(candidate.root_values().resolved_prospect_info().is_some());
    assert_eq!(
        plan_decoded_import(&candidate, &ContentCatalog::empty())
            .unwrap()
            .blockers,
        vec![ImportBlocker::NoRetainedRecorders]
    );
    assert!(
        planned_actors_from_candidate(&candidate)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn decoded_candidate_retains_lossless_gaps_and_enforces_aggregate_allowances() {
    let source = envelope(2, &[recorder(ACTOR, &Body { gap: true, ..CLEAN })]);
    let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
    assert!(
        candidate.recorders()[0]
            .typing()
            .lossless()
            .unwrap()
            .1
            .uninterpreted
            > 0
    );
    let plan = plan_decoded_import(&candidate, &ContentCatalog::empty()).unwrap();
    assert!(
        plan.blockers
            .iter()
            .any(|blocker| matches!(blocker, ImportBlocker::UninterpretedValues { .. }))
    );
    let exact = candidate.required_decode_limits();
    assert!(exact.owned_bytes > candidate.owned_bytes());
    DecodedImportCandidate::decode_with_limits(source.as_slice(), exact).unwrap();
    for limits in [
        CandidateLimits {
            owned_bytes: exact.owned_bytes - 1,
            ..exact
        },
        CandidateLimits {
            typed_elements: exact.typed_elements - 1,
            ..exact
        },
    ] {
        let error =
            DecodedImportCandidate::decode_with_limits(source.as_slice(), limits).unwrap_err();
        assert!(!format!("{error:#}").contains("Secret"));
    }
    let array = tag(
        "PrivateBytes",
        "ArrayProperty",
        &[fstring("ByteProperty"), vec![0]].concat(),
        &[4096_i32.to_le_bytes().to_vec(), vec![7; 4096]].concat(),
    );
    let body = [array, end(), vec![0; 4]].concat();
    let single = envelope(2, &[recorder_bytes(ACTOR, &body)]);
    let one = DecodedImportCandidate::decode(single.as_slice()).unwrap();
    let pair = envelope(
        2,
        &[recorder_bytes(ACTOR, &body), recorder_bytes(ACTOR, &body)],
    );
    assert!(
        DecodedImportCandidate::decode_with_limits(
            pair.as_slice(),
            CandidateLimits {
                typed_elements: one.typed_elements(),
                ..CandidateLimits::default()
            }
        )
        .is_err()
    );
    assert!(
        DecodedImportCandidate::decode_with_limits(
            pair.as_slice(),
            CandidateLimits {
                owned_bytes: one.owned_bytes(),
                ..CandidateLimits::default()
            }
        )
        .is_err()
    );
}

#[test]
fn candidate_decode_requirements_include_sequential_reservations_for_dropped_records() {
    for version in [0, 2] {
        let source = envelope(
            version,
            &[
                recorder(ACTOR, &CLEAN),
                recorder(NO_RECORDER, &Body { gap: true, ..CLEAN }),
                recorder(ACTOR, &CLEAN),
            ],
        );
        let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
        let exact = candidate.required_decode_limits();
        assert!(exact.owned_bytes > candidate.owned_bytes());
        assert!(candidate.inspection().recorders.dropped > 0);
        let repeated =
            DecodedImportCandidate::decode_with_limits(source.as_slice(), exact).unwrap();
        assert_eq!(repeated.required_decode_limits(), exact);
        assert_eq!(repeated.owned_bytes(), candidate.owned_bytes());
        assert_eq!(
            repeated.inspection().recorders,
            candidate.inspection().recorders
        );
        for limits in [
            CandidateLimits {
                owned_bytes: exact.owned_bytes - 1,
                ..exact
            },
            CandidateLimits {
                typed_elements: exact.typed_elements - 1,
                ..exact
            },
        ] {
            let error =
                DecodedImportCandidate::decode_with_limits(source.as_slice(), limits).unwrap_err();
            assert!(!format!("{error:#}").contains("Secret"));
        }
    }
}

#[test]
fn candidate_inspection_reports_configured_allowances_and_headroom() {
    let source = envelope(2, &[recorder(ACTOR, &CLEAN)]);
    let baseline = DecodedImportCandidate::decode(source.as_slice()).unwrap();
    let required = baseline.required_decode_limits();
    for (bytes, elements) in [(0, 0), (1234, 17)] {
        let limits = CandidateLimits {
            owned_bytes: required.owned_bytes + bytes,
            typed_elements: required.typed_elements + elements,
        };
        let candidate =
            DecodedImportCandidate::decode_with_limits(source.as_slice(), limits).unwrap();
        let allocation = candidate.inspection().allocation;
        assert_eq!(allocation.charged_owned_bytes, candidate.owned_bytes());
        assert_eq!(
            allocation.charged_typed_elements,
            candidate.typed_elements()
        );
        assert_eq!(allocation.configured_limits, limits);
        assert_ne!(allocation.configured_limits, CandidateLimits::default());
        assert_eq!(allocation.default_limits, CandidateLimits::default());
        assert_eq!(allocation.implementation_limits, CandidateLimits::default());
        assert_eq!(allocation.required_decode_limits, required);
        assert_eq!(
            allocation.remaining_headroom,
            CandidateLimits {
                owned_bytes: limits.owned_bytes - candidate.owned_bytes(),
                typed_elements: limits.typed_elements - candidate.typed_elements(),
            }
        );
    }
}

#[test]
fn candidate_check_cli_reports_counts_and_default_headroom_without_writing() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("PrivateSource.json");
    let prior = root.path().join("prior-store");
    fs::create_dir(&prior).unwrap();
    fs::write(prior.join("sentinel"), b"prior world").unwrap();
    let gap = Body { gap: true, ..CLEAN };
    for (version, records, retained, dropped, retained_gaps, dropped_gaps) in [
        (
            2,
            vec![recorder(ACTOR, &gap), recorder(NO_RECORDER, &gap)],
            1,
            1,
            1,
            1,
        ),
        (
            0,
            vec![recorder("/Script/Private.Unregistered", &gap)],
            0,
            1,
            0,
            1,
        ),
        (2, vec![], 0, 0, 0, 0),
    ] {
        let bytes = envelope(version, &records);
        fs::write(&source, &bytes).unwrap();
        let candidate = DecodedImportCandidate::decode(bytes.as_slice()).unwrap();
        let inspection = candidate.inspection();
        assert_eq!(inspection.validation, "native_import_candidate_only");
        assert_eq!(inspection.payload_bytes, candidate.payload().len());
        assert_eq!(inspection.recorders.total, candidate.recorders().len());
        assert_eq!(inspection.recorders.retained, retained);
        assert_eq!(inspection.recorders.dropped, dropped);
        assert_eq!(inspection.recorders.lossless, records.len());
        assert_eq!(inspection.recorders.unavailable, 0);
        assert_eq!(
            inspection.recorders.retained_uninterpreted_leaves,
            retained_gaps
        );
        assert_eq!(
            inspection.recorders.dropped_uninterpreted_leaves,
            dropped_gaps
        );
        assert_eq!(
            inspection.allocation.charged_owned_bytes,
            candidate.owned_bytes()
        );
        assert_eq!(
            inspection.allocation.charged_typed_elements,
            candidate.typed_elements()
        );
        assert_eq!(
            inspection.allocation.configured_limits,
            CandidateLimits::default()
        );
        assert_eq!(
            inspection.allocation.default_limits,
            CandidateLimits::default()
        );
        assert_eq!(
            inspection.allocation.implementation_limits,
            CandidateLimits::default()
        );
        assert_eq!(
            inspection.allocation.remaining_headroom,
            CandidateLimits {
                owned_bytes: CandidateLimits::default().owned_bytes - candidate.owned_bytes(),
                typed_elements: CandidateLimits::default().typed_elements
                    - candidate.typed_elements(),
            }
        );
        assert_eq!(
            inspection.allocation.accounting,
            "conservative_owned_allocation_allowance_not_rss_or_peak_memory"
        );
        assert!(!inspection.world_imported && !inspection.gameplay_ready);
        let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .current_dir(root.path())
            .args(["inspect-save", "--candidate-check", "--source"])
            .arg(&source)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert!(output.stderr.is_empty());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report, serde_json::to_value(&inspection).unwrap());
        let debug = format!("{candidate:?} {inspection:?} {:?}", candidate.recorders());
        let hash = Sha1::digest(candidate.payload())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        for private in [
            "Private",
            "Secret",
            "secret",
            "ActorState",
            "NoRecorder",
            "/Script/",
            "/Game/",
            "ProspectID",
            "ActorClassName",
            root.path().to_str().unwrap(),
            &hash,
        ] {
            assert!(
                !report.to_string().contains(private),
                "JSON leaked {private}"
            );
            assert!(!debug.contains(private), "Debug leaked {private}");
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
        assert_eq!(fs::read_dir(&prior).unwrap().count(), 1);
        assert_eq!(fs::read(prior.join("sentinel")).unwrap(), b"prior world");
    }
}

#[test]
fn candidate_check_conflicts_with_every_inspection_selector_and_stage_name() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let bytes = envelope(2, &[recorder(ACTOR, &CLEAN)]);
    fs::write(&source, &bytes).unwrap();
    for selector in [
        "--inner-tags",
        "--recorders",
        "--stage-check",
        "--preserve-check",
        "--typed-check",
    ] {
        for selectors in [
            ["--candidate-check", selector],
            [selector, "--candidate-check"],
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
                .current_dir(root.path())
                .args(["inspect-save", "--source"])
                .arg(&source)
                .args(selectors)
                .output()
                .unwrap();
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
        }
    }
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .current_dir(root.path())
        .args(["inspect-save", "--source"])
        .arg(&source)
        .args([
            "--candidate-check",
            "--expect-prospect-name",
            "secret-prospect.json",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot be used with"));
    let stage = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .current_dir(root.path())
        .args(["inspect-save", "--source"])
        .arg(&source)
        .args([
            "--stage-check",
            "--expect-prospect-name",
            "secret-prospect.json",
        ])
        .output()
        .unwrap();
    assert!(stage.status.success(), "{:?}", stage.stderr);
    assert_eq!(fs::read(&source).unwrap(), bytes);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

fn player_check_members(user_header: &[u8]) -> Vec<u8> {
    player_check_members_for(user_header, [(LINK_PLAYER, 3), (LINK_PLAYER, 5)])
}

fn player_check_members_for<const N: usize>(
    user_header: &[u8],
    roster: [(&str, i32); N],
) -> Vec<u8> {
    let members = roster.map(|(user, slot)| {
        struct_element(&[
            tag("UserID", "StrProperty", user_header, &fstring(user)),
            int_tag("ChrSlot", slot),
        ])
    });
    struct_element(&[
        tag(
            "ProspectID",
            "StrProperty",
            &[0],
            &fstring("PrivateProspect"),
        ),
        struct_array("AssociatedMembers", "AssociatedMemberInfo", &members),
    ])
}

fn player_check_id(slot: i32) -> Vec<u8> {
    player_check_id_with_header(slot, &[0])
}

fn player_check_id_with_header(slot: i32, player_header: &[u8]) -> Vec<u8> {
    player_check_id_for(LINK_PLAYER, slot, player_header)
}

fn player_check_id_for(user: &str, slot: i32, player_header: &[u8]) -> Vec<u8> {
    struct_tag(
        "PlayerCharacterID",
        "PlayerCharacterID",
        &struct_element(&[
            tag("PlayerID", "StrProperty", player_header, &fstring(user)),
            int_tag("ChrSlot", slot),
        ]),
    )
}

fn player_check_save(last_health: Vec<u8>) -> Vec<u8> {
    let info = player_check_members(&[0]);
    let player = player_check_id;
    let controller = |slot| {
        let mut fields = vec![player(slot), int_tag("PlayerRecorderVersion", 1)];
        match slot {
            5 => fields.extend([
                int_tag("AssignedDropshipSpawnUID", 801),
                int_tag("AssignedDropshipUID", 802),
                int_tag("AssignedGravestoneUID", 0),
            ]),
            3 => fields.push(int_tag("AssignedGravestoneUID", -7)),
            // Staging excludes this controller before assignment readback.
            _ => fields.push(tag("AssignedDropshipUID", "UInt32Property", &[0], &[0; 4])),
        }
        recorder_fields("/Script/Icarus.PlayerRecorderComponent", &fields)
    };
    let character = |slot, uid, version, health| {
        recorder_fields(
            CHARACTER,
            &[
                player(slot),
                int_tag("PlayerStateRecorderVersion", version),
                int_tag("IcarusActorGUID", uid),
                health,
                character_inventories(&[link_item(&[])]),
                tag(
                    "FuturePlayerField",
                    "StrProperty",
                    &[0],
                    &fstring("PrivateUnknown"),
                ),
            ],
        )
    };
    let health = || int_tag("Health", 817);
    envelope_with_prospect_info(
        2,
        &[
            controller(5),
            character(3, 701, 0, health()),
            character(3, 702, 1, health()),
            controller(3),
            character(5, 703, 1, health()),
            character(3, 704, 1, last_health),
            recorder_fields(NO_RECORDER, &[]),
            controller(7), // Not an associated member.
        ],
        &info,
        None,
        None,
    )
}

fn player_ordinals(
    players: &icarus_bevy::import_candidate::PreparedPlayerRecords<'_>,
) -> Vec<(Vec<usize>, Vec<usize>)> {
    players
        .roster()
        .into_iter()
        .map(|group| {
            (
                group.controllers.iter().map(|r| r.0).collect(),
                group.characters.iter().map(|r| r.0).collect(),
            )
        })
        .collect()
}

fn roster_record(controller: bool, id: &[u16], slot: i32) -> Vec<u8> {
    let mut encoded = (-i32::try_from(id.len() + 1).unwrap())
        .to_le_bytes()
        .to_vec();
    encoded.extend(id.iter().flat_map(|u| u.to_le_bytes()));
    encoded.extend([0, 0]);
    let player = struct_tag(
        "PlayerCharacterID",
        "PlayerCharacterID",
        &struct_element(&[
            tag("PlayerID", "StrProperty", &[0], &encoded),
            int_tag("ChrSlot", slot),
        ]),
    );
    if controller {
        recorder_fields(
            "/Script/Icarus.PlayerRecorderComponent",
            &[player, int_tag("PlayerRecorderVersion", 1)],
        )
    } else {
        recorder_fields(
            CHARACTER,
            &[player, int_tag("PlayerStateRecorderVersion", 1)],
        )
    }
}

#[test]
fn player_roster_keeps_repeats_and_unmatched_saved_identities() {
    // An inactive prospect permits unmatched records through staging.
    let records = [
        roster_record(false, &units("Éa"), 1),
        roster_record(true, &units("éa"), 1),
        roster_record(false, &[0xd800], 1),
        roster_record(true, &units("ÉA"), 1),
        roster_record(true, &units("Éa"), 1),
        roster_record(true, &[0xd801], 1),
        roster_record(false, &[], -1),
    ];
    let bytes = envelope_with_prospect_info(2, &records, &end(), None, None);
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let players = candidate.prepare_players().unwrap();
    assert_eq!(
        player_ordinals(&players),
        [
            (vec![3, 4], vec![0]),
            (vec![1], vec![]),
            (vec![], vec![2]),
            (vec![5], vec![]),
            (vec![], vec![6]),
        ]
    );
}

fn character_checkpoint() -> (PlayerContext, PlayerCheckpoint) {
    use icarus_bevy::native_players::PlayerInputs;

    let context = PlayerContext::new(
        units("AuthoredLinkProspect"),
        "/Map".into(),
        PlayerInputs {
            authored_gameplay: [1; 32],
            spawn: [2; 32],
            authored_world: [3; 32],
            declaration: [4; 32],
            initial_values: [5; 32],
        },
        vec!["Growth".into()],
    )
    .unwrap();
    let base = PlayerCheckpoint {
        location_cm: [1.5, 2.5, 3.5],
        vitals: CharacterVitals {
            health: 80,
            max_health: 190,
            stamina: 52,
            max_stamina: 70,
            oxygen: 70,
            max_oxygen: 201,
            water: 60,
            max_water: 302,
            food: 50,
            max_food: 403,
            biome_row: 0,
            growth_row: 0,
        },
    };
    (context, base)
}

#[test]
fn character_vitals_require_exact_values_and_complete_baselines() {
    use icarus_bevy::import_candidate::PreparedPlayerRecords;

    let (context, base) = character_checkpoint();
    let candidate = |last| {
        let records = [
            character_with_fields(CHARACTER, 0, vec![int_tag("Health", 0)]),
            character_with_fields(
                CHARACTER,
                1,
                vec![
                    int_tag("Health", 190),
                    int_tag("OxygenLevel", 0),
                    int_tag("WaterLevel", 301),
                    int_tag("FoodLevel", 402),
                ],
            ),
            character_with_fields(CHARACTER, 1, vec![last]),
        ];
        DecodedImportCandidate::decode(&link_prospect(2, &records)[..]).unwrap()
    };
    let input = candidate(int_tag("Health", -1));
    let mut second_base = base;
    second_base.vitals.health = 34;
    let baselines = [(1, base), (2, second_base)];
    for players in [
        input.prepare_players().unwrap(),
        PreparedPlayerRecords::from_preserved(input.preserved()).unwrap(),
    ] {
        let prepared = players
            .prepare_character_vitals(&context, &baselines)
            .unwrap();
        let [first, second] = prepared.as_slice() else {
            panic!("expected two characters")
        };
        assert_eq!((first.recorder_index, second.recorder_index), (1, 2));
        assert_eq!(first.checkpoint.location_cm, base.location_cm);
        assert_eq!(
            first.checkpoint.vitals,
            CharacterVitals {
                health: 190,
                oxygen: 0,
                water: 301,
                food: 402,
                ..base.vitals
            }
        );
        assert!(second.checkpoint == second_base);
        assert_eq!(second.saved.state.health, Some(-1));
        assert_eq!(second.saved.state.oxygen_level, None);
    }

    let players = input.prepare_players().unwrap();
    let refuses = |rows: &[_]| players.prepare_character_vitals(&context, rows).is_err();
    assert!(refuses(&baselines[..1]));
    assert!(refuses(&[(1, base), (1, base)]));
    let mut invalid = base;
    invalid.vitals.health = 191; // A saved replacement must not hide an invalid baseline.
    assert!(refuses(&[(1, invalid), (2, base)]));
    invalid = base;
    invalid.vitals.growth_row = 1;
    assert!(refuses(&[(1, base), (2, invalid)]));
    for last in [
        tag("bIsAlive", "BoolProperty", &[0, 0], &[]),
        int_tag("Health", 0),
        int_tag("OxygenLevel", -2),
        int_tag("WaterLevel", 303),
    ] {
        let input = candidate(last);
        let players = input.prepare_players().unwrap();
        assert!(
            players
                .prepare_character_vitals(&context, &baselines)
                .is_err()
        );
    }
}

#[test]
fn player_assignments_require_the_exact_source_ordinals_slots_and_distinct_keys() {
    use icarus_bevy::{import_candidate::PlayerAssignment, native_players::PlayerKey};

    let (context, baseline) = character_checkpoint();
    let release = row_profile().pin;
    let candidate = |food| {
        let records = [
            character_with_fields(CHARACTER, 1, vec![]),
            character_with_fields(CHARACTER, 0, vec![]),
            character_with_fields(CHARACTER, 1, vec![int_tag("FoodLevel", food)]),
        ];
        DecodedImportCandidate::decode(&link_prospect(2, &records)[..]).unwrap()
    };
    let input = candidate(402);
    let players = input.prepare_players().unwrap();
    let digest = input.preserved().encoded_sha256();
    let assign = |recorder_index, account, slot| PlayerAssignment {
        recorder_index,
        key: PlayerKey::new(account, slot).unwrap(),
        baseline,
    };
    let a = assign(0, 1, 3);
    let b = assign(2, 2, 3);
    let accepts = |hash, rows: &[_]| {
        players
            .prepare_player_checkpoints(hash, &context, &release, rows)
            .is_ok()
    };
    assert!(!accepts(
        candidate(401).preserved().encoded_sha256(),
        &[a, b]
    ));
    assert!(!accepts(digest, &[a]));
    assert!(!accepts(digest, &[a, b, b]));
    assert!(!accepts(digest, &[b, a]));
    assert!(!accepts(digest, &[a, assign(1, 2, 3)]));
    assert!(!accepts(digest, &[a, assign(2, 1, 3)]));
    assert!(!accepts(digest, &[a, assign(2, 2, 4)]));
    let mut invalid = b;
    invalid.baseline.vitals.growth_row = 1;
    assert!(!accepts(digest, &[a, invalid]));
    assert!(accepts(digest, &[a, b]));
}

fn offline_player_config(root: &Path) -> icarus_bevy::config::ServerConfig {
    use icarus_bevy::{
        authored_world_bootstrap::AuthoredWorldBootstrap,
        config::{NetworkConfig, PlayerPersistenceConfig, ServerConfig},
        gameplay_profile::{FreshPlayerValues, fresh_player_profile_from_catalog},
        network,
    };

    let state = root.join("state");
    let profile = row_profile();
    pak_writer::install_rows_without_pak(&state, &pak_writer::fresh_join_pak(), &profile.pin)
        .unwrap();
    let recipe = fresh_player_profile_from_catalog(
        &network::installed_row_catalog(&state, &profile).unwrap(),
        &FreshPlayerValues {
            max_food: 403,
            ..Default::default()
        },
    )
    .unwrap();
    let gameplay = root.join("gameplay.json");
    fs::write(&gameplay, serde_json::to_vec(&recipe).unwrap()).unwrap();
    ServerConfig {
        data_dir: state,
        network: NetworkConfig {
            enabled: false,
            installed_row_catalog: true,
            release_profile: Some(import_release_path().to_owned()),
            authored_gameplay: Some(gameplay),
            authored_world: Some(AuthoredWorldBootstrap {
                seed: 42,
                seed_initialised: true,
                flod_tile_count: 0,
                clock: None,
            }),
            player_persistence: Some(PlayerPersistenceConfig {
                prospect_id: "AuthoredLinkProspect".into(),
                map_url: "/Authored/Maps/Workshop".into(),
                prospect_row: "AuthoredWorkshop".into(),
                difficulty: 2,
            }),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn prepared_vitals_survive_store_reopen_and_only_the_active_player_consumes_food() {
    use icarus_bevy::{
        import_candidate::{CharacterPlacement, PlayerAssignment, PreparedPlayerRecords},
        native_player_runtime::{ConsumptionRates, PlayerRegistry, consume_player_vitals},
        native_players::PlayerKey,
        network,
        persistence::SnapshotStore,
        simulation::{SNAPSHOT_SCHEMA_PLAYERS, WorldSnapshot, build_app, capture},
    };

    // Use the offline runner's real player context. Only authored row
    // identities and gameplay remain when the child processes start.
    let dir = TempDir::new().unwrap();
    let config = offline_player_config(dir.path());
    let path = dir.path().join("server.toml");
    fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let (session, prepared) = network::prepare_cli_run_in_data_dir(
        &config.network,
        network::peer_lab_config(&config.network),
        config.tick_hz,
        &config.data_dir,
    )
    .unwrap();
    assert!(session.is_none());
    let inputs = prepared.unwrap();
    let base = PlayerCheckpoint {
        location_cm: [123.456_789_012_345_67, 2.5, 3.5],
        vitals: inputs.initial_vitals,
    };
    let source = TempDir::new().unwrap();
    let positions = [[0.1_f32, -0.0, 7.5], [-8.25, 16., 3.]];
    let location = |i: usize| struct_tag("Location", "Vector", &floats(&positions[i]));
    let bytes = link_prospect(
        2,
        &[
            character_with_fields(CHARACTER, 1, vec![int_tag("FoodLevel", 402), location(0)]),
            character_with_fields(CHARACTER, 0, vec![int_tag("Health", 0)]),
            character_with_fields(CHARACTER, 1, vec![int_tag("Health", 34), location(1)]),
        ],
    );
    let preserved = character_inventory::preserve_store(source.path(), &bytes);
    let original = store_files(&preserved);
    let section = SnapshotStore::open_existing(&preserved)
        .unwrap()
        .load_current()
        .unwrap()
        .snapshot
        .preserved_prospect
        .unwrap();
    let saved = PreparedPlayerRecords::from_preserved(&section).unwrap();
    assert_eq!(saved.dropped_characters(), &[1]);
    let other = PlayerCheckpoint {
        location_cm: [10., 20., 30.],
        ..base
    };
    // Both records have the same saved identity. The fixture supplies independent
    // keys by original ordinal. No account is inferred from the preserved input.
    let first = PlayerKey::new(22, 3).unwrap();
    let second = PlayerKey::new(11, 3).unwrap();
    let start = |snapshot: &WorldSnapshot| {
        let mut app = build_app(&config, snapshot).unwrap();
        network::install_player_registry(app.world_mut(), Some(&inputs), &config.network).unwrap();
        app
    };
    let (mut active, idle) = {
        let assignments = [
            PlayerAssignment {
                recorder_index: 0,
                key: first,
                baseline: base,
            },
            PlayerAssignment {
                recorder_index: 2,
                key: second,
                baseline: other,
            },
        ];
        let prepare = |rows| {
            saved.prepare_player_checkpoints_with_placement(
                section.encoded_sha256(),
                &inputs.context,
                &inputs.release,
                rows,
                CharacterPlacement::SavedLocationCm,
            )
        };
        // A valid saved position must not hide an invalid baseline.
        let mut invalid = assignments;
        invalid[1].baseline.location_cm[2] = f64::NAN;
        assert!(prepare(&invalid).is_err());
        let prepared = prepare(&assignments).unwrap();
        assert!(std::ptr::eq(prepared.source(), &*section));
        assert!(std::ptr::eq(prepared.assignments(), &assignments[..]));
        let players = prepared.snapshot();
        assert_eq!(players.len(), 2);
        let active = players.projection(first).unwrap();
        let idle = players.projection(second).unwrap();
        assert_eq!((active.player_id, idle.player_id), (1, 2));
        assert_eq!((active.revision, idle.revision), (1, 1));
        let snapshot = WorldSnapshot {
            schema_version: SNAPSHOT_SCHEMA_PLAYERS,
            native_players: Some(players.clone()),
            ..Default::default()
        };
        let mut expected = base;
        expected.location_cm = positions[0].map(f64::from);
        expected.vitals.food = 402;
        assert_eq!(active.checkpoint, expected);
        expected = other;
        expected.location_cm = positions[1].map(f64::from);
        expected.vitals.health = 34;
        assert_eq!(idle.checkpoint, expected);
        let mut store = SnapshotStore::open(&config.data_dir).unwrap();
        assert_eq!(store.save_new(&snapshot).unwrap().generation, 1);
        (active, idle)
    };
    drop(section);

    let restart = |generation, tick, recovered| {
        let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--config")
            .arg(&path)
            .args(["--compressed", "--max-ticks", "3"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let fallback = output.stderr.split(|&b| b == b'\n').any(|line| {
            serde_json::from_slice::<Value>(line)
                .is_ok_and(|msg| msg["event"] == "recovered_previous_generation")
        });
        assert_eq!(fallback, recovered);
        let store = SnapshotStore::open_existing(&config.data_dir).unwrap();
        let mut loaded = store.load_current().unwrap();
        assert_eq!(loaded.selected_generation, generation);
        assert_eq!(loaded.snapshot.tick, tick);
        assert_eq!(loaded.snapshot.schema_version, SNAPSHOT_SCHEMA_PLAYERS);
        assert!(loaded.snapshot.preserved_prospect.is_none());
        network::open_player_snapshot(&mut loaded.snapshot, Some(&inputs)).unwrap();
        (store, start(&loaded.snapshot))
    };
    {
        let (mut store, mut app) = restart(2, 3, false);
        {
            let mut players = app.world_mut().resource_mut::<PlayerRegistry>();
            assert_eq!(players.reserve(first, 1, base).unwrap(), active);
            assert_eq!(players.reserve(second, 2, base).unwrap(), idle);
            players.activate(1).unwrap();
        }
        let rates = ConsumptionRates::new(0, 0, 1).unwrap();
        assert_eq!(consume_player_vitals(app.world_mut(), rates).unwrap(), 1);
        let snapshot = capture(app.world_mut()).unwrap();
        assert_eq!(store.save(&snapshot).unwrap().generation, 3);
    }
    active.revision += 1;
    active.checkpoint.vitals.food -= 1;
    for (generation, recovered) in [(4, false), (5, true)] {
        if recovered {
            // Generation 3 already contains the edit at tick 3. Recovering it
            // and running three ticks must reproduce the clean restart.
            fs::write(config.data_dir.join("snapshot-4.json"), b"partial").unwrap();
        }
        let (_store, mut app) = restart(generation, 6, recovered);
        let mut players = app.world_mut().resource_mut::<PlayerRegistry>();
        assert_eq!(players.reserve(second, 1, base).unwrap(), idle);
        let restored = players.reserve(first, 2, base).unwrap();
        assert_eq!(restored, active);
        assert_eq!(
            restored.checkpoint.location_cm[1].to_bits(),
            (-0.0_f64).to_bits()
        );
        let next = players
            .reserve(PlayerKey::new(33, 3).unwrap(), 3, base)
            .unwrap();
        assert_eq!(next.player_id, 3);
    }
    assert_eq!(store_files(&preserved), original);
}

#[test]
fn prepared_players_keep_source_order_and_reopen_without_the_envelope() {
    use icarus_bevy::{import_candidate::PreparedPlayerRecords, persistence::SnapshotStore};

    let bytes = player_check_save(int_tag("Health", 817));
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let players = candidate.prepare_players().unwrap();
    assert!(std::ptr::eq(players.source(), candidate.preserved()));
    assert_eq!(players.dropped_controllers(), &[7]);
    assert_eq!(players.dropped_characters(), &[1]);
    assert_eq!(
        players
            .controllers()
            .iter()
            .map(|(i, p)| (*i, p.chr_slot))
            .collect::<Vec<_>>(),
        [(0, 5), (3, 3)]
    );
    assert_eq!(
        players
            .characters()
            .iter()
            .map(|(i, p)| (*i, p.chr_slot, p.icarus_uid))
            .collect::<Vec<_>>(),
        [(2, 3, 702), (4, 5, 703), (5, 3, 704)]
    );
    let first = &players.characters()[0].1;
    assert_eq!(first.state.health, Some(817));
    assert_eq!(first.inventories[0].items.len(), 1);

    let dir = TempDir::new().unwrap();
    let source = dir.path().join("save.json");
    let world = dir.path().join("world");
    fs::write(&source, &bytes).unwrap();
    let saved = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .current_dir(dir.path())
        .args(["preserve-save", "--source"])
        .arg(&source)
        .arg("--data-dir")
        .arg(&world)
        .output()
        .unwrap();
    assert!(saved.status.success());
    assert_eq!(fs::read(&source).unwrap(), bytes);
    fs::remove_file(&source).unwrap();
    let loaded = SnapshotStore::open_existing(&world)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    let section = loaded.snapshot.preserved_prospect.unwrap();
    let restored = DecodedImportCandidate::from_preserved(section.clone()).unwrap();
    assert!(std::ptr::eq(restored.preserved(), section.as_ref()));
    assert_eq!(restored.payload(), candidate.payload());
    // The store framed the records that the direct candidate preserved opaquely.
    assert_ne!(
        section.encoded_sha256(),
        candidate.preserved().encoded_sha256()
    );
    assert_eq!(
        restored.owned_bytes() - section.held_bytes(),
        candidate.owned_bytes() - candidate.preserved().held_bytes()
    );
    assert!(restored.envelope().is_none());
    let report = |input: &DecodedImportCandidate| {
        serde_json::to_value(plan_decoded_import(input, &ContentCatalog::empty()).unwrap()).unwrap()
    };
    let mut expected = report(&candidate);
    assert!(expected["envelope"].is_object());
    expected.as_object_mut().unwrap().remove("envelope");
    assert_eq!(report(&restored), expected);

    let reopened = PreparedPlayerRecords::from_preserved(&section).unwrap();
    assert_eq!(
        reopened
            .source()
            .decode()
            .unwrap()
            .to_inner_payload()
            .unwrap(),
        candidate.payload()
    );
    assert_eq!(reopened.controllers(), players.controllers());
    assert!(reopened.controller_assignments() == players.controller_assignments());
    let [(0, first), (3, second)] = reopened.controller_assignments() else {
        panic!("expected assignments at retained controller indices");
    };
    assert_eq!(first.dropship_spawn_uid, Some(801));
    assert_eq!(first.dropship_uid, Some(802));
    assert_eq!(first.gravestone_uid, Some(0));
    assert_eq!(second.dropship_spawn_uid, None);
    assert_eq!(second.dropship_uid, None);
    assert_eq!(second.gravestone_uid, Some(-7));
    assert_eq!(reopened.characters(), players.characters());
    assert_eq!(
        reopened.dropped_controllers(),
        players.dropped_controllers()
    );
    assert_eq!(reopened.dropped_characters(), players.dropped_characters());
    assert_eq!(
        player_ordinals(&reopened),
        [(vec![0], vec![4]), (vec![3], vec![2, 5])]
    );
}

#[test]
fn malformed_controller_assignment_refuses_preparation_but_keeps_history_identities() {
    let controller = |link| {
        recorder_fields(
            "/Script/Icarus.PlayerRecorderComponent",
            &[int_tag("PlayerRecorderVersion", 1), link],
        )
    };
    for (bad, expected, field) in [
        (
            tag("AssignedDropshipUID", "UInt32Property", &[0], &[0; 4]),
            json!({"blocker":"unexpected_controller_field_types","fields":1}),
            "controller.dropship",
        ),
        (
            tag("AssignedDropshipUID", "IntProperty", &[0], &[1, 2]),
            json!({"blocker":"uninterpreted_values","leaves":1}),
            "recorder.value",
        ),
    ] {
        let records = [
            controller(int_tag("AssignedDropshipUID", 11)),
            controller(bad),
        ];
        let bytes = envelope_with_prospect_info(2, &records, &end(), None, None);
        let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
        let history =
            icarus_bevy::prospect::saved_players_from_payload(candidate.payload()).unwrap();
        assert_eq!(history.controllers.unwrap().len(), 2);
        assert!(candidate.prepare_players().is_err());
        let report = plan_decoded_import(&candidate, &ContentCatalog::empty()).unwrap();
        assert_eq!(json!(report.blockers), json!([expected]));
        let [issue] = report.issues.issues.as_slice() else {
            panic!("expected one assignment issue");
        };
        assert_eq!((issue.recorder_index, issue.field), (Some(1), field));
    }
}

#[test]
fn controller_assignments_are_checked_only_on_retained_top_level_fields() {
    let controller = |version, links: Vec<Vec<u8>>| {
        let mut fields = vec![int_tag("PlayerRecorderVersion", version)];
        fields.extend(links);
        recorder_fields("/Script/Icarus.PlayerRecorderComponent", &fields)
    };
    let wrong = || name_field("AssignedDropshipSpawnUID", ROW);
    let records = [
        controller(0, vec![wrong()]),
        controller(
            1,
            vec![
                int_tag("AssignedDropshipSpawnUID", -2),
                int_tag("AssignedGravestoneUID", 0),
                tag("assignedDropshipUID", "UInt32Property", &[0], &[0; 4]),
                struct_tag(
                    "Other",
                    "PlayerCharacterID",
                    &struct_element(&[tag("AssignedDropshipUID", "UInt32Property", &[0], &[0; 4])]),
                ),
            ],
        ),
        controller(
            1,
            vec![
                wrong(),
                tag("AssignedGravestoneUID", "StrProperty", &[0], &fstring(PATH)),
                struct_tag("AssignedDropshipUID", "OtherLayout", &[1, 2]),
            ],
        ),
    ];
    let bytes = envelope_with_prospect_info(2, &records, &end(), None, None);
    let report = plan_import(bytes.as_slice(), &ContentCatalog::empty()).unwrap();
    assert_eq!(
        json!(report.blockers),
        json!([
            {"blocker":"uninterpreted_values","leaves":1},
            {"blocker":"unexpected_controller_field_types","fields":3}
        ])
    );
    assert_eq!(report.content.unmapped_references, 0);
    let issues = &report.issues.issues;
    assert_eq!(issues[0].field, "recorder.value");
    assert_eq!(issues[1].field, "controller.dropship_spawn");
    assert_eq!(issues[2].field, "controller.gravestone");
    assert_eq!(issues[3].field, "controller.dropship");
    assert!(issues[1..4].iter().all(|i| i.recorder_index == Some(2)
        && i.category == ImportIssueCategory::UnexpectedControllerFieldType));
}

#[test]
fn player_check_reports_counts_or_refuses_both_lists_without_writing() {
    let bytes = player_check_save(int_tag("Health", 817));
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("save.json");
    fs::write(&source, &bytes).unwrap();
    let inspect = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .current_dir(dir.path())
            .args(["inspect-save", "--player-check", "--source"])
            .arg(&source)
            .args(extra)
            .output()
            .unwrap()
    };
    let output = inspect(&[]);
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({
            "validation": "player_readback_only", "controllers": 2, "characters": 3,
            "dropped_controllers": 1, "dropped_characters": 1,
            "roster": {
                "identities": 2, "controller_only": 0, "character_only": 0,
                "multiple_controllers": 0, "multiple_characters": 1
            },
            "world_imported": false, "gameplay_ready": false
        })
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(fs::read(&source).unwrap(), bytes);

    // Staging accepts the later character, but its health cannot be read.
    let bad = player_check_save(tag("Health", "StrProperty", &[0], &fstring("PrivateValue")));
    let candidate = DecodedImportCandidate::decode(&bad[..]).unwrap();
    assert!(candidate.prepare_players().is_err());
    fs::write(&source, &bad).unwrap();
    let rejected = inspect(&[]);
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&rejected.stderr).unwrap()["error"],
        "player preparation failed"
    );
    assert_eq!(fs::read(&source).unwrap(), bad);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

    for arg in ["PrivateFilename.json", "--candidate-check"] {
        let output = inspect(&[arg]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stderr).unwrap(),
            json!({"event": "fatal", "error": "invalid player check arguments"})
        );
    }

    // Dropped recorders can exhaust candidate typing without affecting player readback.
    let (_, pair) = dropped_budget_sources(2, NO_RECORDER);
    fs::write(&source, &pair).unwrap();
    let output = inspect(&[]);
    assert!(output.status.success());
    let counts: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(counts["characters"], 0);
    assert_eq!(counts["controllers"], 0);
    assert_eq!(counts["dropped_characters"], 0);
    assert_eq!(counts["dropped_controllers"], 0);
    assert_eq!(fs::read(&source).unwrap(), pair);
}

#[test]
fn version_zero_counts_dropped_players_without_reading_their_state() {
    let bytes = envelope(
        0,
        &[
            recorder_fields(
                CHARACTER,
                &[tag("Health", "StrProperty", &[0], &fstring("Private"))],
            ),
            recorder_fields("/Script/Icarus.PlayerRecorderComponent", &[]),
            recorder_fields("/Script/Icarus.PlayerStateRecorderComponentExtra", &[]),
            recorder_fields(CHARACTER, &[]),
        ],
    );
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let players = candidate.prepare_players().unwrap();
    assert_eq!(players.dropped_characters(), &[0, 3]);
    assert_eq!(players.dropped_controllers(), &[1]);
    assert!(players.roster().is_empty());
}

#[test]
fn preserved_candidates_charge_the_section_and_repeat_staging_and_typing() {
    let preserve = |bytes: Vec<u8>| {
        std::sync::Arc::new(
            icarus_bevy::prospect::preserve(bytes.as_slice(), Default::default())
                .unwrap()
                .preserved,
        )
    };
    let record = recorder(NO_RECORDER, &CLEAN);
    let section = preserve(envelope(2, std::slice::from_ref(&record)));
    let input = DecodedImportCandidate::from_preserved(section.clone()).unwrap();
    assert_eq!(input.recorder_bytes(0).unwrap(), record);
    assert!(!input.recorders()[0].decision().retained);
    let exact = input.required_decode_limits();
    let decode =
        |limits| DecodedImportCandidate::from_preserved_with_limits(section.clone(), limits);
    decode(exact).unwrap();
    assert!(
        decode(CandidateLimits {
            owned_bytes: exact.owned_bytes - 1,
            ..exact
        })
        .is_err()
    );
    assert!(
        decode(CandidateLimits {
            typed_elements: exact.typed_elements - 1,
            ..exact
        })
        .is_err()
    );

    // Opaque preservation alone does not establish a valid recorder body.
    let bad = preserve(envelope(2, &[recorder_bytes(ACTOR, &[1, 2, 3])]));
    assert!(DecodedImportCandidate::from_preserved(bad).is_err());
}

#[test]
fn candidate_check_rejects_schema_and_default_budget_failures_without_writing() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("PrivateSource.json");
    let (_, over_budget) = dropped_budget_sources(0, "/Script/Icarus.Unregistered");
    // Invalid recorder schema must fail even though the envelope is valid.
    let bad_schema = envelope(2, &[recorder_bytes(ACTOR, &[1, 2, 3])]);
    for (bytes, message) in [
        (bad_schema, "invalid staged recorder base component"),
        (over_budget, "typed allocation budget exceeded"),
    ] {
        fs::write(&source, &bytes).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .current_dir(root.path())
            .args(["inspect-save", "--candidate-check", "--source"])
            .arg(&source)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(message), "{error}");
        for private in ["Private", "Unregistered", root.path().to_str().unwrap()] {
            assert!(!error.contains(private), "error leaked {private}");
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }
}

#[test]
fn effective_prospect_key_resolves_only_as_a_data_row_without_leaking() {
    let key = "SecretProspectRow";
    let body = [end(), vec![0; 4]].concat();
    let source = envelope_with_prospect_keys(2, &[recorder_bytes(ACTOR, &body)], Some(key), None);
    for role in [None, Some("actor_class"), Some("data_row")] {
        let catalog = role.map_or_else(ContentCatalog::empty, |role| {
            ContentCatalog::parse(&format!("format = 1\n[references]\n{role} = [\"{key}\"]\n"))
                .unwrap()
        });
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        let mapped = role == Some("data_row");
        assert_eq!(plan.content.name_references, 0);
        assert_eq!(plan.content.path_references, 0);
        assert_eq!(plan.content.distinct, 1);
        assert_eq!(plan.content.mapped_distinct, usize::from(mapped));
        assert_eq!(
            plan.content.roles[&ContentRole::DataRow],
            RoleCount {
                references: 1,
                distinct: 1,
                unmapped_distinct: usize::from(!mapped),
                unmapped_references: usize::from(!mapped),
            }
        );
        assert_eq!(
            plan.classes
                .values()
                .map(|class| class.unmapped_references)
                .sum::<usize>(),
            0
        );
        assert_eq!(plan.importable, mapped);
        assert!(!plan.world_imported);
        assert_eq!(
            plan.blockers,
            if mapped {
                vec![]
            } else {
                vec![ImportBlocker::UnmappedContent {
                    distinct: 1,
                    references: 1,
                }]
            }
        );
        assert!(!serde_json::to_string(&plan).unwrap().contains(key));
        assert!(!format!("{plan:?}").contains(key));
    }
}

#[test]
fn prospect_key_resolution_uses_staged_migration_precedence() {
    let body = [end(), vec![0; 4]].concat();
    for (version, nested, legacy, effective) in [
        (
            1,
            Some("SecretNested"),
            Some("SecretLegacy"),
            Some("SecretLegacy"),
        ),
        (1, Some("SecretNested"), None, Some("SecretNested")),
        (1, Some("SecretNested"), Some(""), None),
        (
            2,
            Some("SecretNested"),
            Some("SecretLegacy"),
            Some("SecretNested"),
        ),
        (2, None, Some("SecretLegacy"), None),
        (0, Some("SecretNested"), Some("SecretLegacy"), None),
    ] {
        let source =
            envelope_with_prospect_keys(version, &[recorder_bytes(ACTOR, &body)], nested, legacy);
        let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
        assert_eq!(plan.staged.has_prospect_dt_key, effective.is_some());
        assert_eq!(plan.content.distinct, usize::from(effective.is_some()));
        assert_eq!(plan.content.name_references, 0);
        if version == 0 {
            assert_eq!(plan.blockers, vec![ImportBlocker::NoRetainedRecorders]);
        } else {
            let catalog = ContentCatalog::from_references(effective);
            let resolved = plan_import(source.as_slice(), &catalog).unwrap();
            assert!(resolved.blockers.is_empty(), "{version}: {resolved:?}");
            assert!(resolved.importable);
        }
    }
}

#[test]
fn root_and_recorder_rows_deduplicate_but_keep_occurrence_counts() {
    let body = [
        tag("ItemStaticData", "NameProperty", &[0], &fstring(ROW)),
        end(),
        vec![0; 4],
    ]
    .concat();
    let source = envelope_with_prospect_keys(2, &[recorder_bytes(ACTOR, &body)], Some(ROW), None);
    let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
    assert_eq!(plan.content.name_references, 1);
    assert_eq!(plan.content.distinct, 1);
    assert_eq!(plan.content.unmapped_references, 2);
    assert_eq!(
        plan.content.roles[&ContentRole::DataRow],
        RoleCount {
            references: 2,
            distinct: 1,
            unmapped_distinct: 1,
            unmapped_references: 2,
        }
    );
    assert_eq!(
        plan.classes
            .values()
            .map(|class| class.unmapped_references)
            .sum::<usize>(),
        1
    );
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnmappedContent {
            distinct: 1,
            references: 2,
        }]
    );
    let catalog = ContentCatalog::parse(&format!(
        "format = 1\n[references]\ndata_row = [\"{ROW}\"]\n"
    ))
    .unwrap();
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(plan.content.mapped_distinct, 1);
    assert_eq!(plan.content.roles[&ContentRole::DataRow].references, 2);
    assert!(plan.importable);
}

#[test]
fn classified_strings_without_package_prefixes_resolve_only_in_their_role() {
    for (property, role, catalog_role, wrong_role) in [
        (
            "ItemStaticData",
            ContentRole::DataRow,
            "data_row",
            "actor_path",
        ),
        (
            "ActorPathName",
            ContentRole::ActorPath,
            "actor_path",
            "data_row",
        ),
    ] {
        let source = string_reference_source(&[tag(property, "StrProperty", &[0], &fstring(ROW))]);
        for catalog in [
            ContentCatalog::empty(),
            ContentCatalog::parse(&format!(
                "format = 1\n[references]\n{wrong_role} = [\"{ROW}\"]\n"
            ))
            .unwrap(),
        ] {
            let plan = plan_import(source.as_slice(), &catalog).unwrap();
            assert_eq!(plan.recorders.typed, 1);
            assert_eq!(plan.content.name_references, 0);
            assert_eq!(plan.content.path_references, 0);
            assert_eq!(plan.content.roles[&role].references, 1);
            assert_eq!(plan.content.roles[&role].unmapped_distinct, 1);
            assert_eq!(
                plan.blockers,
                vec![ImportBlocker::UnmappedContent {
                    distinct: 1,
                    references: 1,
                }]
            );
            assert!(!plan.importable);
        }
        let catalog = ContentCatalog::parse(&format!(
            "format = 1\n[references]\n{catalog_role} = [\"{ROW}\"]\n"
        ))
        .unwrap();
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(plan.content.mapped_distinct, 1);
        assert_eq!(plan.content.roles[&role].unmapped_distinct, 0);
        assert!(plan.blockers.is_empty());
        assert!(plan.importable);
        assert!(!plan.world_imported);
    }
}

#[test]
fn free_text_and_empty_or_none_strings_are_not_references() {
    let mut fields = vec![("Label", ROW)];
    for property in ["ItemStaticData", "ActorPathName", "Label"] {
        for value in ["", "None"] {
            fields.push((property, value));
        }
    }
    for (property, value) in fields {
        let source =
            string_reference_source(&[tag(property, "StrProperty", &[0], &fstring(value))]);
        let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
        assert_eq!(plan.recorders.typed, 1);
        assert_eq!(plan.content.name_references, 0);
        assert_eq!(plan.content.path_references, 0);
        assert_eq!(plan.content.distinct, 0);
        assert!(plan.content.roles.is_empty());
        assert!(plan.blockers.is_empty(), "{property}={value:?}: {plan:?}");
        assert!(plan.importable);
    }
}

#[test]
fn nested_classified_string_arrays_collect_references_and_skip_sentinels() {
    let source = string_reference_source(&[struct_tag(
        "Record",
        "GameModeRecord",
        &[
            tag(
                "SessionFlagRecords",
                "ArrayProperty",
                &[fstring("StrProperty"), vec![0]].concat(),
                &[
                    4_i32.to_le_bytes().to_vec(),
                    fstring(ROW),
                    fstring(ROW),
                    fstring(""),
                    fstring("None"),
                ]
                .concat(),
            ),
            end(),
        ]
        .concat(),
    )]);
    let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
    assert_eq!(plan.recorders.typed, 1);
    assert_eq!(plan.recorders.uninterpreted_leaves, 0, "{plan:?}");
    assert_eq!(plan.content.path_references, 0);
    assert_eq!(
        plan.content.roles[&ContentRole::DataRow],
        RoleCount {
            references: 2,
            distinct: 1,
            unmapped_distinct: 1,
            unmapped_references: 2,
        }
    );
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnmappedContent {
            distinct: 1,
            references: 2,
        }]
    );
    let catalog = ContentCatalog::parse(&format!(
        "format = 1\n[references]\ndata_row = [\"{ROW}\"]\n"
    ))
    .unwrap();
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert!(plan.blockers.is_empty());
    assert!(plan.importable);
}

#[test]
fn a_catalog_resolves_each_reference_only_in_the_roles_it_lists() {
    let source = envelope(2, &[recorder(ACTOR, &CLEAN)]);
    // The row name is the actor class and the item's static data row; the
    // catalog lists it as an actor class only.
    let catalog = ContentCatalog::parse(&clean_catalog("")).unwrap();
    assert_eq!(catalog.len(), 5);
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(plan.catalog_references, 5);
    assert_eq!(
        plan.content.roles[&ContentRole::ActorClass].unmapped_distinct,
        0
    );
    assert_eq!(
        plan.content.roles[&ContentRole::DataRow].unmapped_distinct,
        1
    );
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnmappedContent {
            distinct: 1,
            references: 1
        }]
    );
    let catalog =
        ContentCatalog::parse(&clean_catalog(&format!("data_row = [\"{ROW}\"]\n"))).unwrap();
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert!(plan.importable);
}

#[test]
fn malformed_catalogs_fail_without_naming_their_references() {
    for (text, expected) in [
        ("format = 3\n", "unsupported content catalog format"),
        (
            "format = 1\n[references]\ninstance_name = [\"SecretObject\"]\n",
            "invalid content catalog",
        ),
        (
            "format = 1\n[references]\ndata_row = [\"SecretRow\", \"SecretRow\"]\n",
            "lists a reference twice",
        ),
        (
            "format = 1\n[references]\ndata_row = [\"\"]\n",
            "reference must be",
        ),
        (
            "format = 1\n[references]\ndata_row = [\"SecretRow\"\n",
            "invalid content catalog",
        ),
        (
            "format = 1\nSecretKey = 1\n",
            "invalid content catalog near line 2",
        ),
    ] {
        let error = format!("{:#}", ContentCatalog::parse(text).unwrap_err());
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("Secret"), "{error}");
    }
    let long = "x".repeat(1_025);
    let error = ContentCatalog::parse(&format!(
        "format = 1\n[references]\ndata_row = [\"{long}\"]\n"
    ))
    .unwrap_err();
    assert!(format!("{error:#}").contains("reference must be"));
}

#[test]
fn catalog_files_must_be_small_regular_files() {
    let root = TempDir::new().unwrap();
    let error = ContentCatalog::load(root.path()).unwrap_err();
    assert!(format!("{error:#}").contains("regular file"), "{error:#}");
    let fifo = root.path().join("catalog.fifo");
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .unwrap();
    let error = ContentCatalog::load(&fifo).unwrap_err();
    assert!(format!("{error:#}").contains("regular file"), "{error:#}");
    let large = root.path().join("large.toml");
    let file = fs::File::create(&large).unwrap();
    file.set_len(icarus_bevy::import_plan::MAX_CATALOG_BYTES + 1)
        .unwrap();
    let error = ContentCatalog::load(&large).unwrap_err();
    assert!(format!("{error:#}").contains("4 MiB"), "{error:#}");
}

fn store_files(world: &Path) -> std::collections::BTreeMap<std::ffi::OsString, Vec<u8>> {
    fs::read_dir(world)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), fs::read(entry.path()).unwrap())
        })
        .collect()
}

#[test]
fn snapshot_planning_requires_the_current_preserved_generation_and_never_writes() {
    use icarus_bevy::persistence::SnapshotStore;
    use rustix::fs::inotify;
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let world = root.join("PrivateStore");
    let server = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        cmd.current_dir(root);
        cmd
    };
    let plan = |args: &[&str]| {
        server()
            .args([
                "import-save",
                "--snapshot-dir",
                "PrivateStore",
                "--destination",
                "out/world",
            ])
            .args(args)
            .output()
            .unwrap()
    };
    let refuses = |args: &[&str], message| {
        let output = plan(args);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stderr).unwrap(),
            json!({"event": "fatal", "error": message})
        );
    };
    let dry = &["--dry-run"];
    let failed = "snapshot import planning failed";
    refuses(dry, failed);
    assert!(!world.exists());
    let bytes = envelope(2, &[recorder(ACTOR, &CLEAN)]);
    let source = root.join("source");
    fs::write(&source, &bytes).unwrap();
    assert!(
        server()
            .args([
                "preserve-save",
                "--source",
                "source",
                "--data-dir",
                "PrivateStore"
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::remove_file(source).unwrap();
    let mut store = SnapshotStore::open_existing(&world).unwrap();
    let mut snapshot = store.load().unwrap().unwrap().snapshot;
    snapshot.tick = 17;
    store.save(&snapshot).unwrap();
    refuses(dry, failed);
    drop(store);

    let files = || store_files(&world);
    let before = files();
    refuses(&[], "invalid snapshot plan arguments");
    refuses(
        &["--dry-run", "--source", "PrivateSource"],
        "invalid snapshot plan arguments",
    );
    refuses(&["--dry-run", "--catalog", "PrivateMissing"], failed);
    let catalog = root.join("content.toml");
    fs::write(
        &catalog,
        clean_catalog(&format!("data_row = [\"{ROW}\"]\n")),
    )
    .unwrap();
    for (args, content, pass) in [
        (dry.as_slice(), ContentCatalog::empty(), false),
        (
            &["--dry-run", "--catalog", "content.toml"],
            ContentCatalog::load(&catalog).unwrap(),
            true,
        ),
    ] {
        let mut expected =
            serde_json::to_value(plan_import(&bytes[..], &content).unwrap()).unwrap();
        expected.as_object_mut().unwrap().remove("envelope");
        expected["snapshot"] = json!({"schema_version":3,"generation":2,"tick":17});
        let output = plan(args);
        assert!(output.status.success() && output.stderr.is_empty());
        let actual: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(actual["importable"], pass);
        assert_eq!(actual, expected);
    }
    assert_eq!(files(), before);
    fs::write(world.join("snapshot-2.json"), b"truncated").unwrap();
    let damaged = files();
    // Refusing after the recovery reader has opened the previous generation
    // would still give the same exit status and leave the same files.
    let watch =
        inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(
        &watch,
        world.join("snapshot-1.json"),
        inotify::WatchFlags::OPEN,
    )
    .unwrap();
    let mut buffer = [std::mem::MaybeUninit::uninit(); 512];
    let mut events = inotify::Reader::new(watch, &mut buffer);
    refuses(dry, failed);
    assert!(matches!(events.next(), Err(rustix::io::Errno::WOULDBLOCK)));
    assert!(
        SnapshotStore::open_existing(&world)
            .unwrap()
            .load()
            .unwrap()
            .unwrap()
            .recovered_previous
    );
    assert!(
        events
            .next()
            .unwrap()
            .events()
            .contains(inotify::ReadFlags::OPEN)
    );
    assert_eq!(files(), damaged);
    assert!(!root.join("out").exists());
}

#[test]
fn import_cli_resolves_against_a_catalog_file() {
    let root = TempDir::new().unwrap();
    let path = root.path().join("authored.json");
    fs::write(&path, envelope(2, &[recorder(ACTOR, &CLEAN)])).unwrap();
    let catalog = root.path().join("catalog.toml");
    fs::write(
        &catalog,
        clean_catalog(&format!("data_row = [\"{ROW}\"]\n")),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .args(["import-save", "--dry-run", "--source"])
        .arg(&path)
        .arg("--destination")
        .arg(root.path().join("world"))
        .arg("--catalog")
        .arg(&catalog)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
    // The row name counts once though listed in two roles.
    assert_eq!(plan["catalog_references"], 5);
    assert_eq!(plan["importable"], true);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Secret"));

    fs::write(
        &catalog,
        "format = 1\n[references]\ndata_row = [\"SecretRow\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .args(["import-save", "--dry-run", "--source"])
        .arg(&path)
        .arg("--destination")
        .arg(root.path().join("world"))
        .arg("--catalog")
        .arg(&catalog)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid content catalog"), "{stderr}");
    assert!(!stderr.contains("Secret"), "{stderr}");
}

#[test]
fn import_cli_reports_unresolved_prospect_enums_without_writing_or_disclosing_values() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let catalog = root.path().join("catalog.toml");
    let destination = root.path().join("destination");
    let sentinel = destination.join("sentinel");
    fs::write(
        &catalog,
        clean_catalog(&format!("data_row = [\"{ROW}\"]\n")),
    )
    .unwrap();
    fs::create_dir(&destination).unwrap();
    fs::write(&sentinel, b"prior world").unwrap();

    let run = |dry_run| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .args(["import-save", "--source"])
            .arg(&source)
            .arg("--destination")
            .arg(&destination)
            .arg("--catalog")
            .arg(&catalog);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.success(), dry_run);
        for stream in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(stream);
            assert!(!text.contains("Private"));
            assert!(!text.contains("Secret"));
        }
        assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
        output
    };
    for dry_run in [true, false] {
        let [named, raw] = [
            ("EnumProperty", fstring("PrivateUnknownDifficulty")),
            ("ByteProperty", vec![237]),
        ]
        .map(|(kind, value)| {
            let bytes = difficulty_source(2, kind, &value);
            fs::write(&source, &bytes).unwrap();
            let envelope: Value = serde_json::from_slice(&bytes).unwrap();
            let blob = &envelope["ProspectBlob"];
            let legacy_hash = blob["Hash"].as_str().unwrap();
            let output = run(dry_run);
            let json = if dry_run {
                assert!(output.stderr.is_empty());
                let mut report: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["importable"], false);
                assert_eq!(report["world_imported"], false);
                assert_eq!(report["envelope"]["legacy_sha1_matches"], true);
                assert_eq!(
                    report["blockers"],
                    json!([{"blocker": "unresolved_prospect_info_enums"}])
                );
                // Validate the sizes of each encoding before comparing the reports.
                let metadata = report["envelope"].as_object_mut().unwrap();
                assert_eq!(
                    metadata.remove("compressed_bytes").unwrap(),
                    blob["TotalLength"]
                );
                assert_eq!(
                    metadata.remove("payload_bytes").unwrap(),
                    blob["UncompressedLength"]
                );
                report
            } else {
                assert!(output.stdout.is_empty());
                let fatal: Value = serde_json::from_slice(&output.stderr).unwrap();
                assert_eq!(fatal["event"], "fatal");
                let message = fatal["error"].as_str().unwrap();
                assert!(message.contains(
                    r#"import blocked by [{"blocker":"unresolved_prospect_info_enums"}]"#
                ));
                fatal
            };
            for stream in [&output.stdout, &output.stderr] {
                let text = String::from_utf8_lossy(stream);
                assert!(!text.contains(legacy_hash));
            }
            assert_eq!(fs::read(&source).unwrap(), bytes);
            json
        });
        assert_eq!(named, raw, "CLI JSON differs for --dry-run={dry_run}");
    }

    let enum_tag = |field, kind, type_name, value: &[u8]| {
        tag(field, kind, &[fstring(type_name), vec![0]].concat(), value)
    };
    let member = |value: &str| {
        struct_element(&[
            tag("UserID", "StrProperty", &[0], &fstring("PrivateMemberId")),
            enum_tag(
                "Status",
                "EnumProperty",
                "EProspectLocation",
                &fstring(value),
            ),
        ])
    };
    let info = struct_element(&[
        enum_tag(
            "ProspectState",
            "EnumProperty",
            "EProspectState",
            &fstring("PrivateUnknownState"),
        ),
        enum_tag("Difficulty", "ByteProperty", "EMissionDifficulty", &[237]),
        struct_array(
            "AssociatedMembers",
            "AssociatedMemberInfo",
            &[
                member("PrivateUnknownStatus"),
                struct_element(&[]),
                member("PrivateSecondStatus"),
            ],
        ),
    ]);
    let current_issues = [
        ("root.prospect_info.prospect_state", None),
        ("root.prospect_info.difficulty", None),
        ("root.prospect_info.associated_members.status", Some(0)),
        ("root.prospect_info.associated_members.status", Some(2)),
    ]
    .map(|(field, member_index)| {
        let mut issue =
            json!({"recorder_index": null, "field": field, "category": "unresolved_prospect_info_enums"});
        if let Some(index) = member_index {
            issue["member_index"] = json!(index);
        }
        issue
    });
    for version in [0, 1, 2] {
        let bytes =
            envelope_with_prospect_info(version, &[recorder(ACTOR, &CLEAN)], &info, None, None);
        fs::write(&source, &bytes).unwrap();
        let dry = run(true);
        let fatal = run(false);
        assert!(dry.stderr.is_empty());
        assert!(fatal.stdout.is_empty());
        let dry: Value = serde_json::from_slice(&dry.stdout).unwrap();
        let fatal: Value = serde_json::from_slice(&fatal.stderr).unwrap();
        let (blocker, issues) = if version == 0 {
            (
                "no_retained_recorders",
                json!([{"recorder_index": 0, "field": "recorder", "category": "dropped_recorder"}]),
            )
        } else {
            ("unresolved_prospect_info_enums", json!(current_issues))
        };
        let blockers = json!([{"blocker": blocker}]);
        assert_eq!(dry["blockers"], blockers);
        assert_eq!(dry["importable"], false);
        assert_eq!(dry["world_imported"], false);
        assert_eq!(dry["issues"], json!({"issues": issues, "omitted": 0}));
        assert_eq!(fatal["event"], "fatal");
        assert_eq!(fatal["issues"], dry["issues"]);
        assert!(
            fatal["error"]
                .as_str()
                .unwrap()
                .contains(&blockers.to_string())
        );
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
}

fn import_release_path() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/config/release.toml"))
}

fn row_profile() -> ReleaseProfile {
    ReleaseProfile::load(import_release_path()).unwrap()
}

fn publish_rows(
    root: &TempDir,
    profile: &ReleaseProfile,
    tables: &[(&str, Vec<u8>)],
) -> anyhow::Result<Value> {
    let members: Vec<_> = tables
        .iter()
        .map(|(name, rows)| (*name, rows.as_slice(), true))
        .collect();
    pak_writer::install_rows_without_pak(
        root.path(),
        &pak_writer::write_pak(&members),
        &profile.pin,
    )
}

fn recorder_with_fields(class: &str, fields: &[Vec<u8>]) -> Vec<u8> {
    recorder_bytes(class, &[fields.concat(), end(), vec![0; 4]].concat())
}

fn name_field(field: &str, value: &str) -> Vec<u8> {
    tag(field, "NameProperty", &[0], &fstring(value))
}

fn cosmetic_overrides(inner: &str, names: &[&str]) -> Vec<u8> {
    let mut payload = i32::try_from(names.len()).unwrap().to_le_bytes().to_vec();
    for name in names {
        payload.extend(fstring(name));
    }
    tag(
        COSMETIC_OVERRIDES,
        "ArrayProperty",
        &[fstring(inner), vec![0]].concat(),
        &payload,
    )
}

fn stomach(fields: &[Vec<u8>]) -> Vec<u8> {
    struct_array(
        "StomachContents",
        "StomachContentSaveData",
        &[struct_element(fields)],
    )
}

#[test]
fn cosmetic_item_rows_import_cli_requires_the_ordered_item_table() {
    const ITEM: &str = "PrivateAuthoredCosmetic";

    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let destination = root.path().join("world");
    let sentinel = destination.join("sentinel");
    let catalog = root.path().join("catalog.toml");
    let profile = row_profile();
    let bytes = link_prospect(
        2,
        &[character_with_fields(
            CHARACTER,
            1,
            vec![
                cosmetic_overrides("NameProperty", &[ITEM, ITEM]),
                stomach(&[name_field("FoodRowName", ITEM)]),
            ],
        )],
    );
    fs::write(&source, &bytes).unwrap();
    fs::create_dir(&destination).unwrap();
    fs::write(&sentinel, b"prior world").unwrap();

    let unrelated = TempDir::new_in(root.path()).unwrap();
    publish_rows(
        &unrelated,
        &profile,
        &[("D_Quests.json", pak_writer::table_json(&[ITEM]))],
    )
    .unwrap();
    let installed = TempDir::new_in(root.path()).unwrap();
    let lower = ITEM.to_ascii_lowercase();
    publish_rows(
        &installed,
        &profile,
        &[(
            "D_ItemsStatic.json",
            pak_writer::table_json(&[&lower, "AuthoredOtherItem"]),
        )],
    )
    .unwrap();
    let flat =
        format!("format = 1\n[references]\ndata_row = ['{ITEM}']\nunclassified = ['{ITEM}']\n");
    let authored = format!("{flat}[row_tables]\nD_ItemsStatic = ['{ITEM}', 'AuthoredOtherItem']\n");
    let reversed = format!("{flat}[row_tables]\nD_ItemsStatic = ['AuthoredOtherItem', '{ITEM}']\n");

    for (install, declaration, unmapped, conflicts) in [
        (Some(&unrelated), Some(&flat), 3, 0),
        (None, Some(&authored), 0, 0),
        (Some(&installed), None, 0, 0),
        (Some(&installed), Some(&authored), 0, 0),
        (Some(&installed), Some(&reversed), 3, 3),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .args(["import-save", "--source"])
            .arg(&source)
            .arg("--destination")
            .arg(&destination);
        if let Some(install) = install {
            command
                .arg("--installed-data-dir")
                .arg(install.path())
                .arg("--release-profile")
                .arg(import_release_path());
        }
        if let Some(declaration) = declaration {
            fs::write(&catalog, declaration).unwrap();
            command.arg("--catalog").arg(&catalog);
        }
        let refusal = (unmapped != 0 && conflicts == 0).then(|| command.output().unwrap());
        let output = command.arg("--dry-run").output().unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["recorders"]["typed"], 1, "{report}");
        assert_eq!(report["importable"], unmapped == 0, "{report}");
        assert_eq!(report["world_imported"], false);
        assert_eq!(report["content"]["distinct"], 1);
        assert_eq!(report["content"]["name_references"], 3);
        assert_eq!(report["content"]["unmapped_references"], unmapped);
        assert_eq!(report["content"]["roles"]["data_row"]["references"], 3);
        if let Some(refusal) = refusal {
            assert!(!refusal.status.success());
            let fatal: Value = serde_json::from_slice(&refusal.stderr).unwrap();
            assert_eq!(fatal["issues"], report["issues"]);
            assert!(!String::from_utf8_lossy(&refusal.stderr).contains(ITEM));
        }
        let mut blockers = Vec::new();
        if unmapped > 0 {
            blockers.push(
                json!({"blocker": "unmapped_content", "distinct": 1, "references": unmapped}),
            );
        }
        if conflicts > 0 {
            blockers.push(
                json!({"blocker": "conflicting_recorder_row_tables", "references": conflicts}),
            );
        }
        assert_eq!(report["blockers"], json!(blockers));
        let issues = report["issues"]["issues"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        assert_eq!(issues.len(), unmapped + conflicts);
        for (category, present) in [
            ("unmapped_content", unmapped != 0),
            ("conflicting_recorder_row_table", conflicts != 0),
        ] {
            let fields: Vec<_> = issues
                .iter()
                .filter(|issue| issue["category"] == category)
                .map(|issue| issue["field"].as_str().unwrap())
                .collect();
            if present {
                assert_eq!(
                    fields,
                    [
                        "row.cosmetic_armour_overrides",
                        "row.cosmetic_armour_overrides",
                        "row.stomach_food"
                    ]
                );
            } else {
                assert!(fields.is_empty());
            }
        }
        for stream in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(stream).to_ascii_lowercase();
            for private in [
                ITEM,
                "AuthoredOtherItem",
                COSMETIC_OVERRIDES,
                "FoodRowName",
                CHARACTER,
                LINK_PLAYER,
                "AuthoredLinkProspect",
            ] {
                assert!(!text.contains(&private.to_ascii_lowercase()));
            }
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    }
}

#[test]
fn returning_characters_need_a_positive_saved_uid() {
    let character = |version, id: Option<i32>| {
        let fields = id.map(|id| int_tag("IcarusActorGUID", id));
        player_state_record(CHARACTER, version, fields.into_iter().collect())
    };
    let source = link_prospect(
        2,
        &[
            character(0, None),
            character(1, None),
            character(1, Some(0)),
            character(1, Some(-7)),
            character(1, Some(12)),
        ],
    );
    let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
    assert!(!plan.importable);
    assert_eq!(
        serde_json::to_value(&plan.blockers).unwrap(),
        json!([{"blocker":"invalid_character_actor_guids","recorders":3}])
    );
    assert!(
        plan.issues
            .issues
            .iter()
            .filter(|issue| issue.field == "character.actor_guid")
            .map(|issue| issue.recorder_index)
            .eq([Some(1), Some(2), Some(3)])
    );
}

#[test]
fn character_state_fields_require_the_native_restore_shapes() {
    use icarus_bevy::prospect::saved_player_characters_from_payload;

    let pose = |name, kind| struct_tag(name, kind, &floats(&[1.0, 2.0, 3.0]));
    let flag = |name| tag(name, "BoolProperty", &[1, 0], &[]);
    let mut valid = vec![
        pose("Location", "Vector"),
        pose("Rotation", "Rotator"),
        flag("bIsAlive"),
        flag("HasGrantedLoadout"),
    ];
    let mut invalid = vec![
        pose("Location", "Rotator"),
        pose("Rotation", "Vector"),
        int_tag("bIsAlive", 1),
        int_tag("HasGrantedLoadout", 1),
    ];
    for name in [
        "Health",
        "FoodLevel",
        "WaterLevel",
        "OxygenLevel",
        "RadiationLevel",
        "RespawnCount",
        "IcarusActorGUID",
    ] {
        valid.push(int_tag(name, 1));
        invalid.push(tag(name, "FloatProperty", &[0], &1.0_f32.to_le_bytes()));
    }
    let candidate = |fields| {
        let source = link_prospect(
            2,
            &[
                recorder_fields(NO_RECORDER, &[]),
                player_state_record(CHARACTER, 1, fields),
            ],
        );
        DecodedImportCandidate::decode(source.as_slice()).unwrap()
    };
    let catalog = ContentCatalog::empty();
    let good = candidate(valid);
    assert_eq!(
        saved_player_characters_from_payload(good.payload())
            .unwrap()
            .len(),
        1
    );
    assert!(plan_decoded_import(&good, &catalog).unwrap().importable);
    let bad = candidate(invalid);
    assert!(saved_player_characters_from_payload(bad.payload()).is_err());
    let report = plan_decoded_import(&bad, &catalog).unwrap();
    assert!(!report.importable);
    assert_eq!(
        serde_json::to_value(&report.blockers).unwrap(),
        json!([{"blocker":"unexpected_character_field_types","fields":11}])
    );
    let fields = report
        .issues
        .issues
        .iter()
        .filter(|issue| issue.recorder_index == Some(1))
        .map(|issue| issue.field)
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            "character.location",
            "character.rotation",
            "character.is_alive",
            "character.has_granted_loadout",
            "character.health",
            "character.food",
            "character.water",
            "character.oxygen",
            "character.radiation",
            "character.respawn_count",
            "character.actor_guid",
        ]
    );
}

fn saved_modifiers(fields: &[Vec<u8>]) -> Vec<u8> {
    struct_array(
        "Modifiers",
        "ModifierStateSaveData",
        &[struct_element(fields)],
    )
}

#[test]
fn character_modifier_names_require_the_modifier_table() {
    let install = TempDir::new().unwrap();
    let profile = row_profile();
    publish_rows(
        &install,
        &profile,
        &[
            ("D_Quests.json", pak_writer::table_json(&["Other"])),
            (
                "D_ModifierStates.json",
                pak_writer::table_json(&["Warm", "Cool"]),
            ),
        ],
    )
    .unwrap();
    let catalog = |tables: &str| {
        ContentCatalog::parse(&format!(
            "format = 1\n[references]\ndata_row = ['Other']\n{tables}"
        ))
        .unwrap()
        .with_installed_row_catalog(install.path(), &profile)
        .unwrap()
    };
    let plan = |field, catalog: &ContentCatalog| {
        let source = link_prospect(
            2,
            &[
                recorder_fields(NO_RECORDER, &[]),
                character_with_fields(CHARACTER, 1, vec![field]),
            ],
        );
        plan_import(source.as_slice(), catalog).unwrap()
    };
    let row = |name| name_field("RowName", name);
    let installed = catalog("");
    for name in ["Other", "", "None"] {
        let report = plan(saved_modifiers(&[row(name)]), &installed);
        assert!(!report.importable, "{name:?}");
        assert_eq!(report.content.unmapped_references, 1);
        let issue = &report.issues.issues[0];
        assert_eq!(issue.recorder_index, Some(1));
        assert_eq!(issue.field, "row.modifier_state");
        assert_eq!(issue.category, ImportIssueCategory::UnmappedContent);
    }
    assert!(plan(row("Other"), &installed).importable);
    assert!(plan(saved_modifiers(&[]), &installed).importable);
    assert!(plan(saved_modifiers(&[row("WARM")]), &installed).importable);
    let matching = catalog("[row_tables]\nD_ModifierStates = ['warm', 'Cool']");
    for field in [
        saved_modifiers(&[row("Warm"), row("Cool")]),
        struct_array("Modifiers", "OtherType", &[struct_element(&[row("Other")])]),
    ] {
        let report = plan(field, &matching);
        assert_eq!(
            report.blockers,
            [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 1 }]
        );
        assert_eq!(report.content.roles[&ContentRole::DataRow].references, 1);
    }
    let reversed = catalog("[row_tables]\nD_ModifierStates = ['Cool', 'Warm']");
    assert_eq!(
        plan(saved_modifiers(&[row("Warm")]), &reversed).blockers,
        [
            ImportBlocker::UnmappedContent {
                distinct: 1,
                references: 1,
            },
            ImportBlocker::ConflictingRecorderRowTables { references: 1 },
        ]
    );
}

#[test]
fn saved_food_rows_require_a_direct_index_zero_name() {
    let catalog = ContentCatalog::parse(
        "format = 1\n[references]\ndata_row = ['Other']\n[row_tables]\nD_ItemsStatic = ['Meal']\n",
    )
    .unwrap();
    let food = |name| name_field("FoodRowName", name);
    let plan = |field| {
        let source = link_prospect(
            2,
            &[
                recorder_fields(NO_RECORDER, &[]),
                character_with_fields(CHARACTER, 1, vec![field]),
            ],
        );
        plan_import(source.as_slice(), &catalog).unwrap()
    };
    for name in ["Other", "", "None"] {
        let report = plan(stomach(&[food(name)]));
        assert!(!report.importable, "{name:?}");
        assert_eq!(report.content.unmapped_references, 1);
        let issue = &report.issues.issues[0];
        assert_eq!(issue.recorder_index, Some(1));
        assert_eq!(issue.field, "row.stomach_food");
        assert_eq!(issue.category, ImportIssueCategory::UnmappedContent);
    }
    for field in [
        stomach(&[int_tag("FoodRowName", 1)]),
        stomach(&[indexed_tag(
            "FoodRowName",
            "NameProperty",
            1,
            &[0],
            &fstring("Meal"),
        )]),
        stomach(&[food("Meal"), food("Meal")]),
    ] {
        let report = plan(field);
        assert_eq!(
            report.blockers,
            [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 1 }]
        );
        assert_eq!(report.issues.issues[0].field, "row.stomach_food");
    }
    let modifier = name_field("ModifierName", "Other");
    let entries = |elements: &[Vec<u8>]| {
        plan(struct_array(
            "StomachContents",
            "StomachContentSaveData",
            elements,
        ))
    };
    let valid = struct_element(&[food("Meal"), modifier.clone()]);
    assert!(entries(&[valid.clone(), valid]).importable);
    let report = entries(&[
        struct_element(&[modifier.clone(), modifier.clone()]),
        struct_element(&[indexed_tag(
            "ModifierName",
            "NameProperty",
            1,
            &[0],
            &fstring("Other"),
        )]),
        struct_element(&[int_tag("ModifierName", 1)]),
        struct_element(&[int_tag("PrivateUnknown", 1)]),
    ]);
    assert_eq!(
        report.blockers,
        [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 4 }]
    );
    assert_eq!(report.content.roles[&ContentRole::DataRow].references, 3);
    let issues = &report.issues.issues[..4];
    for (issue, field) in issues.iter().zip([
        "row.stomach_modifier",
        "row.stomach_modifier",
        "row.stomach_modifier",
        "row.stomach_entry",
    ]) {
        assert_eq!(issue.recorder_index, Some(1));
        assert_eq!(
            issue.category,
            ImportIssueCategory::UnexpectedRecorderRowFieldType
        );
        assert_eq!(issue.field, field);
    }

    let shared = indexed_tag(
        "StomachContents",
        "StructProperty",
        1,
        &[fstring("StomachContentSaveData"), vec![0; 17]].concat(),
        &struct_element(std::slice::from_ref(&modifier)),
    );
    let report = plan(array_with_header(
        "StomachContents",
        "StructProperty",
        1,
        &shared,
    ));
    assert_eq!(
        report.blockers,
        [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 1 }]
    );
    assert_eq!(report.issues.issues[0].field, "row.stomach_food");
    assert_eq!(report.content.roles[&ContentRole::DataRow].references, 1);
    assert!(plan(food("Other")).importable);
    assert!(plan(stomach(&[modifier])).importable);
}

#[test]
fn cosmetic_item_rows_distinguish_absence_and_exact_field_shape() {
    let catalog = ContentCatalog::parse(
        "format = 1\n[references]\nunclassified = ['AuthoredLookalike']\n[row_tables]\nD_ItemsStatic = ['none']\n",
    )
    .unwrap();
    for (fields, references, unmapped) in [
        (vec![], 0, 0),
        (vec![cosmetic_overrides("NameProperty", &[])], 0, 0),
        (
            vec![cosmetic_overrides("NameProperty", &["None", "none"])],
            2,
            0,
        ),
        (
            vec![cosmetic_overrides("NameProperty", &["None", ""])],
            2,
            1,
        ),
    ] {
        let source = link_prospect(2, &[character_with_fields(CHARACTER, 1, fields)]);
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(plan.recorders.typed, 1);
        assert_eq!(plan.content.name_references, references);
        assert_eq!(plan.content.unmapped_references, unmapped);
        assert_eq!(plan.importable, unmapped == 0, "{:?}", plan.blockers);
        assert_eq!(
            plan.content
                .roles
                .get(&ContentRole::DataRow)
                .map_or(0, |count| count.references),
            references
        );
    }

    let no_table = link_prospect(
        2,
        &[character_with_fields(
            CHARACTER,
            1,
            vec![cosmetic_overrides("NameProperty", &["None"])],
        )],
    );
    let plan = plan_import(no_table.as_slice(), &ContentCatalog::empty()).unwrap();
    assert_eq!(plan.content.name_references, 1);
    assert_eq!(plan.content.unmapped_references, 1);
    assert!(!plan.importable);

    let lookalike = cosmetic_overrides("NameProperty", &["AuthoredLookalike"]);
    let source = link_prospect(
        2,
        &[
            recorder_with_fields(ACTOR, std::slice::from_ref(&lookalike)),
            character_with_fields(
                CHARACTER,
                1,
                vec![struct_tag(
                    "Other",
                    "AuthoredRecord",
                    &[lookalike, end()].concat(),
                )],
            ),
        ],
    );
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(plan.recorders.typed, 2);
    assert!(plan.importable, "{:?}", plan.blockers);
    assert_eq!(plan.content.roles[&ContentRole::Unclassified].references, 2);
    assert!(!plan.content.roles.contains_key(&ContentRole::DataRow));

    for wrong_field in [
        name_field(COSMETIC_OVERRIDES, "AuthoredLookalike"),
        cosmetic_overrides("StrProperty", &["AuthoredLookalike"]),
    ] {
        let source = link_prospect(2, &[character_with_fields(CHARACTER, 1, vec![wrong_field])]);
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(plan.recorders.typed, 1);
        assert_eq!(plan.content.name_references, 0);
        assert_eq!(
            plan.blockers,
            vec![ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 1 }]
        );
        let [issue] = plan.issues.issues.as_slice() else {
            panic!("expected one field issue");
        };
        assert_eq!(issue.recorder_index, Some(0));
        assert_eq!(issue.field, "row.cosmetic_armour_overrides");
        assert_eq!(
            issue.category,
            ImportIssueCategory::UnexpectedRecorderRowFieldType
        );
        assert!(!plan.importable);
    }
}

#[test]
fn cosmetic_item_rows_use_the_first_ascii_match_and_reject_the_native_sentinel() {
    let sentinel = usize::from(u16::MAX);
    let mut rows: Vec<_> = (0..=sentinel)
        .map(|index| format!("AuthoredItem{index}"))
        .collect();
    rows[sentinel - 1] = "LastAuthoredItem".into();
    rows[sentinel] = "SentinelAuthoredItem".into();
    // Modifiers and inventory slots use the full u16 range. Cosmetic
    // overrides and food reserve the last index.
    let modifiers = serde_json::to_string(&rows).unwrap();
    for duplicate in [false, true] {
        if duplicate {
            rows[0] = "sentinelauthoreditem".into();
        }
        let catalog = ContentCatalog::parse(&format!(
            "{BAG_CATALOG}D_ItemsStatic = {}\nD_ModifierStates = {modifiers}\n",
            serde_json::to_string(&rows).unwrap()
        ))
        .unwrap();
        let slots = [(0, "LastAuthoredItem"), (1, "SentinelAuthoredItem")].map(|(slot, name)| {
            struct_element(&[
                int_tag("Location", slot),
                int_tag("ItemOwnerLookupId", -1),
                name_field("ItemStaticData", name),
            ])
        });
        let container = struct_element(&[bag_info(), container_inventory(&slots)]);
        let manager = recorder_fields(
            CONTAINER_MANAGER,
            &[
                inventory_count(1),
                saved_inventory_containers(CONTAINER_DATA, &[container]),
            ],
        );
        let character = character_with_fields(
            CHARACTER,
            1,
            vec![
                cosmetic_overrides(
                    "NameProperty",
                    &["LASTAUTHOREDITEM", "SENTINELAUTHOREDITEM"],
                ),
                stomach(&[name_field("FoodRowName", "SENTINELAUTHOREDITEM")]),
                saved_modifiers(&[name_field("RowName", "SENTINELAUTHOREDITEM")]),
                character_inventories(&slots),
            ],
        );
        let source = link_prospect(2, &[character, manager]);
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(plan.content.roles[&ContentRole::DataRow].references, 9);
        assert_eq!(
            plan.content.unmapped_references,
            2 * usize::from(!duplicate)
        );
        assert_eq!(plan.importable, duplicate, "{:?}", plan.blockers);
    }
}

#[test]
fn quest_actor_state_must_decode_and_fit_native_stitching() {
    use icarus_bevy::prospect::saved_prospect_from_payload;

    let catalog = ContentCatalog::parse(
        "format = 1\n[references]\nactor_class = ['QuestClass']\ndata_row = ['World']\n[row_tables]\nD_Quests = ['Task']\n",
    )
    .unwrap();
    let check = |extra: Vec<Vec<u8>>, readable: bool, expected: &[&str]| {
        let mut fields = vec![
            int_tag("IcarusActorGUID", 1),
            name_field("ActorClassName", "QuestClass"),
            name_field("QuestName", "Task"),
        ];
        fields.extend(extra);
        let source = envelope_with_prospect_keys(
            2,
            &[
                recorder_fields(NO_RECORDER, &[]),
                recorder_with_fields(QUEST, &fields),
            ],
            Some("World"),
            None,
        );
        let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
        assert_eq!(
            saved_prospect_from_payload(candidate.payload()).is_ok(),
            readable
        );
        let report = plan_decoded_import(&candidate, &catalog).unwrap();
        assert_eq!(report.content.roles[&ContentRole::DataRow].references, 2);
        if expected.is_empty() {
            assert!(report.importable);
            return;
        }
        assert!(!report.importable);
        assert_eq!(
            serde_json::to_value(&report.blockers).unwrap(),
            json!([{"blocker":"invalid_quest_actor_states","recorders":1}])
        );
        let issues: Vec<_> = report
            .issues
            .issues
            .iter()
            .filter(|issue| issue.recorder_index == Some(1))
            .map(|issue| issue.field)
            .collect();
        assert_eq!(issues, expected);
    };
    let transform = |x, scale| {
        let mut parts = transform_children(&CLEAN);
        parts[0] = struct_tag("Rotation", "Quat", &floats(&[x, 0.0, 0.0, -1.0]));
        parts[2] = struct_tag("Scale3D", "Vector", &floats(&[1.0, scale, 1.0]));
        transform_tag("Transform", parts)
    };
    let list = |name, field| struct_array(name, "Record", &[struct_element(&[field])]);
    check(
        vec![
            list("VariableRecords", int_tag("iVariable", 7)),
            list(
                "RelevantActorRecords",
                int_tag("RelevantActorIcarusUID", -1),
            ),
            struct_array("Modifiers", "ModifierStateSaveData", &[]),
            transform(0.0001, 1.0),
        ],
        true,
        &[],
    );
    check(vec![transform(0.001, 1.0)], true, &["quest.transform"]);
    check(vec![transform(0.0, 2.0)], true, &["quest.transform"]);
    check(
        vec![
            list("VariableRecords", int_tag("fVariable", 7)),
            list("RelevantActorRecords", int_tag("Key", 8)),
            list(
                "RelevantCharacterRecords",
                tag(
                    "RelevantActorIcarusUID",
                    "UInt32Property",
                    &[0],
                    &1_u32.to_le_bytes(),
                ),
            ),
            struct_array("Modifiers", "ModifierStateSaveData", &[end()]),
        ],
        false,
        &[
            "quest.variables",
            "quest.relevant_actors",
            "quest.relevant_characters",
            "quest.base_extras",
        ],
    );
}

#[test]
fn quest_actor_guids_must_be_positive_and_unique() {
    let guid = |id| int_tag("IcarusActorGUID", id);
    let quest = |field: Option<Vec<u8>>| {
        let mut fields = vec![
            name_field("ActorClassName", "QuestClass"),
            name_field("QuestName", ROW),
        ];
        fields.extend(field);
        recorder_with_fields(QUEST, &fields)
    };
    let catalog =
        ContentCatalog::parse(&format!("format = 1\n[references]\nactor_class = ['QuestClass']\n[row_tables]\nD_FactionMissions = ['Mission']\nD_Quests = ['{ROW}']")).unwrap();
    let mut records = vec![
        recorder_fields(NO_RECORDER, &[]),
        quest(Some(guid(1))),
        recorder_with_fields(
            QUEST_MANAGER,
            &[guid(1), name_field("FactionMissionName", "Mission")],
        ),
        quest(Some(guid(2))),
    ];
    let plan =
        |records: &[Vec<u8>]| plan_import(envelope(2, records).as_slice(), &catalog).unwrap();
    assert!(plan(&records).importable);
    records.extend([
        quest(None),
        quest(Some(guid(0))),
        quest(Some(guid(-1))),
        quest(Some(tag(
            "IcarusActorGUID",
            "UInt32Property",
            &[0],
            &3_u32.to_le_bytes(),
        ))),
        quest(Some(guid(1))),
    ]);
    let report = plan(&records);
    assert!(!report.importable);
    assert_eq!(report.content.roles[&ContentRole::DataRow].references, 8);
    assert_eq!(report.content.unmapped_references, 0);
    assert_eq!(
        serde_json::to_value(&report.blockers).unwrap(),
        json!([{"blocker":"invalid_quest_actor_guids","recorders":6}])
    );
    assert_eq!(report.issues.issues.len(), 7); // Six GUID issues plus the dropped recorder notice.
    for (issue, index) in report.issues.issues.iter().zip([1, 4, 5, 6, 7, 8]) {
        assert_eq!(issue.recorder_index, Some(index));
        assert_eq!(issue.field, "quest.actor_guid");
        assert_eq!(issue.category, ImportIssueCategory::InvalidQuestActorGuid);
    }
}

#[test]
fn saved_subquests_require_distinct_children_and_acyclic_links() {
    let catalog = ContentCatalog::parse(
        "format = 1\n[references]\nactor_class = ['QuestClass']\ndata_row = ['ChildRow']\n[row_tables]\nD_Quests = ['Task']\n",
    )
    .unwrap();
    let link = |id, class: &str| {
        struct_element(&[
            int_tag("RelevantActorIcarusUID", id),
            tag("SubQuestName", "StrProperty", &[0], &fstring(class)),
            name_field("SubQuestRowName", "ChildRow"),
        ])
    };
    let child = |id| link(id, "QuestClass");
    let quest = |id, links: &[Vec<u8>]| {
        recorder_with_fields(
            QUEST,
            &[
                int_tag("IcarusActorGUID", id),
                name_field("ActorClassName", "QuestClass"),
                name_field("QuestName", "Task"),
                struct_array("SubQuestRecords", "SubQuestSaveRecord", links),
            ],
        )
    };
    let plan =
        |records: &[Vec<u8>]| plan_import(envelope(2, records).as_slice(), &catalog).unwrap();
    // Two distinct children can share the same row and class, in either save order.
    let valid = plan(&[
        quest(2, &[]),
        quest(1, &[child(2), child(3)]),
        quest(3, &[]),
    ]);
    assert!(valid.importable);
    assert_eq!(valid.content.roles[&ContentRole::DataRow].references, 5);

    let bad_id = struct_element(&[
        tag(
            "RelevantActorIcarusUID",
            "UInt32Property",
            &[0],
            &2u32.to_le_bytes(),
        ),
        tag("SubQuestName", "StrProperty", &[0], &fstring("QuestClass")),
    ]);
    for bad in [
        child(0),
        child(1),
        child(999),
        link(2, "questclass"),
        link(2, ""),
        bad_id,
    ] {
        let report = plan(&[quest(1, &[bad]), quest(2, &[])]);
        assert!(!report.importable);
        assert_eq!(report.issues.issues[0].field, "quest.subquests");
    }
    let report = plan(&[
        recorder_with_fields(NO_RECORDER, &[]),
        quest(1, &[child(2), child(3)]),
        quest(2, &[child(1)]), // Cycle with 1. Its sibling 3 is outside the cycle.
        quest(3, &[]),
        quest(4, &[child(6)]),
        quest(5, &[child(6)]), // Both parents are responsible.
        quest(6, &[]),
        quest(7, &[child(8), child(8)]),
        quest(8, &[]),
    ]);
    assert!(!report.importable);
    assert_eq!(report.content.roles[&ContentRole::DataRow].references, 15);
    assert_eq!(report.content.unmapped_references, 0);
    let parents = [1, 2, 4, 5, 7];
    assert_eq!(
        serde_json::to_value(&report.blockers).unwrap(),
        json!([{"blocker":"invalid_quest_links","recorders":parents.len()}])
    );
    let issues = report
        .issues
        .issues
        .iter()
        .filter(|issue| issue.field == "quest.subquests");
    assert!(
        issues
            .map(|issue| issue.recorder_index)
            .eq(parents.map(Some))
    );
}

fn quest_row_recorders(quest: &str, mission: &str) -> [Vec<u8>; 2] {
    [
        recorder_with_fields(
            QUEST,
            &[
                int_tag("IcarusActorGUID", 1),
                name_field("ActorClassName", "QuestClass"),
                name_field("QuestName", quest),
            ],
        ),
        recorder_with_fields(QUEST_MANAGER, &[name_field("FactionMissionName", mission)]),
    ]
}

#[test]
fn recorder_rows_require_their_own_tables_and_keep_per_occurrence_counts() {
    let root = TempDir::new().unwrap();
    let profile = row_profile();
    let lower = ROW.to_ascii_lowercase();
    let [quest, manager] = quest_row_recorders(ROW, ROW);
    let source = envelope(
        2,
        &[
            quest,
            manager,
            recorder_with_fields(ACTOR, &[name_field("ItemRowName", ROW)]),
        ],
    );
    for (quest_row, mission_row, quest_mapped, mission_mapped) in [
        (None, None, false, false),
        (Some("OtherQuest"), Some("OtherMission"), false, false),
        (Some(lower.as_str()), None, true, false),
        (None, Some(ROW), false, true),
        (Some(lower.as_str()), Some(lower.as_str()), true, false),
        (Some(lower.as_str()), Some(ROW), true, true),
    ] {
        let mut members = vec![("Items/D_ItemsStatic.json", pak_writer::table_json(&[ROW]))];
        if let Some(row) = quest_row {
            members.push(("Quests/D_Quests.json", pak_writer::table_json(&[row])));
        }
        if let Some(row) = mission_row {
            members.push((
                "Quests/D_FactionMissions.json",
                pak_writer::table_json(&[row]),
            ));
        }
        // Each case uses a new install so the prior receipt never needs its pak.
        let install = TempDir::new_in(root.path()).unwrap();
        publish_rows(&install, &profile, &members).unwrap();
        let catalog = ContentCatalog::from_references([ROW, "QuestClass"])
            .with_installed_row_catalog(install.path(), &profile)
            .unwrap();
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        let unmapped = usize::from(!quest_mapped) + usize::from(!mission_mapped);
        assert_eq!(plan.recorders.retained, 3);
        assert_eq!(plan.recorders.typed, 3);
        assert_eq!(
            plan.catalog_references,
            if quest_row == Some("OtherQuest") {
                4
            } else {
                2
            }
        );
        assert_eq!(plan.content.distinct, 2);
        assert_eq!(plan.content.name_references, 4);
        assert_eq!(plan.content.unmapped_references, unmapped);
        assert_eq!(
            plan.classes["C019"].unmapped_references,
            usize::from(!quest_mapped)
        );
        assert_eq!(
            plan.classes["C018"].unmapped_references,
            usize::from(!mission_mapped)
        );
        assert_eq!(
            plan.content.roles[&ContentRole::DataRow],
            RoleCount {
                references: 3,
                distinct: 1,
                unmapped_distinct: usize::from(unmapped != 0),
                unmapped_references: unmapped,
            }
        );
        assert_eq!(plan.importable, unmapped == 0);
        assert_eq!(
            plan.blockers,
            if unmapped == 0 {
                vec![]
            } else {
                vec![ImportBlocker::UnmappedContent {
                    distinct: 1,
                    references: unmapped,
                }]
            }
        );
    }
}

#[test]
fn recorder_rows_qualify_only_the_expected_top_level_name_property() {
    let catalog = ContentCatalog::parse(&format!(
        "format = 1\n[references]\nactor_class = ['QuestClass']\ndata_row = [\"{ROW}\"]\nunclassified = [\"{ROW}\"]\n"
    ))
    .unwrap();
    let source = envelope(
        2,
        &[
            recorder_with_fields(
                ACTOR,
                &[
                    name_field("QuestName", ROW),
                    name_field("FactionMissionName", ROW),
                ],
            ),
            recorder_with_fields(
                QUEST,
                &[
                    int_tag("IcarusActorGUID", 1),
                    name_field("ActorClassName", "QuestClass"),
                    name_field("FactionMissionName", ROW),
                    name_field("QuestName", "None"),
                    struct_tag(
                        "Other",
                        "AuthoredRecord",
                        &[name_field("QuestName", ROW), end()].concat(),
                    ),
                ],
            ),
            recorder_with_fields(
                QUEST_MANAGER,
                &[
                    name_field("QuestName", ROW),
                    name_field("FactionMissionName", ""),
                    struct_tag(
                        "Other",
                        "AuthoredRecord",
                        &[name_field("FactionMissionName", ROW), end()].concat(),
                    ),
                ],
            ),
        ],
    );
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(
        plan.blockers,
        [ImportBlocker::UnmappedContent {
            distinct: 2,
            references: 2
        }]
    );
    assert_eq!(plan.recorders.typed, 3);
    assert_eq!(plan.content.roles[&ContentRole::DataRow].references, 6);
    assert_eq!(plan.content.roles[&ContentRole::Unclassified].references, 2);
    assert_eq!(plan.content.name_references, 9);
    assert!(
        plan.issues
            .issues
            .iter()
            .map(|issue| (issue.recorder_index, issue.field))
            .eq([(Some(1), "row.quests"), (Some(2), "row.faction_missions")])
    );
}

#[test]
fn quest_and_manager_identities_cannot_bypass_lookup() {
    let catalog = ContentCatalog::parse(
        "format = 1\n[references]\nactor_class = ['QuestClass']\n[row_tables]\nD_Quests = ['Task', 'None']\nD_FactionMissions = ['Mission', 'None']",
    ).unwrap();
    let plan = |class: Option<&str>, row: Option<&str>, mission: Option<&str>| {
        let mut fields = vec![int_tag("IcarusActorGUID", 1)];
        fields.extend(class.map(|value| name_field("ActorClassName", value)));
        fields.extend(row.map(|value| name_field("QuestName", value)));
        let mission = mission.map(|value| name_field("FactionMissionName", value));
        let source = envelope(
            2,
            &[
                recorder_fields(NO_RECORDER, &[]),
                recorder_with_fields(QUEST, &fields),
                recorder_with_fields(QUEST_MANAGER, mission.as_slice()),
            ],
        );
        plan_import(source.as_slice(), &catalog).unwrap()
    };
    let class = Some("QuestClass");
    let missing = plan(class, None, None);
    assert!(!missing.importable);
    assert_eq!(
        missing.blockers,
        [ImportBlocker::UnexpectedRecorderRowFieldTypes { fields: 2 }]
    );
    assert_eq!(missing.content.name_references, 1); // Only the class.
    assert!(
        missing
            .issues
            .issues
            .iter()
            .filter(|issue| issue.category == ImportIssueCategory::UnexpectedRecorderRowFieldType)
            .map(|issue| (issue.recorder_index, issue.field))
            .eq([(Some(1), "row.quests"), (Some(2), "row.faction_missions")])
    );

    let empty = plan(class, Some(""), Some(""));
    assert_eq!(
        empty.blockers,
        [ImportBlocker::UnmappedContent {
            distinct: 1,
            references: 2
        }]
    );
    let literal = plan(class, Some("None"), Some("None"));
    assert!(literal.importable);
    assert_eq!(literal.content.roles[&ContentRole::DataRow].references, 2);

    for absent in [None, Some(""), Some("None")] {
        let report = plan(absent, Some("Task"), Some("Mission"));
        assert!(!report.importable);
        assert_eq!(report.content.name_references, 2);
        assert_eq!(report.issues.issues[0].recorder_index, Some(1));
        assert_eq!(report.issues.issues[0].field, "quest.actor_class");
    }
}

#[test]
fn recorder_rows_duplicate_or_indexed_tags_fail_during_staging() {
    let catalog = ContentCatalog::parse(&format!(
        "format = 1\n[row_tables]\nD_Quests = ['{ROW}']\nD_FactionMissions = ['{ROW}']"
    ))
    .unwrap();
    for (class, field) in [(QUEST, "QuestName"), (QUEST_MANAGER, "FactionMissionName")] {
        let first = name_field(field, ROW);
        let other = tag(field, "StrProperty", &[0], &fstring("PrivateWrongType"));
        let mut indexed = first.clone();
        let offset = fstring(field).len() + fstring("NameProperty").len() + 4;
        indexed[offset..offset + 4].copy_from_slice(&1_i32.to_le_bytes());
        for (fields, reason) in [
            (
                vec![first.clone(), other.clone()],
                "duplicate staged recorder component property",
            ),
            (
                vec![other, first],
                "duplicate staged recorder component property",
            ),
            (
                vec![indexed],
                "invalid staged recorder component field header",
            ),
        ] {
            let source = envelope(2, &[recorder_with_fields(class, &fields)]);
            let error = format!(
                "{:#}",
                plan_import(source.as_slice(), &catalog).unwrap_err()
            );
            assert!(
                error.contains("invalid staged FProspectSaveState"),
                "{error}"
            );
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains(field));
            assert!(!error.contains(ROW));
            assert!(!error.contains("PrivateWrongType"));
        }
    }
}

#[test]
fn quest_manager_must_be_unique_and_link_to_a_saved_quest() {
    let catalog = ContentCatalog::parse(
        "format = 1\n[references]\nactor_class = ['QuestClass']\n[row_tables]\nD_Quests = ['Task']\nD_FactionMissions = ['Mission']\n",
    )
    .unwrap();
    let actor = || {
        recorder_with_fields(
            QUEST,
            &[
                int_tag("IcarusActorGUID", 7),
                name_field("ActorClassName", "QuestClass"),
                name_field("QuestName", "Task"),
            ],
        )
    };
    let manager = |id, class: &str| {
        let initial = struct_element(&[
            int_tag("RelevantActorIcarusUID", id),
            tag("QuestActorName", "StrProperty", &[0], &fstring(class)),
        ]);
        recorder_with_fields(
            QUEST_MANAGER,
            &[
                name_field("FactionMissionName", "Mission"),
                struct_tag("InitialQuestRecord", "InitialQuestRecord", &initial),
            ],
        )
    };
    let plan = |items: &[Vec<u8>]| plan_import(envelope(2, items).as_slice(), &catalog).unwrap();
    // With no saved quests, stitching clears a stale link.
    assert!(plan(&[manager(9, "OldClass")]).importable);
    for (id, class) in [(7, "QuestClass"), (7, ""), (0, "Other"), (-1, "Other")] {
        assert!(plan(&[manager(id, class), actor()]).importable);
    }
    let dropped = || recorder_with_fields(NO_RECORDER, &[]);
    for (recorders, field, indices) in [
        (
            vec![dropped(), manager(8, ""), actor()],
            "quest.initial_actor",
            vec![1],
        ),
        (
            vec![dropped(), actor(), manager(7, "questclass")],
            "quest.initial_actor",
            vec![2],
        ),
        (
            vec![dropped(), manager(7, ""), actor(), manager(7, "")],
            "quest.manager",
            vec![1, 3],
        ),
        (
            vec![
                dropped(),
                recorder_with_fields(
                    QUEST_MANAGER,
                    &[
                        name_field("FactionMissionName", "Mission"),
                        int_tag("InitialQuestRecord", 7),
                    ],
                ),
            ],
            "quest.manager_state",
            vec![1],
        ),
    ] {
        let report = plan(&recorders);
        assert!(!report.importable);
        assert_eq!(
            report.content.roles[&ContentRole::DataRow].references,
            recorders.len() - 1 // Every retained quest and manager supplies one row.
        );
        assert_eq!(report.content.unmapped_references, 0);
        assert_eq!(
            serde_json::to_value(&report.blockers).unwrap(),
            json!([{"blocker":"invalid_quest_managers","recorders":indices.len()}])
        );
        let failures = report
            .issues
            .issues
            .iter()
            .filter(|issue| issue.category == ImportIssueCategory::InvalidQuestManager)
            .map(|issue| (issue.recorder_index, issue.field));
        assert!(failures.eq(indices.into_iter().map(|index| (Some(index), field))));
    }
}

#[test]
fn recorder_rows_apply_first_match_and_native_index_bounds() {
    use icarus_bevy::experimental::rep_layout::ICARUS_ROW_HANDLE_NONE;

    let root = TempDir::new().unwrap();
    let profile = row_profile();
    let quest_none = usize::from(ICARUS_ROW_HANDLE_NONE);
    let mission_last = usize::from(u8::MAX);
    let mut quests: Vec<_> = (0..=quest_none).map(|i| format!("Q{i}")).collect();
    quests[quest_none - 1] = "LastQuest".into();
    quests[quest_none] = "SentinelQuest".into();
    let mut missions: Vec<_> = (0..=mission_last + 1).map(|i| format!("M{i}")).collect();
    missions[mission_last] = "LastMission".into();
    missions[mission_last + 1] = "OverflowMission".into();
    for duplicate_at_limit in [false, true] {
        if duplicate_at_limit {
            quests[7] = "SentinelQuest".into();
            quests[quest_none] = "sentinelquest".into();
        }
        let install = TempDir::new_in(root.path()).unwrap();
        let table = |rows: &[String]| {
            pak_writer::table_json(&rows.iter().map(String::as_str).collect::<Vec<_>>())
        };
        publish_rows(
            &install,
            &profile,
            &[
                ("D_Quests.json", table(&quests)),
                ("D_FactionMissions.json", table(&missions)),
            ],
        )
        .unwrap();
        let installed = ContentCatalog::from_references(["QuestClass"])
            .with_installed_row_catalog(install.path(), &profile)
            .unwrap();
        if duplicate_at_limit {
            // Authored lists still preserve first exact match for factions.
            missions[7] = "OverflowMission".into();
        }
        let authored = ContentCatalog::parse(&format!(
            "format = 1\n[references]\nactor_class = ['QuestClass']\n[row_tables]\nD_Quests = {}\nD_FactionMissions = {}\n",
            serde_json::to_string(&quests).unwrap(),
            serde_json::to_string(&missions).unwrap(),
        ))
        .unwrap();
        let boundary_unmapped = usize::from(!duplicate_at_limit);
        for (catalog, mission_unmapped) in [(&authored, boundary_unmapped), (&installed, 1)] {
            for (quest, mission, unmapped) in [
                ("q0", "M0", 0),
                ("LASTQUEST", "LastMission", 0),
                ("SentinelQuest", "LastMission", boundary_unmapped),
                ("LastQuest", "OverflowMission", mission_unmapped),
            ] {
                let source = envelope(2, &quest_row_recorders(quest, mission));
                let plan = plan_import(source.as_slice(), catalog).unwrap();
                assert_eq!(plan.content.unmapped_references, unmapped);
                assert_eq!(plan.importable, unmapped == 0, "{:?}", plan.blockers);
            }
        }
    }
}

#[test]
fn recorder_rows_authored_catalog_is_scoped_and_compatible_with_both_formats() {
    let declarations = format!(
        "[row_tables]\nD_Quests = [\"{}\"]\nD_FactionMissions = [\"{ROW}\"]\n",
        ROW.to_ascii_lowercase()
    );
    for (source, catalog) in [
        (
            envelope(2, &quest_row_recorders(ROW, ROW)),
            format!("format = 1\n[references]\nactor_class = ['QuestClass']\n{declarations}"),
        ),
        (
            envelope_with_root_content(
                2,
                &quest_row_recorders(ROW, ROW),
                None,
                None,
                Some("AuthoredMap"),
                None,
                &[],
            ),
            format!(
                "format = 2\n[[world.classes]]\nname = 'QuestClass'\n[[world.maps]]\nname = \"AuthoredMap\"\n{declarations}"
            ),
        ),
    ] {
        let catalog = ContentCatalog::parse(&catalog).unwrap();
        assert!(!catalog.is_empty());
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert!(plan.importable, "{:?}", plan.blockers);
    }
    let catalog = ContentCatalog::parse(&format!("format = 1\n{declarations}")).unwrap();
    assert_eq!(catalog.len(), 2);
    for fields in [
        vec![name_field("ItemRowName", ROW)],
        vec![
            name_field("QuestName", ROW),
            name_field("FactionMissionName", ROW),
        ],
    ] {
        let source = envelope(2, &[recorder_with_fields(ACTOR, &fields)]);
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(plan.content.unmapped_references, fields.len());
    }
}

#[test]
fn recorder_rows_reject_invalid_authored_declarations() {
    for declaration in [
        "D_Quests = ['PrivateName', '']",
        "D_Unrelated = ['PrivateName']",
    ] {
        let error =
            ContentCatalog::parse(&format!("format = 1\n[row_tables]\n{declaration}")).unwrap_err();
        assert!(
            !format!("{error:#}")
                .to_ascii_lowercase()
                .contains("privatename")
        );
    }
    let long = "x".repeat(icarus_bevy::import_plan::MAX_CATALOG_REFERENCE_UNITS + 1);
    let error = ContentCatalog::parse(&format!("format = 1\n[row_tables]\nD_Quests = ['{long}']"))
        .unwrap_err();
    assert!(format!("{error:#}").contains("UTF-16 units"));
    assert!(!format!("{error:#}").contains(long.as_str()));
}

#[test]
fn recorder_projection_refuses_ambiguous_or_malformed_surveyed_tables() {
    let profile = row_profile();
    for table in [
        "D_Quests.json",
        "D_FactionMissions.json",
        "D_ProspectList.json",
    ] {
        let first = format!("A/{table}");
        let other = format!("B/{table}");
        let rows = pak_writer::table_json(&[ROW]);
        for (members, reason) in [
            (vec![(first.as_str(), b"{}".to_vec())], "invalid data table"),
            (
                vec![
                    (first.as_str(), rows.clone()),
                    (other.as_str(), rows.clone()),
                ],
                "data pak member is ambiguous",
            ),
            (
                vec![(table, rows.clone()), (first.as_str(), rows.clone())],
                "data pak member is ambiguous",
            ),
            (
                vec![(table, pak_writer::table_json(&[ROW, ROW]))],
                "duplicate row names",
            ),
        ] {
            let root = TempDir::new().unwrap();
            let error = publish_rows(&root, &profile, &members).unwrap_err();
            assert!(format!("{error:#}").contains(reason), "{error:#}");
            assert!(!root.path().join(OFFICIAL_DIR).join("install.json").exists());
        }
    }
}

#[test]
fn recorder_rows_compare_authored_and_installed_order_using_each_tables_lookup() {
    let root = TempDir::new().unwrap();
    let profile = row_profile();
    let rows = pak_writer::table_json(&[ROW, "PrivateOther", "Third"]);
    publish_rows(
        &root,
        &profile,
        &[
            ("D_Quests.json", rows.clone()),
            ("D_FactionMissions.json", rows),
        ],
    )
    .unwrap();
    let generic = envelope(
        2,
        &[recorder_with_fields(
            ACTOR,
            &[name_field("ItemRowName", ROW)],
        )],
    );
    let source = envelope(2, &quest_row_recorders(ROW, ROW));
    let same = format!("'{ROW}', 'PrivateOther', 'Third'");
    let lower = format!("'{}', 'privateother', 'Third'", ROW.to_ascii_lowercase());
    let reversed_order = format!("'PrivateOther', '{ROW}', 'Third'");
    let shorter = format!("'{ROW}', 'PrivateOther'");
    for (quest, mission, quest_conflicts, mission_conflicts) in [
        (&same, &same, false, false),
        (&lower, &same, false, false),
        (&same, &lower, false, true),
        (&reversed_order, &same, true, false),
        (&same, &reversed_order, false, true),
        (&shorter, &shorter, true, true),
    ] {
        let catalog = ContentCatalog::parse(&format!(
            "format = 1\n[references]\nactor_class = ['QuestClass']\n[row_tables]\nD_Quests = [{quest}]\nD_FactionMissions = [{mission}]"
        ))
        .unwrap();
        let catalog = catalog
            .with_installed_row_catalog(root.path(), &profile)
            .unwrap();
        assert!(
            plan_import(generic.as_slice(), &catalog)
                .unwrap()
                .importable
        );
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        let conflicts = usize::from(quest_conflicts) + usize::from(mission_conflicts);
        assert_eq!(plan.importable, conflicts == 0);
        assert_eq!(
            plan.classes["C019"].unmapped_references,
            usize::from(quest_conflicts)
        );
        assert_eq!(
            plan.classes["C018"].unmapped_references,
            usize::from(mission_conflicts)
        );
        if conflicts != 0 {
            assert_eq!(
                plan.blockers,
                vec![
                    ImportBlocker::UnmappedContent {
                        distinct: 1,
                        references: conflicts,
                    },
                    ImportBlocker::ConflictingRecorderRowTables {
                        references: conflicts,
                    },
                ]
            );
        }
    }
}

#[test]
fn recorder_rows_import_cli_checks_installed_or_authored_membership_without_writing() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let destination = root.path().join("world");
    let sentinel = destination.join("sentinel");
    let profile = row_profile();
    let catalog = root.path().join("catalog.toml");
    let bytes = envelope(2, &quest_row_recorders(ROW, ROW));
    fs::write(&source, &bytes).unwrap();
    fs::create_dir(&destination).unwrap();
    fs::write(&sentinel, b"prior world").unwrap();
    let flat =
        format!("format = 1\n[references]\nactor_class = ['QuestClass']\ndata_row = [\"{ROW}\"]\n");
    let authored =
        format!("{flat}[row_tables]\nD_Quests = [\"{ROW}\"]\nD_FactionMissions = [\"{ROW}\"]\n");
    let lower = ROW.to_ascii_lowercase();
    for (members, declarations, unmapped, conflicts) in [
        (
            vec![("Items/D_ItemsStatic.json", pak_writer::table_json(&[ROW]))],
            Some(&flat),
            2,
            0,
        ),
        (
            vec![
                ("D_Quests.json", pak_writer::table_json(&[&lower])),
                ("D_FactionMissions.json", pak_writer::table_json(&[&lower])),
            ],
            Some(&flat),
            1,
            0,
        ),
        (
            vec![
                ("D_Quests.json", pak_writer::table_json(&[&lower])),
                ("D_FactionMissions.json", pak_writer::table_json(&[ROW])),
            ],
            None,
            1, // The installed rows supply no actor classes.
            0,
        ),
        (
            vec![("Items/D_ItemsStatic.json", pak_writer::table_json(&[ROW]))],
            Some(&authored),
            0,
            0,
        ),
        (
            vec![
                ("D_Quests.json", pak_writer::table_json(&[&lower])),
                ("D_FactionMissions.json", pak_writer::table_json(&[&lower])),
            ],
            Some(&authored),
            1,
            1,
        ),
    ] {
        let install = TempDir::new_in(root.path()).unwrap();
        publish_rows(&install, &profile, &members).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .args(["import-save", "--dry-run", "--source"])
            .arg(&source)
            .arg("--destination")
            .arg(&destination)
            .arg("--installed-data-dir")
            .arg(install.path())
            .arg("--release-profile")
            .arg(import_release_path());
        if let Some(declarations) = declarations {
            fs::write(&catalog, declarations.as_bytes()).unwrap();
            command.arg("--catalog").arg(&catalog);
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["importable"], unmapped == 0, "{report}");
        assert_eq!(report["world_imported"], false);
        assert_eq!(report["content"]["distinct"], 2);
        assert_eq!(
            report["content"]["roles"]["data_row"]["unmapped_references"],
            if declarations.is_none() { 0 } else { unmapped }
        );
        let mut blockers = Vec::new();
        if unmapped != 0 {
            blockers.push(
                json!({"blocker": "unmapped_content", "distinct": 1, "references": unmapped}),
            );
        }
        if conflicts != 0 {
            blockers.push(
                json!({"blocker": "conflicting_recorder_row_tables", "references": conflicts}),
            );
        }
        assert_eq!(report["blockers"], json!(blockers));
        if conflicts != 0 {
            let issues = report["issues"]["issues"].as_array().unwrap();
            assert!(issues.iter().any(|issue| {
                issue["category"] == "conflicting_recorder_row_table"
                    && issue["field"] == "row.faction_missions"
            }));
        }
        for stream in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(stream).to_ascii_lowercase();
            assert!(!text.contains(lower.as_str()));
            assert!(!text.contains("questname"));
            assert!(!text.contains("factionmissionname"));
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    }
}

#[test]
fn recorder_rows_import_cli_reports_wrong_wire_kinds_without_disclosure() {
    use icarus_bevy::experimental::prospect_info::{SavedQuestActor, SavedQuestManager};

    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let destination = root.path().join("world");
    let catalog = root.path().join("catalog.toml");
    fs::write(
        &catalog,
        format!(
            "format = 1\n[references]\nactor_class = ['QuestClass']\ndata_row = ['{PATH}']\n[row_tables]\nD_Quests = ['{PATH}']\nD_FactionMissions = ['{PATH}']"
        ),
    )
    .unwrap();
    for (kind, payload) in [
        ("StrProperty", fstring(PATH)),
        ("IntProperty", 123_456_789_i32.to_le_bytes().to_vec()),
    ] {
        let bytes = envelope(
            2,
            &[
                recorder_with_fields(
                    QUEST,
                    &[
                        int_tag("IcarusActorGUID", 1),
                        name_field("ActorClassName", "QuestClass"),
                        tag("QuestName", kind, &[0], &payload),
                    ],
                ),
                recorder_with_fields(
                    QUEST_MANAGER,
                    &[tag("FactionMissionName", kind, &[0], &payload)],
                ),
            ],
        );
        let candidate = DecodedImportCandidate::decode(bytes.as_slice()).unwrap();
        let recorders = candidate.recorders();
        let quest = &recorders[0].typing().lossless().unwrap().0.tree;
        let manager = &recorders[1].typing().lossless().unwrap().0.tree;
        for error in [
            SavedQuestActor::from_tree(quest).unwrap_err(),
            SavedQuestManager::from_tree(manager).unwrap_err(),
        ] {
            assert!(format!("{error:#}").contains("is not a NameProperty"));
        }

        fs::write(&source, &bytes).unwrap();
        let run = |dry_run: bool| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
            command
                .args(["import-save", "--source"])
                .arg(&source)
                .arg("--destination")
                .arg(&destination)
                .arg("--catalog")
                .arg(&catalog);
            if dry_run {
                command.arg("--dry-run");
            }
            command.output().unwrap()
        };
        let dry_run = run(true);
        assert!(dry_run.status.success(), "{:?}", dry_run.stderr);
        let report: Value = serde_json::from_slice(&dry_run.stdout).unwrap();
        assert_eq!(report["importable"], false);
        assert_eq!(report["world_imported"], false);
        assert_eq!(report["recorders"]["typed"], 2);
        // The class is still counted, but neither wrong-kind field contributes a row.
        assert_eq!(report["content"]["distinct"], 1);
        assert_eq!(report["content"]["name_references"], 1);
        assert_eq!(report["content"]["path_references"], 0);
        assert!(report["content"]["roles"].get("data_row").is_none());
        assert_eq!(
            report["blockers"],
            json!([{"blocker": "unexpected_recorder_row_field_types", "fields": 2}])
        );
        let issues = report["issues"]["issues"].as_array().unwrap();
        assert!(issues.iter().any(|issue| {
            issue["category"] == "unexpected_recorder_row_field_type"
                && issue["field"] == "row.quests"
        }));
        assert!(issues.iter().any(|issue| {
            issue["category"] == "unexpected_recorder_row_field_type"
                && issue["field"] == "row.faction_missions"
        }));

        let rejected = run(false);
        assert!(!rejected.status.success());
        assert!(rejected.stdout.is_empty());
        let fatal: Value = serde_json::from_slice(&rejected.stderr).unwrap();
        assert_eq!(fatal["event"], "fatal");
        assert_eq!(
            fatal["error"],
            format!(
                "import blocked by {}; run with --dry-run for the plan; no files were written",
                report["blockers"]
            )
        );
        assert_eq!(fatal["issues"], report["issues"]);
        for stream in [&dry_run.stdout, &dry_run.stderr, &rejected.stderr] {
            let text = String::from_utf8_lossy(stream).to_ascii_lowercase();
            for private in [PATH, kind, "QuestName", "FactionMissionName", "123456789"] {
                assert!(
                    !text.contains(private.to_ascii_lowercase().as_str()),
                    "{text}"
                );
            }
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert!(!destination.exists());
    }
}

#[test]
fn class_variable_identity_accepts_names_and_preserves_legacy_strings() {
    let bytes = envelope(
        2,
        &variable_identity_recorders(&name_field("VariableName", ROW)),
    );
    let catalog = ContentCatalog::parse(&variable_identity_catalog()).unwrap();
    let plan = plan_import(bytes.as_slice(), &catalog).unwrap();
    assert!(plan.importable, "{:?}", plan.blockers);
    assert!(plan.issues.is_empty());
    assert_eq!(plan.content.name_references, 2);
    assert_eq!(
        plan.content.roles[&ContentRole::ClassVariable].references,
        3
    );
    assert_eq!(plan.content.roles[&ContentRole::Unclassified].references, 1);
}

fn variable_identity_catalog() -> String {
    format!("format = 1\n[references]\nclass_variable = ['{ROW}']\nunclassified = ['{PATH}']")
}

fn variable_identity_recorders(identity: &[u8]) -> [Vec<u8>; 3] {
    let string = |value| tag("VariableName", "StrProperty", &[0], &fstring(value));
    let element = [identity, end().as_slice()].concat();
    [
        recorder_with_fields(
            ACTOR,
            &[
                struct_tag(
                    "QuestVariables",
                    "QuestVariableRecord",
                    &[string(PATH), end()].concat(),
                ),
                struct_tag(
                    "TextVariables",
                    "ActorTextVariableRecord",
                    &[string(ROW), end()].concat(),
                ),
            ],
        ),
        recorder_with_fields(
            ACTOR,
            &[struct_tag(
                "BoolVariables",
                "ActorBoolVariableRecord",
                &element,
            )],
        ),
        recorder_with_fields(
            ACTOR,
            &[struct_array(
                "IntVariables",
                "ActorIntVariableRecord",
                &[element],
            )],
        ),
    ]
}

#[test]
fn class_variable_identity_rejects_mapped_strings() {
    assert_variable_identity_refused("StrProperty", &fstring(ROW));
}

#[test]
fn class_variable_identity_rejects_integers() {
    assert_variable_identity_refused("IntProperty", &123_456_789_i32.to_le_bytes());
}

fn assert_variable_identity_refused(kind: &str, payload: &[u8]) {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let destination = root.path().join("world");
    let sentinel = destination.join("sentinel");
    let catalog = root.path().join("catalog.toml");
    let identity = tag("VariableName", kind, &[0], payload);
    let bytes = envelope(2, &variable_identity_recorders(&identity));
    fs::write(&source, &bytes).unwrap();
    fs::write(&catalog, variable_identity_catalog()).unwrap();
    fs::create_dir(&destination).unwrap();
    fs::write(&sentinel, b"prior world").unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
    command
        .current_dir(root.path())
        .args(["import-save", "--source"])
        .arg(&source)
        .arg("--destination")
        .arg(&destination)
        .arg("--catalog")
        .arg(&catalog);
    let refused = command.output().unwrap();
    let dry_run = command.arg("--dry-run").output().unwrap();
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    assert!(dry_run.status.success(), "{:?}", dry_run.stderr);
    let plan: Value = serde_json::from_slice(&dry_run.stdout).unwrap();
    let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(
        plan["importable"], false,
        "{kind} identity made the plan importable"
    );
    assert_eq!(plan["world_imported"], false);
    assert_eq!(plan["recorders"]["typed"], 3);
    assert_eq!(plan["content"]["name_references"], 0);
    assert_eq!(plan["content"]["roles"]["class_variable"]["references"], 1);
    assert_eq!(
        plan["blockers"],
        json!([{"blocker": "unexpected_class_variable_field_types", "fields": 2}])
    );
    let issues = [1, 2].map(|index| {
        json!({
            "recorder_index": index,
            "field": "content.class_variable",
            "category": "unexpected_class_variable_field_type"
        })
    });
    assert_eq!(plan["issues"], json!({"issues": issues, "omitted": 0}));
    assert_eq!(fatal["issues"], plan["issues"]);
    for stream in [&dry_run.stdout, &dry_run.stderr, &refused.stderr] {
        let text = String::from_utf8_lossy(stream).to_ascii_lowercase();
        for private in [ROW, PATH, "VariableName", kind, "123456789"] {
            assert!(
                !text.contains(private.to_ascii_lowercase().as_str()),
                "{text}"
            );
        }
    }
    assert_eq!(fs::read(&source).unwrap(), bytes);
    assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
}

#[test]
fn field_issue_report_is_redacted_and_preserves_source_and_destination() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let destination = root.path().join("world");
    let bytes = envelope(
        2,
        &[recorder(
            ACTOR,
            &Body {
                translation: [f32::NAN, 2.0, 3.0],
                gap: true,
                owner_byte: false,
                class_as_int: true,
                read_fields: false,
            },
        )],
    );
    fs::write(&source, &bytes).unwrap();
    let before = fs::read(&source).unwrap();
    let plan = plan_import(bytes.as_slice(), &ContentCatalog::empty()).unwrap();
    let categories: Vec<_> = plan
        .issues
        .issues
        .iter()
        .map(|issue| issue.category)
        .collect();
    assert!(categories.contains(&ImportIssueCategory::UnmappedContent));
    assert!(categories.contains(&ImportIssueCategory::UnexpectedBaseFieldType));
    assert!(categories.contains(&ImportIssueCategory::UninterpretedValues));
    assert!(categories.contains(&ImportIssueCategory::NonFiniteTransform));
    let report = serde_json::to_value(&plan).unwrap();
    let text = report.to_string().to_ascii_lowercase();
    for private in ["secret", "actorclassname", "secret plain text"] {
        assert!(!text.contains(private), "{text}");
    }
    assert!(!destination.exists());
    assert_eq!(fs::read(&source).unwrap(), before);
}

#[test]
fn field_issue_report_caps_repeated_failures_and_keeps_aggregate_counts() {
    let recorders: Vec<_> = (0..=MAX_IMPORT_ISSUES)
        .map(|_| {
            recorder(
                ACTOR,
                &Body {
                    translation: [0.0, 0.0, 0.0],
                    gap: false,
                    owner_byte: false,
                    class_as_int: false,
                    read_fields: false,
                },
            )
        })
        .collect();
    let root = TempDir::new().unwrap();
    let source = root.path().join("authored.json");
    let destination = root.path().join("world");
    let bytes = envelope(2, &recorders);
    fs::write(&source, &bytes).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
    command
        .args(["import-save", "--source"])
        .arg(&source)
        .arg("--destination")
        .arg(&destination);
    let refused = command.output().unwrap();
    let dry = command.arg("--dry-run").output().unwrap();
    assert!(!refused.status.success());
    assert!(dry.status.success());
    let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
    let plan: Value = serde_json::from_slice(&dry.stdout).unwrap();
    let issues = &plan["issues"];
    assert_eq!(&fatal["issues"], issues);
    assert_eq!(
        issues["issues"].as_array().unwrap().len(),
        MAX_IMPORT_ISSUES
    );
    let omitted = issues["omitted"].as_u64().unwrap();
    assert!(omitted > 0);
    let blocker = plan["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["blocker"] == "unmapped_content")
        .unwrap();
    assert_eq!(
        blocker["references"].as_u64().unwrap(),
        MAX_IMPORT_ISSUES as u64 + omitted
    );
    let roles = plan["content"]["roles"].as_object().unwrap();
    let occurrences = recorders.len() as u64;
    for role in ["actor_class", "actor_path", "class_variable", "data_row"] {
        assert_eq!(roles[role]["unmapped_distinct"], 1);
        assert_eq!(roles[role]["unmapped_references"], occurrences);
    }
    assert_eq!(roles["unclassified"]["unmapped_distinct"], 2);
    assert_eq!(
        roles["unclassified"]["unmapped_references"],
        2 * occurrences
    );
    assert_eq!(roles["instance_name"]["references"], occurrences);
    assert_eq!(roles["instance_name"]["unmapped_references"], 0);
    for report in [&dry.stdout, &refused.stderr] {
        let report = std::str::from_utf8(report).unwrap();
        for private in [
            ROW,
            PATH,
            "SecretObject_C_7",
            "SecretTile",
            "secret-prospect",
        ] {
            assert!(!report.contains(private));
        }
    }
    assert_eq!(fs::read(&source).unwrap(), bytes);
    assert!(!destination.exists());
}

#[test]
fn table_catalog_counts_distinct_rows_and_authored_overlap() {
    let root = TempDir::new().unwrap();
    let profile = row_profile();
    publish_rows(
        &root,
        &profile,
        &[
            (
                "Items/D_ItemsStatic.json",
                pak_writer::table_json(&[ROW, "Other", "CASE"]),
            ),
            (
                "Stats/D_Stats.json",
                pak_writer::table_json(&[&ROW.to_ascii_lowercase(), "Other", "case"]),
            ),
        ],
    )
    .unwrap();
    let empty = ContentCatalog::empty();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    let catalog = empty
        .with_installed_row_catalog(root.path(), &profile)
        .unwrap();
    assert!(!catalog.is_empty());
    assert_eq!(catalog.len(), 3);
    let source =
        string_reference_source(&[tag("ItemStaticData", "StrProperty", &[0], &fstring(ROW))]);
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(plan.catalog_references, 3);
    assert!(plan.importable);
    assert!(format!("{catalog:?}").contains("references: 3"));

    // Repeated attachment and rows shared across tables add no references.
    let catalog = catalog
        .with_installed_row_catalog(root.path(), &profile)
        .unwrap();
    assert_eq!(catalog.len(), 3);

    for authored in [
        ContentCatalog::from_references([ROW, "AuthoredOnly"]),
        ContentCatalog::parse(&format!(
            "format = 1\n[references]\nactor_class = [\"{ROW}\", \"AuthoredOnly\"]\ndata_row = [\"{ROW}\"]\n"
        ))
        .unwrap(),
    ] {
        let catalog = authored
            .with_installed_row_catalog(root.path(), &profile)
            .unwrap();
        assert_eq!(catalog.len(), 4);
        assert_eq!(plan_import(source.as_slice(), &catalog).unwrap().catalog_references, 4);
    }

    // Case-sensitive authored spellings still count separately. A table row
    // covered by either spelling does not add a third entry.
    let catalog = ContentCatalog::from_references(["Case", "CASE"])
        .with_installed_row_catalog(root.path(), &profile)
        .unwrap();
    assert_eq!(catalog.len(), 4);
    let source =
        string_reference_source(&[tag("ActorPathName", "StrProperty", &[0], &fstring("case"))]);
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(
        plan.content.roles[&ContentRole::ActorPath].unmapped_distinct,
        1
    );
    assert!(!plan.importable);
}

#[test]
fn import_cli_uses_only_surveyed_identity_rows_and_preserves_input_and_destination() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let destination = root.path().join("world");
    let sentinel = destination.join("sentinel");
    let catalog = root.path().join("catalog.toml");
    let prospect = "FixtureProspect";
    let unsurveyed = "FixtureUnsurveyed";
    let bytes = envelope_with_prospect_keys(
        2,
        &[
            recorder(ACTOR, &CLEAN),
            recorder_with_fields(ACTOR, &[name_field("ItemRowName", unsurveyed)]),
        ],
        Some(prospect),
        None,
    );
    fs::write(&source, &bytes).unwrap();
    fs::create_dir(&destination).unwrap();
    fs::write(&sentinel, b"prior world").unwrap();
    let mut receipt = publish_rows(
        &root,
        &row_profile(),
        &[
            (
                "Items/D_ItemsStatic.json",
                pak_writer::table_json(&[&ROW.to_ascii_lowercase()]),
            ),
            (
                "Prospects/D_ProspectList.json",
                pak_writer::table_json(&[&prospect.to_ascii_lowercase()]),
            ),
            ("D_Unsurveyed.json", pak_writer::table_json(&[unsurveyed])),
            (
                "D_Unrelated.json",
                b"malformed JSON outside the survey".to_vec(),
            ),
        ],
    )
    .unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    let artifact = official.join(OFFICIAL_ROW_CATALOG);
    let mut projection: Value = serde_json::from_slice(&fs::read(&artifact).unwrap()).unwrap();
    assert!(projection["tables"].get("D_Unsurveyed").is_none());
    // Even a well-formed extra table in a digest-matching artifact cannot
    // extend the installer's survey.
    projection["tables"]["D_Unsurveyed"] = json!([unsurveyed]);
    rewrite_row_projection(&artifact, &projection, &mut receipt);

    let run = |installed: bool, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["import-save", "--source"])
            .arg(&source)
            .arg("--destination")
            .arg(&destination)
            .arg("--catalog")
            .arg(&catalog)
            .args(args);
        if installed {
            // Exercise the default release profile as well as the explicit
            // profile used by the scoped-row CLI test.
            command.arg("--installed-data-dir").arg(root.path());
        }
        let output = command.output().unwrap();
        for stream in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(stream);
            assert!(!text.contains(ROW) && !text.contains(unsurveyed) && !text.contains(prospect));
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
        output
    };
    let plan = |installed| {
        let output = run(installed, &["--dry-run"]);
        assert!(output.status.success(), "{:?}", output.stderr);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["world_imported"], false);
        report
    };
    fs::write(&catalog, clean_catalog("")).unwrap();
    assert_eq!(plan(false)["content"]["unmapped_references"], 3);
    let partial = plan(true);
    assert_eq!(partial["importable"], false);
    assert_eq!(
        partial["blockers"],
        json!([{"blocker": "unmapped_content", "distinct": 1, "references": 1}])
    );

    fs::write(
        &catalog,
        clean_catalog(&format!("data_row = ['{unsurveyed}']\n")),
    )
    .unwrap();
    let installed = plan(true);
    assert_eq!(installed["importable"], true);
    let refused = run(true, &[]);
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no files were written"));

    fs::write(
        &catalog,
        clean_catalog(&format!(
            "data_row = ['{unsurveyed}', '{ROW}', '{prospect}']\n"
        )),
    )
    .unwrap();
    assert_eq!(plan(false), installed);

    let legacy = run(false, &["--dry-run", "--data-pak", "never-open-this.pak"]);
    assert!(!legacy.status.success());
    assert!(legacy.stdout.is_empty());
    let error = String::from_utf8_lossy(&legacy.stderr);
    for guidance in [
        "--data-pak",
        "install-official-data",
        "--installed-data-dir",
        "--catalog",
    ] {
        assert!(error.contains(guidance), "{error}");
    }
    assert!(!error.contains("never-open-this.pak"), "{error}");
}

fn rewrite_row_projection(artifact: &Path, projection: &Value, receipt: &mut Value) {
    let bytes = serde_json::to_vec(projection).unwrap();
    receipt["catalog"]["size"] = json!(bytes.len());
    receipt["catalog"]["sha256"] = json!(icarus_bevy::steam_fetch::hex(&Sha256::digest(&bytes)));
    fs::write(artifact, bytes).unwrap();
    fs::write(
        artifact.with_file_name("install.json"),
        serde_json::to_vec(receipt).unwrap(),
    )
    .unwrap();
}

#[test]
fn import_cli_refuses_unverified_installed_rows_before_planning() {
    let root = TempDir::new().unwrap();
    let profile = row_profile();
    let source = root.path().join("source.json");
    let destination = root.path().join("missing-world");
    let bytes = envelope(2, &quest_row_recorders(ROW, ROW));
    fs::write(&source, &bytes).unwrap();
    let mut receipt = publish_rows(
        &root,
        &profile,
        &[("D_Quests.json", pak_writer::table_json(&[ROW]))],
    )
    .unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    let receipt_path = official.join("install.json");
    let artifact = official.join(OFFICIAL_ROW_CATALOG);
    let original = fs::read(&artifact).unwrap();
    let receipt_bytes = fs::read(&receipt_path).unwrap();

    let rejects = |reason: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .args(["import-save", "--dry-run", "--source"])
            .arg(&source)
            .arg("--destination")
            .arg(&destination)
            .arg("--installed-data-dir")
            .arg(root.path())
            .arg("--release-profile")
            .arg(import_release_path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(reason) && !error.contains(ROW), "{error}");
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert!(!destination.exists());
    };

    let lock = fs::File::open(&official).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    rejects("lock official data directory");
    lock.unlock().unwrap();
    drop(lock);

    fs::remove_file(&receipt_path).unwrap();
    rejects("read official data install record");
    fs::write(&receipt_path, b"{").unwrap();
    rejects("official data install record");
    let mut stale = receipt.clone();
    stale["build_id"] = json!(profile.pin.build_id - 1);
    fs::write(&receipt_path, serde_json::to_vec(&stale).unwrap()).unwrap();
    rejects("does not match release build");
    stale = receipt.clone();
    stale.as_object_mut().unwrap().remove("catalog");
    fs::write(&receipt_path, serde_json::to_vec(&stale).unwrap()).unwrap();
    rejects("has no row catalog; refresh with install-official-data");
    fs::write(&receipt_path, &receipt_bytes).unwrap();

    fs::remove_file(&artifact).unwrap();
    rejects("open row identity catalog");
    let mut changed = original.clone();
    changed[0] = b'[';
    fs::write(&artifact, changed).unwrap();
    rejects("SHA-256 differs from its receipt");
    let mut projection: Value = serde_json::from_slice(&original).unwrap();
    projection["tables"]
        .as_object_mut()
        .unwrap()
        .remove("D_Quests");
    rewrite_row_projection(&artifact, &projection, &mut receipt);
    rejects("lacks surveyed table D_Quests");
    projection["tables"]["D_Quests"] = json!([{"Name": ROW, "Value": 123}]);
    rewrite_row_projection(&artifact, &projection, &mut receipt);
    rejects("row identity catalog JSON");
}

#[test]
fn installed_prospect_resolution_requires_its_table_for_every_occurrence() {
    let profile = row_profile();
    let body = [
        tag("ItemStaticData", "NameProperty", &[0], &fstring(ROW)),
        end(),
        vec![0; 4],
    ]
    .concat();
    for prospect_table in [false, true] {
        let root = TempDir::new().unwrap();
        let mut members = vec![("Items/D_ItemsStatic.json", pak_writer::table_json(&[ROW]))];
        if prospect_table {
            members.push((
                "Prospects/D_ProspectList.json",
                pak_writer::table_json(&[&ROW.to_ascii_lowercase()]),
            ));
        }
        publish_rows(&root, &profile, &members).unwrap();
        let catalog = ContentCatalog::empty()
            .with_installed_row_catalog(root.path(), &profile)
            .unwrap();
        for version in [1, 2] {
            let source = envelope_with_prospect_keys(
                version,
                &[recorder_bytes(ACTOR, &body)],
                Some(if version == 1 {
                    "SecretOverwritten"
                } else {
                    ROW
                }),
                (version == 1).then_some(ROW),
            );
            let plan = plan_import(source.as_slice(), &catalog).unwrap();
            assert_eq!(plan.importable, prospect_table);
            assert_eq!(plan.content.distinct, 1);
            assert_eq!(
                plan.content.unmapped_references,
                usize::from(!prospect_table)
            );
            assert_eq!(
                plan.content.roles[&ContentRole::DataRow],
                RoleCount {
                    references: 2,
                    distinct: 1,
                    unmapped_distinct: usize::from(!prospect_table),
                    unmapped_references: usize::from(!prospect_table),
                }
            );
            assert_eq!(
                plan.classes
                    .values()
                    .map(|class| class.unmapped_references)
                    .sum::<usize>(),
                0
            );
            assert_eq!(
                plan.blockers,
                if prospect_table {
                    vec![]
                } else {
                    vec![ImportBlocker::UnmappedContent {
                        distinct: 1,
                        references: 1,
                    }]
                }
            );
        }
        for role in ["data_row", "actor_class"] {
            let explicit =
                ContentCatalog::parse(&format!("format = 1\n[references]\n{role} = [\"{ROW}\"]\n"))
                    .unwrap();
            let explicit = explicit
                .with_installed_row_catalog(root.path(), &profile)
                .unwrap();
            let source =
                envelope_with_prospect_keys(2, &[recorder_bytes(ACTOR, &body)], Some(ROW), None);
            assert_eq!(
                plan_import(source.as_slice(), &explicit)
                    .unwrap()
                    .importable,
                prospect_table || role == "data_row"
            );
        }
        let any = ContentCatalog::from_references([ROW])
            .with_installed_row_catalog(root.path(), &profile)
            .unwrap();
        let source =
            envelope_with_prospect_keys(2, &[recorder_bytes(ACTOR, &body)], Some(ROW), None);
        assert!(plan_import(source.as_slice(), &any).unwrap().importable);
    }
}

#[test]
fn root_content_requires_its_role_and_reports_no_values() {
    let body = [end(), vec![0; 4]].concat();
    let recorders = [recorder_bytes(ACTOR, &body)];
    let key = "PrivateRootContent";
    let settings = [key];
    for version in [1, 2] {
        for field in 0..3 {
            let source = envelope_with_root_content(
                version,
                &recorders,
                None,
                None,
                (field == 0).then_some(key),
                (field == 1).then_some(key),
                if field == 2 { &settings } else { &[] },
            );
            for role in [
                None,
                Some("actor_class"),
                Some("data_row"),
                Some("unclassified"),
            ] {
                let catalog = role.map_or_else(ContentCatalog::empty, |role| {
                    ContentCatalog::parse(&format!(
                        "format = 1\n[references]\n{role} = [\"{key}\"]\n"
                    ))
                    .unwrap()
                });
                let plan = plan_import(source.as_slice(), &catalog).unwrap();
                let mapped = role
                    == Some(if field == 0 {
                        "unclassified"
                    } else {
                        "data_row"
                    });
                assert_eq!(
                    plan.importable, mapped,
                    "version {version}, field {field}, role {role:?}"
                );
                assert_eq!(
                    plan.blockers,
                    if mapped {
                        vec![]
                    } else {
                        vec![ImportBlocker::UnmappedContent {
                            distinct: 1,
                            references: 1,
                        }]
                    }
                );
                assert!(!plan.world_imported);
                assert_eq!(plan.content.distinct, 1);
                assert_eq!(plan.content.unmapped_references, usize::from(!mapped));
                assert_eq!(plan.content.name_references, 0);
                assert_eq!(plan.content.path_references, 0);
                assert!(!serde_json::to_string(&plan).unwrap().contains(key));
                assert!(!format!("{plan:?}").contains(key));
            }
        }
    }
    for version in [1, 2] {
        for value in [None, Some("")] {
            let source =
                envelope_with_root_content(version, &recorders, None, None, value, value, &[""]);
            let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
            assert!(plan.importable);
            assert_eq!(plan.content.distinct, 0);
        }
    }
}

#[test]
fn root_content_migration_clears_info_but_preserves_map() {
    let body = [end(), vec![0; 4]].concat();
    let recorders = [recorder_bytes(ACTOR, &body)];
    let source = envelope_with_root_content(
        0,
        &recorders,
        Some(ROW),
        Some(ROW),
        Some(PATH),
        Some(ROW),
        &[ROW],
    );
    let plan = plan_import(source.as_slice(), &ContentCatalog::empty()).unwrap();
    assert_eq!(plan.recorders.retained, 0);
    assert_eq!(plan.content.distinct, 1);
    assert_eq!(plan.content.unmapped_references, 1);
    assert_eq!(plan.content.roles.len(), 1);
    assert_eq!(plan.content.roles[&ContentRole::Unclassified].references, 1);
    assert!(plan.blockers.contains(&ImportBlocker::NoRetainedRecorders));
}

#[test]
fn root_content_aggregates_occurrences_and_roles_with_recorders() {
    let body = [
        tag("ItemStaticData", "NameProperty", &[0], &fstring(ROW)),
        end(),
        vec![0; 4],
    ]
    .concat();
    let recorders = [recorder_bytes(ACTOR, &body)];
    for role in ["data_row", "unclassified"] {
        let catalog =
            ContentCatalog::parse(&format!("format = 1\n[references]\n{role} = [\"{ROW}\"]\n"))
                .unwrap();
        let source = envelope_with_root_content(
            2,
            &recorders,
            Some(ROW),
            None,
            Some(ROW),
            Some(ROW),
            &[ROW, ROW],
        );
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert!(!plan.importable);
        assert_eq!(plan.content.distinct, 1);
        assert_eq!(plan.content.unmapped_distinct, 1);
        let data_row = &plan.content.roles[&ContentRole::DataRow];
        let unclassified = &plan.content.roles[&ContentRole::Unclassified];
        assert_eq!(data_row.references, 5);
        assert_eq!(unclassified.references, 1);
        let data_row_unmapped = if role == "data_row" { 0 } else { 5 };
        let unclassified_unmapped = usize::from(role != "unclassified");
        assert_eq!(data_row.unmapped_references, data_row_unmapped);
        assert_eq!(unclassified.unmapped_references, unclassified_unmapped);
        assert_eq!(
            plan.content.unmapped_references,
            data_row_unmapped + unclassified_unmapped
        );
    }
}

#[test]
fn generic_root_rows_cannot_overwrite_an_unmapped_prospect_occurrence() {
    let root = TempDir::new().unwrap();
    let profile = row_profile();
    publish_rows(
        &root,
        &profile,
        &[("Items/D_ItemsStatic.json", pak_writer::table_json(&[ROW]))],
    )
    .unwrap();
    let catalog = ContentCatalog::empty()
        .with_installed_row_catalog(root.path(), &profile)
        .unwrap();
    let body = [
        tag("ItemStaticData", "NameProperty", &[0], &fstring(ROW)),
        end(),
        vec![0; 4],
    ]
    .concat();
    let source = envelope_with_root_content(
        2,
        &[recorder_bytes(ACTOR, &body)],
        Some(ROW),
        None,
        None,
        Some(ROW),
        &[ROW, ROW],
    );
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert!(!plan.importable);
    assert_eq!(plan.content.unmapped_references, 1);
    assert_eq!(plan.content.unmapped_distinct, 1);
    assert_eq!(
        plan.content.roles[&ContentRole::DataRow],
        RoleCount {
            references: 5,
            distinct: 1,
            unmapped_distinct: 1,
            unmapped_references: 1,
        }
    );
}

// Authored declarations only. They do not provide runtime archetypes or world
// geometry, and a plan passing these checks must still never write a world.
const SCOPED_CATALOG: &str = r#"
format = 2
[references]
data_row = ["PrivateRow"]
unclassified = ["PrivateMapA", "PrivateMapMissing", "PrivateVariable", "PrivateTile"]
[[world.classes]]
name = "PrivateClassA"
variables = ["PrivateVariable"]
[[world.classes]]
name = "PrivateClassB"
[[world.maps]]
name = "PrivateMapA"
tiles = ["PrivateTile"]
[[world.maps.actors]]
path = "/Game/Private/Placement"
class = "PrivateClassA"
[[world.maps]]
name = "PrivateMapB"
[[world.maps.actors]]
path = "/Game/Private/Placement"
class = "PrivateClassB"
"#;

fn scoped_recorder(class: Option<&str>, path: Option<&str>, variable: bool, tile: bool) -> Vec<u8> {
    let mut fields = Vec::new();
    if let Some(class) = class {
        fields.push(tag("ActorClassName", "NameProperty", &[0], &fstring(class)));
    }
    if let Some(path) = path {
        fields.push(tag("ActorPathName", "StrProperty", &[0], &fstring(path)));
    }
    if variable {
        fields.push(struct_tag(
            "Variables",
            "ActorBoolVariableRecord",
            &[
                tag(
                    "VariableName",
                    "NameProperty",
                    &[0],
                    &fstring("PrivateVariable"),
                ),
                end(),
            ]
            .concat(),
        ));
    }
    if tile {
        fields.push(struct_tag(
            "Tile",
            "FLODTileRecorderRecord",
            &[
                tag("TileName", "NameProperty", &[0], &fstring("PrivateTile")),
                end(),
            ]
            .concat(),
        ));
    }
    fields.push(end());
    fields.push(vec![0; 4]);
    recorder_bytes(ACTOR, &fields.concat())
}

#[test]
fn scoped_world_references_require_the_saved_map_and_owner_class() {
    let catalog = ContentCatalog::parse(SCOPED_CATALOG).unwrap();
    assert!(!catalog.is_empty());
    assert_eq!(catalog.len(), 9);
    let recorder = scoped_recorder(
        Some("PrivateClassA"),
        Some("/Game/Private/Placement"),
        true,
        true,
    );
    let source = envelope_with_root_content(
        2,
        &[recorder],
        None,
        None,
        Some("PrivateMapA"),
        Some("PrivateRow"),
        &[],
    );
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert!(plan.importable, "{:?}", plan.blockers);
    assert!(!plan.world_imported);
    assert_eq!(
        plan.content.roles[&ContentRole::WorldMap].unmapped_distinct,
        0
    );
    assert_eq!(plan.content.distinct, 6);
    assert_eq!(plan.catalog_references, 9);
    for text in [
        format!("{catalog:?}"),
        format!("{plan:?}"),
        serde_json::to_string(&plan).unwrap(),
    ] {
        assert!(!text.contains("Private"), "{text}");
    }

    // The path exists in both maps, but has a different class in the second;
    // its tile is absent there. Flat unclassified entries cannot override it.
    let recorder = scoped_recorder(
        Some("PrivateClassA"),
        Some("/Game/Private/Placement"),
        true,
        true,
    );
    let source =
        envelope_with_root_content(2, &[recorder], None, None, Some("PrivateMapB"), None, &[]);
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnmappedContent {
            distinct: 2,
            references: 2
        }]
    );
    assert_eq!(
        plan.content.roles[&ContentRole::ActorPath].unmapped_distinct,
        1
    );
    assert_eq!(
        plan.content.roles[&ContentRole::WorldTile].unmapped_distinct,
        1
    );

    // This class matches the second placement, but does not declare the variable.
    let recorder = scoped_recorder(
        Some("PrivateClassB"),
        Some("/Game/Private/Placement"),
        true,
        false,
    );
    let source =
        envelope_with_root_content(2, &[recorder], None, None, Some("PrivateMapB"), None, &[]);
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnmappedContent {
            distinct: 1,
            references: 1
        }]
    );
    assert_eq!(
        plan.content.roles[&ContentRole::ActorPath].unmapped_distinct,
        0
    );
    assert_eq!(
        plan.content.roles[&ContentRole::ClassVariable].unmapped_distinct,
        1
    );
}

#[test]
fn scoped_resolution_keeps_every_occurrence_in_its_own_class_context() {
    let catalog = ContentCatalog::parse(SCOPED_CATALOG).unwrap();
    let a = scoped_recorder(Some("PrivateClassA"), None, true, false);
    let b = scoped_recorder(Some("PrivateClassB"), None, true, false);
    for recorders in [[a.clone(), b.clone()], [b.clone(), a.clone()]] {
        let source =
            envelope_with_root_content(2, &recorders, None, None, Some("PrivateMapA"), None, &[]);
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert_eq!(
            plan.blockers,
            vec![ImportBlocker::UnmappedContent {
                distinct: 1,
                references: 1
            }]
        );
        assert_eq!(
            plan.content.roles[&ContentRole::ClassVariable],
            RoleCount {
                references: 2,
                distinct: 1,
                unmapped_distinct: 1,
                unmapped_references: 1,
            }
        );
        assert_eq!(plan.classes["C001"].unmapped_references, 1);
    }
}

#[test]
fn scoped_world_context_cannot_be_missing_or_inferred_from_a_matching_name() {
    let catalog = ContentCatalog::parse(SCOPED_CATALOG).unwrap();
    for map in [
        None,
        Some(""),
        Some("PrivateMapMissing"),
        Some("privatemapa"),
    ] {
        let source = envelope_with_root_content(
            2,
            &[scoped_recorder(None, None, false, false)],
            None,
            None,
            map,
            None,
            &[],
        );
        let plan = plan_import(source.as_slice(), &catalog).unwrap();
        assert!(!plan.importable);
        if map.is_none_or(str::is_empty) {
            assert_eq!(plan.blockers, vec![ImportBlocker::MissingWorldMap]);
        } else {
            assert_eq!(
                plan.blockers,
                vec![ImportBlocker::UnmappedContent {
                    distinct: 1,
                    references: 1
                }]
            );
            assert_eq!(
                plan.content.roles[&ContentRole::WorldMap].unmapped_distinct,
                1
            );
        }
    }
    let source = envelope_with_root_content(
        2,
        &[scoped_recorder(
            None,
            Some("/Game/Private/Placement"),
            true,
            false,
        )],
        None,
        None,
        Some("PrivateMapA"),
        None,
        &[],
    );
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnmappedContent {
            distinct: 2,
            references: 2
        }]
    );
}

#[test]
fn scoped_catalog_rejects_legacy_world_role_bypasses() {
    for role in ["actor_class", "actor_path", "world_tile", "class_variable"] {
        let text = SCOPED_CATALOG.replace(
            "[references]",
            &format!("[references]\n{role} = [\"PrivateBypass\"]"),
        );
        let error = format!("{:#}", ContentCatalog::parse(&text).unwrap_err());
        assert!(error.contains("scoped world roles"), "{error}");
        assert!(!error.contains("Private"));
    }
    for text in ["format = 2", "format = 1\n[world]"] {
        let error = ContentCatalog::parse(text).unwrap_err().to_string();
        assert!(
            error.contains("format 2 requires world declarations"),
            "{error}"
        );
    }
    let oversized = format!("format = 1\n#{}", "x".repeat(4 * 1024 * 1024));
    assert!(
        ContentCatalog::parse(&oversized)
            .unwrap_err()
            .to_string()
            .contains("4 MiB")
    );
}

#[test]
fn installed_rows_cannot_resolve_scoped_world_references() {
    let root = TempDir::new().unwrap();
    let profile = row_profile();
    publish_rows(
        &root,
        &profile,
        &[(
            "D_ItemsStatic.json",
            pak_writer::table_json(&["PrivateMissingClass"]),
        )],
    )
    .unwrap();
    let catalog = ContentCatalog::parse(SCOPED_CATALOG)
        .unwrap()
        .with_installed_row_catalog(root.path(), &profile)
        .unwrap();
    let source = envelope_with_root_content(
        2,
        &[scoped_recorder(
            Some("PrivateMissingClass"),
            None,
            false,
            false,
        )],
        None,
        None,
        Some("PrivateMapA"),
        Some("PrivateMissingClass"),
        &[],
    );
    let plan = plan_import(source.as_slice(), &catalog).unwrap();
    assert_eq!(
        plan.content.roles[&ContentRole::DataRow].unmapped_distinct,
        0
    );
    assert_eq!(
        plan.content.roles[&ContentRole::ActorClass].unmapped_distinct,
        1
    );
    assert_eq!(
        plan.blockers,
        vec![ImportBlocker::UnmappedContent {
            distinct: 1,
            references: 1
        }]
    );
}

#[test]
fn scoped_catalog_cli_reports_context_and_never_writes_an_import() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let catalog = root.path().join("world.toml");
    let destination = root.path().join("destination");
    let bytes = envelope_with_root_content(
        2,
        &[scoped_recorder(
            Some("PrivateClassA"),
            Some("/Game/Private/Placement"),
            true,
            true,
        )],
        None,
        None,
        Some("PrivateMapA"),
        None,
        &[],
    );
    fs::write(&source, &bytes).unwrap();
    fs::write(&catalog, SCOPED_CATALOG).unwrap();
    for (existing, dry_run) in [(false, true), (false, false), (true, true), (true, false)] {
        let sentinel = destination.join("sentinel");
        if existing && !destination.exists() {
            fs::create_dir(&destination).unwrap();
            fs::write(&sentinel, b"prior world").unwrap();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .arg("import-save")
            .arg("--source")
            .arg(&source)
            .arg("--destination")
            .arg(&destination)
            .arg("--catalog")
            .arg(&catalog);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.success(), dry_run);
        if dry_run {
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["importable"], true);
            assert_eq!(report["world_imported"], false);
            assert_eq!(report["content"]["roles"]["world_map"]["references"], 1);
        } else {
            assert!(String::from_utf8_lossy(&output.stderr).contains("writing is not implemented"));
        }
        assert_eq!(destination.exists(), existing);
        if existing {
            assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
            assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Private"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Private"));
    }
}

// Each body is below its existing framing limit and independently fits the
// default candidate policy. Together the scalar elements exceed the new
// aggregate ceiling. These bytes are authored, not a supplied-save sample.
fn dropped_budget_sources(version: i32, class: &str) -> (Vec<u8>, Vec<u8>) {
    let count = icarus_bevy::import_candidate::MAX_CANDIDATE_TYPED_ELEMENTS / 2 + 1;
    let body = [
        tag(
            "PrivateBudgetArray",
            "ArrayProperty",
            &[fstring("ByteProperty"), vec![0]].concat(),
            &[
                i32::try_from(count).unwrap().to_le_bytes().to_vec(),
                vec![7; count],
            ]
            .concat(),
        ),
        end(),
        vec![0; 4],
    ]
    .concat();
    let record = recorder_bytes(class, &body);
    (
        envelope(version, std::slice::from_ref(&record)),
        envelope(version, &[record.clone(), record]),
    )
}

#[test]
fn dropped_recorders_still_obey_the_whole_candidate_budget() {
    use icarus_bevy::experimental::typed_value::TypedBudgetExceeded;
    for (version, class) in [(0, "/Script/Icarus.Unregistered"), (2, NO_RECORDER)] {
        let (single, pair) = dropped_budget_sources(version, class);
        let candidate = DecodedImportCandidate::decode(single.as_slice()).unwrap();
        assert!(!candidate.recorders()[0].decision().retained);
        assert!(candidate.recorders()[0].typing().lossless().is_some());
        let plan = plan_decoded_import(&candidate, &ContentCatalog::empty()).unwrap();
        assert_eq!(plan.blockers, vec![ImportBlocker::NoRetainedRecorders]);
        assert_eq!(plan.recorders.typed, 0);
        drop(candidate);
        // Policy exhaustion cannot silently turn dropped typing into an
        // optional failure, or return a partial candidate/report instead.
        assert!(
            DecodedImportCandidate::decode(pair.as_slice())
                .unwrap_err()
                .is::<TypedBudgetExceeded>()
        );
        assert!(
            plan_import(pair.as_slice(), &ContentCatalog::empty())
                .unwrap_err()
                .is::<TypedBudgetExceeded>()
        );
        assert!(
            planned_actors(pair.as_slice())
                .err()
                .unwrap()
                .is::<TypedBudgetExceeded>()
        );
    }
}

#[test]
fn cli_budget_refusal_for_dropped_records_never_opens_the_destination() {
    let root = TempDir::new().unwrap();
    let source = root.path().join("source.json");
    let destination = root.path().join("destination");
    let (_, bytes) = dropped_budget_sources(0, "/Script/Icarus.Unregistered");
    fs::write(&source, &bytes).unwrap();
    for (existing, dry_run) in [(false, true), (false, false), (true, true), (true, false)] {
        let sentinel = destination.join("sentinel");
        if existing && !destination.exists() {
            fs::create_dir(&destination).unwrap();
            fs::write(&sentinel, b"prior world").unwrap();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .args(["import-save", "--source"])
            .arg(&source)
            .arg("--destination")
            .arg(&destination);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("typed allocation budget exceeded"),
            "{error}"
        );
        assert!(!error.contains("Private") && !error.contains("Unregistered"));
        assert_eq!(destination.exists(), existing);
        if existing {
            assert_eq!(fs::read(&sentinel).unwrap(), b"prior world");
            assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
}
