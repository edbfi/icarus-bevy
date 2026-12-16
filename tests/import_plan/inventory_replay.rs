use super::*;
use character_inventory::{character, item_types, player_recipe, slot};
use container_inventories::{contracts, manager};
use icarus_bevy::native_world::CompiledNativeCatalog;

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
    let target = struct_element(&[
        inventory_index(9),
        bag_info(),
        container_inventory(&[slot(2, "Ore", &[(7, count)])]),
    ]);
    link_prospect(
        2,
        &[
            character(&[slot(2, "Ore", &[(7, 4), (13, 9)]), slot(0, "Token", &[])]),
            manager(i32::MAX, &[target, struct_element(&[bag_info()])]),
            character(&[slot(1, "ore", &[(7, 3), (13, -1)])]),
            // Unmapped content outside the inventory projection must still block the plan.
            recorder(ACTOR, &CLEAN),
        ],
    )
}

#[test]
fn replay_after_source_removal_keeps_the_whole_plan_and_checks_the_receipt() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let bytes = source(8);
    let catalog = format!("{BAG_CATALOG}D_ItemsStatic = ['ORE', 'Ore', 'Token']\n");
    let file = serde_json::to_vec(&spec()).unwrap();
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let receipt = candidate
        .replay_inventories(&ContentCatalog::parse(&catalog).unwrap(), &file)
        .unwrap();
    let server = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap()
    };
    fs::write(dir.join("catalog"), &catalog).unwrap();
    fs::write(dir.join("PrivateReplay"), file).unwrap();
    fs::write(dir.join("input"), bytes).unwrap();
    assert!(
        server(&["preserve-save", "--source", "input", "--data-dir", "world"])
            .status
            .success()
    );
    fs::remove_file(dir.join("input")).unwrap();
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
