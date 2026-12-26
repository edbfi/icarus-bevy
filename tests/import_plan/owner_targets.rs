use std::{process::Output, sync::Arc};

use icarus_bevy::import_plan::{
    ControllerTarget, ControllerTargetRole, SavedControllerTarget, prepare_controller_links,
    prepare_controller_target_restore, prepare_restored_controller_links,
    prepare_saved_controller_links,
};
use icarus_bevy::native_lifecycle::{
    CompiledNativeLifecycle, LifecycleDefinition, OwnerHandle, Presence, RecorderKind,
    RecorderSource, ResolvePolicy, RestoreBatch, RestoreRecorder, SlotDeclaration, SpawnComponent,
    prepare_lifecycle_world, prepare_owner_restore,
};
use icarus_bevy::native_world::{CompiledNativeCatalog, prepare_authored_world};
use icarus_bevy::persistence::SnapshotStore;
use icarus_bevy::preservation::{PreserveLimits, PreservedSection};
use icarus_bevy::simulation::{DomainId, WorldSnapshot};

use super::*;

const MAP: &str = "PrivateSourceMap";
const CLASS: &str = "PrivateSourceClass";
const FIRST_PATH: &str = "/Game/Private/First";
const SECOND_PATH: &str = "/Game/Private/Second";
const FIRST_NAME: &str = "PrivateFirstOwner";
const SECOND_NAME: &str = "PrivateSecondOwner";
pub(super) const NATIVE: &str = r#"
native_format = 1
frame = "right_handed_z_up_meters"
[[classes]]
key = "NativeMarker"
kind = "spatial_object_v1"
local_bounds = { min = [-1.0, -1.0, -1.0], max = [1.0, 1.0, 1.0] }
variables = []
[[classes]]
key = "NativeSign"
kind = "spatial_object_v1"
local_bounds = { min = [-1.0, -1.0, -1.0], max = [1.0, 1.0, 1.0] }
variables = []
[[maps]]
key = "NativeWorkshop"
[[maps.tiles]]
key = "yard"
bounds = { min = [-20.0, -20.0, -20.0], max = [20.0, 20.0, 20.0] }
[[maps.placements]]
key = "zulu"
class = "NativeMarker"
tile = "yard"
transform = { translation = [8.125, 0.0, 0.0], rotation = [0.0, 0.0, 0.0, 1.0], scale = [1.0, 1.0, 1.0] }
[[maps.placements]]
key = "alpha"
class = "NativeSign"
tile = "yard"
transform = { translation = [2.0, 0.0, 0.0], rotation = [0.0, 0.0, 0.0, 1.0], scale = [1.0, 1.0, 1.0] }
[[maps.placements]]
key = "unobserved"
class = "NativeSign"
tile = "yard"
transform = { translation = [3.0, 0.0, 0.0], rotation = [0.0, 0.0, 0.0, 1.0], scale = [1.0, 1.0, 1.0] }
[[maps]]
key = "ForeignWorkshop"
[[maps.tiles]]
key = "yard"
bounds = { min = [-20.0, -20.0, -20.0], max = [20.0, 20.0, 20.0] }
[[maps.placements]]
key = "foreign"
class = "NativeSign"
tile = "yard"
transform = { translation = [5.0, 0.0, 0.0], rotation = [0.0, 0.0, 0.0, 1.0], scale = [1.0, 1.0, 1.0] }
"#;

fn content(catalog_id: &str) -> String {
    format!(
        r#"
format = 2
[[world.classes]]
name = '{CLASS}'
[[world.maps]]
name = '{MAP}'
native = {{ catalog_id = '{catalog_id}', map = 'NativeWorkshop' }}
[[world.maps.actors]]
path = '{FIRST_PATH}'
class = '{CLASS}'
native = {{ object_name = '{FIRST_NAME}', icarus_guid = 701, class = 'NativeMarker', placement = 'zulu' }}
[[world.maps.actors]]
path = '{SECOND_PATH}'
class = '{CLASS}'
native = {{ object_name = '{SECOND_NAME}', icarus_guid = 902, class = 'NativeSign', placement = 'alpha' }}
"#
    )
}

fn identity(path: &str, name: &str, guid: i32, policy: u8) -> Vec<Vec<u8>> {
    vec![
        name_field("ActorClassName", CLASS),
        tag("ActorPathName", "StrProperty", &[0], &fstring(path)),
        name_field("ObjectFName", name),
        int_tag("IcarusActorGUID", guid),
        tag(
            "OwnerResolvePolicy",
            "ByteProperty",
            &[fstring("None"), vec![0]].concat(),
            &[policy],
        ),
    ]
}

fn first() -> Vec<Vec<u8>> {
    identity(FIRST_PATH, FIRST_NAME, 701, 0)
}

fn second() -> Vec<Vec<u8>> {
    identity(SECOND_PATH, SECOND_NAME, 902, 2)
}

fn prospect(map: &str, recorders: &[Vec<u8>]) -> Vec<u8> {
    envelope_with_root_content(2, recorders, None, None, Some(map), None, &[])
}

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let directory = TempDir::new().unwrap();
        let destination = directory.path().join("PrivateDestination");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("sentinel"), b"prior state").unwrap();
        Self(directory)
    }

    fn run(&self, source: &[u8], content: &str, native: Option<&str>, dry_run: bool) -> Output {
        let root = self.0.path();
        let source_path = root.join("PrivateSource.json");
        let content_path = root.join("PrivateContent.toml");
        let native_path = root.join("PrivateNative.toml");
        let destination = root.join("PrivateDestination");
        fs::write(&source_path, source).unwrap();
        fs::write(&content_path, content).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
        command
            .arg("import-save")
            .arg("--source")
            .arg(&source_path)
            .arg("--destination")
            .arg(&destination)
            .arg("--catalog")
            .arg(&content_path);
        if let Some(native) = native {
            fs::write(&native_path, native).unwrap();
            command.arg("--native-world-catalog").arg(&native_path);
        }
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert_eq!(fs::read(&source_path).unwrap(), source);
        assert_eq!(fs::read(&content_path).unwrap(), content.as_bytes());
        if let Some(native) = native {
            assert_eq!(fs::read(&native_path).unwrap(), native.as_bytes());
        }
        assert_eq!(
            fs::read(destination.join("sentinel")).unwrap(),
            b"prior state"
        );
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
        for bytes in [&output.stdout, &output.stderr] {
            let text = std::str::from_utf8(bytes).unwrap();
            for private in ["Private", "NativeWorkshop", "NativeMarker", "zulu", "8.125"] {
                assert!(!text.contains(private), "private value leaked");
            }
            assert!(!text.contains(root.to_str().unwrap()));
        }
        output
    }

    fn plan(&self, source: &[u8], content: &str, native: Option<&str>) -> Value {
        let output = self.run(source, content, native, true);
        assert!(output.status.success(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["world_imported"], false);
        report
    }
}

fn assert_issue(report: &Value, recorder: Option<usize>, category: &str) {
    assert!(
        report["issues"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| {
                issue["recorder_index"] == json!(recorder) && issue["category"] == category
            }),
        "missing {category} for {recorder:?}"
    );
}

fn controller(fields: Vec<Vec<u8>>) -> Vec<u8> {
    controller_with_headers(fields, &[0], &[0])
}

fn controller_with_headers(mut fields: Vec<Vec<u8>>, wrapper: &[u8], version: &[u8]) -> Vec<u8> {
    fields.push(tag(
        "PlayerRecorderVersion",
        "IntProperty",
        version,
        &1i32.to_le_bytes(),
    ));
    let bytes = [struct_element(&fields), vec![0; 4]].concat();
    recorder_with_class_header("/Script/Icarus.PlayerRecorderComponent", &bytes, wrapper)
}

fn controller_candidate(spawn_policy: u8, ship: i32, extra: Vec<u8>) -> DecodedImportCandidate {
    let spawn = identity(FIRST_PATH, FIRST_NAME, 701, spawn_policy);
    let bytes = envelope_with_prospect_info(
        2,
        &[
            controller(vec![int_tag("AssignedDropshipSpawnUID", 701)]),
            recorder_fields(NO_RECORDER, &first()),
            recorder_fields(ACTOR, &spawn),
            controller(vec![
                int_tag("AssignedDropshipSpawnUID", 701),
                int_tag("AssignedDropshipUID", ship),
                int_tag("AssignedGravestoneUID", 0),
            ]),
            extra,
        ],
        &end(),
        None,
        Some(MAP),
    );
    DecodedImportCandidate::decode(bytes.as_slice()).unwrap()
}

