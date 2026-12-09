//! Bounded subprocess tests using wholly authored C001 bytes.
#[path = "common/c001_scalar_owners.rs"]
mod fixture;
#[path = "common/publication_companion.rs"]
mod publication_companion;

use icarus_bevy::{
    config::ServerConfig,
    native_lifecycle_runtime::{native_owner_handle, set_enabled, try_use},
    native_scalar_owners::ScalarUseOutcome,
    persistence::SnapshotStore,
    simulation::{DomainId, WorldSnapshot, build_app, capture},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Seek},
    path::Path,
    process::{Command, Output, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

// Serialize store owners and subprocess launch: a sibling fork can otherwise
// briefly inherit a fixture lock before exec closes its descriptor.
static FIXTURE_LOCK: Mutex<()> = Mutex::new(());
const INPUT_NAMES: [&str; 6] = [
    "source",
    "catalog",
    "bindings",
    "lifecycle",
    "contracts",
    "relationships",
];

fn write_source(root: &Path, fixture: &fixture::Fixture) {
    fs::write(root.join("source.json"), &fixture.envelope).unwrap();
    fs::write(
        root.join("bindings.json"),
        serde_json::to_vec(fixture.bindings.definition()).unwrap(),
    )
    .unwrap();
}

fn inputs(root: &Path) -> fixture::Fixture {
    let fixture = fixture::fixture();
    write_source(root, &fixture);
    fs::write(
        root.join("catalog.json"),
        serde_json::to_vec(fixture.catalog.definition()).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("contracts.json"),
        serde_json::to_vec(fixture.contracts.definition()).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("lifecycle.json"),
        serde_json::to_vec(&fixture.base.native_lifecycle.as_ref().unwrap().definition).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("relationships.json"),
        serde_json::to_vec(
            &fixture
                .base
                .native_relationships
                .as_ref()
                .unwrap()
                .definition,
        )
        .unwrap(),
    )
    .unwrap();
    fixture
}

fn execute(command: &mut Command) -> Output {
    let mut stdout = tempfile::tempfile().unwrap();
    let mut stderr = tempfile::tempfile().unwrap();
    let mut child = command
        .stdout(Stdio::from(stdout.try_clone().unwrap()))
        .stderr(Stdio::from(stderr.try_clone().unwrap()))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("authored CLI deadline exceeded");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    stdout.rewind().unwrap();
    stderr.rewind().unwrap();
    let mut out = vec![];
    let mut err = vec![];
    stdout.read_to_end(&mut out).unwrap();
    stderr.read_to_end(&mut err).unwrap();
    Output {
        status,
        stdout: out,
        stderr: err,
    }
}

fn command(root: &Path, dry_run: bool) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_icarus-server"));
    command.arg("create-c001-scalar-owner-fixture");
    for name in INPUT_NAMES {
        command
            .arg(format!("--{name}"))
            .arg(root.join(format!("{name}.json")));
    }
    command.arg("--data-dir").arg(root.join("world"));
    if dry_run {
        command.arg("--dry-run");
    }
    command
}

fn files(path: &Path) -> BTreeMap<String, Vec<u8>> {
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

fn private_safe(output: &Output) {
    for value in [
        "SourceCrate",
        "/Authored/Owner",
        "SourceObject",
        "SpawnOwner",
        "FindOwner",
        "ReplaceOwner",
        "Authored owner fixture",
    ] {
        assert!(!String::from_utf8_lossy(&output.stdout).contains(value));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(value));
    }
}

