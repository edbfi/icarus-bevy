use super::*;
use character_inventory::{character, item_types, player_recipe, slot};
use container_inventories::{contracts, manager};
use icarus_bevy::{
    import_plan::with_saved_inventories,
    native_inventory::ItemTotalV1,
    native_player_inventory::{PlayerInventoryRecipeV1, PlayerInventorySnapshotV2},
    native_players::PlayerKey,
    native_world::CompiledNativeCatalog,
    simulation::WorldSnapshot,
};

fn spec() -> Value {
    let types = item_types();
    let layout = |inventories: &str| {
        json!({
            "inventories": inventories, "slots": types.slots, "dynamic_data": types.dynamic_data,
            "additional_stats": types.additional_stats, "alterations": types.alterations,
            "living_item_slots": types.living_item_slots
        })
    };
    let world = CompiledNativeCatalog::parse(owner_targets::NATIVE).unwrap();
    json!({
        "format": 1,
        "native_world": world.definition(), "container_contracts": contracts(3).definition(),
        "player_recipe": player_recipe(),
        "character_types": layout(types.inventories), "container_types": layout(CONTAINER_DATA),
        "character_inventories": [[2, "bag"]],
        "character_items": [
            {"name":"Ore","expected_row":0,"item":"ore","quantity":"itemable_stack"},
            {"name":"Token","expected_row":2,"item":"token","quantity":"singleton"}
        ],
        "container_inventories": [
            {"name":"Bag","expected_row":0,"slots":3,"native_class":"NativeSign","inventory":"shelf"}
        ],
        "container_items": [
            {"name":"Ore","expected_row":1,"item":"counted","quantity":"itemable_stack"}
        ]
    })
}

pub(super) fn source(count: i32) -> Vec<u8> {
    source_with_items(
        count,
        &[slot(2, "Ore", &[(7, 4), (13, 9)]), slot(0, "Token", &[])],
    )
}

fn source_with_items(count: i32, items: &[Vec<u8>]) -> Vec<u8> {
    source_with_characters(
        count,
        character(items),
        character(&[slot(1, "ore", &[(7, 3), (13, -1)])]),
    )
}

fn source_with_characters(count: i32, first: Vec<u8>, second: Vec<u8>) -> Vec<u8> {
    source_with_contents(first, second, &[slot(2, "Ore", &[(7, count)])])
}

fn source_with_contents(first: Vec<u8>, second: Vec<u8>, contents: &[Vec<u8>]) -> Vec<u8> {
    let target = struct_element(&[
        inventory_index(9),
        bag_info(),
        container_inventory(contents),
    ]);
    link_prospect(
        2,
        &[
            first,
            manager(i32::MAX, &[target, struct_element(&[bag_info()])]),
            second,
            // Unmapped content outside the inventory projection must still block the plan.
            recorder(ACTOR, &CLEAN),
        ],
    )
}

fn server(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn replay_catalog() -> String {
    format!("{BAG_CATALOG}D_ItemsStatic = ['ORE', 'Ore', 'Token']\n")
}

fn preserved_replay(
    dir: &Path,
) -> (
    String,
    icarus_bevy::import_plan::InventoryReplayReceipt,
    Sha256,
) {
    let bytes = source(8);
    let catalog = replay_catalog();
    let file = serde_json::to_vec(&spec()).unwrap();
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let receipt = candidate
        .replay_inventories(&ContentCatalog::parse(&catalog).unwrap(), &file)
        .unwrap();
    fs::write(dir.join("catalog"), &catalog).unwrap();
    fs::write(dir.join("PrivateReplay"), &file).unwrap();
    character_inventory::preserve_store(dir, &bytes);
    let mut digest = Sha256::new();
    digest.update(b"icarus/inventory-replay/v1\0");
    digest.update(candidate.preserved().payload_sha256());
    digest.update(Sha256::digest(&file));
    (catalog, receipt, digest)
}

#[test]
fn replay_after_source_removal_keeps_the_whole_plan_and_checks_the_receipt() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let (catalog, receipt, _) = preserved_replay(dir);
    let server = |args: &[&str]| server(dir, args);
    let before = store_files(&dir.join("world"));
    let plan = |extra: &[&str]| {
        let mut args = vec![
            "import-save",
            "--snapshot-dir",
            "world",
            "--catalog",
            "catalog",
            "--dry-run",
            "--destination",
            "out",
        ];
        args.extend_from_slice(extra);
        server(&args)
    };
    let success = |extra: &[&str]| {
        let output = plan(extra);
        assert!(output.status.success());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let check = ["--inventory-replay", "PrivateReplay"];
    let pinned = [
        "--inventory-replay=PrivateReplay",
        "--expect-inventory-sha256",
        receipt.sha256(),
    ];
    let mut expected = success(&[]);
    assert_eq!(expected["importable"], false);
    expected["inventory_replay"] = json!({
        "format":1, "sha256":receipt.sha256(), "characters":2, "dropped_characters":0,
        "character_inventories":2, "character_stacks":3, "linked_stacks":1,
        "managers":1,"dropped_managers":0,"containers":2,"container_stacks":1,"next_stack_id":5
    });
    assert_eq!(success(&check), expected);
    assert_eq!(success(&pinned), expected);

    let refuses = |output: std::process::Output, code, error| {
        assert_eq!(output.status.code(), Some(code));
        assert!(output.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stderr).unwrap(),
            json!({"event":"fatal","error":error})
        );
    };
    refuses(
        server(&[
            "import-save",
            "--source",
            "input",
            "--destination",
            "out",
            "--inventory-replay=PrivateReplay",
        ]),
        2,
        "invalid snapshot plan arguments",
    );
    let failed = "snapshot import planning failed";
    // A row outside the used range changes the identity even with identical stacks.
    fs::write(
        dir.join("catalog"),
        catalog.replace("'Token'", "'Token', 'Unused'"),
    )
    .unwrap();
    assert_ne!(
        success(&check)["inventory_replay"]["sha256"],
        receipt.sha256()
    );
    refuses(plan(&pinned), 1, failed);
    fs::write(dir.join("catalog"), catalog).unwrap();
    let mut stale = spec();
    stale["container_items"][0]["expected_row"] = json!(0);
    fs::write(dir.join("PrivateReplay"), stale.to_string()).unwrap();
    refuses(plan(&check), 1, failed);
    assert_eq!(store_files(&dir.join("world")), before);
    assert!(!dir.join("out").exists());
}

fn rehash(dir: &Path, digest: Sha256, slots: &[u8]) -> String {
    let manifest = dir.join("manifest.json");
    fs::write(dir.join("snapshot-inventories.jsonl"), slots).unwrap();
    let forged = icarus_bevy::steam_fetch::hex(&digest.chain_update(slots).finalize());
    let mut meta: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    meta["sha256"] = json!(forged);
    fs::write(&manifest, serde_json::to_vec(&meta).unwrap()).unwrap();
    forged
}

fn inspect_rehashed(dir: &Path, digest: Sha256, slots: &[u8]) -> String {
    let forged = rehash(dir, digest, slots);
    icarus_bevy::import_plan::inspect_inventory_checkpoint(dir, &forged)
        .err()
        .unwrap()
        .to_string()
}

#[test]
fn offline_checkpoint_replays_without_external_inputs_and_refuses_a_rehashed_edit() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use icarus_bevy::{
        import_plan::{
            inspect_inventory_checkpoint, open_inventory_players, with_assigned_inventories,
        },
        persistence::SnapshotStore,
    };
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("offline");
    let (receipt, digest) = {
        let inputs = TempDir::new_in(temp.path()).unwrap();
        let (_, receipt, digest) = preserved_replay(inputs.path());
        // Change only the child's mask so parallel tests are unaffected.
        let publish = |expected: &str, mask: &str| {
            Command::new("/bin/sh")
                .current_dir(inputs.path())
                .args([
                    "-c",
                    r#"umask "$0" && exec "$@""#,
                    mask,
                    env!("CARGO_BIN_EXE_icarus-server"),
                    "checkpoint-inventories",
                    "--snapshot-dir",
                    "world",
                    "--catalog",
                    "catalog",
                    "--inventory-replay",
                    "PrivateReplay",
                    "--expect-inventory-sha256",
                    expected,
                    "--destination",
                    "../offline",
                ])
                .output()
                .unwrap()
        };
        // Only the inputs may remain, even with unreadable staging (N-091).
        for mask in ["0277", "0477"] {
            let result = publish(receipt.sha256(), mask);
            assert_eq!(result.status.code(), Some(1));
            assert!(result.stdout.is_empty());
            assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        }
        assert!(!publish(&"0".repeat(64), "0077").status.success());
        assert!(!dir.exists());
        assert!(publish(receipt.sha256(), "0077").status.success());
        let before = store_files(&dir);
        assert!(!publish(receipt.sha256(), "0077").status.success());
        assert_eq!(store_files(&dir), before);
        (receipt, digest)
    };
    let before = store_files(&dir);
    let inspect = |expected: &str| inspect_inventory_checkpoint(&dir, expected);
    assert!(inspect(&"0".repeat(64)).is_err());
    let lock = dir.join("server.lock");
    let alias = temp.path().join("lock-alias");
    fs::hard_link(&lock, &alias).unwrap();
    assert!(inspect(receipt.sha256()).is_err());
    fs::remove_file(&alias).unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(inspect(receipt.sha256()).is_err());
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&lock, &alias).unwrap();
    symlink(&alias, &lock).unwrap();
    assert!(inspect(receipt.sha256()).is_err());
    fs::rename(&alias, &lock).unwrap();
    let reopened = inspect(receipt.sha256()).unwrap();
    with_saved_inventories(&dir, receipt.sha256(), |_, saved| {
        assert!(saved.characters().map(|(index, _)| index).eq([0, 2]));
        Ok(())
    })
    .unwrap();
    assert!(open_inventory_players(&dir, receipt.sha256()).is_err());
    assert!(
        with_assigned_inventories::<()>(&dir, receipt.sha256(), |_, _| panic!("unassigned"))
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(reopened).unwrap(),
        serde_json::to_value(&receipt).unwrap()
    );
    assert!(SnapshotStore::open(&dir).unwrap().load().is_err());
    assert_eq!(store_files(&dir), before);

    let path = dir.join("snapshot-inventories.jsonl");
    let resign = |slots: &[u8]| inspect_rehashed(&dir, digest.clone(), slots);
    let mut slots = fs::read(&path).unwrap();
    // Neither catalog source accepts an empty name, even in an unused row.
    let mut invalid = String::from_utf8(slots.clone()).unwrap();
    let end = invalid.match_indices('\n').nth(1).unwrap().0;
    invalid.insert_str(end - 1, ",[]");
    assert_eq!(
        resign(invalid.as_bytes()),
        "invalid inventory checkpoint row"
    );

    // Even a new digest cannot make an edited allocator match the source.
    assert!(slots.ends_with(b"\n5\n"));
    let index = slots.len() - 2;
    slots[index] = b'6';
    fs::write(&path, &slots).unwrap();
    assert!(inspect(receipt.sha256()).is_err());
    assert_eq!(resign(&slots), "inventory checkpoint replay mismatch");
    fs::remove_file(dir.join("manifest.json")).unwrap();
    assert!(SnapshotStore::open(&dir).unwrap().load().is_err());
}