#[test]
fn controller_links_require_unique_observed_owners_of_the_declared_role() {
    use ControllerTarget::{Omitted, Placement, Unassigned};
    use ControllerTargetRole::{Dropship, DropshipSpawn, Gravestone};

    let native = CompiledNativeCatalog::parse(NATIVE).unwrap();
    let catalog = ContentCatalog::parse(&content(native.identity()))
        .unwrap()
        .with_native_world_catalog(native.clone())
        .unwrap();
    let roles = [("NativeMarker", DropshipSpawn), ("NativeSign", Dropship)];
    let candidate = |ship, extra| controller_candidate(0, ship, extra);
    let actor = || recorder_fields(ACTOR, &second());
    let source = candidate(902, actor());
    let batch = prepare_controller_links(&source, &catalog, &roles).unwrap();
    assert!(std::ptr::eq(batch.players.source(), source.preserved()));
    assert_eq!(batch.catalog_id, native.identity());
    assert_eq!(batch.native_map_index, 1);
    let [a, b] = batch.links.as_slice() else {
        panic!("expected both controllers")
    };
    assert_eq!((a.recorder_index, b.recorder_index), (0, 3));
    assert!(
        a.dropship_spawn
            == Placement {
                recorder_index: 2,
                domain_id: DomainId(3)
            }
    );
    assert!(b.dropship_spawn == a.dropship_spawn);
    assert!(a.dropship == Omitted && b.gravestone == Unassigned);
    assert!(
        b.dropship
            == Placement {
                recorder_index: 4,
                domain_id: DomainId(1)
            }
    );

    let wrong = [("NativeMarker", DropshipSpawn), ("NativeSign", Gravestone)];
    assert!(prepare_controller_links(&source, &catalog, &wrong).is_err());
    let repeated = [roles[0], roles[1], roles[1]];
    assert!(prepare_controller_links(&source, &catalog, &repeated).is_err());

    // A respawn-only ship still has a source record, but no fixed placement.
    let ship = identity(SECOND_PATH, SECOND_NAME, 902, 1);
    let moving = candidate(902, recorder_fields(ACTOR, &ship));
    assert!(prepare_controller_links(&moving, &catalog, &roles).is_err());
    let saved = prepare_saved_controller_links(&moving).unwrap();
    let [a, b] = saved.as_slice() else {
        panic!("expected both saved controllers")
    };
    assert_eq!((a.recorder_index, b.recorder_index), (0, 3));
    for link in [a, b] {
        assert!(
            matches!(link.dropship_spawn, SavedControllerTarget::Actor(r) if r.source_index() == 2)
        );
    }
    assert!(matches!(a.dropship, SavedControllerTarget::Omitted));
    assert!(matches!(b.gravestone, SavedControllerTarget::Unassigned));
    assert!(
        matches!(b.dropship, SavedControllerTarget::Actor(r) if std::ptr::eq(r, &moving.recorders()[4]))
    );

    // Ignoring a mistyped claim would make the spawn look unique.
    let malformed = controller(vec![tag(
        "IcarusActorGUID",
        "UInt32Property",
        &[0],
        &701u32.to_le_bytes(),
    )]);
    for (ship, extra) in [
        (-1, actor()),
        (902, recorder_fields(NO_RECORDER, &second())),
        (902, controller(second())), // Only a direct recorder claims the ship.
        (0, recorder_fields(ACTOR, &first())),
        (0, controller(first())), // Direct recorder with the same owner identity.
        (0, malformed),
    ] {
        let unresolved = candidate(ship, extra);
        assert!(prepare_controller_links(&unresolved, &catalog, &roles).is_err());
        assert!(prepare_saved_controller_links(&unresolved).is_err());
        let plan = plan_decoded_import(&unresolved, &catalog).unwrap();
        assert!(!plan.importable);
        let report = serde_json::to_value(plan).unwrap();
        let category = "unresolved_controller_target";
        if ship == 0 {
            // Both controllers reference the disputed spawn.
            for ordinal in [0, 3] {
                assert_eq!(
                    issue_fields(&report, ordinal, category),
                    ["controller.dropship_spawn"]
                );
            }
        } else {
            assert_eq!(issue_fields(&report, 3, category), ["controller.dropship"]);
        }
    }
}

#[test]
fn native_plan_reports_unresolved_controller_fields_before_dropped_notices() {
    let fixture = Fixture::new();
    let native = CompiledNativeCatalog::parse(NATIVE).unwrap();
    let catalog = content(native.identity());
    let mut records = vec![recorder_fields(NO_RECORDER, &[]); MAX_IMPORT_ISSUES];
    records.push(controller(vec![
        int_tag("AssignedDropshipUID", 0),
        int_tag("AssignedGravestoneUID", 902),
        int_tag("AssignedDropshipSpawnUID", 701),
    ]));
    let source = envelope_with_prospect_info(2, &records, &end(), None, Some(MAP));
    let report = fixture.plan(&source, &catalog, Some(NATIVE));
    assert_eq!(report["importable"], false);
    assert_eq!(
        report["blockers"],
        json!([{"blocker": "unresolved_controller_targets", "fields": 2}])
    );
    assert_eq!(
        issue_fields(&report, MAX_IMPORT_ISSUES, "unresolved_controller_target"),
        ["controller.gravestone", "controller.dropship_spawn"]
    );
    assert_eq!(report["issues"]["omitted"], 2);
    let refused = fixture.run(&source, &catalog, Some(NATIVE), false);
    assert!(!refused.status.success());
    let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(fatal["issues"], report["issues"]);
}

#[test]
fn restored_controller_links_require_the_current_completion_after_reopen() -> anyhow::Result<()> {
    use ControllerTargetRole::{Dropship, DropshipSpawn, Gravestone};
    use icarus_bevy::import_plan::RestoredControllerTarget::{Omitted, Owner, Unassigned};

    let native = CompiledNativeCatalog::parse(NATIVE)?;
    let mapping = content(native.identity());
    let catalog = ContentCatalog::parse(&mapping)?.with_native_world_catalog(native.clone())?;
    let roles = [("NativeMarker", DropshipSpawn), ("NativeSign", Dropship)];
    let ship = identity(SECOND_PATH, SECOND_NAME, 902, 1);
    let source = controller_candidate(1, 902, recorder_fields(ACTOR, &ship));
    let digest = source.preserved().payload_sha256();
    let (initial, mut batch) = controller_restore(&native, &source, SECOND_NAME, "Unused")?;
    let pin = batch.lifecycle_id.as_str();
    let lookup = |snapshot: &WorldSnapshot, catalog: &ContentCatalog| {
        prepare_restored_controller_links(snapshot, catalog, &roles, digest, pin)
    };
    assert!(lookup(&initial, &catalog).is_err());
    // The completed restore cannot override a different saved policy.
    let fixed = controller_candidate(0, 902, recorder_fields(ACTOR, &ship));
    let (fixed_base, _) = controller_restore(&native, &fixed, SECOND_NAME, "Unused")?;
    let fixed_world = prepare_owner_restore(&fixed_base, &batch)?;
    assert!(
        prepare_restored_controller_links(
            fixed_world.snapshot(),
            &catalog,
            &roles,
            fixed.preserved().payload_sha256(),
            pin,
        )
        .is_err()
    );

    // Both policies can spawn the absent ship. Only one matches its saved policy.
    let mut alternate = batch.clone();
    alternate.recorders[1].policy = ResolvePolicy::FindOrRespawn;
    let spawned = prepare_owner_restore(&initial, &alternate)?;
    assert!(lookup(spawned.snapshot(), &catalog).is_err());

    // The slot and name match, but the actor restored there has a different GUID.
    let mut unrelated = batch.clone();
    unrelated.recorders[1].guid += 1;
    let mismatched = prepare_owner_restore(&initial, &unrelated)?;
    let error = lookup(mismatched.snapshot(), &catalog).err().unwrap();
    assert_eq!(error.to_string(), "controller recorder 3 dropship");
    assert_eq!(
        error.root_cause().to_string(),
        "controller target restore mismatch"
    );
    let restored = prepare_owner_restore(&initial, &batch)?;
    let directory = TempDir::new()?;
    SnapshotStore::open(directory.path())?.save_new(restored.snapshot())?;
    let mut reopened = SnapshotStore::open_existing(directory.path())?
        .load_current()?
        .snapshot;
    // A read-only lookup can reuse an empty vector with a large allocation.
    reopened
        .entities
        .reserve(icarus_bevy::native_world::MAX_NATIVE_PLACEMENTS + 1);
    let links = lookup(&reopened, &catalog)?;
    reopened.entities = Vec::new();
    let [a, b] = links.as_slice() else {
        panic!("expected both restored controllers")
    };
    assert_eq!((a.recorder_index, b.recorder_index), (0, 3));
    let spawn = OwnerHandle {
        id: DomainId(3),
        incarnation: 1,
    };
    for link in [a, b] {
        assert!(
            matches!(link.dropship_spawn, Owner { recorder_index: 2, owner } if owner == spawn)
        );
    }
    assert!(matches!(a.dropship, Omitted));
    assert!(matches!(b.gravestone, Unassigned));
    assert!(matches!(
        b.dropship,
        Owner {
            recorder_index: 4,
            owner: OwnerHandle {
                id: DomainId(1),
                incarnation: 1
            }
        }
    ));

    let wrong = [roles[0], ("NativeSign", Gravestone)];
    assert!(prepare_restored_controller_links(&reopened, &catalog, &wrong, digest, pin).is_err());
    assert!(prepare_restored_controller_links(&reopened, &catalog, &roles, [0; 32], pin).is_err());
    assert!(
        prepare_restored_controller_links(&reopened, &catalog, &roles, digest, native.identity())
            .is_err()
    );
    let renamed = ContentCatalog::parse(&mapping.replace(SECOND_NAME, "OtherOwner"))?
        .with_native_world_catalog(native.clone())?;
    assert!(lookup(&reopened, &renamed).is_err());
    // The restore is valid under its own lifecycle pin. The saved name is
    // missing from every slot, or belongs to a slot other than the bound one.
    let elsewhere = SECOND_NAME.to_ascii_uppercase();
    for spare in ["Unused", elsewhere.as_str()] {
        let (base, batch) = controller_restore(&native, &source, "OtherOwner", spare)?;
        let other = prepare_owner_restore(&base, &batch)?;
        let error = prepare_restored_controller_links(
            other.snapshot(),
            &catalog,
            &roles,
            digest,
            &batch.lifecycle_id,
        )
        .err()
        .unwrap();
        assert_eq!(
            error.root_cause().to_string(),
            "missing or ambiguous controller target owner name"
        );
    }

    // A bound update keeps its incarnation even with the respawn-only policy.
    batch.sequence += 1;
    for request in &mut batch.recorders {
        request.expected_presence = Presence::Live;
        request.expected_incarnation = 1;
        request.source = RecorderSource::Bound;
    }
    let kept = prepare_owner_restore(&reopened, &batch)?;
    assert!(lookup(kept.snapshot(), &catalog).is_err());

    for (request, id) in batch.recorders.iter_mut().zip([DomainId(3), DomainId(1)]) {
        request.source = RecorderSource::Detached {
            expected_prior_binding: Some(OwnerHandle { id, incarnation: 1 }),
        };
    }
    let replaced = prepare_owner_restore(&reopened, &batch)?;
    let updated = lookup(replaced.snapshot(), &catalog)?;
    assert!(matches!(
        updated[1].dropship,
        Owner {
            owner: OwnerHandle { incarnation: 2, .. },
            ..
        }
    ));

    // Both owners are still bound, but the ship is absent from the latest completion.
    batch.recorders.truncate(1);
    let partial = prepare_owner_restore(&reopened, &batch)?;
    let error = lookup(partial.snapshot(), &catalog).err().unwrap();
    assert_eq!(
        error.root_cause().to_string(),
        "controller target absent from latest restore"
    );
    Ok(())
}