#[test]
fn creation_dry_run_and_autosave_keep_source_receipt_without_source_files() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let fixture = inputs(root.path());
    let expected = fixture.snapshot();
    let before = files(root.path());
    let dry = execute(&mut command(root.path(), true));
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    private_safe(&dry);
    assert_eq!(files(root.path()), before);
    let created = execute(&mut command(root.path(), false));
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    private_safe(&created);
    let report: Value = serde_json::from_slice(&created.stdout).unwrap();
    assert_eq!(report["schema_version"], 9);
    assert_eq!(report["world_imported"], false);
    assert_eq!(report["gameplay_ready"], false);
    let stored = SnapshotStore::open(&root.path().join("world"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap()
        .snapshot;
    assert_eq!(stored, expected);
    for name in INPUT_NAMES {
        fs::remove_file(root.path().join(format!("{name}.json"))).unwrap();
    }
    let run = execute(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--data-dir")
            .arg(root.path().join("world"))
            .args(["--compressed", "--max-ticks", "3601"]),
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    private_safe(&run);
    let loaded = SnapshotStore::open(&root.path().join("world"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap()
        .snapshot;
    assert_eq!(loaded.tick, 3601);
    assert_eq!(
        loaded,
        WorldSnapshot {
            tick: 3601,
            ..expected
        }
    );
    let manifest: Value =
        serde_json::from_slice(&fs::read(root.path().join("world/manifest.json")).unwrap())
            .unwrap();
    assert!(manifest["current"]["number"].as_u64().unwrap() >= 3);
}

#[test]
fn sparse_source_ordinals_and_scalar_state_survive_cli_publication_and_reopen() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let world = root.path().join("world");
    let mut fixture = inputs(root.path());
    // Staging recognizes the decoded class. Its forced-wide ASCII encoding
    // is outside the scalar adapter's source contract, even for a dropped recorder.
    let mut wide_marker = fixture::dropped_marker();
    let class = wide_marker
        .iter_mut()
        .find(|field| field.name == "ComponentClassName")
        .unwrap();
    let text = "/Script/Icarus.NoRecorderComponent";
    class.payload = (-i32::try_from(text.len() + 1).unwrap())
        .to_le_bytes()
        .to_vec();
    class
        .payload
        .extend(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    fixture.rebuild_source_with_gap(Some((1, wide_marker)));
    write_source(root.path(), &fixture);
    assert!(!fixture.candidate().recorders()[1].decision().retained);
    let rejected = execute(&mut command(root.path(), false));
    assert!(!rejected.status.success());
    let error = String::from_utf8_lossy(&rejected.stderr);
    assert!(error.contains("recorder Some(1)"));
    assert!(error.contains("c001_scalar_owners.class"));
    assert!(!error.contains(text));
    assert!(!world.exists());
    fixture.rebuild_source_with_gap(Some((1, fixture::dropped_marker())));
    write_source(root.path(), &fixture);
    let candidate = fixture.candidate();
    assert_eq!(
        candidate
            .recorders()
            .iter()
            .map(|r| r.decision().retained)
            .collect::<Vec<_>>(),
        [true, false, true, true]
    );

    let bindings = fixture.bindings.definition();
    let mut missing = bindings.clone();
    missing.owners.pop().unwrap();
    let mut duplicate = bindings.clone();
    duplicate.owners[1] = bindings.owners[0].clone();
    let mut redirected = bindings.clone();
    redirected.owners[0].owner.source_actor_path = fixture::units("/Authored/OwnerMissing");
    for rejected in [missing, duplicate, redirected] {
        fs::write(
            root.path().join("bindings.json"),
            serde_json::to_vec(&rejected).unwrap(),
        )
        .unwrap();
        let output = execute(&mut command(root.path(), false));
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        private_safe(&output);
        assert!(!world.exists());
    }
    // Restore only the declaration so the publication check also covers any
    // accidental writes to the source during a refused import.
    fs::write(
        root.path().join("bindings.json"),
        serde_json::to_vec(bindings).unwrap(),
    )
    .unwrap();
    let output = execute(&mut command(root.path(), false));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    private_safe(&output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema_version"], 9);
    assert_eq!(report["receipt"]["generation"], 1);
    assert_eq!(report["inspection"]["owners"]["recorders"], 4);
    assert_eq!(report["inspection"]["owners"]["bindings"], 3);
    assert_eq!(report["inspection"]["scalar_properties"], 6);
    assert_eq!(
        fs::read(root.path().join("source.json")).unwrap(),
        fixture.envelope
    );
    for name in INPUT_NAMES {
        fs::remove_file(root.path().join(format!("{name}.json"))).unwrap();
    }

    let store = SnapshotStore::open_existing(&world).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.selected_generation, 1);
    assert!(!loaded.recovered_previous);
    let snapshot = loaded.snapshot;
    let metadata = snapshot.native_scalar_owner_import.as_ref().unwrap();
    let actors = &snapshot.native_world.as_ref().unwrap().actors;
    let expected = [(0, 2, 3, true, 1), (2, 0, 1, false, 2), (3, 1, 2, true, 2)];
    assert_eq!(metadata.resolved.len(), expected.len());
    assert_eq!(actors.len(), expected.len());
    for ((resolved, transform), (ordinal, binding_index, id, enabled, uses)) in metadata
        .resolved
        .iter()
        .zip(&fixture.transforms)
        .zip(expected)
    {
        assert_eq!(
            (resolved.source_index, resolved.binding_index, resolved.id),
            (ordinal, binding_index, DomainId(id))
        );
        let actor = actors.iter().find(|actor| actor.id == resolved.id).unwrap();
        assert_eq!(&actor.transform, transform);
        assert_eq!(actor.variables, fixture::scalar_pair(enabled, uses));
    }
    let preserved = snapshot.preserved_prospect.as_ref().unwrap();
    assert_eq!(
        preserved.decode().unwrap().to_inner_payload().unwrap(),
        fixture.payload
    );
    let generation_path = world.join("snapshot-1.json");
    let generation: Value = serde_json::from_slice(&fs::read(&generation_path).unwrap()).unwrap();
    let digest = generation["preserved_prospect"]["encoded_sha256"]
        .as_str()
        .unwrap();
    let sidecar = world.join(format!("preserved-{digest}.bin"));
    assert_eq!(
        fs::read(&sidecar).unwrap(),
        candidate.preserved().native_encoding()
    );
    drop(store);
    assert_gap_redirection_rejected(&world, &generation_path, generation);

    let mut app = build_app(&ServerConfig::default(), &snapshot).unwrap();
    let owner = native_owner_handle(app.world(), DomainId(1)).unwrap();
    set_enabled(app.world_mut(), owner, true).unwrap();
    let ScalarUseOutcome::Used(state) = try_use(app.world_mut(), owner).unwrap() else {
        panic!("expected a use on the owner after the recorder gap");
    };
    assert!(state.enabled);
    assert_eq!(state.remaining_uses, 1);
    let edited = capture(app.world_mut()).unwrap();
    SnapshotStore::open_existing(&world)
        .unwrap()
        .save(&edited)
        .unwrap();
    let run = execute(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--data-dir")
            .arg(&world)
            .args(["--compressed", "--max-ticks", "1"]),
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let reloaded = SnapshotStore::open_existing(&world)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert!(!reloaded.recovered_previous);
    assert_eq!(reloaded.snapshot, WorldSnapshot { tick: 1, ..edited });
    assert_eq!(
        fs::read(&sidecar).unwrap(),
        candidate.preserved().native_encoding()
    );
}

fn assert_gap_redirection_rejected(world: &Path, generation_path: &Path, mut generation: Value) {
    let original = fs::read(generation_path).unwrap();
    let manifest_path = world.join("manifest.json");
    let original_manifest = fs::read(&manifest_path).unwrap();
    let mut manifest: Value = serde_json::from_slice(&original_manifest).unwrap();
    generation["native_scalar_owner_import"]["resolved"][1]["source_index"] = json!(1);
    let encoded = serde_json::to_vec(&generation).unwrap();
    manifest["current"]["sha256"] = Sha256::digest(&encoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .into();
    fs::write(generation_path, encoded).unwrap();
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    // A valid checksum lets the tampered generation reach source replay.
    let before = files(world);
    let store = SnapshotStore::open_existing(world).unwrap();
    let error = store.load().unwrap_err();
    assert!(format!("{error:#}").contains("scalar retained source ordinal missing"));
    assert_eq!(files(world), before);
    fs::write(generation_path, original).unwrap();
    fs::write(manifest_path, original_manifest).unwrap();
}

#[test]
fn invalid_final_binding_never_touches_absent_or_existing_destination() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    for existing in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let fixture = inputs(root.path());
        let mut bindings = fixture.bindings.definition().clone();
        bindings
            .owners
            .last_mut()
            .unwrap()
            .owner
            .native_recorder_guid = 0;
        fs::write(
            root.path().join("bindings.json"),
            serde_json::to_vec(&bindings).unwrap(),
        )
        .unwrap();
        let destination = root.path().join("world");
        if existing {
            fs::create_dir(&destination).unwrap();
            fs::write(destination.join("sentinel"), b"unchanged").unwrap();
        }
        for dry in [false, true] {
            let output = execute(&mut command(root.path(), dry));
            assert!(!output.status.success());
            private_safe(&output);
            if existing {
                assert_eq!(
                    files(&destination),
                    BTreeMap::from([("sentinel".into(), b"unchanged".to_vec())])
                );
            } else {
                assert!(!destination.exists());
            }
        }
    }
}

#[test]
fn supported_subset_is_never_published_after_last_recorder_rejection() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut fixture = inputs(root.path());
    fixture
        .owners
        .last_mut()
        .unwrap()
        .push(fixture::Tag::integer("UnsupportedOwnerValue", 1));
    fixture.rebuild_source_with_gap(Some((1, fixture::dropped_marker())));
    write_source(root.path(), &fixture);
    for dry in [false, true] {
        let output = execute(&mut command(root.path(), dry));
        assert!(!output.status.success());
        private_safe(&output);
        assert!(String::from_utf8_lossy(&output.stderr).contains("recorder Some(3)"));
        assert!(!root.path().join("world").exists());
    }
}

#[test]
fn existing_and_recoverable_worlds_are_refused_without_changing_any_file() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let fixture = inputs(root.path());
    let path = root.path().join("world");
    let mut store = SnapshotStore::open(&path).unwrap();
    let mut initial = fixture.snapshot();
    store.save_new(&initial).unwrap();
    initial.tick = 1;
    store.save(&initial).unwrap();
    drop(store);
    for corrupt in [false, true] {
        if corrupt {
            fs::write(path.join("snapshot-2.json"), b"corrupt").unwrap();
        }
        let before = files(&path);
        let output = execute(&mut command(root.path(), false));
        assert!(!output.status.success());
        private_safe(&output);
        assert_eq!(files(&path), before);
    }
}

#[test]
fn policy_overrides_are_not_cli_or_manifest_options() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    inputs(root.path());
    let output = execute(
        command(root.path(), false)
            .arg("--restore")
            .arg(root.path().join("source.json")),
    );
    assert!(!output.status.success());
    assert!(!root.path().join("world").exists());
    let path = root.path().join("bindings.json");
    let mut bindings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    bindings["owners"][0]["policy"] = json!("respawn_only");
    fs::write(path, serde_json::to_vec(&bindings).unwrap()).unwrap();
    let output = execute(&mut command(root.path(), false));
    assert!(!output.status.success());
    private_safe(&output);
    assert!(!root.path().join("world").exists());
}

#[test]
fn source_preservation_refuses_managed_scalar_owner_declaration() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let world = root.path().join("world");
    let _fixture = inputs(root.path());
    publication_companion::assert_companion_refusal(
        &world,
        &root.path().join("contracts.json"),
        |dry| execute(&mut command(root.path(), dry)),
    );
}
