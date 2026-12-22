use std::{
    collections::BTreeMap, ffi::OsString, fs, os::unix::fs::MetadataExt, path::Path,
    process::Output,
};

use icarus_bevy::{
    native_inventory_restore::{InventoryRestoreBatchV1, prepare_inventory_owner_restore},
    persistence::{LoadedSnapshot, SnapshotStore},
    simulation::WorldSnapshot,
};
use serde_json::Value;

use crate::{cli, inventory_fixture};

fn restore(data_dir: &Path, request: &Path, dry_run: bool) -> Output {
    let mut command = cli();
    command
        .arg("restore-native-inventory-owners")
        .arg("--request")
        .arg(request)
        .arg("--data-dir")
        .arg(data_dir);
    if dry_run {
        command.arg("--dry-run");
    }
    command.output().unwrap()
}

fn store_files(data_dir: &Path) -> BTreeMap<OsString, Vec<u8>> {
    fs::read_dir(data_dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), fs::read(entry.path()).unwrap())
        })
        .collect()
}

fn reload(data_dir: &Path) -> LoadedSnapshot {
    SnapshotStore::open_existing(data_dir)
        .unwrap()
        .load()
        .unwrap()
        .unwrap()
}

fn report(output: Output, outcome: &str, dry_run: bool, published: bool) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["event"], "native_inventory_owners_restore_result");
    assert_eq!(report["outcome"], outcome);
    assert_eq!(report["dry_run"], dry_run);
    assert_eq!(report["published"], published);
    assert_eq!(report["recovered_previous"], false);
    assert_eq!(report["world_imported"], false);
    assert_eq!(report["gameplay_ready"], false);
    assert_eq!(report.get("receipt").is_some(), published);
    report
}

fn assert_refusal(
    output: Output,
    data_dir: &Path,
    request: &Path,
    expected_files: &BTreeMap<OsString, Vec<u8>>,
    reason: &str,
    private_tokens: &[&str],
) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(reason), "{stderr}");
    assert!(!stderr.contains(data_dir.to_str().unwrap()), "{stderr}");
    assert!(!stderr.contains(request.to_str().unwrap()), "{stderr}");
    for token in private_tokens {
        assert!(!stderr.contains(token), "{stderr}");
    }
    assert_eq!(&store_files(data_dir), expected_files);
}

fn write_request(path: &Path, request: &InventoryRestoreBatchV1) {
    fs::write(path, serde_json::to_vec(request).unwrap()).unwrap();
}

