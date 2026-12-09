//! Authored framing and native geometry only; no supplied or original inputs.
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, write::ZlibEncoder};
use icarus_bevy::steam_fetch::hex;
use icarus_bevy::{
    config::ServerConfig,
    import_candidate::DecodedImportCandidate,
    import_plan::planned_actors_from_candidate,
    native_import::{
        CompiledC001InertBindings, PreparedC001InertImport, prepare_c001_inert_import,
        publish_new_c001_inert_import,
    },
    native_runtime::{
        NativeRotation, NativeWorldContext, native_world_bounds, update_native_actor,
    },
    native_world::{CompiledNativeCatalog, NativeTransform, prepare_authored_world},
    persistence::SnapshotStore,
    simulation::{
        C001InertImportState, DomainId, PreservedProspectState, SimulationClock, SnapshotMode,
        build_app, capture,
    },
};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use sha2::Sha256;

// Hold through child exit and fixture teardown: fork can briefly inherit a
// sibling test's advisory store lock before exec closes its descriptors.
static FIXTURE_LOCK: Mutex<()> = Mutex::new(());

const CATALOG: &str = r#"
native_format = 1
frame = "right_handed_z_up_meters"
[[classes]]
key = "private_box"
kind = "spatial_object_v1"
local_bounds = { min = [-1.0,-2.0,-1.0], max = [1.0,2.0,1.0] }
variables = []
[[maps]]
key = "private_map"
[[maps.tiles]]
key = "private_tile"
bounds = { min = [-100.0,-100.0,-100.0], max = [100.0,100.0,100.0] }
[[maps.placements]]
key = "zeta"
class = "private_box"
tile = "private_tile"
transform = { translation=[0.0,0.0,0.0], rotation=[0.0,0.0,0.0,1.0], scale=[1.0,1.0,1.0] }
[[maps.placements]]
key = "alpha"
class = "private_box"
tile = "private_tile"
transform = { translation=[0.0,0.0,0.0], rotation=[0.0,0.0,0.0,1.0], scale=[1.0,1.0,1.0] }
"#;