#[test]
fn checkpoint_cli_needs_only_the_new_directory_and_receipt_to_reopen() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let server = |args: &[&str]| server(dir, args);
    let run = |args: &[&str]| {
        let out = server(args);
        assert!(out.status.success(), "{args:?} {:?}", out.stderr);
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let expected = {
        let inputs = TempDir::new_in(dir).unwrap();
        let root = inputs.path();
        fs::write(root.join("input"), source(8)).unwrap();
        publish_rows(
            &inputs,
            &row_profile(),
            &[
                (
                    "D_InventoryID.json",
                    pak_writer::table_json(&["A", "B", "C"]),
                ),
                ("D_InventoryInfo.json", pak_writer::table_json(&["Bag"])),
                (
                    "D_ItemsStatic.json",
                    pak_writer::table_json(&["ORE", "Ore", "Token"]),
                ),
            ],
        )
        .unwrap();
        fs::write(root.join("replay"), spec().to_string()).unwrap();
        let path = |name| root.join(name).into_os_string().into_string().unwrap();
        let world = path("world");
        run(&[
            "preserve-save",
            "--source",
            &path("input"),
            "--data-dir",
            &world,
        ]);
        let before = store_files(Path::new(&world));
        let installed = root.to_str().unwrap();
        let replay = path("replay");
        let args = [
            "--snapshot-dir",
            &world,
            "--installed-data-dir",
            installed,
            "--release-profile",
            import_release_path().to_str().unwrap(),
            "--inventory-replay",
            &replay,
        ];
        let plan = run(&[
            &["import-save", "--dry-run", "--destination", "out"][..],
            &args,
        ]
        .concat());
        let receipt = &plan["inventory_replay"];
        let write = |destination: &str| {
            server(
                &[
                    &["checkpoint-inventories"][..],
                    &args,
                    &[
                        "--expect-inventory-sha256",
                        receipt["sha256"].as_str().unwrap(),
                        "--destination",
                        destination,
                    ],
                ]
                .concat(),
            )
        };
        let nested = path("world/invalid");
        assert_checkpoint_refused(write(&nested));
        let result = write("offline");
        assert!(result.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stdout).unwrap(),
            *receipt
        );
        assert_eq!(store_files(Path::new(&world)), before);
        receipt.clone()
    };
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    let args = [
        "inspect-inventory-checkpoint",
        "--checkpoint",
        "offline",
        "--expect-inventory-sha256",
        expected["sha256"].as_str().unwrap(),
    ];
    assert_eq!(run(&args), expected);
    fs::write(dir.join("offline/inventory-replay.json"), b"{}").unwrap();
    let failed = server(&args);
    assert!(!failed.status.success() && failed.stdout.is_empty());
}

fn move_stack(
    dir: &Path,
    source: &str,
    digest: &str,
    [recorder, stack, from, to]: [&str; 4],
    mode: &[&str],
) -> std::process::Output {
    server(
        dir,
        &[
            &[
                "move-inventory-stack",
                "--checkpoint",
                source,
                "--expect-inventory-sha256",
                digest,
                "--recorder-index",
                recorder,
                "--stack-id",
                stack,
                "--from-slot",
                from,
                "--to-slot",
                to,
            ][..],
            mode,
        ]
        .concat(),
    )
}

#[test]
fn unresolved_character_associations_survive_reopen_and_block_all_moves() {
    let mut replay = spec();
    replay["preserve_unresolved_character_associations"] = json!(true);
    let bytes = source_with_items(
        8,
        &[
            slot(2, "Ore", &[(0, 0), (1, 0), (7, 4), (13, 9)]),
            slot(0, "Token", &[(0, i32::MIN), (1, i32::MAX)]),
        ],
    );
    let (_, receipt) = check_immovable_checkpoint(&bytes, |_| replay);
    assert_eq!(receipt.unresolved_character_associations(), 2);
    let public = serde_json::to_value(receipt).unwrap();
    assert_eq!(public["unresolved_character_associations"], 2);
    assert!(public.get("unresolved_character_item_owners").is_none());
    assert!(public.get("unresolved_container_associations").is_none());
}

fn accepts_replay(bytes: &[u8], replay: &Value) -> bool {
    let catalog = ContentCatalog::parse(&replay_catalog()).unwrap();
    DecodedImportCandidate::decode(bytes)
        .unwrap()
        .replay_inventories(&catalog, &serde_json::to_vec(replay).unwrap())
        .is_ok()
}

#[test]
fn unresolved_container_associations_survive_reopen_and_block_all_moves() {
    let source = |dynamic: &[(i32, i32)]| {
        source_with_contents(
            character(&[slot(2, "Ore", &[(7, 4), (13, 9)]), slot(0, "Token", &[])]),
            character(&[slot(1, "ore", &[(7, 3)])]),
            &[slot(2, "Ore", dynamic)],
        )
    };
    let bytes = source(&[(7, 8), (0, 0), (1, 0)]);
    let mut character_only = spec();
    character_only["preserve_unresolved_character_associations"] = json!(true);
    assert!(!accepts_replay(&bytes, &character_only));

    let mut replay = spec();
    replay["preserve_unresolved_container_associations"] = json!(true);
    let (_, receipt) = check_immovable_checkpoint(&bytes, |_| replay.clone());
    assert_eq!(receipt.unresolved_container_associations(), 1);
    let public = serde_json::to_value(receipt).unwrap();
    assert_eq!(public["unresolved_container_associations"], 1);
    assert!(public.get("unresolved_character_associations").is_none());
    assert!(!accepts_replay(&source(&[(7, 0), (0, 0), (1, 0)]), &replay));
    assert!(!accepts_replay(&source(&[(0, 0), (7, 8), (1, 0)]), &replay));
}

#[test]
fn offline_character_item_owners_require_both_explicit_fields() {
    let source = |owner: Option<i32>, guid: Option<&str>, dynamic: &[(i32, i32)]| {
        let mut fields = character_inventory::item_fields(2, "Ore", dynamic);
        fields.remove(1); // Remove the fixture's explicit -1 owner.
        if let Some(id) = owner {
            fields.push(int_tag("ItemOwnerLookupId", id));
        }
        if let Some(value) = guid {
            fields.push(tag("ItemGuid", "StrProperty", &[0], &fstring(value)));
        }
        source_with_items(8, &[struct_element(&fields), slot(0, "Token", &[])])
    };
    let mut replay = spec();
    replay["preserve_unresolved_character_item_owners"] = json!(true);
    let guid = Some("PrivateItemGuid");
    let linked = &[(7, 4), (13, 9)];
    let bytes = source(Some(0), guid, linked);
    let (_, receipt) = check_immovable_checkpoint(&bytes, |_| replay.clone());
    assert_eq!(receipt.unresolved_character_item_owners(), 1);
    let public = serde_json::to_value(receipt).unwrap();
    assert_eq!(public["unresolved_character_item_owners"], 1);
    assert!(!public.to_string().contains("PrivateItemGuid"));

    for (owner, name) in [
        (None, guid),
        (Some(-1), guid),
        (Some(0), None),
        (Some(0), Some("")),
    ] {
        assert!(!accepts_replay(&source(owner, name, linked), &replay));
    }
    let both = source(Some(i32::MIN), guid, &[(7, 4), (0, 0), (1, 0)]);
    assert!(!accepts_replay(&both, &replay));
    replay["preserve_unresolved_character_associations"] = json!(true);
    assert!(accepts_replay(&both, &replay));
    replay["preserve_unresolved_character_item_owners"] = json!(false);
    assert!(!accepts_replay(&both, &replay));
}

#[test]
fn zero_quantity_container_items_are_preserved_without_granting_a_stack() {
    use icarus_bevy::import_plan::{
        CharacterContainerTarget::Linked, open_inventory_players, with_assigned_inventories,
    };

    let source = |location, dynamic: &[(i32, i32)]| {
        source_with_contents(
            character(&[slot(2, "Ore", &[(7, 4), (13, 9)]), slot(0, "Token", &[])]),
            character(&[slot(1, "ore", &[(7, 3)])]),
            &[slot(location, "Ore", dynamic), slot(2, "Ore", &[(7, 8)])],
        )
    };
    let preserve = |mut replay: Value| {
        replay["preserve_container_zero_quantities"] = json!(true);
        replay
    };
    let bytes = source(1, &[(7, 0)]);
    let (temp, receipt) =
        check_immovable_checkpoint(&bytes, |digest| preserve(assigned_spec(digest)));
    let public = serde_json::to_value(&receipt).unwrap();
    assert_eq!(public["assigned_players"], 2);
    assert_eq!(public["preserved_container_zero_quantities"], 1);
    assert_eq!(public["container_stacks"], 1);
    assert_eq!(public["next_stack_id"], 5);
    let path = temp.path().join("offline");
    assert!(open_inventory_players(&path, receipt.sha256()).is_err());
    assert!(
        with_assigned_inventories::<()>(&path, receipt.sha256(), |_, _| panic!(
            "partial inventory"
        ))
        .is_err()
    );
    with_saved_inventories(&path, receipt.sha256(), |_, saved| {
        let (_, first) = saved.characters().next().unwrap();
        assert_eq!(first[0].items[0].dynamic, [(7, 4), (13, 9)]);
        let Linked {
            manager_index,
            inventory_index,
            container_ordinal,
        } = saved.links[0].target
        else {
            panic!("missing saved link")
        };
        let manager = &saved.managers[0];
        assert_eq!(manager_index, manager.recorder_index);
        let container = &manager.containers[container_ordinal];
        assert_eq!(container.index, inventory_index);
        let items = &container.items;
        assert_eq!(items[0].saved.location, 1);
        assert_eq!(items[0].saved.dynamic, [(7, 0)]);
        assert_eq!(items[1].saved.dynamic, [(7, 8)]);
        Ok(())
    })
    .unwrap();
    let replay = preserve(spec());
    assert!(accepts_replay(&bytes, &replay));
    assert!(!accepts_replay(&source(0, &[(7, 0)]), &replay));
    assert!(!accepts_replay(&source(1, &[(7, 0), (7, 2)]), &replay));
    assert!(!accepts_replay(&source(1, &[(7, -1)]), &replay));
}