#[test]
fn controller_targets_restore_once_from_their_saved_poses() -> anyhow::Result<()> {
    use ControllerTargetRole::{Dropship, DropshipSpawn};
    use icarus_bevy::import_plan::RestoredControllerTarget::{Omitted, Owner, Unassigned};
    use icarus_bevy::native_import::AuthoredCoordinatesV1;

    let native = CompiledNativeCatalog::parse(NATIVE)?;
    let catalog = ContentCatalog::parse(&content(native.identity()))?
        .with_native_world_catalog(native.clone())?;
    let roles = [("NativeMarker", DropshipSpawn), ("NativeSign", Dropship)];
    let coordinates = AuthoredCoordinatesV1::RightHandedZUpMetersQuatXyzwWorldSpace;
    for (ship_rotation, extended, rejection) in [
        (0.0, "", None),
        (-1.0, "member", Some("ProspectInfo.member.header")),
        (-1.0, "wrapper", Some("recorder.header, recorder Some(3)")),
        (
            -1.0,
            "identity",
            Some("controller recorder 3 identity field 0 header"),
        ),
        (
            -1.0,
            "version",
            Some("controller recorder 3 version header"),
        ),
        (
            -1.0,
            "assignment",
            Some("controller recorder 3 assignment header"),
        ),
        (-1.0, "", None),
    ] {
        let header = |field: &str| -> &[u8] { if field == extended { &[1; 17] } else { &[0] } };
        let spawn = identity(FIRST_PATH, FIRST_NAME, 701, 1);
        let ship = identity(SECOND_PATH, SECOND_NAME, 902, 1);
        let bytes = envelope_with_prospect_info(
            2,
            &[
                controller(vec![
                    player_check_id(3),
                    int_tag("AssignedDropshipSpawnUID", 701),
                ]),
                recorder_fields(NO_RECORDER, &first()),
                inert_owner(spawn, 6.25, 1.0),
                controller_with_headers(
                    vec![
                        player_check_id_with_header(5, header("identity")),
                        int_tag("AssignedDropshipSpawnUID", 701),
                        tag(
                            "AssignedDropshipUID",
                            "IntProperty",
                            header("assignment"),
                            &902i32.to_le_bytes(),
                        ),
                        int_tag("AssignedGravestoneUID", 0),
                    ],
                    header("wrapper"),
                    header("version"),
                ),
                inert_owner(ship, -3.5, ship_rotation),
            ],
            &player_check_members(header("member")),
            None,
            Some(MAP),
        );
        let source = DecodedImportCandidate::decode(bytes.as_slice())?;
        let digest = source.preserved().payload_sha256();
        let (initial, batch) = controller_restore(&native, &source, SECOND_NAME, "Unused")?;
        let pin = batch.lifecycle_id.as_str();
        let result =
            prepare_controller_target_restore(&initial, &catalog, &roles, digest, pin, coordinates);
        if let Some(reason) = rejection {
            let error = result.err().expect("accepted a property GUID");
            assert!(format!("{error:#}").contains(reason), "{error:#}");
            continue;
        }
        if ship_rotation == 0.0 {
            // The final target's zero quaternion must withhold even the valid shared spawn.
            let Err(error) = result else {
                panic!("accepted invalid ship pose")
            };
            let message = format!("{error:#}");
            assert!(
                message.contains("controller recorder 3 dropship"),
                "{message}"
            );
            assert!(message.contains("target recorder 4"));
            assert!(message.contains("ActorTransform"));
            continue;
        }

        let prepared = result?;
        assert_eq!(prepared.completion().outcomes.len(), 2);
        let directory = TempDir::new()?;
        SnapshotStore::open(directory.path())?.save_new(prepared.snapshot())?;
        let reopened = SnapshotStore::open_existing(directory.path())?
            .load_current()?
            .snapshot;
        let preserved = reopened.preserved_prospect.as_ref().unwrap();
        assert!(preserved.verified_payload()? == source.payload());
        assert!(
            prepare_controller_target_restore(
                &reopened,
                &catalog,
                &roles,
                digest,
                pin,
                coordinates
            )
            .is_err()
        );
        let links = prepare_restored_controller_links(&reopened, &catalog, &roles, digest, pin)?;
        assert_eq!(links.len(), 2);
        assert!(links[0].dropship_spawn == links[1].dropship_spawn);
        assert!(matches!(links[0].dropship, Omitted));
        assert!(matches!(links[1].gravestone, Unassigned));
        let actors = &reopened.native_world.as_ref().unwrap().actors;
        for (link, index, placement, x, w) in [
            (links[0].dropship_spawn, 2, "zulu", 6.25, 1.0),
            (links[1].dropship, 4, "alpha", -3.5, -1.0),
        ] {
            let Owner {
                recorder_index,
                owner,
            } = link
            else {
                panic!("missing restored owner")
            };
            assert_eq!(recorder_index, index);
            let actor = actors.iter().find(|actor| actor.id == owner.id).unwrap();
            assert_eq!(actor.placement, placement);
            assert_eq!(actor.transform.translation, [x, 0.0, 0.0]);
            assert_eq!(actor.transform.rotation, [0.0, 0.0, 0.0, w]);
            assert_eq!(actor.transform.scale, [1.0; 3]);
        }
    }
    Ok(())
}

