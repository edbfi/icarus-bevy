//! Bounded subprocess tests using wholly authored C001 bytes.
#[path = "common/c001_owners.rs"]
mod fixture;
#[path = "common/publication_companion.rs"]
mod publication_companion;

use icarus_bevy::{persistence::SnapshotStore, simulation::WorldSnapshot};
use serde_json::{Value, json};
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

fn inputs(root: &Path) -> fixture::Fixture {
    let fixture = fixture::fixture();
    write_inputs(root, &fixture);
    fixture
}

fn write_inputs(root: &Path, fixture: &fixture::Fixture) {
    fs::write(root.join("source.json"), &fixture.envelope).unwrap();
    fs::write(
        root.join("catalog.json"),
        serde_json::to_vec(fixture.catalog.definition()).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("bindings.json"),
        serde_json::to_vec(&fixture.bindings).unwrap(),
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
    command.arg("create-c001-owner-fixture");
    for name in [
        "source",
        "catalog",
        "bindings",
        "lifecycle",
        "relationships",
    ] {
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
    check_publication(fixture::fixture(), [0, 1, 2]);
}

#[test]
fn sparse_lifecycle_owners_keep_source_ordinals_and_payload_after_restart() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let mut fixture = fixture::fixture();
    fixture.rebuild_with_gap(Some((1, fixture::dropped_marker())));
    check_publication(fixture, [0, 2, 3]);
}

fn check_publication(fixture: fixture::Fixture, ordinals: [usize; 3]) {
    let root = tempfile::tempdir().unwrap();
    write_inputs(root.path(), &fixture);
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
    assert_eq!(report["schema_version"], 8);
    assert_eq!(report["world_imported"], false);
    assert_eq!(report["gameplay_ready"], false);
    let dry_report: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_report["inspection"], report["inspection"]);
    assert_eq!(
        report["inspection"]["recorders"],
        fixture.candidate().recorders().len()
    );
    for field in ["bindings", "slots", "live_owners"] {
        assert_eq!(report["inspection"][field], 3);
    }
    for field in ["attached", "spawned", "replaced"] {
        assert_eq!(report["inspection"][field], 1);
    }
    let stored = SnapshotStore::open(&root.path().join("world"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap()
        .snapshot;
    let expected = fixture.snapshot();
    assert_eq!(stored, expected);
    let metadata = stored.native_owner_import.as_ref().unwrap();
    assert_eq!(metadata.owners.len(), 3);
    for (owner, (index, id)) in metadata
        .owners
        .iter()
        .zip(ordinals.into_iter().zip([3, 1, 2]))
    {
        assert_eq!((owner.source_index, owner.id.0), (index, id));
    }
    let preserved = stored.preserved_prospect.as_ref().unwrap();
    assert_eq!(
        preserved.decode().unwrap().to_inner_payload().unwrap(),
        fixture.payload
    );
    for name in [
        "source",
        "catalog",
        "bindings",
        "lifecycle",
        "relationships",
    ] {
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
fn rejected_prospect_field_is_redacted_and_preserves_source_and_destination() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut fixture = inputs(root.path());
    let private_value = "AuthoredPrivateAccount";
    fixture.info.push(fixture::Tag::text(
        "ClaimedAccountID",
        "StrProperty",
        &fixture::units(private_value),
    ));
    fixture.rebuild_source();
    let source = root.path().join("source.json");
    fs::write(&source, &fixture.envelope).unwrap();
    fs::write(
        root.path().join("bindings.json"),
        serde_json::to_vec(&fixture.bindings).unwrap(),
    )
    .unwrap();
    let destination = root.path().join("world");
    for existing in [false, true] {
        if existing {
            fs::create_dir(&destination).unwrap();
            fs::write(destination.join("sentinel"), b"unchanged").unwrap();
        }
        for dry_run in [false, true] {
            let output = execute(&mut command(root.path(), dry_run));
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            private_safe(&output);
            let fatal: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(fatal["event"], "fatal");
            let diagnostic = fatal["error"].as_str().unwrap();
            assert!(diagnostic.contains(
                "Unsupported: field root.prospect_info.claimed_account_id, recorder None"
            ));
            assert!(!diagnostic.contains(private_value));
            assert_eq!(fs::read(&source).unwrap(), fixture.envelope);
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
fn invalid_final_binding_never_touches_absent_or_existing_destination() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    for existing in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut fixture = inputs(root.path());
        fixture
            .bindings
            .owners
            .last_mut()
            .unwrap()
            .native_recorder_guid = 0;
        fs::write(
            root.path().join("bindings.json"),
            serde_json::to_vec(&fixture.bindings).unwrap(),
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
    let mut fixture = fixture::fixture();
    fixture
        .owners
        .last_mut()
        .unwrap()
        .push(fixture::Tag::integer("UnsupportedOwnerValue", 1));
    for (gap, index) in [(None, 2), (Some((1, fixture::dropped_marker())), 3)] {
        fixture.rebuild_with_gap(gap);
        write_inputs(root.path(), &fixture);
        let before = files(root.path());
        for dry in [false, true] {
            let output = execute(&mut command(root.path(), dry));
            assert!(!output.status.success());
            private_safe(&output);
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains(&format!("recorder Some({index})"))
            );
            assert!(!root.path().join("world").exists());
            assert_eq!(files(root.path()), before);
        }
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
fn source_preservation_refuses_managed_owner_declaration() {
    let _guard = FIXTURE_LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let world = root.path().join("world");
    let _fixture = inputs(root.path());
    publication_companion::assert_companion_refusal(
        &world,
        &root.path().join("lifecycle.json"),
        |dry| execute(&mut command(root.path(), dry)),
    );
}