fn check_immovable_checkpoint(
    bytes: &[u8],
    replay: impl FnOnce([u8; 32]) -> Value,
) -> (TempDir, icarus_bevy::import_plan::InventoryReplayReceipt) {
    use icarus_bevy::import_plan::inspect_inventory_checkpoint;

    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let catalog = ContentCatalog::parse(&replay_catalog()).unwrap();
    let inputs = TempDir::new_in(dir).unwrap();
    let root = inputs.path();
    let world = character_inventory::preserve_store(root, bytes);
    let section = character_inventory::read_section(&world);
    let file = serde_json::to_vec(&replay(section.encoded_sha256())).unwrap();
    let candidate = DecodedImportCandidate::from_preserved(section).unwrap();
    assert!(
        candidate
            .replay_inventories(&catalog, &serde_json::to_vec(&spec()).unwrap())
            .is_err()
    );
    let receipt = candidate.replay_inventories(&catalog, &file).unwrap();
    let expected = serde_json::to_value(&receipt).unwrap();
    assert_eq!(expected["linked_stacks"], 1);
    let (sidecar, original) = {
        let saved = store_files(&world)
            .into_iter()
            .find(|(name, _)| name.to_str().unwrap().starts_with("preserved-"))
            .unwrap();
        fs::write(root.join("catalog"), replay_catalog()).unwrap();
        fs::write(root.join("spec"), &file).unwrap();
        let published = server(
            root,
            &[
                "checkpoint-inventories",
                "--snapshot-dir",
                "world",
                "--catalog",
                "catalog",
                "--inventory-replay",
                "spec",
                "--expect-inventory-sha256",
                receipt.sha256(),
                "--destination",
                "../offline",
            ],
        );
        assert!(published.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&published.stdout).unwrap(),
            expected
        );
        saved
    };
    drop(inputs);
    let output = dir.join("offline");
    let before = store_files(&output);
    assert_eq!(before[&sidecar], original);
    let reopened = inspect_inventory_checkpoint(&output, receipt.sha256()).unwrap();
    assert_eq!(serde_json::to_value(reopened).unwrap(), expected);
    for [recorder, stack] in [["0", "1"], ["1", "4"]] {
        let result = move_stack(
            dir,
            "offline",
            receipt.sha256(),
            [recorder, stack, "2", "1"],
            &["--dry-run"],
        );
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
    }
    assert_eq!(store_files(&output), before);
    (temp, receipt)
}

#[test]
fn offline_associations_require_one_literal_ordered_pair_per_affected_item() {
    let catalog = ContentCatalog::parse(&replay_catalog()).unwrap();
    let mut replay = spec();
    replay["preserve_unresolved_character_associations"] = json!(true);
    let file = serde_json::to_vec(&replay).unwrap();
    let accepts = |dynamic: &[(i32, i32)]| {
        let bytes = source_with_items(8, &[slot(0, "Token", dynamic)]);
        DecodedImportCandidate::decode(&bytes[..])
            .unwrap()
            .replay_inventories(&catalog, &file)
            .is_ok()
    };
    assert!(accepts(&[]));
    assert!(accepts(&[(0, 2), (1, 1)]));
    for invalid in [
        &[(0, 2)][..],
        &[(1, 1)],
        &[(1, 1), (0, 2)],
        &[(0, 2), (6, 3), (1, 1)],
        &[(256, 2), (1, 1)],
        &[(0, 2), (257, 1)],
        &[(0, 2), (1, 1), (0, 2), (1, 1)],
    ] {
        assert!(!accepts(invalid));
    }
}

fn success(result: std::process::Output) -> Value {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

// A synthetic location that needs a round-trip decimal reader.
const ASSIGNED_X: f64 = 123.456_789_012_345_67;

fn assigned_spec(digest: [u8; 32]) -> Value {
    // Generate private baselines from two characters with no saved vitals.
    // Their key order is deliberately the opposite of their ID order.
    let input = DecodedImportCandidate::decode(&source(8)[..]).unwrap();
    assigned_spec_for(&input, digest, [(0, 22), (2, 11)], character_checkpoint())
}

fn assigned_spec_for(
    input: &DecodedImportCandidate,
    digest: [u8; 32],
    accounts: impl IntoIterator<Item = (usize, u64)>,
    (context, mut baseline): (PlayerContext, PlayerCheckpoint),
) -> Value {
    use icarus_bevy::import_candidate::PlayerAssignment;

    let players = input.prepare_players().unwrap();
    baseline.location_cm[0] = ASSIGNED_X;
    let assign = |recorder_index, account| PlayerAssignment {
        recorder_index,
        key: PlayerKey::new(account, 3).unwrap(),
        baseline,
    };
    let assignments: Vec<_> = accounts
        .into_iter()
        .map(|(i, key)| assign(i, key))
        .collect();
    let prepared = players
        .prepare_player_checkpoints(
            input.preserved().encoded_sha256(),
            &context,
            &row_profile().pin,
            &assignments,
        )
        .unwrap();
    let mut replay = spec();
    replay["format"] = json!(2);
    replay["players"] = json!({
        "source_sha256": icarus_bevy::steam_fetch::hex(&digest),
        "recorder_indices": assignments.iter().map(|a| a.recorder_index).collect::<Vec<_>>(),
        "baselines": prepared.snapshot()
    });
    replay
}

#[test]
fn replay_requires_complete_fresh_assignments_for_the_exact_section() {
    let input = DecodedImportCandidate::decode(&source(8)[..]).unwrap();
    let catalog = ContentCatalog::parse(&replay_catalog()).unwrap();
    let spec = assigned_spec(input.preserved().encoded_sha256());
    let accepts = |v: &Value| {
        input
            .replay_inventories(&catalog, &serde_json::to_vec(v).unwrap())
            .is_ok()
    };
    assert!(accepts(&spec));
    for (field, invalid) in [
        ("/format", json!(1)),
        ("/players", Value::Null),
        ("/players/source_sha256", json!("0".repeat(64))),
        ("/players/recorder_indices", json!([2, 0])),
        ("/players/recorder_indices", json!([0])),
        ("/players/baselines/high_water", json!(3)),
        ("/players/baselines/written_under", Value::Null),
        ("/players/baselines/records/0/revision", json!(2)),
        ("/players/baselines/records/0/slot", json!(4)),
    ] {
        let mut changed = spec.clone();
        *changed.pointer_mut(field).unwrap() = invalid;
        assert!(!accepts(&changed), "{field}");
    }
}

#[test]
fn saved_positions_require_one_explicit_in_bounds_vector_per_retained_character() {
    let catalog = ContentCatalog::parse(&replay_catalog()).unwrap();
    let location = |x| struct_tag("Location", "Vector", &floats(&[x, 0., 0.]));
    let accepts = |fields: Vec<Vec<u8>>| {
        let bytes = source_with_characters(
            8,
            character_with_fields(CHARACTER, 1, vec![location(1.)]),
            character_with_fields(CHARACTER, 1, fields),
        );
        let input = DecodedImportCandidate::decode(&bytes[..]).unwrap();
        let mut spec = assigned_spec(input.preserved().encoded_sha256());
        spec["players"]["use_saved_locations_cm"] = json!(true);
        input
            .replay_inventories(&catalog, &serde_json::to_vec(&spec).unwrap())
            .is_ok()
    };
    assert!(accepts(vec![location(0.)]));
    assert!(!accepts(vec![]));
    for x in [f32::NAN, f32::INFINITY, -1_048_577., 1_048_577.] {
        assert!(!accepts(vec![location(x)]));
    }
}

fn rejected_preview(dir: &Path, spec: &Value, extra: &[&str]) -> Value {
    fs::write(dir.join("PrivateReplay"), serde_json::to_vec(spec).unwrap()).unwrap();
    let mut args = vec![
        "import-save",
        "--snapshot-dir",
        "world",
        "--catalog",
        "catalog",
        "--dry-run",
        "--destination",
        "out",
        "--inventory-replay",
        "PrivateReplay",
    ];
    args.extend_from_slice(extra);
    let output = server(dir, &args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!dir.join("out").exists());
    serde_json::from_slice::<Value>(&output.stderr).unwrap()
}

#[test]
fn rejected_preview_counts_bad_quantities_only_for_bound_container_items() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let bytes = source_with_contents(
        character(&[]),
        character(&[]),
        &[
            slot(1, "Ore", &[(0, 0), (1, 0), (7, 0)]),
            slot(2, "Ore", &[(7, 11)]),
            slot(0, "Token", &[]),
        ],
    );
    let world = character_inventory::preserve_store(dir, &bytes);
    let before = store_files(&world);
    fs::write(dir.join("catalog"), replay_catalog()).unwrap();
    let mut replay = spec();
    replay["preserve_unresolved_container_associations"] = json!(true);
    let generic = json!({"event":"fatal","error":"snapshot import planning failed"});
    // The last item has no binding yet. Withhold the earlier issues.
    assert_eq!(rejected_preview(dir, &replay, &[]), generic);
    replay["container_items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"Token","expected_row":2,"item":"single","quantity":"singleton"}));
    let mut detailed = generic.clone();
    let issue = json!({"category":"unsupported_container_item","recorder_index":1,
                      "field":"container.item.quantity"});
    detailed["issues"] = json!({"issues":[issue,issue],"omitted":0});
    assert_eq!(rejected_preview(dir, &replay, &[]), detailed);
    assert_eq!(
        rejected_preview(
            dir,
            &replay,
            &["--expect-inventory-sha256", &"0".repeat(64)]
        ),
        generic
    );
    // The preserved zero is no longer an issue. The over-limit stack still is.
    replay["preserve_container_zero_quantities"] = json!(true);
    detailed["issues"]["issues"] = json!([issue]);
    assert_eq!(rejected_preview(dir, &replay, &[]), detailed);
    assert_eq!(store_files(&world), before);
}

#[test]
fn rejected_player_preview_reports_only_fields_from_a_fully_bound_batch() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let first = character_with_fields(
        CHARACTER,
        1,
        vec![
            tag("bIsAlive", "BoolProperty", &[0, 0], &[]),
            int_tag("Health", 0),
            int_tag("OxygenLevel", -1),
            int_tag("WaterLevel", 0),
            int_tag("FoodLevel", 404),
        ],
    );
    let second = character_with_fields(
        CHARACTER,
        1,
        vec![
            struct_tag("Location", "Vector", &floats(&[f32::NAN, 0., 0.])),
            int_tag("OxygenLevel", -2),
            int_tag("WaterLevel", 303),
        ],
    );
    let bytes = source_with_characters(8, first, second);
    let world = character_inventory::preserve_store(dir, &bytes);
    let before = store_files(&world);
    fs::write(dir.join("catalog"), replay_catalog()).unwrap();
    let mut replay = assigned_spec(character_inventory::read_section(&world).encoded_sha256());
    replay["players"]["use_saved_locations_cm"] = json!(true);
    // The second character inherits zero health. Only the first explicitly saved it.
    replay["players"]["baselines"]["records"][0]["vitals"][0] = json!(0);
    let refuse = |spec: &Value, extra: &[&str]| rejected_preview(dir, spec, extra);
    let generic = json!({"event":"fatal","error":"snapshot import planning failed"});
    let mut detailed = generic.clone();
    let issue = |index, field: &str| {
        json!({"category":"invalid_character_projection",
        "recorder_index":index, "field":format!("character.{field}")})
    };
    detailed["issues"] = json!({"issues":[
        issue(0, "location"), issue(0, "is_alive"), issue(0, "health"), issue(0, "food"),
        issue(2, "location"), issue(2, "oxygen"), issue(2, "water")
    ], "omitted":0});
    assert_eq!(refuse(&replay, &[]), detailed);
    assert_eq!(
        refuse(&replay, &["--expect-inventory-sha256", &"0".repeat(64)]),
        generic
    );
    // The first record by key belongs to the last retained character.
    replay["players"]["baselines"]["records"][0]["slot"] = json!(4);
    assert_eq!(refuse(&replay, &[]), generic);
    assert_eq!(store_files(&world), before);
}