#[test]
fn assigned_controller_links_require_unique_pairs_after_reopen() -> anyhow::Result<()> {
    use ControllerTargetRole::{Dropship, DropshipSpawn};
    use icarus_bevy::import_candidate::{PlayerAssignment, PreparedPlayerRecords};
    use icarus_bevy::import_plan::RestoredControllerTarget::{Omitted, Owner, Unassigned};
    use icarus_bevy::import_plan::prepare_assigned_controller_links;
    use icarus_bevy::native_import::AuthoredCoordinatesV1;
    use icarus_bevy::native_players::PlayerKey;

    let native = CompiledNativeCatalog::parse(NATIVE)?;
    let catalog = ContentCatalog::parse(&content(native.identity()))?
        .with_native_world_catalog(native.clone())?;
    let roles = [("NativeMarker", DropshipSpawn), ("NativeSign", Dropship)];
    let (context, baseline) = character_checkpoint();
    let release = row_profile().pin;
    let other = "SecondPlayer";
    let members = player_check_members_for(&[0], [(LINK_PLAYER, 3), (LINK_PLAYER, 5), (other, 3)]);
    let character = |user, slot, guid| {
        recorder_fields(
            CHARACTER,
            &[
                player_check_id_for(user, slot, &[0]),
                int_tag("PlayerStateRecorderVersion", 1),
                int_tag("IcarusActorGUID", guid),
            ],
        )
    };
    let shared = || {
        controller(vec![
            player_check_id(3),
            int_tag("AssignedDropshipSpawnUID", 701),
        ])
    };
    // The first two characters reverse both controller order and native key order.
    let assignments =
        [(5, 20, 5), (6, 10, 3), (7, 30, 3)].map(|(recorder_index, account, slot)| {
            PlayerAssignment {
                recorder_index,
                key: PlayerKey::new(account, slot).unwrap(),
                baseline,
            }
        });
    let three = |guid| character(LINK_PLAYER, 3, guid);
    let same_slot = controller(vec![player_check_id_for(
        &other.to_ascii_uppercase(),
        3,
        &[0],
    )]);
    for (tail, count, valid) in [
        (vec![], 1, false),
        (vec![three(802), shared()], 2, false),
        (vec![three(802), three(803)], 3, false),
        // Even equal counts can leave two indistinguishable pairs.
        (vec![three(802), three(803), shared()], 3, false),
        (vec![character(other, 3, 802)], 2, false),
        (
            vec![three(802), character(other, 3, 803), same_slot],
            3,
            true,
        ),
    ] {
        let mut records = vec![
            shared(),
            recorder_fields(NO_RECORDER, &[]),
            inert_owner(identity(FIRST_PATH, FIRST_NAME, 701, 1), 6.25, 1.0),
            controller(vec![
                player_check_id(5),
                int_tag("AssignedDropshipSpawnUID", 701),
                int_tag("AssignedDropshipUID", 902),
                int_tag("AssignedGravestoneUID", 0),
            ]),
            inert_owner(identity(SECOND_PATH, SECOND_NAME, 902, 1), -3.5, 1.0),
            character(LINK_PLAYER, 5, 801),
        ];
        records.extend(tail);
        let bytes = envelope_with_prospect_info(2, &records, &members, None, Some(MAP));
        let source = DecodedImportCandidate::decode(bytes.as_slice())?;
        let digest = source.preserved().payload_sha256();
        let (initial, batch) = controller_restore(&native, &source, SECOND_NAME, "Unused")?;
        let pin = batch.lifecycle_id.as_str();
        let section = initial.preserved_prospect.as_deref().unwrap();
        let players = PreparedPlayerRecords::from_preserved(section)?;
        let rows = &assignments[..count];
        let checkpoints = players.prepare_player_checkpoints(
            section.encoded_sha256(),
            &context,
            &release,
            rows,
        )?;
        let restored = prepare_controller_target_restore(
            &initial,
            &catalog,
            &roles,
            digest,
            pin,
            AuthoredCoordinatesV1::RightHandedZUpMetersQuatXyzwWorldSpace,
        )?;
        let directory = TempDir::new()?;
        SnapshotStore::open(directory.path())?.save_new(restored.snapshot())?;
        let reopened = SnapshotStore::open_existing(directory.path())?
            .load_current()?
            .snapshot;
        let lookup = |checkpoints| {
            prepare_assigned_controller_links(&reopened, &catalog, &roles, digest, pin, checkpoints)
        };
        if !valid {
            let error = lookup(&checkpoints)
                .err()
                .expect("ambiguous or missing pair");
            assert!(error.to_string().contains("saved identity at recorder 0"));
            continue;
        }
        let links = lookup(&checkpoints)?;
        let five_links = links.get(rows[0].key, 1).unwrap();
        let three_links = links.get(rows[1].key, 2).unwrap();
        let same_slot_links = links.get(rows[2].key, 3).unwrap();
        assert_eq!(
            (
                five_links.recorder_index,
                three_links.recorder_index,
                same_slot_links.recorder_index
            ),
            (3, 0, 8)
        );
        assert!(same_slot_links.dropship_spawn == Omitted);
        assert!(links.get(rows[1].key, 3).is_none());
        assert!(links.get(rows[0].key, 0).is_none());
        assert!(links.get(PlayerKey::new(20, 3)?, 1).is_none());
        assert!(links.get(PlayerKey::new(30, 5)?, 1).is_none());
        assert!(three_links.dropship == Omitted && five_links.gravestone == Unassigned);
        assert!(three_links.dropship_spawn == five_links.dropship_spawn);
        let target = |recorder_index, id| Owner {
            recorder_index,
            owner: OwnerHandle {
                id: DomainId(id),
                incarnation: 1,
            },
        };
        assert!(five_links.dropship_spawn == target(2, 3));
        assert!(five_links.dropship == target(4, 1));

        // The envelope decoder retains opaque components for the same payload.
        let opaque = source.preserved().encoded_sha256();
        assert_eq!(section.payload_sha256(), digest);
        assert_ne!(section.encoded_sha256(), opaque);
        let other_players = source.prepare_players()?;
        let mismatched =
            other_players.prepare_player_checkpoints(opaque, &context, &release, rows)?;
        let error = lookup(&mismatched)
            .err()
            .expect("different preserved section");
        assert_eq!(error.to_string(), "controller checkpoint source mismatch");
    }
    Ok(())
}

#[test]
fn transferred_stack_keeps_assigned_controller_links_after_reopen() -> anyhow::Result<()> {
    use ControllerTargetRole::{Dropship, DropshipSpawn};
    use character_inventory::slot;
    use icarus_bevy::import_plan::RestoredControllerTarget::{Omitted, Owner};
    use icarus_bevy::import_plan::with_assigned_inventories;
    use icarus_bevy::native_import::AuthoredCoordinatesV1;
    use icarus_bevy::native_player_inventory::PlayerInventoryOwnerV1;
    use icarus_bevy::native_players::PlayerKey;

    let other = "SecondPlayer";
    let members = player_check_members_for(&[0], [(LINK_PLAYER, 3), (other, 3)]);
    let character = |user, guid, location, count| {
        recorder_fields(
            CHARACTER,
            &[
                player_check_id_for(user, 3, &[0]),
                int_tag("PlayerStateRecorderVersion", 1),
                int_tag("IcarusActorGUID", guid),
                character_inventories(&[slot(location, "Ore", &[(7, count), (13, -1)])]),
            ],
        )
    };
    // Both controllers and account keys are in reverse character order.
    let records = [
        character(LINK_PLAYER, 801, 2, 4),
        controller(vec![
            player_check_id_for(other, 3, &[0]),
            int_tag("AssignedDropshipSpawnUID", 701),
        ]),
        character(other, 802, 1, 3),
        controller(vec![
            player_check_id(3),
            int_tag("AssignedDropshipSpawnUID", 701),
            int_tag("AssignedDropshipUID", 902),
        ]),
        inert_owner(identity(FIRST_PATH, FIRST_NAME, 701, 1), 6.25, 1.0),
        inert_owner(identity(SECOND_PATH, SECOND_NAME, 902, 1), -3.5, 1.0),
    ];
    let bytes = envelope_with_prospect_info(2, &records, &members, None, Some(MAP));
    let source = DecodedImportCandidate::decode(bytes.as_slice())?;
    let digest = source.preserved().payload_sha256();
    let native = CompiledNativeCatalog::parse(NATIVE)?;
    let catalog = ContentCatalog::parse(&content(native.identity()))?
        .with_native_world_catalog(native.clone())?;
    let roles = [("NativeMarker", DropshipSpawn), ("NativeSign", Dropship)];
    let (initial, batch) = controller_restore(&native, &source, SECOND_NAME, "Unused")?;
    let pin = batch.lifecycle_id.as_str();
    let restored = prepare_controller_target_restore(
        &initial,
        &catalog,
        &roles,
        digest,
        pin,
        AuthoredCoordinatesV1::RightHandedZUpMetersQuatXyzwWorldSpace,
    )?;
    let directory = TempDir::new()?;
    let world = directory.path().join("restored");
    SnapshotStore::open(&world)?.save_new(restored.snapshot())?;
    let section = initial.preserved_prospect.unwrap();
    let reopened = SnapshotStore::open_existing(&world)?
        .load_current()?
        .snapshot;
    // Keep source and transfer fixed. Change the map or the catalog alone.
    let changed = CompiledNativeCatalog::parse(&NATIVE.replace("8.125", "8.375"))?;
    assert_ne!(native.identity(), changed.identity());
    for (world_catalog, map) in [(&native, "ForeignWorkshop"), (&changed, "NativeWorkshop")] {
        let foreign = TempDir::new()?;
        let wrong = inventory_replay::transfer_assigned_stack(
            foreign.path(),
            section.clone(),
            world_catalog,
            map,
        )?;
        with_assigned_inventories(&foreign.path().join("moved"), &wrong, |_, view| {
            let error = view
                .controller_links(&reopened, &catalog, &roles, digest, pin)
                .err()
                .unwrap();
            assert_eq!(error.to_string(), "controller inventory world mismatch");
            Ok(())
        })?;
    }
    let expected = inventory_replay::transfer_assigned_stack(
        directory.path(),
        section,
        &native,
        "NativeWorkshop",
    )?;
    with_assigned_inventories(&directory.path().join("moved"), &expected, |_, view| {
        let sender = PlayerKey::new(22, 3)?;
        let recipient = PlayerKey::new(11, 3)?;
        let owner = |player_id| PlayerInventoryOwnerV1 {
            player_id,
            incarnation: 1,
        };
        let sent = view.bags().bag(sender, owner(1)).unwrap();
        let received = view.bags().bag(recipient, owner(2)).unwrap();
        assert!(sent.inventories[0].slots.iter().all(Option::is_none));
        let slots = &received.inventories[0].slots;
        assert_eq!(slots[1].as_ref().unwrap().count, 3);
        let moved = slots[2].as_ref().unwrap();
        assert_eq!((moved.id.get(), moved.count), (1, 4));
        assert_eq!(view.character_origin(moved.id).unwrap().1.recorder_index, 0);

        assert!(
            view.controller_links(&reopened, &catalog, &roles, [0; 32], pin)
                .is_err()
        );
        let links = view.controller_links(&reopened, &catalog, &roles, digest, pin)?;
        let first = links.get(sender, 1).unwrap();
        let second = links.get(recipient, 2).unwrap();
        assert_eq!((first.recorder_index, second.recorder_index), (3, 1));
        assert!(first.dropship_spawn == second.dropship_spawn);
        assert!(matches!(
            first.dropship_spawn,
            Owner {
                recorder_index: 4,
                ..
            }
        ));
        assert!(matches!(
            first.dropship,
            Owner {
                recorder_index: 5,
                ..
            }
        ));
        assert!(second.dropship == Omitted);
        Ok(())
    })
}