fn string(value: &str) -> Vec<u8> {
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

fn units(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

fn tag(name: &str, kind: &str, extra: &[u8], payload: &[u8]) -> Vec<u8> {
    [
        string(name),
        string(kind),
        i32::try_from(payload.len()).unwrap().to_le_bytes().to_vec(),
        vec![0; 4],
        extra.to_vec(),
        payload.to_vec(),
    ]
    .concat()
}

fn structure(name: &str, kind: &str, payload: &[u8]) -> Vec<u8> {
    tag(
        name,
        "StructProperty",
        &[string(kind), vec![0; 17]].concat(),
        payload,
    )
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn pose(index: usize) -> NativeTransform {
    if index == 1 {
        return NativeTransform {
            translation: [6.0, -0.0, -2.0],
            rotation: [1.0, 0.0, 0.0, 0.0],
            scale: [1.0, 3.0, 2.0],
        };
    }
    NativeTransform {
        translation: [5.0, 7.0, -2.0],
        rotation: [
            0.0,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ],
        scale: [2.0, 1.0, 3.0],
    }
}

fn recorder(class: &str, body: &[u8]) -> Vec<u8> {
    [
        tag("ComponentClassName", "StrProperty", &[0], &string(class)),
        tag(
            "BinaryData",
            "ArrayProperty",
            &[string("ByteProperty"), vec![0]].concat(),
            &[
                i32::try_from(body.len()).unwrap().to_le_bytes().as_slice(),
                body,
            ]
            .concat(),
        ),
        string("None"),
    ]
    .concat()
}

#[derive(Clone, Copy)]
enum UnsupportedOwner {
    Field,
    Class,
    Decision,
}

fn source(include_dropped: bool, unsupported_last: Option<UnsupportedOwner>) -> Vec<u8> {
    const C001: &str = "/Script/Icarus.ActorStateRecorderComponent";
    let mut records = Vec::new();
    for index in 0..2 {
        let pose = pose(index);
        let transform = [
            structure("Translation", "Vector", &floats(&pose.translation)),
            structure("Rotation", "Quat", &floats(&pose.rotation)),
            structure("Scale3D", "Vector", &floats(&pose.scale)),
            string("None"),
        ]
        .concat();
        let mut body = [
            tag(
                "ActorClassName",
                "NameProperty",
                &[0],
                &string("SecretAuthoredClass"),
            ),
            tag(
                "ActorPathName",
                "StrProperty",
                &[0],
                &string(&format!("SecretPath{index}")),
            ),
            tag(
                "ObjectFName",
                "NameProperty",
                &[0],
                &string(&format!("SecretObject{index}")),
            ),
            tag("bWasMovedToSubLevel", "BoolProperty", &[0, 0], &[]),
            tag("RecordedVersion", "IntProperty", &[0], &3_i32.to_le_bytes()),
            tag(
                "IcarusActorGUID",
                "IntProperty",
                &[0],
                &(99_i32 + index as i32).to_le_bytes(),
            ),
            structure("ActorTransform", "Transform", &transform),
        ]
        .concat();
        let mut class = C001;
        if index == 1 {
            match unsupported_last {
                Some(UnsupportedOwner::Field) => body.extend(tag(
                    "SecretUnsupported",
                    "IntProperty",
                    &[0],
                    &0_i32.to_le_bytes(),
                )),
                Some(UnsupportedOwner::Decision) => body.extend(tag(
                    "bSkipDefaultOwnerResolution",
                    "BoolProperty",
                    &[1, 0],
                    &[],
                )),
                Some(UnsupportedOwner::Class) => class = "/Script/Icarus.TreeRecorderComponent",
                None => {}
            }
        }
        body.extend(string("None"));
        body.extend([0; 4]);
        records.push(recorder(class, &body));
    }
    if include_dropped {
        let marker = [
            tag("SecretMarker", "IntProperty", &[0], &7_i32.to_le_bytes()),
            string("None"),
            vec![0; 4],
        ]
        .concat();
        records.insert(1, recorder("/Script/Icarus.NoRecorderComponent", &marker));
    }
    let prospect_id = [
        (-4_i32).to_le_bytes().to_vec(),
        [0x70_u16, 0xd800, 0x71, 0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect(),
    ]
    .concat();
    let info = [
        tag("ProspectID", "StrProperty", &[0], &prospect_id),
        tag("LobbyName", "StrProperty", &[0], &string("SecretLobby")),
        string("None"),
    ]
    .concat();
    let payload = [
        tag("Version", "IntProperty", &[0], &2_i32.to_le_bytes()),
        structure("ProspectInfo", "ProspectInfo", &info),
        tag(
            "ProspectMapName",
            "StrProperty",
            &[0],
            &string("SecretSourceMap"),
        ),
        structure("LastSavedDateTime", "DateTime", &(-42_i64).to_le_bytes()),
        tag(
            "StateRecorderBlobs",
            "ArrayProperty",
            &[string("StructProperty"), vec![0]].concat(),
            &[
                i32::try_from(records.len()).unwrap().to_le_bytes().to_vec(),
                structure("StateRecorderBlobs", "StateRecorderBlob", &records.concat()),
            ]
            .concat(),
        ),
        string("None"),
    ]
    .concat();
    let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
    compressed.write_all(&payload).unwrap();
    let compressed = compressed.finish().unwrap();
    let hash: String = Sha1::digest(&payload)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    serde_json::to_vec(&json!({"ProspectBlob": {
        "Hash": hash,
        "TotalLength":compressed.len(),"DataLength":0,"UncompressedLength":payload.len(),"BinaryBlob":STANDARD.encode(compressed)
    }})).unwrap()
}

fn inputs(
    include_dropped: bool,
    unsupported_last: Option<UnsupportedOwner>,
) -> (Vec<u8>, Arc<CompiledNativeCatalog>, Value) {
    let bytes = source(include_dropped, unsupported_last);
    let candidate = DecodedImportCandidate::decode(bytes.as_slice()).unwrap();
    let catalog = Arc::new(CompiledNativeCatalog::parse(CATALOG).unwrap());
    let digest: String = candidate
        .preserved()
        .payload_sha256()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect();
    let bindings = json!({
        "format":1,"expected_payload_sha256":digest,"native_catalog_id":catalog.identity(),
        "source_map": units("SecretSourceMap"), "native_map":"private_map",
        "coordinates":"right_handed_z_up_meters_quat_xyzw_world_space",
        "owners": (["zeta","alpha"].iter().enumerate().map(|(index, placement)| json!({
            "source_actor_class":units("SecretAuthoredClass"),"source_actor_path":units(&format!("SecretPath{index}")),
            "source_object_name":units(&format!("SecretObject{index}")),"source_icarus_guid":99+index,
            "native_placement":placement,"native_class":"private_box"
        })).collect::<Vec<_>>())
    });
    (bytes, catalog, bindings)
}

fn prepared() -> (DecodedImportCandidate, PreparedC001InertImport) {
    let (bytes, catalog, bindings) = inputs(false, None);
    let candidate = DecodedImportCandidate::decode(bytes.as_slice()).unwrap();
    let prepared = prepare_c001_inert_import(
        &candidate,
        catalog,
        &CompiledC001InertBindings::parse(&bindings.to_string()).unwrap(),
    )
    .unwrap();
    (candidate, prepared)
}

#[test]
fn complete_authored_import_survives_storage_activation_pose_edits_and_capture() {
    let _fixture = FIXTURE_LOCK.lock().unwrap();
    let (candidate, prepared) = prepared();
    let poses = planned_actors_from_candidate(&candidate).unwrap();
    let expected = prepared.snapshot().clone();
    assert_eq!(expected.schema_version, 5);
    let metadata = expected.native_import.as_ref().unwrap();
    assert_eq!(metadata.source_prospect_id, [0x70, 0xd800, 0x71]);
    assert_eq!(metadata.source_last_saved_date_time, Some(-42));
    let actors = &expected.native_world.as_ref().unwrap().actors;
    assert_eq!(actors[0].placement, "alpha");
    assert_eq!(actors[0].id, DomainId(1));
    assert_eq!(actors[0].transform, pose(1));
    assert_eq!(actors[1].id, DomainId(2));
    assert_eq!(actors[1].transform, pose(0));
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("world");
    publish_new_c001_inert_import(prepared, &data).unwrap();
    let mut store = SnapshotStore::open(&data).unwrap();
    let loaded = store.load().unwrap().unwrap().snapshot;
    assert_eq!(loaded, expected);
    let owners = &loaded.native_import.as_ref().unwrap().owners;
    let actors = &loaded.native_world.as_ref().unwrap().actors;
    assert_eq!(poses.len(), owners.len());
    for planned in poses {
        let owner = owners
            .iter()
            .find(|owner| owner.source_index == planned.source_index)
            .unwrap();
        let actor = actors.iter().find(|actor| actor.id == owner.id).unwrap();
        assert_eq!(actor.transform.translation, planned.translation);
        assert_eq!(actor.transform.rotation, planned.rotation);
        assert_eq!(actor.transform.scale, planned.scale);
    }
    let mut app = build_app(&ServerConfig::default(), &loaded).unwrap();
    assert_eq!(capture(app.world_mut()).unwrap(), expected);
    let old_bounds = native_world_bounds(app.world_mut(), DomainId(1)).unwrap();
    let changed = NativeTransform {
        translation: [-7.0, 8.0, 9.0],
        scale: [1.0, 2.0, 1.0],
        ..pose(0)
    };
    update_native_actor(app.world_mut(), DomainId(1), changed.clone(), Vec::new()).unwrap();
    app.world_mut().resource_mut::<SimulationClock>().tick = 19;
    let captured = capture(app.world_mut()).unwrap();
    assert_eq!(captured.schema_version, 5);
    assert_eq!(captured.tick, 19);
    assert_eq!(captured.native_import, expected.native_import);
    assert_eq!(captured.preserved_prospect, expected.preserved_prospect);
    assert_eq!(
        captured.native_world.as_ref().unwrap().actors[0].transform,
        changed
    );
    assert_ne!(
        native_world_bounds(app.world_mut(), DomainId(1)).unwrap(),
        old_bounds
    );
    store.save(&captured).unwrap();
    let loaded = store.load().unwrap().unwrap().snapshot;
    assert_eq!(loaded, captured);
    let mut reloaded = build_app(&ServerConfig::default(), &loaded).unwrap();
    assert_eq!(capture(reloaded.world_mut()).unwrap(), captured);
    assert_eq!(
        captured
            .preserved_prospect
            .as_ref()
            .unwrap()
            .decode()
            .unwrap()
            .to_inner_payload()
            .unwrap(),
        candidate.payload()
    );
}

#[test]
fn imported_capture_refuses_missing_or_changed_context_and_allows_repair() {
    let _fixture = FIXTURE_LOCK.lock().unwrap();
    let (_, prepared) = prepared();
    let initial = prepared.snapshot().clone();
    let temporary = tempfile::tempdir().unwrap();
    let mut store = SnapshotStore::open(temporary.path()).unwrap();
    store.save_new(&initial).unwrap();
    let prior = fs::read(temporary.path().join("manifest.json")).unwrap();
    let mut app = build_app(&ServerConfig::default(), &initial).unwrap();
    let context = app
        .world_mut()
        .remove_resource::<C001InertImportState>()
        .unwrap();
    assert!(capture(app.world_mut()).is_err());
    app.insert_resource(context.clone());
    let mut changed = context.0.as_ref().clone();
    changed.source_lobby_name = units("DifferentSecret");
    app.insert_resource(C001InertImportState(Arc::new(changed)));
    assert!(capture(app.world_mut()).is_err());
    app.insert_resource(context);
    let preserved = app
        .world_mut()
        .remove_resource::<PreservedProspectState>()
        .unwrap();
    assert!(capture(app.world_mut()).is_err());
    app.insert_resource(preserved);
    let mode = app.world_mut().remove_resource::<SnapshotMode>().unwrap();
    assert!(capture(app.world_mut()).is_err());
    app.insert_resource(mode);
    let entity = app
        .world()
        .iter_entities()
        .find(|e| e.get::<DomainId>() == Some(&DomainId(1)))
        .unwrap()
        .id();
    let rotation = *app.world().get::<NativeRotation>(entity).unwrap();
    app.world_mut()
        .entity_mut(entity)
        .remove::<NativeRotation>();
    assert!(capture(app.world_mut()).is_err());
    app.world_mut().entity_mut(entity).insert(rotation);
    let original_context = app.world().resource::<NativeWorldContext>().clone();
    for change_map in [false, true] {
        let mut definition = initial.native_world.as_ref().unwrap().definitions.clone();
        if change_map {
            definition.maps[0].key = "other_map".into();
        } else {
            // Keep every current actor valid while changing the catalog identity.
            definition.maps[0].tiles[0].bounds.max[0] += 1.0;
        }
        let map = definition.maps[0].key.clone();
        let catalog = Arc::new(CompiledNativeCatalog::compile(definition).unwrap());
        let other = prepare_authored_world(catalog, &map)
            .unwrap()
            .initial_snapshot();
        let mut other_app = build_app(&ServerConfig::default(), &other).unwrap();
        let replacement = other_app
            .world_mut()
            .remove_resource::<NativeWorldContext>()
            .unwrap();
        app.insert_resource(replacement);
        // Even valid replacement definitions cannot replace the pinned activation.
        assert!(native_world_bounds(app.world_mut(), DomainId(1)).is_err());
        assert!(capture(app.world_mut()).is_err());
        app.insert_resource(original_context.clone());
    }
    assert_eq!(
        fs::read(temporary.path().join("manifest.json")).unwrap(),
        prior
    );
    assert_eq!(capture(app.world_mut()).unwrap(), initial);
}

fn inventory(path: &Path) -> BTreeMap<String, Vec<u8>> {
    if !path.exists() {
        return BTreeMap::new();
    }
    fs::read_dir(path)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

fn cli_command(source: &Path, catalog: &Path, bindings: &Path, destination: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
    command
        .arg("create-c001-inert-fixture")
        .arg("--source")
        .arg(source)
        .arg("--catalog")
        .arg(catalog)
        .arg("--bindings")
        .arg(bindings)
        .arg("--data-dir")
        .arg(destination);
    command
}

fn cli(
    source: &Path,
    catalog: &Path,
    bindings: &Path,
    destination: &Path,
    dry: bool,
) -> std::process::Output {
    let mut command = cli_command(source, catalog, bindings, destination);
    if dry {
        command.arg("--dry-run");
    }
    command.output().unwrap()
}

#[test]
fn sparse_authored_cli_publishes_and_reopens_exact_source_bindings() {
    let _fixture = FIXTURE_LOCK.lock().unwrap();
    let inputs_dir = tempfile::tempdir().unwrap();
    let source_path = inputs_dir.path().join("source.json");
    let catalog_path = inputs_dir.path().join("catalog.toml");
    let bindings_path = inputs_dir.path().join("bindings.json");
    let (bytes, catalog, bindings) = inputs(true, None);
    fs::write(&source_path, &bytes).unwrap();
    fs::write(&catalog_path, CATALOG).unwrap();

    let candidate = DecodedImportCandidate::decode(bytes.as_slice()).unwrap();
    assert_eq!(
        candidate
            .recorders()
            .iter()
            .map(|r| r.decision().retained)
            .collect::<Vec<_>>(),
        [true, false, true]
    );
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("world");
    let mut missing = bindings.clone();
    missing["owners"].as_array_mut().unwrap().pop().unwrap();
    let mut ambiguous = bindings.clone();
    ambiguous["owners"][1]["native_placement"] = json!("zeta");
    for rejected in [missing, ambiguous] {
        fs::write(&bindings_path, rejected.to_string()).unwrap();
        let output = cli(&source_path, &catalog_path, &bindings_path, &data, false);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!data.exists());
    }
    fs::write(&bindings_path, bindings.to_string()).unwrap();
    let output = cli(&source_path, &catalog_path, &bindings_path, &data, false);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["event"], "c001_inert_fixture_materialized");
    assert_eq!(report["schema_version"], 5);
    assert_eq!(report["receipt"]["generation"], 1);
    assert_eq!(report["inspection"]["recorders"], 3);
    assert_eq!(report["inspection"]["bindings"], 2);
    assert_eq!(report["inspection"]["placements"], 2);
    assert_eq!(report["world_imported"], false);
    assert_eq!(report["gameplay_ready"], false);

    let relationships_path = inputs_dir.path().join("relationships.json");
    let foundation = json!({"name":units("AuthoredFoundation"),"guid":1});
    let relationships = json!({
        "relationship_format":1, "native_catalog_id":catalog.identity(), "map":"private_map",
        "actors":[
            {"placement":"zeta", "role":"deployable", "identity":{"name":units("AuthoredDeployable"),"guid":2}, "foundation":foundation},
            {"placement":"alpha", "role":"foundation", "identity":foundation, "foundation":null}
        ]
    });
    fs::write(&relationships_path, relationships.to_string()).unwrap();
    let related_data = temporary.path().join("related-world");
    let output = cli_command(&source_path, &catalog_path, &bindings_path, &related_data)
        .arg("--relationships")
        .arg(&relationships_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema_version"], 6);
    assert_eq!(report["receipt"]["generation"], 1);
    assert_eq!(fs::read(&source_path).unwrap(), bytes);
    inputs_dir.close().unwrap();

    let store = SnapshotStore::open(&data).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert!(!loaded.recovered_previous);
    assert_eq!(loaded.selected_generation, 1);
    let snapshot = loaded.snapshot;
    assert_eq!(snapshot.schema_version, 5);
    let owners = &snapshot.native_import.as_ref().unwrap().owners;
    let actors = &snapshot.native_world.as_ref().unwrap().actors;
    assert_eq!(owners.len(), 2);
    assert_eq!(actors.len(), 2);
    for (ordinal, id, placement, source_pose) in [
        (0, DomainId(2), "zeta", pose(0)),
        (2, DomainId(1), "alpha", pose(1)),
    ] {
        let owner = owners.iter().find(|o| o.source_index == ordinal).unwrap();
        assert_eq!(owner.id, id);
        assert_eq!(owner.native_placement, placement);
        let actor = actors.iter().find(|actor| actor.id == owner.id).unwrap();
        assert_eq!(actor.placement, placement);
        assert_eq!(actor.transform, source_pose);
        assert_eq!(
            actor.transform.translation.map(f32::to_bits),
            source_pose.translation.map(f32::to_bits)
        );
    }

    let related = SnapshotStore::open_existing(&related_data)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert!(!related.recovered_previous);
    assert_eq!(related.selected_generation, 1);
    assert_eq!(related.snapshot.schema_version, 6);
    assert_eq!(related.snapshot.native_import, snapshot.native_import);
    assert_eq!(related.snapshot.native_world, snapshot.native_world);
    let foundations = &related
        .snapshot
        .native_relationships
        .as_ref()
        .unwrap()
        .foundations;
    assert_eq!(foundations.len(), 1);
    assert_eq!(foundations[0].owner, DomainId(2));
    assert_eq!(foundations[0].foundation, Some(DomainId(1)));

    let preserved = snapshot.preserved_prospect.as_ref().unwrap();
    let sidecar_digest = hex(&Sha256::digest(preserved.native_encoding()));
    assert_eq!(
        fs::read(data.join(format!("preserved-{sidecar_digest}.bin"))).unwrap(),
        candidate.preserved().native_encoding()
    );
    assert_eq!(
        preserved.decode().unwrap().to_inner_payload().unwrap(),
        candidate.payload()
    );
    drop(store);

    // Repoint the second owner to the dropped marker. A valid checksum ensures
    // reopening reaches semantic validation.
    let mut invalid = snapshot;
    invalid
        .native_import
        .as_mut()
        .unwrap()
        .owners
        .iter_mut()
        .find(|o| o.source_index == 2)
        .unwrap()
        .source_index = 1;
    let empty = temporary.path().join("unpublished");
    let mut store = SnapshotStore::open(&empty).unwrap();
    let before = inventory(&empty);
    assert!(store.save_new(&invalid).is_err());
    assert_eq!(inventory(&empty), before);
    drop(store);

    let generation_path = data.join("snapshot-1.json");
    let mut generation: Value =
        serde_json::from_slice(&fs::read(&generation_path).unwrap()).unwrap();
    generation["native_import"] = serde_json::to_value(&invalid.native_import).unwrap();
    let encoded = serde_json::to_vec(&generation).unwrap();
    fs::write(generation_path, &encoded).unwrap();
    let manifest_path = data.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["current"]["sha256"] = json!(hex(&Sha256::digest(&encoded)));
    fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let before = inventory(&data);
    let store = SnapshotStore::open(&data).unwrap();
    let error = store.load().unwrap_err();
    assert!(format!("{error:#}").contains("retained source ordinal missing"));
    assert_eq!(inventory(&data), before);
}

#[test]
fn authored_cli_dry_run_rejections_and_existing_world_refusal_never_change_destinations() {
    let _fixture = FIXTURE_LOCK.lock().unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let source_path = temporary.path().join("SecretSource.json");
    let catalog_path = temporary.path().join("SecretCatalog.toml");
    let bindings_path = temporary.path().join("SecretBindings.json");
    fs::write(&catalog_path, CATALOG).unwrap();
    for (case, unsupported) in [
        ("valid", None),
        ("field", Some(UnsupportedOwner::Field)),
        ("class", Some(UnsupportedOwner::Class)),
        ("decision", Some(UnsupportedOwner::Decision)),
    ] {
        let invalid = unsupported.is_some();
        let (bytes, _, bindings) = inputs(invalid, unsupported);
        fs::write(&source_path, &bytes).unwrap();
        fs::write(&bindings_path, bindings.to_string()).unwrap();
        for exists in [false, true] {
            let destination = temporary.path().join(format!("dest-{case}-{exists}"));
            if exists {
                fs::create_dir(&destination).unwrap();
                fs::write(destination.join("sentinel"), b"unchanged").unwrap();
            }
            let before = inventory(&destination);
            for dry in [true, false] {
                if !invalid && !dry {
                    continue;
                }
                let output = cli(
                    &source_path,
                    &catalog_path,
                    &bindings_path,
                    &destination,
                    dry,
                );
                assert_eq!(output.status.success(), !invalid);
                assert_eq!(destination.exists(), exists);
                assert_eq!(inventory(&destination), before);
                assert_eq!(fs::read(&source_path).unwrap(), bytes);
                for diagnostic in [&output.stdout, &output.stderr] {
                    assert!(!String::from_utf8_lossy(diagnostic).contains("Secret"));
                }
                if invalid {
                    assert!(output.stdout.is_empty());
                    assert!(String::from_utf8_lossy(&output.stderr).contains("recorder Some(2)"));
                } else {
                    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                    assert_eq!(report["world_imported"], false);
                    assert_eq!(report["gameplay_ready"], false);
                }
            }
        }
    }
    let (bytes, _, bindings) = inputs(false, None);
    fs::write(&source_path, &bytes).unwrap();
    fs::write(&bindings_path, bindings.to_string()).unwrap();
    let data = temporary.path().join("published");
    let output = cli(&source_path, &catalog_path, &bindings_path, &data, false);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let published: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(published["event"], "c001_inert_fixture_materialized");
    assert_eq!(published["world_imported"], false);
    let before = inventory(&data);
    assert!(
        !cli(&source_path, &catalog_path, &bindings_path, &data, false)
            .status
            .success()
    );
    assert_eq!(inventory(&data), before);
    // Normal run must keep schema 5 through an autosave and final save.
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .args(["run", "--data-dir"])
        .arg(&data)
        .args([
            "--max-ticks",
            "65",
            "--compressed",
            "--autosave-seconds",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let loaded = SnapshotStore::open(&data)
        .unwrap()
        .load()
        .unwrap()
        .unwrap()
        .snapshot;
    assert_eq!(loaded.schema_version, 5);
    assert!(loaded.tick >= 65);
    assert_eq!(
        loaded.native_import.as_ref().unwrap().source_prospect_id,
        [0x70, 0xd800, 0x71]
    );
    assert_eq!(
        loaded
            .preserved_prospect
            .as_ref()
            .unwrap()
            .decode()
            .unwrap()
            .to_inner_payload()
            .unwrap(),
        DecodedImportCandidate::decode(bytes.as_slice())
            .unwrap()
            .payload()
    );
}