fn publish_assigned(root: &Path, expected: &str, destination: &str) -> std::process::Output {
    server(
        root,
        &[
            "checkpoint-inventories",
            "--snapshot-dir",
            "world",
            "--catalog",
            "catalog",
            "--inventory-replay",
            "spec",
            "--expect-inventory-sha256",
            expected,
            "--destination",
            destination,
        ],
    )
}

fn advance(
    root: &Path,
    parent: &str,
    digest: &str,
    step: [&str; 4],
    destination: &str,
    flags: &[&str],
) -> Value {
    let run = |args: &[&str]| move_stack(root, parent, digest, step, &[flags, args].concat());
    let preview = success(run(&["--dry-run"]));
    let expected = preview["sha256"].as_str().unwrap();
    assert_eq!(
        success(run(&[
            "--destination",
            destination,
            "--expect-result-sha256",
            expected
        ])),
        preview
    );
    preview
}

pub(super) fn transfer_assigned_stack(
    dir: &Path,
    section: std::sync::Arc<icarus_bevy::preservation::PreservedSection>,
    native: &CompiledNativeCatalog,
    map: &str,
) -> anyhow::Result<String> {
    use icarus_bevy::{persistence::SnapshotStore, simulation::SNAPSHOT_SCHEMA_REFERENCED};

    let inputs = TempDir::new_in(dir)?;
    let root = inputs.path();
    SnapshotStore::open(&root.join("world"))?.save_new(&WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_REFERENCED,
        preserved_prospect: Some(section.clone()),
        ..Default::default()
    })?;
    let mut spec = assigned_spec(section.encoded_sha256());
    spec["native_world"] = json!(native.definition());
    let contracts = &mut spec["container_contracts"];
    contracts["native_catalog_id"] = json!(native.identity());
    contracts["native_map"] = json!(map);
    // Contracts must cover every placed class. Both maps have signs,
    // but only NativeWorkshop has a marker, which has no inventories.
    if map == "NativeWorkshop" {
        contracts["classes"].as_array_mut().unwrap().push(json!({
            "native_class": "NativeMarker", "inventories": []
        }));
    }
    let replay = serde_json::to_vec(&spec)?;
    let candidate = DecodedImportCandidate::from_preserved(section)?;
    let receipt =
        candidate.replay_inventories(&ContentCatalog::parse(&replay_catalog())?, &replay)?;
    fs::write(root.join("catalog"), replay_catalog())?;
    fs::write(root.join("spec"), replay)?;
    success(publish_assigned(root, receipt.sha256(), "initial"));
    let moved = advance(
        root,
        "initial",
        receipt.sha256(),
        ["0", "1", "2", "2"],
        "../moved",
        &[
            "--player-id",
            "1",
            "--to-player-id",
            "2",
            "--to-inventory-id",
            "2",
        ],
    );
    inputs.close()?;
    Ok(moved["sha256"].as_str().unwrap().to_owned())
}

fn split_flags<'a>(sender: &'a str, recipient: &'a str, count: &'a str) -> [&'a str; 8] {
    [
        "--player-id",
        sender,
        "--to-player-id",
        recipient,
        "--to-inventory-id",
        "2",
        "--split-count",
        count,
    ]
}

fn two_stack_recipe() -> PlayerInventoryRecipeV1 {
    let mut recipe = player_recipe();
    recipe.starter[0].count = 4;
    let mut second = recipe.starter[0].clone();
    second.requested_slot = 2;
    recipe.starter.push(second);
    recipe
}

fn token_starter_recipe() -> PlayerInventoryRecipeV1 {
    let mut recipe = two_stack_recipe();
    recipe.starter[1].item = "token".into();
    recipe.starter[1].requested_slot = 0;
    recipe
}

fn character_pair_checkpoint(
    root: &Path,
    second: Vec<u8>,
    recipe: &PlayerInventoryRecipeV1,
    initial: (PlayerContext, PlayerCheckpoint),
) -> anyhow::Result<String> {
    let player = |health, location: [f32; 3], item| {
        character_with_fields(
            CHARACTER,
            1,
            vec![
                int_tag("Health", health),
                struct_tag("Location", "Vector", &floats(&location)),
                character_inventories(&[item]),
            ],
        )
    };
    let bytes = link_prospect(
        2,
        &[
            player(41, [1., 2., 3.], slot(2, "Ore", &[(7, 8), (13, -1)])),
            player(72, [4., 5., 6.], second),
        ],
    );
    let world = character_inventory::preserve_store(root, &bytes);
    let section = character_inventory::read_section(&world);
    let empty = link_prospect(2, &[character(&[]), character(&[])]);
    let mut spec = assigned_spec_for(
        &DecodedImportCandidate::decode(&empty[..])?,
        section.encoded_sha256(),
        [(0, 22), (1, 11)],
        initial,
    );
    spec["player_recipe"] = json!(recipe);
    spec["preserve_unresolved_character_item_owners"] = json!(true);
    spec["players"]["use_saved_locations_cm"] = json!(true);
    publish_characters(root, DecodedImportCandidate::from_preserved(section)?, spec)
}

fn publish_characters(
    root: &Path,
    input: DecodedImportCandidate,
    spec: Value,
) -> anyhow::Result<String> {
    let replay = serde_json::to_vec(&spec)?;
    let receipt = input.replay_inventories(&ContentCatalog::parse(&replay_catalog())?, &replay)?;
    fs::write(root.join("catalog"), replay_catalog())?;
    fs::write(root.join("spec"), replay)?;
    success(publish_assigned(root, receipt.sha256(), "initial"));
    Ok(receipt.sha256().to_owned())
}

fn empty_assigned_checkpoint(
    root: &Path,
    n: usize,
    recipe: &PlayerInventoryRecipeV1,
) -> anyhow::Result<String> {
    let bytes = link_prospect(2, &vec![character(&[]); n]);
    let world = character_inventory::preserve_store(root, &bytes);
    let input = DecodedImportCandidate::from_preserved(character_inventory::read_section(&world))?;
    let mut spec = assigned_spec_for(
        &input,
        input.preserved().encoded_sha256(),
        (0..n).map(|i| (i, i as u64 + 1)),
        character_checkpoint(),
    );
    spec["player_recipe"] = json!(recipe);
    publish_characters(root, input, spec)
}

#[test]
fn assigned_bags_charge_staging_without_runtime_copies() -> anyhow::Result<()> {
    use icarus_bevy::{
        import_plan::with_assigned_inventories,
        native_player_inventory::CompiledPlayerInventoryRecipe,
    };

    // One projection fits. Eight copies of the slot arrays alone exceed 64 MiB.
    let n = 820;
    let dir = TempDir::new()?;
    let mut recipe = player_recipe();
    recipe.starter.clear();
    let bag = &mut recipe.inventories[0];
    bag.initial_slots = 256;
    bag.slot_rules.resize(256, bag.slot_rules[1].clone());
    let digest = empty_assigned_checkpoint(dir.path(), n, &recipe)?;
    let compiled = CompiledPlayerInventoryRecipe::compile(recipe)?;
    with_assigned_inventories(&dir.path().join("initial"), &digest, |_, view| {
        assert_eq!(
            view.prepare_transfer_bags(&compiled)
                .unwrap_err()
                .to_string(),
            "player inventory allocation limit"
        );
        let assigned = view.prepare_assigned_bags(&compiled)?;
        assert_eq!(assigned.bags().len(), n);
        for (bag, starting) in assigned.bags() {
            assert!(starting.is_empty());
            let slots = &bag.inventories[0].slots;
            assert_eq!(slots.len(), 256);
            assert!(slots.iter().all(Option::is_none));
        }
        Ok(())
    })
}

#[test]
fn wide_assigned_replay_keeps_one_shared_baseline() -> anyhow::Result<()> {
    use icarus_bevy::{
        import_plan::with_assigned_inventories,
        native_player_inventory::CompiledPlayerInventoryRecipe,
    };

    // Both projections must fit without duplicating the dense starting
    // totals per bag. Schema 16 shares one baseline (N-115). Assigned
    // bags need no sparse rows for these empty inventories.
    let n = 820;
    let dir = TempDir::new()?;
    let root = dir.path();
    let mut recipe = player_recipe();
    recipe.starter.clear();
    for i in recipe.items.len()..513 {
        let mut item = recipe.items[0].clone();
        item.key = format!("i{i}");
        recipe.items.push(item);
    }
    let digest = empty_assigned_checkpoint(root, n, &recipe)?;
    let compiled = CompiledPlayerInventoryRecipe::compile(recipe)?;
    with_assigned_inventories(&root.join("initial"), &digest, |_, view| {
        let staged = view.prepare_transfer_bags(&compiled)?;
        assert_eq!(staged.bags.len(), n);
        assert_eq!(staged.baseline.items.len(), 513);
        drop(staged);
        let assigned = view.prepare_assigned_bags(&compiled)?;
        assert_eq!(assigned.bags().len(), n);
        assert!(assigned.bags().all(|(_, totals)| totals.is_empty()));
        Ok(())
    })
}