#[test]
fn assigned_controller_links_reject_missing_or_invalid_identities() -> anyhow::Result<()> {
    use icarus_bevy::import_candidate::{PlayerAssignment, PreparedPlayerRecords};
    use icarus_bevy::import_plan::prepare_assigned_controller_links;
    use icarus_bevy::native_players::PlayerKey;

    let native = CompiledNativeCatalog::parse(NATIVE)?;
    let catalog = ContentCatalog::parse(&content(native.identity()))?
        .with_native_world_catalog(native.clone())?;
    let (context, baseline) = character_checkpoint();
    let assignment = [PlayerAssignment {
        recorder_index: 1,
        key: PlayerKey::new(20, 3)?,
        baseline,
    }];
    // Both halves of a pair agree even for an empty or unpaired UTF-16 ID.
    let pair = |id: &[u16]| vec![roster_record(true, id, 3), roster_record(false, id, 3)];
    let invalid = "invalid saved player ID at controller recorder 0";
    for (records, rows, reason) in [
        (
            vec![recorder_fields(NO_RECORDER, &[])],
            &assignment[..0],
            "no retained controllers",
        ),
        (pair(&[]), &assignment[..], invalid),
        (pair(&[0xd800]), &assignment[..], invalid),
    ] {
        let bytes = envelope_with_prospect_info(2, &records, &end(), None, Some(MAP));
        let source = DecodedImportCandidate::decode(bytes.as_slice())?;
        let (initial, batch) = controller_restore(&native, &source, SECOND_NAME, "Unused")?;
        // Complete the actor restore independently so an empty roster reaches the lookup.
        let restored = prepare_owner_restore(&initial, &batch)?;
        let section = initial.preserved_prospect.as_deref().unwrap();
        let players = PreparedPlayerRecords::from_preserved(section)?;
        let checkpoints = players.prepare_player_checkpoints(
            section.encoded_sha256(),
            &context,
            &row_profile().pin,
            rows,
        )?;
        let result = prepare_assigned_controller_links(
            restored.snapshot(),
            &catalog,
            &[],
            section.payload_sha256(),
            &batch.lifecycle_id,
            &checkpoints,
        );
        assert_eq!(result.err().expect("invalid roster").to_string(), reason);
    }
    Ok(())
}

#[test]
fn controller_restore_rejects_empty_assignments_and_unmapped_variables() -> anyhow::Result<()> {
    use icarus_bevy::native_import::AuthoredCoordinatesV1;

    let with_variable = NATIVE.replacen(
        "variables = []",
        r#"variables = [{ key = "charge", default = { type = "i32", value = 1 } }]"#,
        1,
    );
    let native = CompiledNativeCatalog::parse(&with_variable)?;
    let catalog = ContentCatalog::parse(&content(native.identity()))?
        .with_native_world_catalog(native.clone())?;
    for (assignment, reason) in [
        (0, "no assigned controller targets"),
        (701, "target recorder 1 requires a class without variables"),
    ] {
        let spawn = identity(FIRST_PATH, FIRST_NAME, 701, 1);
        let bytes = envelope_with_prospect_info(
            2,
            &[
                controller(vec![
                    player_check_id(3),
                    int_tag("AssignedDropshipSpawnUID", assignment),
                ]),
                inert_owner(spawn, 6.25, 1.0),
            ],
            &player_check_members(&[0]),
            None,
            Some(MAP),
        );
        let source = DecodedImportCandidate::decode(bytes.as_slice())?;
        let (initial, batch) = controller_restore(&native, &source, SECOND_NAME, "Unused")?;
        let result = prepare_controller_target_restore(
            &initial,
            &catalog,
            &[("NativeMarker", ControllerTargetRole::DropshipSpawn)],
            source.preserved().payload_sha256(),
            &batch.lifecycle_id,
            AuthoredCoordinatesV1::RightHandedZUpMetersQuatXyzwWorldSpace,
        );
        assert_eq!(result.err().unwrap().root_cause().to_string(), reason);
    }
    Ok(())
}

fn controller_restore(
    native: &CompiledNativeCatalog,
    source: &DecodedImportCandidate,
    ship_name: &str,
    spare_name: &str,
) -> anyhow::Result<(WorldSnapshot, RestoreBatch)> {
    let map = "NativeWorkshop";
    let mut base = prepare_authored_world(Arc::new(native.clone()), map)?.initial_snapshot();
    base.preserved_prospect = Some(Arc::new(PreservedSection::from_inner_payload(
        source.payload(),
        PreserveLimits::default(),
    )?));
    let actors = [("zulu", FIRST_NAME, 701), ("alpha", ship_name, 902)];
    let slots = actors
        .into_iter()
        .chain([("unobserved", spare_name, 0)])
        .map(|(placement, name, _)| SlotDeclaration {
            placement: placement.into(),
            owner_name: name.encode_utf16().collect(),
            recorder_kind: RecorderKind::SpatialStateV1,
            initial_presence: Presence::Absent,
            initial_component: None,
            spawn_component: SpawnComponent::DeclaredKind,
        })
        .collect();
    let lifecycle = CompiledNativeLifecycle::compile(
        LifecycleDefinition {
            lifecycle_format: 1,
            native_catalog_id: native.identity().into(),
            map: map.into(),
            slots,
        },
        native,
    )?;
    let world = prepare_lifecycle_world(base, &lifecycle)?;
    let batch = RestoreBatch {
        lifecycle_id: lifecycle.identity().into(),
        sequence: 1,
        recorders: actors
            .into_iter()
            .map(|(placement, name, guid)| RestoreRecorder {
                guid,
                kind: RecorderKind::SpatialStateV1,
                target_placement: placement.into(),
                owner_name: name.encode_utf16().collect(),
                policy: ResolvePolicy::RespawnOnly,
                source: RecorderSource::Detached {
                    expected_prior_binding: None,
                },
                create_if_missing: false,
                expected_presence: Presence::Absent,
                expected_incarnation: 0,
                transform: Default::default(),
                variables: vec![],
            })
            .collect(),
    };
    Ok((world.into_snapshot(), batch))
}