#[test]
fn durable_inventory_restore_cli_publishes_one_generation_and_retries_without_writes() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("store");
    let request_path = data_dir.join("restore.json");
    let before = inventory_fixture::imported();
    let request = inventory_fixture::replacement(&before);
    let mut store = SnapshotStore::open(&data_dir).unwrap();
    write_request(&request_path, &request);
    let seed = store.save(&before).unwrap();
    drop(store);
    let initial_files = store_files(&data_dir);

    let dry_run = report(
        restore(&data_dir, &request_path, true),
        "prepared",
        true,
        false,
    );
    assert_eq!(store_files(&data_dir), initial_files);
    assert_eq!(reload(&data_dir).selected_generation, seed.generation);

    let applied = report(
        restore(&data_dir, &request_path, false),
        "applied",
        false,
        true,
    );
    assert_eq!(applied["receipt"]["generation"], seed.generation + 1);
    let loaded = reload(&data_dir);
    assert_eq!(loaded.selected_generation, seed.generation + 1);
    assert!(!loaded.recovered_previous);
    assert_eq!(loaded.snapshot.schema_version, before.schema_version);
    assert_eq!(loaded.snapshot.tick, before.tick);

    let lifecycle = loaded.snapshot.native_lifecycle.as_ref().unwrap();
    assert_eq!(lifecycle.restore_sequence, request.lifecycle.sequence);
    assert_eq!(applied["restore_sequence"], lifecycle.restore_sequence);
    let old_lifecycle = before.native_lifecycle.as_ref().unwrap();
    let old_inventory = before.native_inventories.as_ref().unwrap();
    let inventory = loaded.snapshot.native_inventories.as_ref().unwrap();
    assert_eq!(inventory.revision, old_inventory.revision + 1);
    assert_eq!(applied["inventory_revision"], inventory.revision);
    assert_eq!(dry_run["inventory_revision"], inventory.revision);
    assert_eq!(dry_run["restore_sequence"], lifecycle.restore_sequence);
    assert_eq!(inventory.owners.len(), old_inventory.owners.len());
    for old in &old_inventory.owners {
        let restored = inventory
            .owners
            .iter()
            .find(|new| new.owner.id == old.owner.id)
            .unwrap();
        let slot = lifecycle
            .slots
            .iter()
            .find(|slot| slot.id == old.owner.id)
            .unwrap();
        let prior = old_lifecycle
            .slots
            .iter()
            .find(|slot| slot.id == old.owner.id)
            .unwrap();
        assert_eq!(slot.incarnation, prior.incarnation + 1);
        assert_eq!(restored.owner.incarnation, slot.incarnation);
        assert_eq!(restored.inventories, old.inventories);
    }

    let committed_files = store_files(&data_dir);
    let manifest: Value = serde_json::from_slice(
        committed_files
            .get(std::ffi::OsStr::new("manifest.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["current"]["number"], seed.generation + 1);
    assert_eq!(manifest["previous"]["number"], seed.generation);
    for (name, initial) in &initial_files {
        if name != "manifest.json" {
            assert_eq!(committed_files.get(name), Some(initial));
        }
    }
    let retry = report(
        restore(&data_dir, &request_path, false),
        "already_completed",
        false,
        false,
    );
    assert_eq!(retry["restore_sequence"], lifecycle.restore_sequence);
    assert_eq!(retry["inventory_revision"], inventory.revision);
    assert_eq!(store_files(&data_dir), committed_files);
    assert_eq!(reload(&data_dir).selected_generation, seed.generation + 1);
}

/// Earlier inventory edits raise the revision above the restore count, so only
/// the request says which revision its completion must have passed.
#[test]
fn a_completed_inventory_restore_requires_a_later_inventory_revision() {
    let mut edited = inventory_fixture::imported();
    edited.native_inventories.as_mut().unwrap().revision += 3;
    let request = inventory_fixture::replacement(&edited);
    let mut completed = prepare_inventory_owner_restore(&edited, &request)
        .unwrap()
        .into_snapshot();
    assert!(
        prepare_inventory_owner_restore(&completed, &request)
            .unwrap()
            .already_completed()
    );
    completed.native_inventories.as_mut().unwrap().revision = request.expected_inventory_revision;
    completed.validate().unwrap();
    let error = prepare_inventory_owner_restore(&completed, &request)
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "completed inventory restore has no later inventory revision"
    );
}

#[test]
fn durable_inventory_restore_cli_refusals_leave_store_and_private_input_untouched() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("private-seed-store");
    let request_path = directory.path().join("private-request.json");
    let before = inventory_fixture::imported();
    let request = inventory_fixture::replacement(&before);
    write_request(&request_path, &request);
    let valid_request = fs::read(&request_path).unwrap();

    let empty = directory.path().join("empty-store");
    fs::create_dir(&empty).unwrap();
    assert_refusal(
        restore(&empty, &request_path, true),
        &empty,
        &request_path,
        &BTreeMap::new(),
        "open existing native inventory owner store failed",
        &[],
    );

    let mut store = SnapshotStore::open(&data_dir).unwrap();
    store.save(&before).unwrap();
    let initial_files = store_files(&data_dir);
    assert_refusal(
        restore(&data_dir, &request_path, false),
        &data_dir,
        &request_path,
        &initial_files,
        "open existing native inventory owner store failed",
        &[],
    );
    assert_eq!(fs::read(&request_path).unwrap(), valid_request);
    drop(store);

    for path in [request_path.join(""), request_path.join(".")] {
        assert_refusal(
            restore(&data_dir, &path, false),
            &data_dir,
            &path,
            &initial_files,
            "native inventory owner restore request invalid",
            &[],
        );
    }
    assert_eq!(fs::read(&request_path).unwrap(), valid_request);

    let mut rejected = request.clone();
    let stack = rejected
        .owners
        .iter_mut()
        .flat_map(|owner| &mut owner.inventories)
        .flat_map(|inventory| inventory.slots.iter_mut().flatten())
        .find(|stack| stack.count > 1)
        .unwrap();
    let private_item = stack.item.clone();
    stack.count -= 1;
    // Keep every lifecycle recorder valid and reach conservation after staging.
    let Err(error) = prepare_inventory_owner_restore(&before, &rejected) else {
        panic!("stack count change unexpectedly passed conservation");
    };
    assert_eq!(
        error.to_string(),
        "inventory restore stack multiset mismatch"
    );
    write_request(&request_path, &rejected);
    let rejected_request = fs::read(&request_path).unwrap();
    assert_refusal(
        restore(&data_dir, &request_path, false),
        &data_dir,
        &request_path,
        &initial_files,
        "native inventory owner restore rejected",
        &[&private_item, "stack multiset mismatch"],
    );
    assert_eq!(fs::read(&request_path).unwrap(), rejected_request);

    fs::write(&request_path, br#"{"private-parse-marker":true}"#).unwrap();
    assert_refusal(
        restore(&data_dir, &request_path, true),
        &data_dir,
        &request_path,
        &initial_files,
        "native inventory owner restore request invalid",
        &["private-parse-marker"],
    );

    let other_schema = directory.path().join("private-other-schema");
    let mut store = SnapshotStore::open(&other_schema).unwrap();
    store.save(&WorldSnapshot::default()).unwrap();
    drop(store);
    fs::write(&request_path, valid_request).unwrap();
    let other_files = store_files(&other_schema);
    assert_refusal(
        restore(&other_schema, &request_path, false),
        &other_schema,
        &request_path,
        &other_files,
        "inventory owner restore requires authored schema 10",
        &[],
    );
}

#[test]
fn durable_inventory_restore_cli_refuses_requests_aliasing_the_next_generation() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("store");
    let before = inventory_fixture::imported();
    let request = inventory_fixture::replacement(&before);

    let mut store = SnapshotStore::open(&data_dir).unwrap();
    let seed = store.save(&before).unwrap();
    drop(store);
    let reserved = data_dir.join(format!("snapshot-{}.json", seed.generation + 1));
    write_request(&reserved, &request);
    let request_bytes = fs::read(&reserved).unwrap();
    let case_alias = data_dir.join(format!("Snapshot-{}.json", seed.generation + 1));
    // Exercise one file identity under both names even on a case-sensitive filesystem.
    if !case_alias.exists() {
        fs::hard_link(&reserved, &case_alias).unwrap();
    }
    let publication_metadata = fs::metadata(&reserved).unwrap();
    let alias_metadata = fs::metadata(&case_alias).unwrap();
    assert_eq!(
        (publication_metadata.dev(), publication_metadata.ino()),
        (alias_metadata.dev(), alias_metadata.ino())
    );
    let original_files = store_files(&data_dir);

    let alias = directory.path().join("external-request.json");
    std::os::unix::fs::symlink(&reserved, &alias).unwrap();
    for (request_path, reason) in [
        (
            &reserved,
            "native inventory owner restore request overlaps managed snapshot store files",
        ),
        (
            &case_alias,
            "native inventory owner restore request overlaps managed snapshot store files",
        ),
        (&alias, "native inventory owner restore request invalid"),
    ] {
        assert_refusal(
            restore(&data_dir, request_path, false),
            &data_dir,
            request_path,
            &original_files,
            reason,
            &[reserved.to_str().unwrap()],
        );
        assert_eq!(fs::read(request_path).unwrap(), request_bytes);
        assert_eq!(reload(&data_dir).selected_generation, seed.generation);
    }
    assert_eq!(fs::read_link(alias).unwrap(), reserved);

    // Publishing replaces the store's entry by rename. A hard link in a
    // different directory remains a valid source for the same request.
    let external = directory.path().join("restore.json");
    fs::hard_link(&reserved, &external).unwrap();
    report(restore(&data_dir, &external, false), "applied", false, true);
    assert_eq!(fs::read(&external).unwrap(), request_bytes);
    assert_ne!(fs::read(&reserved).unwrap(), request_bytes);
    let applied = store_files(&data_dir);
    report(
        restore(&data_dir, &external, false),
        "already_completed",
        false,
        false,
    );
    assert_eq!(store_files(&data_dir), applied);
    assert_eq!(fs::read(&external).unwrap(), request_bytes);
}