fn ore(count: u64) -> ItemTotalV1 {
    ItemTotalV1 {
        item: "ore".into(),
        count,
    }
}

#[test]
fn assigned_bags_keep_unequal_starting_counts_after_a_split() -> anyhow::Result<()> {
    use icarus_bevy::{
        import_plan::with_assigned_inventories,
        native_player_inventory::CompiledPlayerInventoryRecipe,
    };

    let dir = TempDir::new()?;
    let input = TempDir::new_in(dir.path())?;
    // Neither character saved the starter token. A missing starting row
    // must mean zero even when the fresh-player recipe grants that item.
    let definition = token_starter_recipe();
    let digest = character_pair_checkpoint(
        input.path(),
        slot(1, "Ore", &[(7, 7)]),
        &definition,
        character_checkpoint(),
    )?;
    let moved = advance(
        input.path(),
        "initial",
        &digest,
        ["0", "1", "2", "2"],
        "../moved",
        &split_flags("1", "2", "2"),
    );
    input.close()?;
    let recipe = CompiledPlayerInventoryRecipe::compile(definition)?;
    let staged = with_assigned_inventories(
        &dir.path().join("moved"),
        moved["sha256"].as_str().unwrap(),
        |_, view| {
            assert_eq!(
                view.prepare_transfer_bags(&recipe).unwrap_err().to_string(),
                "inventory starting totals differ at recorder 0"
            );
            view.prepare_assigned_bags(&recipe)
        },
    )?;
    dir.close()?;
    let mut bags = staged.bags();
    assert_eq!(bags.len(), 2);
    let (a, first) = bags.next().unwrap();
    let (b, second) = bags.next().unwrap();
    assert_eq!((a.owner.player_id, b.owner.player_id), (1, 2));
    assert_eq!(first, [ore(8)]);
    assert_eq!(second, [ore(7)]);
    assert_eq!(a.sent, [ore(2)]);
    assert_eq!(b.received, [ore(2)]);
    assert!(a.inventories[0].slots[0].is_none() && b.inventories[0].slots[0].is_none());
    assert!(a.received.is_empty() && b.sent.is_empty());
    assert!(a.consumed.is_empty() && b.consumed.is_empty());
    for (bag, slot, id, count) in [(a, 2, 1, 6), (b, 1, 2, 7), (b, 2, 3, 2)] {
        let stack = bag.inventories[0].slots[slot].as_ref().unwrap();
        assert_eq!((stack.id.get(), stack.count), (id, count));
    }
    assert_eq!(staged.next_stack_id(), 5);
    Ok(())
}