#[test]
fn sparse_and_repeated_ordinals_link_to_compiled_native_domain_ids() {
    let fixture = Fixture::new();
    let native = CompiledNativeCatalog::parse(NATIVE).unwrap();
    let content = content(native.identity());
    let source = prospect(
        MAP,
        &[
            recorder_fields(NO_RECORDER, &first()),
            recorder_fields(ACTOR, &first()),
            recorder_fields(NO_RECORDER, &second()),
            recorder_fields(ACTOR, &second()),
            recorder_fields(ACTOR, &first()),
        ],
    );
    let prepared = prepare_authored_world(Arc::new(native.clone()), "NativeWorkshop").unwrap();
    let [alpha, unobserved, zulu] = prepared.snapshot().actors.as_slice() else {
        panic!("expected three independently authored placements");
    };
    assert_eq!(alpha.id, DomainId(1));
    assert_eq!(unobserved.id, DomainId(2));
    assert_eq!(zulu.id, DomainId(3));
    let report = fixture.plan(&source, &content, Some(NATIVE));
    assert_eq!(report["importable"], true);
    assert_eq!(report["recorders"]["dropped_by_validate"], 2);
    assert_eq!(
        report["native_owner_targets"],
        json!({
            "catalog_id": native.identity(),
            "native_map_index": 1,
            "unresolved_recorders": 0,
            "links": [
                {"recorder_index": 1, "owner_policy": "find_only", "target": {"domain_id": zulu.id}},
                {"recorder_index": 3, "owner_policy": "find_or_respawn", "target": {"domain_id": alpha.id}},
                {"recorder_index": 4, "owner_policy": "find_only", "target": {"domain_id": zulu.id}},
            ]
        })
    );

    let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
    let catalog = ContentCatalog::parse(&content)
        .unwrap()
        .with_native_world_catalog(native)
        .unwrap();
    let plan = plan_decoded_import(&candidate, &catalog).unwrap();
    let links = plan.native_owner_targets.unwrap().links;
    assert_eq!(links[0].target.map, prepared.snapshot().map);
    assert_eq!(links[0].target.placement, zulu.placement);
    assert_eq!(links[0].target.class, zulu.class);
    assert_eq!(links[0].target.domain_id, zulu.id);
    assert_eq!(links[1].target.class, alpha.class);
    assert_eq!(links[0].target, links[2].target);
    assert!(!format!("{links:?}").contains("NativeWorkshop"));

    let refused = fixture.run(&source, &content, Some(NATIVE), false);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("writing is not implemented"));
}

#[test]
fn owner_bindings_check_context_without_changing_legacy_plans() {
    let fixture = Fixture::new();
    let native = CompiledNativeCatalog::parse(NATIVE).unwrap();
    let content = content(native.identity());
    let source = prospect(MAP, &[recorder_fields(ACTOR, &first())]);
    let legacy: String = content
        .lines()
        .filter(|line| !line.starts_with("native ="))
        .collect::<Vec<_>>()
        .join("\n");
    let report = fixture.plan(&source, &legacy, None);
    assert_eq!(report["importable"], true);
    assert!(report.get("native_owner_targets").is_none());

    let (_, legacy_map) = legacy.split_once("[[world.maps]]").unwrap();
    let mixed = format!(
        "{content}\n[[world.maps]]{}",
        legacy_map.replace(MAP, "PrivateLegacyMap")
    );
    let legacy_source = prospect("PrivateLegacyMap", &[recorder_fields(ACTOR, &first())]);
    let legacy_plan = fixture.plan(&legacy_source, &mixed, None);
    assert_eq!(legacy_plan["importable"], true);
    assert!(legacy_plan.get("native_owner_targets").is_none());
    let explicit = fixture.plan(&legacy_source, &mixed, Some(NATIVE));
    assert_eq!(explicit, legacy_plan);

    let stale = NATIVE.replace("8.125", "8.375");
    let updated = CompiledNativeCatalog::parse(&stale).unwrap();
    let discovery = fixture.plan(&source, &content, Some(&stale));
    assert_eq!(
        discovery["native_owner_targets"]["catalog_id"],
        updated.identity()
    );
    assert!(discovery["native_owner_targets"]["native_map_index"].is_null());
    let unknown_map = content.replace("NativeWorkshop", "UnknownWorkshop");
    let foreign_source = prospect("PrivateOtherMap", &[recorder_fields(ACTOR, &first())]);
    for (source, content, native, issue) in [
        (&source, &content, None, "missing_native_owner_catalog"),
        (
            &source,
            &content,
            Some(stale.as_str()),
            "native_owner_catalog_mismatch",
        ),
        (
            &source,
            &unknown_map,
            Some(NATIVE),
            "unresolved_native_owner_map",
        ),
        (
            &foreign_source,
            &content,
            Some(NATIVE),
            "missing_native_owner_map_binding",
        ),
    ] {
        let report = fixture.plan(source, content, native);
        assert_eq!(report["importable"], false);
        assert_eq!(report["native_owner_targets"]["links"], json!([]));
        assert_eq!(report["native_owner_targets"]["unresolved_recorders"], 1);
        assert_issue(&report, None, issue);
    }
}

#[test]
fn owner_binding_conflicts_withhold_every_affected_link() {
    let fixture = Fixture::new();
    let native = CompiledNativeCatalog::parse(NATIVE).unwrap();
    let content = content(native.identity());
    let first = first();
    let second = second();
    let source = prospect(
        MAP,
        &[
            recorder_fields(ACTOR, &first),
            recorder_fields(ACTOR, &second),
        ],
    );
    for (catalog, issue) in [
        (
            content.replace("placement = 'alpha'", "placement = 'zulu'"),
            "conflicting_native_owner_placement",
        ),
        (
            content.replace("icarus_guid = 902", "icarus_guid = 701"),
            "conflicting_native_owner_identity",
        ),
    ] {
        let report = fixture.plan(&source, &catalog, Some(NATIVE));
        assert_eq!(report["importable"], false);
        assert_eq!(report["content"]["unmapped_references"], 0);
        assert_eq!(report["native_owner_targets"]["links"], json!([]));
        assert_eq!(
            report["blockers"],
            json!([{"blocker": "unresolved_native_owner_targets", "recorders": 2}])
        );
        assert_issue(&report, Some(0), issue);
        assert_issue(&report, Some(1), issue);
    }
    let wide_path = [
        (-i32::try_from(FIRST_PATH.len() + 1).unwrap())
            .to_le_bytes()
            .to_vec(),
        FIRST_PATH
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect(),
    ]
    .concat();
    for competing in [
        identity(FIRST_PATH, FIRST_NAME, 999, 0),
        identity(FIRST_PATH, SECOND_NAME, 701, 0),
        identity("/Game/Private/Alternate", FIRST_NAME, 701, 0),
        vec![first[1].clone(), first[3].clone()],
        vec![name_field("ActorPathName", FIRST_PATH)],
        vec![tag(
            "ActorPathName",
            "ByteProperty",
            &[fstring("PrivateEnum"), vec![0]].concat(),
            &fstring(FIRST_PATH),
        )],
        vec![tag("ActorPathName", "StrProperty", &[0], &wide_path)],
        vec![tag(
            "IcarusActorGUID",
            "UInt32Property",
            &[0],
            &701u32.to_le_bytes(),
        )],
        vec![tag(
            "IcarusActorGUID",
            "Int64Property",
            &[0],
            &701i64.to_le_bytes(),
        )],
    ] {
        let source = prospect(
            MAP,
            &[
                recorder_fields(ACTOR, &first),
                recorder_fields(ACTOR, &competing),
                recorder_fields(ACTOR, &second),
            ],
        );
        let report = fixture.plan(&source, &content, Some(NATIVE));
        let links = report["native_owner_targets"]["links"].as_array().unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["recorder_index"], 2);
        assert_eq!(report["native_owner_targets"]["unresolved_recorders"], 2);
        assert_issue(&report, Some(0), "conflicting_native_owner_identity");
    }
    for (descriptor, expected_ordinals) in [("None", vec![2]), ("PrivateEnum", vec![0, 2])] {
        let byte_guid = tag(
            "IcarusActorGUID",
            "ByteProperty",
            &[fstring(descriptor), vec![0]].concat(),
            &[42],
        );
        let source = prospect(
            MAP,
            &[
                recorder_fields(ACTOR, &identity(FIRST_PATH, FIRST_NAME, 42, 0)),
                recorder_fields(ACTOR, &[byte_guid]),
                recorder_fields(ACTOR, &second),
            ],
        );
        let report = fixture.plan(
            &source,
            &content.replace("icarus_guid = 701", "icarus_guid = 42"),
            Some(NATIVE),
        );
        let linked: Vec<_> = report["native_owner_targets"]["links"]
            .as_array()
            .unwrap()
            .iter()
            .map(|link| link["recorder_index"].as_u64().unwrap())
            .collect();
        assert_eq!(linked, expected_ordinals);
        assert_issue(&report, Some(1), "invalid_native_owner_identity");
    }
}

#[test]
fn direct_state_recorders_can_dispute_a_placement_without_receiving_one() {
    let fixture = Fixture::new();
    let content = content(CompiledNativeCatalog::parse(NATIVE).unwrap().identity());
    let record = struct_tag(
        "Record",
        "FLODRecorderRecord",
        &[int_tag("NumTiles", 0), end()].concat(),
    );
    let path_only = vec![
        name_field("ActorClassName", CLASS),
        tag("ActorPathName", "StrProperty", &[0], &fstring(FIRST_PATH)),
    ];
    for (fields, expected_ordinals) in [
        (vec![int_tag("IcarusActorGUID", 701)], vec![2]),
        (path_only, vec![2]),
        (vec![int_tag("IcarusActorGUID", 999)], vec![0, 2]),
        (first(), vec![0, 2]),
    ] {
        let mut direct = fields;
        direct.push(record.clone());
        let source = prospect(
            MAP,
            &[
                recorder_fields(ACTOR, &first()),
                recorder_fields("/Script/Icarus.FLODRecorderComponent", &direct),
                recorder_fields(ACTOR, &second()),
            ],
        );
        let report = fixture.plan(&source, &content, Some(NATIVE));
        let targets = &report["native_owner_targets"];
        let linked: Vec<_> = targets["links"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["recorder_index"].as_u64().unwrap())
            .collect();
        assert_eq!(linked, expected_ordinals);
        assert_eq!(targets["unresolved_recorders"], 2 - linked.len());
        if linked.len() == 1 {
            assert_issue(&report, Some(0), "conflicting_native_owner_identity");
        }
    }
}