#[test]
fn transfer_bags_refuse_a_different_baseline_or_extra_item_state() -> anyhow::Result<()> {
    use icarus_bevy::{
        import_plan::with_assigned_inventories,
        native_player_inventory::CompiledPlayerInventoryRecipe,
    };
    let definition = two_stack_recipe();
    let recipe = CompiledPlayerInventoryRecipe::compile(definition.clone())?;
    let dir = TempDir::new()?;
    let digest = character_pair_checkpoint(
        dir.path(),
        slot(1, "Ore", &[(7, 7)]),
        &definition,
        character_checkpoint(),
    )?;
    with_assigned_inventories(&dir.path().join("initial"), &digest, |_, view| {
        assert_eq!(
            view.prepare_transfer_bags(&recipe).unwrap_err().to_string(),
            "inventory starting totals differ at recorder 1"
        );
        let staged = view.prepare_assigned_bags(&recipe)?;
        assert!(
            staged
                .bags()
                .all(|(bag, _)| bag.sent.is_empty() && bag.received.is_empty())
        );
        Ok(())
    })?;
    let fields = || character_inventory::item_fields(1, "Ore", &[(7, 8)]);
    let mut owned = fields();
    owned[1] = int_tag("ItemOwnerLookupId", 0);
    owned.push(tag("ItemGuid", "StrProperty", &[0], &fstring("TestItem")));
    let with = |extra| {
        let mut item = fields();
        item.push(extra);
        struct_element(&item)
    };
    let name = || tag("Name", "StrProperty", &[0], &fstring("Test"));
    let stats = struct_array(
        "AdditionalStats",
        "InventorySlotStatData",
        &[struct_element(&[
            int_tag("Index", -1),
            name(),
            int_tag("Value", 4),
        ])],
    );
    let alterations = struct_array(
        "Alterations",
        "InventorySlotAlterationData",
        &[struct_element(&[name()])],
    );
    for (second, expected) in [
        (
            slot(1, "Ore", &[(7, 8), (6, 77)]),
            "unsupported dynamic property at recorder 1 inventory 0 item 0",
        ),
        (
            struct_element(&owned),
            "unsupported ownership at recorder 1 inventory 0 item 0",
        ),
        (
            with(stats),
            "unsupported stats at recorder 1 inventory 0 item 0",
        ),
        (
            with(alterations),
            "unsupported alterations at recorder 1 inventory 0 item 0",
        ),
    ] {
        let dir = TempDir::new()?;
        let digest =
            character_pair_checkpoint(dir.path(), second, &definition, character_checkpoint())?;
        with_assigned_inventories(&dir.path().join("initial"), &digest, |_, view| {
            let error = view.prepare_transfer_bags(&recipe).unwrap_err();
            assert_eq!(error.to_string(), expected);
            let error = view.prepare_assigned_bags(&recipe).unwrap_err();
            assert_eq!(error.to_string(), expected);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn assigned_split_survives_reverse_activation_and_live_consumption() -> anyhow::Result<()> {
    // Three stacks survive. Reserve enough IDs for those stacks and for
    // the recipe, which would issue either two or four across both bags.
    check_assigned_split(player_recipe(), SplitMode::Shared(two_stack_recipe()), 4)?;
    check_assigned_split(two_stack_recipe(), SplitMode::Shared(player_recipe()), 5)
}

#[test]
fn unequal_assigned_split_survives_consumption_and_return_transfer() -> anyhow::Result<()> {
    check_assigned_split(token_starter_recipe(), SplitMode::Assigned, 5)
}

enum SplitMode {
    Shared(PlayerInventoryRecipeV1),
    Assigned,
}

fn check_assigned_starts(snapshot: &WorldSnapshot) -> &PlayerInventorySnapshotV2 {
    use icarus_bevy::simulation::SNAPSHOT_SCHEMA_PLAYER_ASSIGNMENTS;

    assert_eq!(snapshot.schema_version, SNAPSHOT_SCHEMA_PLAYER_ASSIGNMENTS);
    let section = snapshot.player_inventory.as_ref().unwrap().as_v3().unwrap();
    assert_eq!(section.transfers.format, 3);
    assert_eq!(section.starting.len(), 2);
    for (row, (id, count)) in section.starting.iter().zip([(1, 8), (2, 7)]) {
        let bag = section.transfers.bag(id).unwrap();
        assert!(row.owner == bag.owner);
        assert_eq!(row.items, [ore(count)]);
        assert!(bag.inventories[0].slots[0].is_none());
        assert!(bag.inventories[0].overflow.is_empty());
    }
    &section.transfers
}

fn return_ore(
    world: &mut bevy::prelude::World,
    recipient: PlayerKey,
    sender: PlayerKey,
) -> anyhow::Result<()> {
    use icarus_bevy::{
        native_inventory::StackId,
        native_player_inventory::{
            PlayerInventoryRevisionPairV1, PlayerInventoryTransferRequestV1, PlayerSlotEndpointV1,
            PlayerStackEndpointV1,
        },
        native_player_runtime::apply_player_inventory_transfer,
        simulation::capture,
    };

    // Return three of the recipient's original seven. An occupied
    // destination must leave both owners and the allocator unchanged.
    let consumed = capture(world)?;
    let section = check_assigned_starts(&consumed);
    let mut request = PlayerInventoryTransferRequestV1 {
        source: PlayerStackEndpointV1 {
            owner: section.bag(2).unwrap().owner,
            inventory: "bag".into(),
            stack_id: StackId::new(2)?,
        },
        destination: PlayerSlotEndpointV1 {
            owner: section.bag(1).unwrap().owner,
            inventory: "bag".into(),
            slot: 2,
        },
        amount: 3,
        source_cas: PlayerInventoryRevisionPairV1 {
            expected_player_revision: 2,
            expected_bag_revision: 2,
        },
        destination_cas: PlayerInventoryRevisionPairV1 {
            expected_player_revision: 1,
            expected_bag_revision: 1,
        },
    };
    assert!(apply_player_inventory_transfer(world, recipient, 1, sender, 2, &request).is_err());
    assert_eq!(capture(world)?, consumed);
    request.destination.slot = 1;
    apply_player_inventory_transfer(world, recipient, 1, sender, 2, &request)?;
    Ok(())
}

fn check_assigned_split(
    definition: PlayerInventoryRecipeV1,
    mode: SplitMode,
    next_id: u64,
) -> anyhow::Result<()> {
    use icarus_bevy::{
        config::SharedObjectConfig,
        import_plan::{open_inventory_players, prepare_inventory_player_snapshot},
        native_inventory::StackId,
        native_player_inventory::{
            PlayerInventoryActionV1, PlayerInventoryRequestV1, PlayerStackEndpointV1,
        },
        native_player_runtime::{PlayerRegistry, activate_player, apply_player_inventory_action},
        network,
        persistence::SnapshotStore,
        simulation::{SNAPSHOT_SCHEMA_PLAYER_TRANSFERS, build_app, capture},
    };
    let assigned = matches!(mode, SplitMode::Assigned);
    let dir = TempDir::new()?;
    let mut config = offline_player_config(dir.path());
    let recipe = dir.path().join("inventory.json");
    fs::write(&recipe, serde_json::to_vec(&definition)?)?;
    config.network.player_inventory = Some(recipe.clone());
    config.network.player_inventory_transfers = true;
    config.network.player_inventory_assignments = assigned;
    config.network.shared_objects.push(SharedObjectConfig {
        door: None,
        id: 11,
        position_cm: [20, 50, 80],
        archetype: "Default__Cart".into(),
        package: "/Authored/Cart".into(),
        checksum: 27,
        movable: true,
    });
    let (_, prepared) = network::prepare_cli_run_in_data_dir(
        &config.network,
        network::peer_lab_config(&config.network),
        config.tick_hz,
        &config.data_dir,
    )?;
    let prepared = prepared.unwrap();
    let baseline = PlayerCheckpoint {
        location_cm: [1., 2., 3.],
        vitals: prepared.initial_vitals,
    };
    // A replay can carry diagnostic ceilings under the correct context.
    // Do not admit them as the configured character limits.
    let diagnostic = TempDir::new()?;
    let mut inflated = baseline;
    inflated.vitals.max_food += 1;
    let digest = character_pair_checkpoint(
        diagnostic.path(),
        slot(1, "Ore", &[(7, 8)]),
        &definition,
        (prepared.context.clone(), inflated),
    )?;
    let error =
        prepare_inventory_player_snapshot(&diagnostic.path().join("initial"), &digest, &config)
            .unwrap_err();
    // Both baselines differ. ID 1 sorts last by private account key.
    assert_eq!(
        error.to_string(),
        "player ID 1 vitals.max_food differs from startup"
    );
    diagnostic.close()?;
    let replay = TempDir::new()?;
    let inputs = TempDir::new_in(replay.path())?;
    let digest = character_pair_checkpoint(
        inputs.path(),
        slot(1, "Ore", &[(7, if assigned { 7 } else { 8 })]),
        &definition,
        (prepared.context.clone(), baseline),
    )?;
    let moved = advance(
        inputs.path(),
        "initial",
        &digest,
        ["0", "1", "2", "2"],
        "../moved",
        &split_flags("1", "2", "2"),
    );
    inputs.close()?;
    let source = replay.path().join("moved");
    let original = store_files(&source);
    let sha = moved["sha256"].as_str().unwrap();
    let stage = |config: &icarus_bevy::config::ServerConfig| {
        prepare_inventory_player_snapshot(&source, sha, config)
    };
    assert_eq!(
        prepare_inventory_player_snapshot(&source, &"0".repeat(64), &config)
            .unwrap_err()
            .to_string(),
        "inventory checkpoint identity mismatch"
    );
    let mut live = config.clone();
    live.network.enabled = true;
    let mut local = config.clone();
    local.network.player_inventory_transfers = false;
    for unsupported in [&live, &local] {
        assert_eq!(
            stage(unsupported).unwrap_err().to_string(),
            "expected offline player inventory transfers"
        );
    }
    if let SplitMode::Shared(other) = mode {
        // Same quantities, different starter stack count.
        fs::write(&recipe, serde_json::to_vec(&other)?)?;
        assert_eq!(
            stage(&config).unwrap_err().to_string(),
            "transfer bag recipe mismatch"
        );
        fs::write(&recipe, serde_json::to_vec(&definition)?)?;
        for field in ["prospect_id", "map_url"] {
            let mut changed = config.clone();
            let persistence = changed.network.player_persistence.as_mut().unwrap();
            if field == "prospect_id" {
                persistence.prospect_id = "Other".into();
            } else {
                persistence.map_url = "/Authored/Other".into();
            }
            assert_eq!(
                format!("{:#}", stage(&changed).unwrap_err()),
                format!(
                    "checkpoint baselines and startup config differ at network.player_persistence.{field}"
                )
            );
        }
        let mut changed = config.clone();
        changed.network.shared_objects[0].position_cm[1] += 1;
        assert_eq!(
            format!("{:#}", stage(&changed).unwrap_err()),
            "checkpoint baselines and startup config differ at network.authored_world (check network.shared_objects, network.shared_object_bounds and network.player_body)"
        );
        changed.network.player_inventory_assignments = true;
        let error = stage(&changed).unwrap_err().to_string();
        for field in [
            "network.shared_object_bounds",
            "network.player_inventory_transfers",
            "network.player_inventory_assignments",
        ] {
            assert!(error.contains(field), "{error}");
        }
        let mut survival = config.clone();
        survival.network.player_consumption =
            Some(icarus_bevy::native_player_runtime::ConsumptionConfig {
                oxygen: 0,
                water: 1,
                food: 0,
            });
        let error = stage(&survival).unwrap_err().to_string();
        for field in [
            "network.player_consumption",
            "network.player_depletion_damage",
            "tick_hz",
        ] {
            assert!(error.contains(field), "{error}");
        }
        // Resolve the baseline's Creature row before comparing recipe indices.
        let rows = TempDir::new()?;
        let mut creature = baseline;
        creature.vitals.growth_row = 0;
        let digest = character_pair_checkpoint(
            rows.path(),
            slot(1, "Ore", &[(7, 8)]),
            &definition,
            (prepared.context.clone(), creature),
        )?;
        let initial = rows.path().join("initial");
        let saved = store_files(&initial);
        let fillers: Vec<_> = (0..255).map(|i| format!("Filler_{i}")).collect();
        let mut names = vec!["Player"];
        names.extend(fillers.iter().map(String::as_str));
        names.push("Creature");
        for (catalog, reason) in [
            (&names[..1], "missing from"),
            (&names[..], "beyond index 255 in"),
        ] {
            let mut target = config.clone();
            target.data_dir = rows.path().join(catalog.len().to_string());
            let pak = pak_writer::fresh_join_pak_with(&[(
                "Character/D_CharacterGrowth.json",
                pak_writer::table_json(catalog),
            )]);
            pak_writer::install_rows_without_pak(&target.data_dir, &pak, &row_profile().pin)?;
            let error = prepare_inventory_player_snapshot(&initial, &digest, &target).unwrap_err();
            assert_eq!(
                format!("{error:#}"),
                format!(
                    "checkpoint baselines reference a D_CharacterGrowth row {reason} the startup catalog"
                )
            );
            assert!(!target.data_dir.join("server.lock").exists());
        }
        assert_eq!(store_files(&initial), saved);
        rows.close()?;
    } else {
        let mut shared = config.clone();
        shared.network.player_inventory_assignments = false;
        assert_eq!(
            stage(&shared).unwrap_err().to_string(),
            "inventory starting totals differ at recorder 0 (check network.player_inventory_assignments for a fresh schema 17 store)"
        );
    }
    // The replay retains only referenced names, so Player moves from 0 to 1.
    let growth = |players: &icarus_bevy::native_players::PlayerSnapshot| {
        players
            .projection_by_id(1)
            .unwrap()
            .checkpoint
            .vitals
            .growth_row
    };
    assert_eq!(growth(&open_inventory_players(&source, sha)?), 0);
    let state = stage(&config)?;
    assert_eq!(growth(state.native_players.as_ref().unwrap()), 1);
    if assigned {
        check_assigned_starts(&state);
    } else {
        assert_eq!(state.schema_version, SNAPSHOT_SCHEMA_PLAYER_TRANSFERS);
    }
    assert_eq!(
        state.player_inventory.as_ref().unwrap().next_stack_id(),
        next_id
    );
    assert_eq!(state.entities[0].position.0, [20., 50., 80.]);
    assert_eq!(store_files(&source), original);
    assert!(!config.data_dir.join("server.lock").exists());
    replay.close()?;
    // Only the native generation and authored configuration remain.
    let path = &config.data_dir;
    fs::write(dir.path().join("server.toml"), toml::to_string(&config)?)?;
    let restart = |mut expected: WorldSnapshot, generation| -> anyhow::Result<_> {
        let output = server(
            dir.path(),
            &[
                "run",
                "--config",
                "server.toml",
                "--compressed",
                "--max-ticks",
                "3",
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let store = SnapshotStore::open_existing(path)?;
        let mut loaded = store.load_current()?;
        assert_eq!(loaded.selected_generation, generation);
        network::open_player_snapshot(&mut loaded.snapshot, Some(&prepared))?;
        expected.tick += 3;
        assert_eq!(loaded.snapshot, expected);
        let mut app = build_app(&config, &loaded.snapshot)?;
        network::install_player_registry(app.world_mut(), Some(&prepared), &config.network)?;
        assert_eq!(capture(app.world_mut())?, expected);
        Ok((store, app, expected))
    };
    SnapshotStore::open(path)?.save_new(&state)?;
    let (mut store, mut app, state) = restart(state, 2)?;
    let recipient = PlayerKey::new(11, 3)?;
    let sender = PlayerKey::new(22, 3)?;
    for (key, epoch, id, health, position) in [
        (recipient, 1, 2, 72, [4., 5., 6.]),
        (sender, 2, 1, 41, [1., 2., 3.]),
    ] {
        app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .reserve(key, epoch, baseline)?;
        let player = activate_player(app.world_mut(), epoch)?;
        assert_eq!((player.player_id, player.is_new), (id, false));
        assert_eq!(player.checkpoint.vitals.health, health);
        assert_eq!(player.checkpoint.location_cm, position);
    }
    assert_eq!(capture(app.world_mut())?, state);
    let section = state.player_inventory.as_ref().unwrap();
    let owner = section.bag(2).unwrap().owner;
    apply_player_inventory_action(
        app.world_mut(),
        recipient,
        1,
        &PlayerInventoryRequestV1 {
            player_id: 2,
            expected_player_revision: 1,
            expected_bag_revision: 1,
            action: PlayerInventoryActionV1::Consume {
                source: PlayerStackEndpointV1 {
                    owner,
                    inventory: "bag".into(),
                    stack_id: StackId::new(3)?,
                },
                amount: 1,
            },
        },
    )?;
    if assigned {
        return_ore(app.world_mut(), recipient, sender)?;
    }
    let edited = capture(app.world_mut())?;
    assert_eq!(store.save(&edited)?.generation, 3);
    drop(store);
    drop(app);
    let (_store, _app, restored) = restart(edited, 4)?;
    let bags = if assigned {
        check_assigned_starts(&restored)
    } else {
        restored.player_inventory.as_ref().unwrap().as_v2().unwrap()
    };
    let a = bags.bag(1).unwrap();
    let b = bags.bag(2).unwrap();
    assert_eq!(bags.next_stack_id, next_id + u64::from(assigned));
    assert_eq!(a.sent, [ore(2)]);
    assert_eq!(b.received, [ore(2)]);
    assert_eq!(b.consumed, [ore(1)]);
    assert!(a.consumed.is_empty());
    let remaining = if assigned {
        assert_eq!(a.received, [ore(3)]);
        assert_eq!(b.sent, [ore(3)]);
        let returned = a.inventories[0].slots[1].as_ref().unwrap();
        assert_eq!((returned.id.get(), returned.count), (next_id, 3));
        4
    } else {
        assert!(a.received.is_empty() && b.sent.is_empty());
        8
    };
    for (bag, slot, id, count) in [(a, 2, 1, 6), (b, 1, 2, remaining), (b, 2, 3, 1)] {
        let stack = bag.inventories[0].slots[slot].as_ref().unwrap();
        assert_eq!((stack.id.get(), stack.count), (id, count));
    }
    Ok(())
}

#[test]
fn moved_bag_and_projected_vitals_reopen_together_without_the_parent() {
    use icarus_bevy::{
        import_plan::{open_inventory_players, with_assigned_inventories},
        native_player_inventory::{CompiledPlayerInventoryRecipe, PlayerInventoryOwnerV1},
    };

    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let inputs = TempDir::new_in(dir).unwrap();
    let root = inputs.path();
    // The second player has the same recipe but never saved inventory 5.
    let items =
        saved_character_inventories(&[(5, &[]), (2, &[slot(2, "Ore", &[(7, 4), (13, 9)])])]);
    let positions = [[-0., 0.1, 1_048_576.], [-1_048_576., 3.25, 0.]];
    let location = |i: usize| struct_tag("Location", "Vector", &floats(&positions[i]));
    let first = character_with_fields(
        CHARACTER,
        1,
        vec![items, int_tag("FoodLevel", 402), location(0)],
    );
    let second = character_with_fields(
        CHARACTER,
        1,
        vec![
            character_inventories(&[slot(1, "ore", &[(7, 3), (13, -1)])]),
            location(1),
        ],
    );
    let world =
        character_inventory::preserve_store(root, &source_with_characters(8, first, second));
    let section = character_inventory::read_section(&world);
    let mut spec = assigned_spec(section.encoded_sha256());
    let mut pack = spec["player_recipe"]["inventories"][0].clone();
    pack["key"] = json!("pack");
    // Only the destination forbids ore in slot zero.
    spec["player_recipe"]["inventories"][0]["slot_rules"][0]["allowed_items"] =
        json!(["ore", "token"]);
    spec["player_recipe"]["inventories"]
        .as_array_mut()
        .unwrap()
        .push(pack);
    spec["character_inventories"] = json!([[2, "bag"], [5, "pack"]]);
    let file = serde_json::to_vec(&spec).unwrap();
    let digest = Sha256::new()
        .chain_update(b"icarus/inventory-replay/v2\0")
        .chain_update(section.payload_sha256())
        .chain_update(Sha256::digest(&file));
    let candidate = DecodedImportCandidate::from_preserved(section).unwrap();
    let catalog = ContentCatalog::parse(&replay_catalog()).unwrap();
    let receipt = candidate.replay_inventories(&catalog, &file).unwrap();
    fs::write(root.join("catalog"), replay_catalog()).unwrap();
    let publish = |expected: &str, destination: &str| publish_assigned(root, expected, destination);
    // Both replays use the same source. Only the opt-in replaces baseline positions.
    let mut positioned = spec.clone();
    positioned["players"]["use_saved_locations_cm"] = json!(true);
    let positioned = serde_json::to_vec(&positioned).unwrap();
    let saved = candidate.replay_inventories(&catalog, &positioned).unwrap();
    drop(candidate);
    fs::write(root.join("spec"), positioned).unwrap();
    success(publish(saved.sha256(), "../positioned"));
    let before = store_files(&world);
    spec["players"]["recorder_indices"] = json!([0]);
    fs::write(root.join("spec"), serde_json::to_vec(&spec).unwrap()).unwrap();
    assert_checkpoint_refused(publish(receipt.sha256(), "initial"));
    assert!(!root.join("initial").exists());
    assert_eq!(store_files(&world), before);

    fs::write(root.join("spec"), file).unwrap();
    let published = success(publish(receipt.sha256(), "initial"));
    assert_eq!(published["assigned_players"], 2);
    assert_eq!(published, serde_json::to_value(&receipt).unwrap());
    let linked = ["0", "1", "2", "1"];
    let to_pack = ["--player-id", "1", "--to-inventory-id", "5"];
    for (step, player, inventory) in [
        (linked, "1", "2"),               // Same inventory.
        (["0", "1", "2", "0"], "1", "5"), // Slot rejects ore.
        (["2", "2", "1", "2"], "2", "5"), // Absent from this player's save.
        (["1", "3", "2", "1"], "1", "5"), // Container stack.
    ] {
        assert_checkpoint_refused(move_stack(
            root,
            "initial",
            receipt.sha256(),
            step,
            &[
                "--player-id",
                player,
                "--to-inventory-id",
                inventory,
                "--dry-run",
            ],
        ));
    }
    let bag = advance(root, "initial", receipt.sha256(), linked, "bag", &to_pack);
    let contents = advance(
        root,
        "bag",
        bag["sha256"].as_str().unwrap(),
        ["1", "3", "2", "1"],
        "contents",
        &[],
    );
    let parent = contents["sha256"].as_str().unwrap();
    for (recipient, inventory, slot) in [
        ("1", "2", "0"), // An explicit transfer must change players.
        ("3", "2", "0"), // No such player.
        ("2", "5", "2"), // Only the sender saved this inventory.
        ("2", "2", "1"), // The recipient already has a stack here.
    ] {
        assert_checkpoint_refused(move_stack(
            root,
            "contents",
            parent,
            ["0", "1", "1", slot],
            &[
                "--player-id",
                "1",
                "--to-player-id",
                recipient,
                "--to-inventory-id",
                inventory,
                "--dry-run",
            ],
        ));
    }
    let preview = advance(
        root,
        "contents",
        parent,
        ["0", "1", "1", "0"],
        "../moved",
        &[
            "--player-id",
            "1",
            "--to-player-id",
            "2",
            "--to-inventory-id",
            "2",
        ],
    );
    let expected = preview["sha256"].as_str().unwrap();
    let returned = advance(
        root,
        "../moved",
        expected,
        ["2", "1", "0", "2"],
        "../returned",
        &[
            "--player-id",
            "2",
            "--to-player-id",
            "1",
            "--to-inventory-id",
            "2",
        ],
    );
    for (step, count) in [
        (linked, "1"),               // Would duplicate a container link.
        (["1", "3", "2", "1"], "1"), // Container contents.
        (["2", "2", "1", "2"], "3"), // Must leave a remainder.
    ] {
        assert_checkpoint_refused(move_stack(
            root,
            "initial",
            receipt.sha256(),
            step,
            &["--split-count", count, "--dry-run"],
        ));
    }
    // Send two units to the first player, then return one from the new stack.
    let part = advance(
        root,
        "initial",
        receipt.sha256(),
        ["2", "2", "1", "1"],
        "part",
        &split_flags("2", "1", "2"),
    );
    let part_digest = part["sha256"].as_str().unwrap();
    // The recipient can also split the new stack locally or into the pack.
    for (slot, flags) in [("0", &[][..]), ("1", &to_pack[..])] {
        let args = [flags, &["--split-count", "1", "--dry-run"]].concat();
        let local = success(move_stack(
            root,
            "part",
            part_digest,
            ["0", "4", "1", slot],
            &args,
        ));
        assert_eq!(local["character_stacks"], 4);
    }
    let divided = advance(
        root,
        "part",
        part_digest,
        ["0", "4", "1", "2"],
        "../divided",
        &split_flags("1", "2", "1"),
    );
    drop(inputs);

    let moved = dir.join("moved");
    assert!(open_inventory_players(&moved, receipt.sha256()).is_err());
    let players = open_inventory_players(&moved, expected).unwrap();
    let first_key = PlayerKey::new(22, 3).unwrap();
    let second_key = PlayerKey::new(11, 3).unwrap();
    let first = players.projection(first_key).unwrap();
    let second = players.projection(second_key).unwrap();
    assert_eq!((first.player_id, second.player_id), (1, 2));
    let (_, mut baseline) = character_checkpoint();
    baseline.location_cm[0] = ASSIGNED_X;
    assert_eq!(
        first.checkpoint.location_cm[0].to_bits(),
        ASSIGNED_X.to_bits()
    );
    assert_eq!(second.checkpoint, baseline);
    baseline.vitals.food = 402;
    assert_eq!(first.checkpoint, baseline);

    let restored = open_inventory_players(&dir.join("positioned"), saved.sha256()).unwrap();
    for ((key, mut expected), xyz) in [(first_key, first), (second_key, second)]
        .into_iter()
        .zip(positions)
    {
        let actual = restored.projection(key).unwrap();
        expected.checkpoint.location_cm = xyz.map(f64::from);
        assert_eq!(actual, expected);
        assert_eq!(
            actual.checkpoint.location_cm.map(f64::to_bits),
            expected.checkpoint.location_cm.map(f64::to_bits)
        );
    }

    let owner = |player_id| PlayerInventoryOwnerV1 {
        player_id,
        incarnation: 1,
    };
    let split_dir = dir.join("divided");
    assert_eq!(divided["character_stacks"], 4);
    assert_eq!(divided["container_stacks"], 1);
    assert_eq!(divided["next_stack_id"], 6);
    with_assigned_inventories(
        &split_dir,
        divided["sha256"].as_str().unwrap(),
        |_, view| {
            let recipe = CompiledPlayerInventoryRecipe::parse(&spec["player_recipe"].to_string())?;
            assert_eq!(
                view.prepare_transfer_bags(&recipe).unwrap_err().to_string(),
                "transfer bags require only retained character records"
            );
            for (key, id, totals) in [(first_key, 1, (4, 1, 2, 5)), (second_key, 2, (3, 2, 1, 2))] {
                let rows = view.balances(key, owner(id))?;
                let ore = &rows[0];
                assert_eq!((ore.initial, ore.sent, ore.received, ore.current), totals);
            }
            let a = view.bags().bag(first_key, owner(1)).unwrap();
            let b = view.bags().bag(second_key, owner(2)).unwrap();
            for (bag, slot, id) in [(b, 1, 2), (a, 1, 4), (b, 2, 5)] {
                let stack = bag.inventories[0].slots[slot].as_ref().unwrap();
                assert_eq!((stack.id.get(), stack.count), (id, 1));
                let (original, source) = view.character_origin(stack.id).unwrap();
                assert_eq!((original.get(), source.recorder_index), (2, 2));
                assert_eq!((source.inventory_ordinal, source.slot_ordinal), (0, 0));
                let saved = view.saved_item(stack.id).unwrap();
                assert_eq!(saved.dynamic, [(7, 3), (13, -1)]);
                assert!(view.linked_container(stack.id).is_none());
            }
            Ok(())
        },
    )
    .unwrap();
    with_saved_inventories(
        &split_dir,
        divided["sha256"].as_str().unwrap(),
        |_, saved| {
            let mut characters = saved.characters();
            let (_, first) = characters.next().unwrap();
            let (_, second) = characters.next().unwrap();
            assert_eq!((first[0].id, first[1].id), (5, 2));
            assert!(first[0].items.is_empty());
            assert_eq!(first[1].items[0].location, 2);
            assert_eq!(second[0].items[0].dynamic, [(7, 3), (13, -1)]);
            assert_eq!(saved.links.len(), 2);
            assert_eq!(saved.managers[0].containers[0].items[0].saved.location, 2);
            Ok(())
        },
    )
    .unwrap();
    let stream = fs::read_to_string(split_dir.join("snapshot-inventories.jsonl")).unwrap();
    let edited = stream.replace(r#""split_count":2"#, r#""split_count":1"#);
    assert_eq!(
        inspect_rehashed(&split_dir, digest.clone(), edited.as_bytes()),
        "expected a partial stack"
    );

    // A round trip restores the slot quantities but still counts both transfers.
    with_assigned_inventories(
        &dir.join("returned"),
        returned["sha256"].as_str().unwrap(),
        |_, view| {
            for (key, id, count) in [(first_key, 1, 4), (second_key, 2, 3)] {
                let rows = view.balances(key, owner(id))?;
                let ore = &rows[0];
                assert_eq!(
                    (ore.initial, ore.sent, ore.received, ore.current),
                    (count, 4, 4, count)
                );
            }
            Ok(())
        },
    )
    .unwrap();
    let declined = with_assigned_inventories::<()>(&moved, expected, |receipt, view| {
        assert_eq!(receipt.sha256(), expected);
        assert_eq!(view.players().projection(first_key), Some(first));
        let bags = view.bags();
        assert!(view.balances(second_key, owner(first.player_id)).is_err());
        let other = bags.bag(second_key, owner(second.player_id)).unwrap();
        let bag = bags.bag(first_key, owner(first.player_id)).unwrap();
        assert_eq!((bag.recorder_index, other.recorder_index), (0, 2));
        for (key, id, totals) in [(first_key, 1, (4, 4, 0, 0)), (second_key, 2, (3, 0, 4, 7))] {
            let rows = view.balances(key, owner(id))?;
            let ore = &rows[0];
            assert_eq!(ore.item, "ore");
            assert_eq!((ore.initial, ore.sent, ore.received, ore.current), totals);
            assert_eq!((rows[1].item, rows[1].current), ("token", 0));
        }
        assert!(bag.inventories[0].slots.iter().all(Option::is_none));
        assert_eq!(bag.inventories[1].key, "pack");
        assert!(bag.inventories[1].slots.iter().all(Option::is_none));
        let stack = other.inventories[0].slots[0].as_ref().unwrap();
        assert_eq!((stack.id.get(), stack.count), (1, 4));
        let (original, source) = view.character_origin(stack.id).unwrap();
        assert_eq!((original.get(), source.recorder_index), (1, 0));
        assert_eq!((source.inventory_ordinal, source.slot_ordinal), (1, 0));
        let saved = view.saved_item(stack.id).unwrap();
        assert_eq!(saved.location, 2);
        assert_eq!(saved.dynamic, [(7, 4), (13, 9)]);
        let shelf = view.linked_container(stack.id).unwrap();
        assert_eq!(shelf.saved.index, 9);
        let all = view.containers().containers();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].saved.index, 0); // Unlinked, still in saved order.
        let inside = shelf.inventory.slots[1].as_ref().unwrap();
        assert_eq!((inside.id.get(), inside.count), (3, 8));
        assert!(view.character_origin(inside.id).is_none());
        let saved = view.saved_item(inside.id).unwrap();
        assert_eq!(saved.location, 2);
        assert_eq!(saved.dynamic, [(7, 8)]);
        let original = other.inventories[0].slots[1].as_ref().unwrap();
        assert_eq!((original.id.get(), original.count), (2, 3));
        assert!(view.linked_container(original.id).is_none());
        anyhow::bail!("consumer declined")
    })
    .unwrap_err();
    assert_eq!(declined.to_string(), "consumer declined");
    let stream = fs::read_to_string(moved.join("snapshot-inventories.jsonl")).unwrap();
    let bag: Value = serde_json::from_str(stream.lines().nth(5).unwrap()).unwrap();
    assert_eq!(bag[1][0]["slots"][0]["id"], 1);
    assert_eq!(
        stream.lines().rev().nth(1).unwrap(),
        serde_json::to_string(&("players", players)).unwrap()
    );
    // Change only the transfer's sender, keeping the prior moves valid.
    let edited = stream.replace(
        r#""assigned":{"player_id":1,"inventory_id":2"#,
        r#""assigned":{"player_id":2,"inventory_id":2"#,
    );
    assert_ne!(stream, edited);
    assert_eq!(
        inspect_rehashed(&moved, digest.clone(), edited.as_bytes()),
        "inventory move player mismatch"
    );
    // Omitting the recipient makes the last step a valid local move, but
    // cannot explain the stack in the other player's bag.
    let edited = stream.replace(r#","to_player_id":2"#, "");
    assert_ne!(stream, edited);
    assert_eq!(
        inspect_rehashed(&moved, digest.clone(), edited.as_bytes()),
        "inventory checkpoint replay mismatch"
    );
    // Edit just the projected food and recompute the outer digest.
    let edited = stream.replacen(",402,403]", ",401,403]", 1);
    assert_ne!(stream, edited);
    let forged = rehash(&moved, digest, edited.as_bytes());
    assert!(
        with_saved_inventories::<()>(&moved, &forged, |_, _| panic!("unverified source")).is_err()
    );
    assert_eq!(
        with_assigned_inventories::<()>(&moved, &forged, |_, _| panic!("unverified projection"))
            .unwrap_err()
            .to_string(),
        "inventory checkpoint replay mismatch"
    );
}

fn assert_checkpoint_refused(result: std::process::Output) {
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stderr).unwrap(),
        json!({"event":"fatal","error":"inventory checkpoint failed"})
    );
}

#[test]
fn offline_moves_keep_the_linked_bag_and_its_contents_across_two_reopens() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let original = {
        let inputs = TempDir::new_in(dir).unwrap();
        let (_, receipt, _) = preserved_replay(inputs.path());
        success(server(
            inputs.path(),
            &[
                "checkpoint-inventories",
                "--snapshot-dir",
                "world",
                "--catalog",
                "catalog",
                "--inventory-replay",
                "PrivateReplay",
                "--expect-inventory-sha256",
                receipt.sha256(),
                "--destination",
                "../initial",
            ],
        ))
    };
    let frames = |name: &str| {
        fs::read_to_string(dir.join(name).join("snapshot-inventories.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    let run = |source: &str, digest: &str, step: [&str; 4], mode: &[&str]| {
        move_stack(dir, source, digest, step, mode)
    };
    let parent = dir.join("initial");
    let before = store_files(&parent);
    let digest = original["sha256"].as_str().unwrap();
    let bag = ["0", "1", "2", "1"];
    let preview = &["--dry-run"][..];
    assert_checkpoint_refused(run("initial", &"0".repeat(64), bag, preview));
    // A plain character stack still needs player assignments for splitting.
    assert_checkpoint_refused(run(
        "initial",
        digest,
        ["2", "3", "1", "2"],
        &["--split-count", "1", "--dry-run"],
    ));
    for args in [
        ["2", "1", "2", "1"], // wrong character
        ["0", "1", "1", "2"], // wrong source
        ["0", "1", "2", "2"], // no change
        ["0", "1", "2", "0"], // occupied
        ["2", "3", "1", "0"], // empty but ineligible
        ["1", "4", "2", "3"], // outside the container
        ["1", "4", "2", "0"], // incompatible container slot
    ] {
        assert_checkpoint_refused(run("initial", digest, args, preview));
    }

    let moved = success(run("initial", digest, bag, preview));
    let first = moved["sha256"].as_str().unwrap();
    let publish = |source, expected, args, name, result| {
        run(
            source,
            expected,
            args,
            &["--destination", name, "--expect-result-sha256", result],
        )
    };
    assert_checkpoint_refused(publish("initial", digest, bag, "initial/nested", first));
    assert_checkpoint_refused(publish("initial", digest, bag, "bag", digest));
    assert!(!dir.join("bag").exists());
    assert_eq!(
        success(publish("initial", digest, bag, "bag", first)),
        moved
    );
    assert_eq!(store_files(&parent), before);
    let mut expected = frames("initial");
    // All link frames, original locations, totals and the other character must stay exact.
    let slots = expected[4][1][0]["slots"].as_array_mut().unwrap();
    assert_eq!(slots[2], json!({"id":1,"item":"ore","count":4}));
    slots.swap(1, 2);
    expected.push(json!([{"recorder_index":0,"stack_id":1,"from_slot":2,"to_slot":1}]));
    assert_eq!(frames("bag"), expected);
    fs::rename(&parent, dir.join("retired")).unwrap();

    let bag_files = store_files(&dir.join("bag"));
    assert_checkpoint_refused(run("bag", first, bag, preview));
    let shelf = ["1", "4", "2", "1"];
    let final_receipt = success(run("bag", first, shelf, preview));
    let last = final_receipt["sha256"].as_str().unwrap();
    assert_eq!(
        success(publish("bag", first, shelf, "final", last)),
        final_receipt
    );
    assert_eq!(store_files(&dir.join("bag")), bag_files);
    fs::rename(dir.join("bag"), dir.join("previous")).unwrap();
    let slots = expected[15][8]["slots"].as_array_mut().unwrap();
    assert_eq!(slots[2], json!({"id":4,"item":"counted","count":8}));
    slots.swap(1, 2);
    expected
        .last_mut()
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(json!({"recorder_index":1,"stack_id":4,"from_slot":2,"to_slot":1}));
    assert_eq!(frames("final"), expected);
    let mut receipt = original.clone();
    receipt["format"] = json!(2);
    receipt["moves"] = json!(2);
    receipt["sha256"] = json!(last);
    assert_eq!(
        success(server(
            dir,
            &[
                "inspect-inventory-checkpoint",
                "--checkpoint",
                "final",
                "--expect-inventory-sha256",
                last
            ]
        )),
        receipt
    );

    // Keep both moves intact but change the count of the moved stack.
    let output = dir.join("final");
    let stream = fs::read_to_string(output.join("snapshot-inventories.jsonl")).unwrap();
    let edited = stream.replacen(r#""count":4"#, r#""count":5"#, 1);
    let candidate = DecodedImportCandidate::decode(&source(8)[..]).unwrap();
    let digest = Sha256::new()
        .chain_update(b"icarus/inventory-replay/v2\0")
        .chain_update(candidate.preserved().payload_sha256())
        .chain_update(Sha256::digest(serde_json::to_vec(&spec()).unwrap()));
    let (prefix, _) = stream.trim_end().rsplit_once('\n').unwrap();
    inspect_rehashed(&output, digest.clone(), format!("{prefix}\n").as_bytes());
    assert_eq!(
        inspect_rehashed(
            &output,
            digest.clone(),
            format!("{prefix}\n[]\n").as_bytes()
        ),
        "empty inventory moves"
    );
    assert_eq!(
        inspect_rehashed(&output, digest, edited.as_bytes()),
        "inventory checkpoint replay mismatch"
    );
}