#[test]
fn malformed_explicit_policy_withholds_otherwise_exact_competing_links() {
    let fixture = Fixture::new();
    let content = content(CompiledNativeCatalog::parse(NATIVE).unwrap().identity());
    let extension = [vec![1], vec![7; 16]].concat();
    for (malformed, field) in [
        (
            tag(
                "OwnerResolvePolicy",
                "ByteProperty",
                &[fstring("None"), extension.clone()].concat(),
                &[0],
            ),
            "base.owner_policy",
        ),
        (
            tag(
                "OwnerResolvePolicy",
                "ByteProperty",
                &[fstring("WrongEnum"), vec![0]].concat(),
                &[0],
            ),
            "base.owner_policy",
        ),
        (
            tag(
                "bSkipDefaultOwnerResolution",
                "BoolProperty",
                &[vec![0], extension].concat(),
                &[],
            ),
            "owner.skip_default",
        ),
    ] {
        let mut competing = first();
        competing.pop();
        competing.push(malformed);
        let source = prospect(
            MAP,
            &[
                recorder_fields(ACTOR, &first()),
                recorder_fields(ACTOR, &competing),
                recorder_fields(ACTOR, &second()),
            ],
        );
        let report = fixture.plan(&source, &content, Some(NATIVE));
        let links = report["native_owner_targets"]["links"].as_array().unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["recorder_index"], 2);
        assert_issue(&report, Some(0), "conflicting_native_owner_identity");
        assert_eq!(invalid_owner_fields(&report, 1), [field]);
    }
}

#[test]
fn owner_bindings_refuse_wrong_targets_policies_and_top_level_identity() {
    let fixture = Fixture::new();
    let native = CompiledNativeCatalog::parse(NATIVE).unwrap();
    let content = content(native.identity());
    let source = prospect(MAP, &[recorder_fields(ACTOR, &second())]);
    for (catalog, issue) in [
        (
            content.replace("placement = 'alpha'", "placement = 'unknown'"),
            "unresolved_native_owner_target",
        ),
        (
            content.replace("placement = 'alpha'", "placement = 'foreign'"),
            "unresolved_native_owner_target",
        ),
        (
            content.replace(
                "class = 'NativeSign', placement = 'alpha'",
                "class = 'NativeMarker', placement = 'alpha'",
            ),
            "unresolved_native_owner_target",
        ),
        (
            content
                .lines()
                .filter(|line| !line.contains("icarus_guid = 902"))
                .collect::<Vec<_>>()
                .join("\n"),
            "missing_native_owner_binding",
        ),
    ] {
        let report = fixture.plan(&source, &catalog, Some(NATIVE));
        assert_eq!(report["importable"], false);
        assert_eq!(report["content"]["unmapped_references"], 0);
        assert_eq!(report["native_owner_targets"]["links"], json!([]));
        assert_issue(&report, Some(0), issue);
        let refused = fixture.run(&source, &catalog, Some(NATIVE), false);
        assert!(!refused.status.success());
        let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
        assert_eq!(fatal["issues"], report["issues"]);
    }

    let policy = "base.owner_policy";
    let skip = "owner.skip_default";
    let stitch = "owner.requires_stitching";
    for (class, value, skipped, expected) in [
        (ACTOR, 1, false, vec![policy]),
        (ACTOR, 3, false, vec![policy]),
        (ACTOR, 2, true, vec![skip]),
        (QUEST_MANAGER, 2, false, vec![stitch]),
        (QUEST_MANAGER, 1, true, vec![policy, skip, stitch]),
    ] {
        let mut fields = identity(SECOND_PATH, SECOND_NAME, 902, value);
        if skipped {
            fields.push(tag(
                "bSkipDefaultOwnerResolution",
                "BoolProperty",
                &[1, 0],
                &[],
            ));
        }
        let source = prospect(
            MAP,
            &[
                recorder_fields(NO_RECORDER, &[]),
                recorder_fields(class, &fields),
            ],
        );
        let report = fixture.plan(&source, &content, Some(NATIVE));
        assert_eq!(report["native_owner_targets"]["links"], json!([]));
        assert_eq!(report["native_owner_targets"]["unresolved_recorders"], 1);
        assert_eq!(
            issue_fields(&report, 1, "unsupported_native_owner_policy"),
            expected
        );
        let refused = fixture.run(&source, &content, Some(NATIVE), false);
        assert!(!refused.status.success());
        let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
        assert_eq!(fatal["issues"], report["issues"]);
    }

    let fields = second();
    for (index, wrong) in [
        (
            0,
            tag("ActorClassName", "StrProperty", &[0], &fstring(CLASS)),
        ),
        (1, name_field("ActorPathName", SECOND_PATH)),
        (
            2,
            tag("ObjectFName", "StrProperty", &[0], &fstring(SECOND_NAME)),
        ),
        (
            3,
            tag(
                "IcarusActorGUID",
                "UInt32Property",
                &[0],
                &902u32.to_le_bytes(),
            ),
        ),
        (3, int_tag("IcarusActorGUID", 0)),
        (
            3,
            tag(
                "IcarusActorGUID",
                "IntProperty",
                &[vec![1], vec![7; 16]].concat(),
                &902i32.to_le_bytes(),
            ),
        ),
        (
            3,
            struct_tag(
                "Nested",
                "PrivateWrapper",
                &[fields[3].clone(), end()].concat(),
            ),
        ),
    ] {
        let mut fields = fields.clone();
        fields[index] = wrong;
        let source = prospect(MAP, &[recorder_fields(ACTOR, &fields)]);
        let report = fixture.plan(&source, &content, Some(NATIVE));
        assert_eq!(report["native_owner_targets"]["links"], json!([]));
        let expected = [
            "base.actor_class",
            "base.actor_path",
            "owner.object_name",
            "owner.guid",
        ];
        assert_eq!(invalid_owner_fields(&report, 0), [expected[index]]);
        if index < 2 {
            assert_issue(&report, Some(0), "unexpected_base_field_type");
        }
    }

    for dropped in [1, MAX_IMPORT_ISSUES] {
        let mut records = vec![recorder_fields(NO_RECORDER, &[]); dropped];
        records.push(recorder_fields(ACTOR, &identity(SECOND_PATH, "None", 0, 2)));
        let source = prospect(MAP, &records);
        let report = fixture.plan(&source, &content, Some(NATIVE));
        assert_eq!(report["native_owner_targets"]["unresolved_recorders"], 1);
        assert_eq!(
            invalid_owner_fields(&report, dropped),
            ["owner.object_name", "owner.guid"]
        );
        let kept = dropped.min(MAX_IMPORT_ISSUES - 2);
        assert_eq!(report["issues"]["omitted"], dropped - kept);
        let details = report["issues"]["issues"].as_array().unwrap();
        assert_eq!(details.len(), kept + 2);
        for (index, notice) in details[2..].iter().enumerate() {
            assert_eq!(notice["category"], "dropped_recorder");
            assert_eq!(notice["recorder_index"], index);
        }
        let refused = fixture.run(&source, &content, Some(NATIVE), false);
        assert!(!refused.status.success());
        let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
        assert_eq!(fatal["issues"], report["issues"]);
    }
}

fn invalid_owner_fields(report: &Value, ordinal: usize) -> Vec<&str> {
    issue_fields(report, ordinal, "invalid_native_owner_identity")
}

fn issue_fields<'a>(report: &'a Value, ordinal: usize, category: &str) -> Vec<&'a str> {
    report["issues"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|issue| issue["category"] == category && issue["recorder_index"] == ordinal)
        .map(|issue| issue["field"].as_str().unwrap())
        .collect()
}

#[test]
fn duplicate_or_indexed_identity_fields_are_refused_during_staging() {
    let fixture = Fixture::new();
    let content = content(CompiledNativeCatalog::parse(NATIVE).unwrap().identity());
    for bad_field in [
        int_tag("IcarusActorGUID", 701),
        indexed_tag(
            "IcarusActorGUID",
            "IntProperty",
            1,
            &[0],
            &701i32.to_le_bytes(),
        ),
    ] {
        let mut fields = first();
        fields.push(bad_field);
        let source = prospect(MAP, &[recorder_fields(ACTOR, &fields)]);
        let output = fixture.run(&source, &content, Some(NATIVE), true);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn name_coincidence_cannot_supply_a_native_binding() {
    let fixture = Fixture::new();
    let native_text = NATIVE
        .replace("alpha", SECOND_NAME)
        .replace("NativeSign", CLASS);
    let native = CompiledNativeCatalog::parse(&native_text).unwrap();
    let content = content(native.identity())
        .lines()
        .filter(|line| !line.contains("icarus_guid = 902"))
        .collect::<Vec<_>>()
        .join("\n");
    let source = prospect(MAP, &[recorder_fields(ACTOR, &second())]);
    let report = fixture.plan(&source, &content, Some(&native_text));
    assert_eq!(report["content"]["unmapped_references"], 0);
    assert_eq!(report["native_owner_targets"]["links"], json!([]));
    assert_eq!(report["importable"], false);
    assert_issue(&report, Some(0), "missing_native_owner_binding");
}

#[test]
fn verified_native_placement_keeps_unrelated_content_and_shape_blockers() {
    let fixture = Fixture::new();
    let native = CompiledNativeCatalog::parse(NATIVE).unwrap();
    let content = content(native.identity());
    let mut fields = first();
    fields.push(name_field("PrivateItemRow", "PrivateUnmappedRow"));
    fields.push(transform_tag("WrongTransform", transform_children(&CLEAN)));
    let source = prospect(MAP, &[recorder_fields(ACTOR, &fields)]);
    let report = fixture.plan(&source, &content, Some(NATIVE));
    assert_eq!(
        report["native_owner_targets"]["links"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(report["importable"], false);
    assert_issue(&report, Some(0), "unmapped_content");
    assert_issue(&report, Some(0), "malformed_transform");
}

fn inert_owner(mut identity: Vec<Vec<u8>>, translation: f32, scalar: f32) -> Vec<u8> {
    identity.extend([
        int_tag("RecordedVersion", 3),
        tag("bWasMovedToSubLevel", "BoolProperty", &[0, 0], &[]),
        transform_tag(
            "Transform",
            vec![
                struct_tag("Rotation", "Quat", &floats(&[0.0, 0.0, 0.0, scalar])),
                struct_tag("Translation", "Vector", &floats(&[translation, 0.0, 0.0])),
                struct_tag("Scale3D", "Vector", &floats(&[1.0, 1.0, 1.0])),
            ],
        ),
    ]);
    recorder_fields(ACTOR, &identity)
}

fn preparation_catalog(content: &str, digest: &str) -> String {
    content.replacen(
        "map = 'NativeWorkshop' }",
        &format!(
            "map = 'NativeWorkshop', prepare = {{ adapter = 'c001_inert_placement_v1', expected_payload_sha256 = '{digest}', coordinates = 'right_handed_z_up_meters_quat_xyzw_world_space' }} }}"
        ),
        1,
    )
}

#[test]
fn normal_import_prepares_only_qualified_sparse_c001_owners() {
    let fixture = Fixture::new();
    let (two_owners, extra_placement) = NATIVE
        .split_once("[[maps.placements]]\nkey = \"unobserved\"")
        .unwrap();
    let (_, foreign_map) = extra_placement.split_once("[[maps]]").unwrap();
    let native_text = format!("{two_owners}[[maps]]{foreign_map}");
    let native = CompiledNativeCatalog::parse(&native_text).unwrap();
    let content = content(native.identity());
    let mut direct_fields = first();
    let first = inert_owner(first(), 8.125, 1.0);
    let dropped = recorder_fields(NO_RECORDER, &second());
    let valid = inert_owner(second(), 2.0, 1.0);
    let invalid = inert_owner(second(), 2.0, 0.0);
    direct_fields.push(struct_tag(
        "Record",
        "FLODRecorderRecord",
        &[int_tag("NumTiles", 0), end()].concat(),
    ));
    let direct = recorder_fields("/Script/Icarus.FLODRecorderComponent", &direct_fields);
    let cap = icarus_bevy::import_plan::MAX_IMPORT_ISSUES;
    let mut saturated = vec![recorder_fields(NO_RECORDER, &[]); cap];
    saturated.extend([first.clone(), invalid.clone()]);
    for (recorders, rejection) in [
        (
            vec![
                dropped.clone(),
                first.clone(),
                dropped.clone(),
                valid.clone(),
            ],
            None,
        ),
        (
            vec![dropped.clone(), first.clone(), dropped, invalid],
            Some((3, "ActorTransform")),
        ),
        (
            vec![first.clone(), valid, first, direct.clone()],
            Some((2, "owner.identity")),
        ),
        (
            vec![
                recorder_fields(NO_RECORDER, &[]),
                direct.clone(),
                direct.clone(),
            ],
            Some((1, "ComponentClassName")),
        ),
        (saturated, Some((cap + 1, "ActorTransform"))),
    ] {
        let source = prospect(MAP, &recorders);
        let candidate = DecodedImportCandidate::decode(source.as_slice()).unwrap();
        let digest = icarus_bevy::steam_fetch::hex(&candidate.preserved().payload_sha256());
        let opted_in = preparation_catalog(&content, &digest);
        let coverage = fixture.plan(&source, &content, Some(&native_text));
        assert_eq!(coverage["importable"], true);
        assert!(coverage.get("c001_inert_preparation").is_none());
        assert!(
            coverage["issues"]
                .get("unsupported_c001_inert_recorders")
                .is_none()
        );
        let report = fixture.plan(&source, &opted_in, Some(&native_text));
        assert_eq!(
            report["native_owner_targets"],
            coverage["native_owner_targets"]
        );
        let refused = fixture.run(&source, &opted_in, Some(&native_text), false);
        assert!(!refused.status.success());
        if let Some((index, field)) = rejection {
            assert_eq!(report["importable"], false);
            assert_eq!(report["c001_inert_preparation"]["status"], "rejected");
            assert!(report["issues"]["issues"].as_array().unwrap().contains(&json!({
                "recorder_index": index, "field": field, "category": "c001_inert_preparation"
            })));
            let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
            assert_eq!(fatal["issues"], report["issues"]);
            if field == "ComponentClassName" {
                assert!(report["blockers"].as_array().unwrap().contains(&json!({
                    "blocker": "c001_inert_preparation", "category": "unsupported"
                })));
                let blocked = fixture.plan(&source, &opted_in, None);
                assert_eq!(
                    blocked["c001_inert_preparation"]["status"],
                    "blocked_by_plan"
                );
                for plan in [&report, &blocked] {
                    assert_eq!(plan["issues"]["unsupported_c001_inert_recorders"], 2);
                    let ordinals: Vec<_> = plan["issues"]["issues"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|issue| issue["field"] == "ComponentClassName")
                        .map(|issue| issue["recorder_index"].as_u64().unwrap())
                        .collect();
                    assert_eq!(ordinals, [1, 2]);
                }
            }
            if field == "owner.identity" {
                assert_issue(&report, Some(3), "c001_inert_preparation");
                assert_eq!(report["issues"]["unsupported_c001_inert_recorders"], 1);
            }
            if index > cap {
                assert_eq!(report["issues"]["issues"].as_array().unwrap().len(), cap);
                assert_eq!(report["issues"]["omitted"], 1);
            }
        } else {
            assert_eq!(report["importable"], true);
            assert_eq!(report["c001_inert_preparation"]["status"], "prepared");
            assert_eq!(
                report["c001_inert_preparation"]["inspection"]["placements"],
                2
            );
            let ordinals_and_ids: Vec<_> = report["native_owner_targets"]["links"]
                .as_array()
                .unwrap()
                .iter()
                .map(|link| {
                    (
                        link["recorder_index"].as_u64().unwrap(),
                        link["target"]["domain_id"].as_u64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(ordinals_and_ids, [(1, 2), (3, 1)]);
            assert!(
                String::from_utf8_lossy(&refused.stderr).contains("writing is not implemented")
            );

            let missing_catalog = fixture.plan(&source, &opted_in, None);
            assert_eq!(
                missing_catalog["c001_inert_preparation"]["status"],
                "blocked_by_plan"
            );

            let stale = fixture.plan(
                &source,
                &preparation_catalog(&content, &"0".repeat(64)),
                Some(&native_text),
            );
            assert_eq!(stale["importable"], false);
            assert_eq!(stale["c001_inert_preparation"]["status"], "rejected");
            assert!(stale["issues"]["issues"].as_array().unwrap().contains(&json!({
                "recorder_index": null, "field": "payload_sha256", "category": "c001_inert_preparation"
            })));
        }
        assert!(!report.to_string().contains(&digest));
    }

    let source = prospect(MAP, &vec![direct; cap + 1]);
    let opted_in = preparation_catalog(&content, &"0".repeat(64));
    let report = fixture.plan(&source, &opted_in, Some(&native_text));
    assert_eq!(
        report["issues"]["unsupported_c001_inert_recorders"],
        cap + 1
    );
    assert_eq!(report["issues"]["issues"].as_array().unwrap().len(), cap);
    assert_eq!(report["issues"]["omitted"], 1);
    assert_issue(&report, Some(cap - 1), "c001_inert_preparation");
}
