use super::*;
use icarus_bevy::{
    import_candidate::PreparedPlayerRecords,
    native_inventory::{InventoryDefinitionV1, ItemDefinitionV1, SlotRuleV1},
    native_player_inventory::{
        CharacterInventoryBindings, CharacterInventoryTypes, CompiledPlayerInventoryRecipe,
        PlayerInventoryRecipeV1, PlayerStarterItemV1, SavedQuantity,
    },
};

pub(super) fn item_types() -> CharacterInventoryTypes<&'static str> {
    CharacterInventoryTypes {
        inventories: "InventorySaveData",
        slots: "InventorySlotSaveData",
        dynamic_data: "InventorySlotDynamicData",
        additional_stats: "InventorySlotStatData",
        alterations: "InventorySlotAlterationData",
        living_item_slots: "AuthoredLivingSlot",
    }
}

fn recipe() -> CompiledPlayerInventoryRecipe {
    CompiledPlayerInventoryRecipe::compile(player_recipe()).unwrap()
}

pub(super) fn player_recipe() -> PlayerInventoryRecipeV1 {
    PlayerInventoryRecipeV1 {
        format: 1,
        items: ["token", "ore"]
            .map(|key| ItemDefinitionV1 {
                key: key.into(),
                stack_limit: 10,
            })
            .into(),
        inventories: vec![InventoryDefinitionV1 {
            key: "bag".into(),
            initial_slots: 3,
            slot_rules: ["token", "ore", "ore"]
                .map(|key| SlotRuleV1 {
                    allowed_items: vec![key.into()],
                })
                .into(),
            force_add_when_zero: false,
            overflow_limit: 3,
        }],
        starter: vec![PlayerStarterItemV1 {
            inventory: "bag".into(),
            requested_slot: 1,
            item: "ore".into(),
            count: 8,
        }],
    }
}

pub(super) fn slot(location: i32, name: &str, data: &[(i32, i32)]) -> Vec<u8> {
    struct_element(&item_fields(location, name, data))
}

pub(super) fn item_fields(location: i32, name: &str, data: &[(i32, i32)]) -> Vec<Vec<u8>> {
    let entries: Vec<_> = data
        .iter()
        .map(|&(i, v)| struct_element(&[int_tag("Index", i), int_tag("Value", v)]))
        .collect();
    vec![
        int_tag("Location", location),
        int_tag("ItemOwnerLookupId", -1),
        tag("ItemStaticData", "NameProperty", &[0], &fstring(name)),
        struct_array("DynamicData", "InventorySlotDynamicData", &entries),
    ]
}

pub(super) fn character(items: &[Vec<u8>]) -> Vec<u8> {
    character_with_inventories(CHARACTER, 1, character_inventories(items))
}

#[test]
fn character_bag_keeps_source_order_counts_and_exact_slots_after_reopen() {
    let bytes = link_prospect(
        2,
        &[
            character_with_inventories(CHARACTER, 0, character_inventories(&[])),
            character(&[slot(2, "Ore", &[(263, 10)]), slot(0, "Token", &[])]),
            character(&[]), // Same identity, empty bag.
        ],
    );
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let recipe = recipe();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[
            (&units("Ore"), "ore", SavedQuantity::ItemableStack),
            (&units("Token"), "token", SavedQuantity::Singleton),
        ],
    };
    for players in [
        candidate.prepare_players().unwrap(),
        PreparedPlayerRecords::from_preserved(candidate.preserved()).unwrap(),
    ] {
        let prepare = |index| recipe.prepare_character_inventory(&players, index, &bindings);
        assert!(prepare(0).is_err());
        let bag = prepare(1).unwrap();
        assert_eq!(bag.recorder_index, 1);
        assert!(std::ptr::eq(bag.source, candidate.preserved()));
        assert!(std::ptr::eq(bag.saved, &players.characters()[0].1));
        assert_eq!(bag.recipe_id, recipe.identity());
        let slots = &bag.inventories[0].slots;
        let stack = |i: usize| {
            slots[i]
                .as_ref()
                .map(|s| (s.id.get(), s.item.as_str(), s.count))
        };
        assert_eq!(stack(2), Some((1, "ore", 10)));
        assert_eq!(stack(0), Some((2, "token", 1)));
        assert_eq!(stack(1), None);
        let totals: Vec<_> = bag
            .initial_totals
            .items
            .iter()
            .map(|t| (t.item.as_str(), t.count))
            .collect();
        assert_eq!(totals, [("ore", 10), ("token", 1)]);
        assert!(
            prepare(2).unwrap().inventories[0]
                .slots
                .iter()
                .all(Option::is_none)
        );
    }
}

pub(super) fn preserve_store(root: &Path, bytes: &[u8]) -> std::path::PathBuf {
    let source = root.join("input");
    let world = root.join("world");
    fs::write(&source, bytes).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .args(["preserve-save", "--source"])
        .arg(&source)
        .arg("--data-dir")
        .arg(&world)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(fs::read(&source).unwrap(), bytes);
    fs::remove_file(source).unwrap();
    world
}

pub(super) fn reopen_store(
    bytes: &[u8],
) -> std::sync::Arc<icarus_bevy::preservation::PreservedSection> {
    let dir = TempDir::new().unwrap();
    let world = preserve_store(dir.path(), bytes);
    read_section(&world)
}

pub(super) fn read_section(
    world: &Path,
) -> std::sync::Arc<icarus_bevy::preservation::PreservedSection> {
    let loaded = icarus_bevy::persistence::SnapshotStore::open_existing(world)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    loaded.snapshot.preserved_prospect.unwrap()
}

#[test]
fn all_character_bags_share_one_allocator_but_keep_their_own_totals_on_reopen() {
    let recipe = recipe();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[(&units("Ore"), "ore", SavedQuantity::ItemableStack)],
    };
    // Same saved identity throughout. Staging drops ordinal 1.
    let input = |last| {
        link_prospect(
            2,
            &[
                character(&[slot(2, "Ore", &[(7, 2)])]),
                character_with_inventories(CHARACTER, 0, character_inventories(&[])),
                character(&[]),
                character(&[slot(1, "Ore", &[(7, last)])]),
            ],
        )
    };
    let bytes = input(9);
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let players = candidate.prepare_players().unwrap();
    let batch = recipe
        .prepare_character_inventories(&players, &bindings)
        .unwrap();
    assert!(std::ptr::eq(batch.bindings(), &bindings));
    assert_eq!(batch.recipe_id(), recipe.identity());
    assert_eq!(batch.next_stack_id(), 3);
    assert_eq!(batch.characters().len(), 3);
    for (bag, (ordinal, slot, count, id)) in
        batch
            .characters()
            .iter()
            .zip([(0, 2, 2, 1), (2, 1, 0, 0), (3, 1, 9, 2)])
    {
        assert_eq!(bag.recorder_index, ordinal);
        assert_eq!(bag.initial_totals.items[0].count, u64::from(count));
        assert_eq!(bag.initial_totals.items[1].count, 0);
        let slots = &bag.inventories[0].slots;
        if count == 0 {
            assert!(slots.iter().all(Option::is_none));
        } else {
            let stack = slots[slot].as_ref().unwrap();
            assert_eq!((stack.id.get(), stack.count), (id, count));
        }
    }

    let section = reopen_store(&bytes);
    let reopened = PreparedPlayerRecords::from_preserved(&section).unwrap();
    let replay = recipe
        .prepare_character_inventories(&reopened, &bindings)
        .unwrap();
    assert_eq!(
        replay.source().payload_sha256(),
        batch.source().payload_sha256()
    );
    assert_eq!(replay.next_stack_id(), batch.next_stack_id());
    assert_eq!(replay.characters().len(), batch.characters().len());
    for (a, b) in batch.characters().iter().zip(replay.characters()) {
        assert_eq!(a.recorder_index, b.recorder_index);
        assert_eq!(a.inventories, b.inventories);
        assert_eq!(a.initial_totals, b.initial_totals);
    }
    let bad = DecodedImportCandidate::decode(&input(11)[..]).unwrap();
    let players = bad.prepare_players().unwrap();
    assert!(
        recipe
            .prepare_character_inventory(&players, 0, &bindings)
            .is_ok()
    );
    assert!(
        recipe
            .prepare_character_inventories(&players, &bindings)
            .is_err()
    );
}

#[test]
fn catalog_stacks_share_the_first_item_row_and_retain_each_saved_spelling() {
    let install = TempDir::new().unwrap();
    let profile = row_profile();
    publish_rows(
        &install,
        &profile,
        &[(
            "D_ItemsStatic.json",
            pak_writer::table_json(&["TOKEN", "ORE", "Ore"]),
        )],
    )
    .unwrap();
    let catalog = ContentCatalog::parse(&format!(
        "{BAG_CATALOG}D_ItemsStatic = ['Token', 'ORE', 'Ore']\n"
    ))
    .unwrap()
    .with_installed_row_catalog(install.path(), &profile)
    .unwrap();
    let recipe = recipe();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[(&units("Ore"), "ore", SavedQuantity::ItemableStack)],
    };
    let bytes = link_prospect(
        2,
        &[character(&[
            slot(2, "Ore", &[(7, 4)]),
            slot(1, "ore", &[(7, 3)]),
        ])],
    );
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let section = reopen_store(&bytes);
    let direct = candidate.prepare_players().unwrap();
    // Even an exact spelling at a later index cannot override the first match.
    let error = recipe
        .prepare_catalog_character_stacks(&direct, &bindings, &catalog, &[2])
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "character item row index mismatch");
    let error = recipe
        .prepare_character_stacks(&direct, &bindings)
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "unmapped character item");
    for players in [
        direct,
        PreparedPlayerRecords::from_preserved(&section).unwrap(),
    ] {
        let batch = recipe
            .prepare_catalog_character_stacks(&players, &bindings, &catalog, &[1])
            .unwrap();
        let bag = &batch.stacks().bags().characters()[0];
        assert_eq!(bag.initial_totals.items[0].count, 7);
        for (slot, spelling, count) in [(2, "Ore", 4), (1, "ore", 3)] {
            let stack = bag.inventories[0].slots[slot].as_ref().unwrap();
            assert_eq!(stack.count, count);
            assert_eq!(batch.row_index(stack.id), Some(1));
            assert_eq!(
                batch.stacks().saved_item(stack.id).unwrap().row_name,
                units(spelling)
            );
        }
    }
}

#[test]
fn empty_character_bags_still_require_a_consistent_item_table() {
    let bytes = link_prospect(2, &[character(&[])]);
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let players = candidate.prepare_players().unwrap();
    let recipe = recipe();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[],
    };
    let prepare = |catalog: &ContentCatalog| {
        recipe
            .prepare_catalog_character_stacks(&players, &bindings, catalog, &[])
            .is_ok()
    };
    let catalog =
        ContentCatalog::parse(&format!("{BAG_CATALOG}D_ItemsStatic = ['Ore']\n")).unwrap();
    assert!(prepare(&catalog));
    let install = TempDir::new().unwrap();
    let profile = row_profile();
    publish_rows(
        &install,
        &profile,
        &[("D_ItemsStatic.json", pak_writer::table_json(&["Token"]))],
    )
    .unwrap();
    let conflict = catalog
        .with_installed_row_catalog(install.path(), &profile)
        .unwrap();
    assert!(!prepare(&conflict), "conflicting table admitted");
    assert!(!prepare(&ContentCatalog::empty()), "missing table admitted");
}

#[test]
fn character_stacks_keep_each_original_item_across_reopen() {
    use icarus_bevy::{
        import_candidate::PlayerAssignment,
        native_inventory::{PlayerInventoryOwnerV1, StackId},
        native_player_runtime::PlayerRegistry,
        native_players::PlayerKey,
    };
    let recipe = recipe();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[
            (&units("Ore"), "ore", SavedQuantity::ItemableStack),
            (&units("Token"), "token", SavedQuantity::Singleton),
        ],
    };
    let name = |s| tag("Name", "StrProperty", &[0], &fstring(s));
    let data = [(6, -2), (263, 8), (6, 9), (13, -1)];
    let mut fields = item_fields(2, "Ore", &data);
    fields.push(struct_array(
        "AdditionalStats",
        "InventorySlotStatData",
        &[struct_element(&[
            int_tag("Index", -1),
            name("ValueA"),
            int_tag("Value", -41),
        ])],
    ));
    fields.push(struct_array(
        "Alterations",
        "InventorySlotAlterationData",
        &[
            struct_element(&[name("Second")]),
            struct_element(&[name("First")]),
        ],
    ));
    let bytes = link_prospect(
        2,
        &[
            character(&[struct_element(&fields), slot(1, "Ore", &[(7, 2)])]),
            character_with_inventories(CHARACTER, 0, character_inventories(&[])),
            character(&[]),
            character(&[slot(0, "Token", &[(8, 77)])]),
        ],
    );
    let (context, baseline) = character_checkpoint();
    let release = row_profile().pin;
    // Recorder 1 was dropped. All three survivors share a saved identity.
    let assignments =
        [(0, 33), (2, 11), (3, 22)].map(|(recorder_index, account)| PlayerAssignment {
            recorder_index,
            key: PlayerKey::new(account, 3).unwrap(),
            baseline,
        });
    let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let section = reopen_store(&bytes);
    let separate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let other = separate.prepare_players().unwrap();
    let unrelated = other
        .prepare_player_checkpoints(
            other.source().encoded_sha256(),
            &context,
            &release,
            &assignments,
        )
        .unwrap();
    for players in [
        candidate.prepare_players().unwrap(),
        PreparedPlayerRecords::from_preserved(&section).unwrap(),
    ] {
        assert!(
            recipe
                .prepare_character_inventories(&players, &bindings)
                .is_err()
        );
        let batch = recipe
            .prepare_character_stacks(&players, &bindings)
            .unwrap();
        assert!(batch.bags().assign_to(&unrelated).is_err());
        let prepared = players
            .prepare_player_checkpoints(
                players.source().encoded_sha256(),
                &context,
                &release,
                &assignments,
            )
            .unwrap();
        let assigned = batch.bags().assign_to(&prepared).unwrap();
        let mut registry = PlayerRegistry::new(prepared.snapshot().clone(), &context, 3).unwrap();
        let owner = |player_id, incarnation| PlayerInventoryOwnerV1 {
            player_id,
            incarnation,
        };
        for id in [0, u64::MAX] {
            assert!(assigned.bag(assignments[0].key, owner(id, 1)).is_none());
        }
        // Reserve in neither source nor key order and use the returned IDs.
        let [last, first, empty] = [(1, 2), (2, 0), (3, 1)].map(|(epoch, index)| {
            let key = assignments[index].key;
            let id = registry.reserve(key, epoch, baseline).unwrap().player_id;
            let other_key = assignments[(index + 1) % 3].key;
            assert!(assigned.bag(other_key, owner(id, 1)).is_none());
            assert!(assigned.bag(key, owner(id, 2)).is_none());
            assigned.bag(key, owner(id, 1)).unwrap()
        });
        let bags = [first, empty, last];
        assert_eq!(bags.map(|bag| bag.recorder_index), [0, 2, 3]);
        assert!(empty.inventories[0].slots.iter().all(Option::is_none));
        assert_eq!(bags[0].initial_totals.items[0].count, 10);
        for (bag, slot, occurrence, id, count) in
            [(0, 2, 0, 1, 8), (0, 1, 1, 2, 2), (2, 0, 0, 3, 1)]
        {
            let stack = bags[bag].inventories[0].slots[slot].as_ref().unwrap();
            assert_eq!((stack.id.get(), stack.count), (id, count));
            let item = batch.saved_item(stack.id).unwrap();
            assert!(std::ptr::eq(
                item,
                &players.characters()[bag].1.inventories[0].items[occurrence]
            ));
        }
        let first = batch.saved_item(StackId::new(1).unwrap()).unwrap();
        assert_eq!(first.dynamic, data);
        assert_eq!(first.stats, [(-1, units("ValueA"), -41)]);
        assert_eq!(first.alterations, [units("Second"), units("First")]);
        assert!(batch.saved_item(StackId::new(4).unwrap()).is_none());
    }
}

#[test]
fn linked_stacks_keep_sparse_targets_with_their_own_source_after_reopen() {
    use icarus_bevy::import_plan::CharacterContainerTarget::{ExplicitNoLink, Omitted};
    use icarus_bevy::native_inventory::StackId;
    let recipe = recipe();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[
            (&units("Ore"), "ore", SavedQuantity::ItemableStack),
            (&units("Token"), "token", SavedQuantity::Singleton),
        ],
    };
    let input = |last: &[(i32, i32)]| {
        link_prospect(
            2,
            &[
                character_with_inventories(CHARACTER, 0, character_inventories(&[])),
                character(&[
                    slot(2, "Ore", &[(7, 4), (13, 0)]),
                    slot(0, "Token", &[]),
                    slot(1, "Ore", &[(13, -1), (7, 3)]),
                ]),
                container_recorder(CONTAINER_MANAGER, Some(i32::MAX), &[Some(9), None]),
                character(&[slot(0, "Token", last)]),
            ],
        )
    };
    let bytes = input(&[(13, 9)]);
    let direct = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let reopened = DecodedImportCandidate::from_preserved(reopen_store(&bytes)).unwrap();
    let original = direct.prepare_players().unwrap();
    let restored = PreparedPlayerRecords::from_preserved(reopened.preserved()).unwrap();
    let original_links = direct.prepare_character_container_links().unwrap();
    let restored_links = reopened.prepare_character_container_links().unwrap();
    assert!(
        recipe
            .prepare_character_stacks(&original, &bindings)
            .is_err()
    );
    for (players, links) in [(&original, &original_links), (&restored, &restored_links)] {
        let linked = recipe
            .prepare_linked_character_stacks(players, links, &bindings)
            .unwrap();
        let bags = linked.stacks().bags().characters();
        assert_eq!(bags[0].initial_totals.items[0].count, 7);
        let manager = links.manager().unwrap();
        for (bag, slot, id, ordinal) in [(0, 2, 1, 1), (1, 0, 4, 0)] {
            let stack = bags[bag].inventories[0].slots[slot].as_ref().unwrap();
            assert_eq!(stack.id.get(), id);
            assert!(std::ptr::eq(
                linked.saved_container(stack.id).unwrap(),
                &manager.containers[ordinal]
            ));
            assert!(std::ptr::eq(
                linked.stacks().saved_item(stack.id).unwrap(),
                &bags[bag].saved.inventories[0].items[0]
            ));
        }
        for (n, target) in [(2, Omitted), (3, ExplicitNoLink)] {
            let id = StackId::new(n).unwrap();
            assert!(linked.container_link(id).unwrap().target == target);
            assert!(linked.saved_container(id).is_none());
        }
        assert!(linked.container_link(StackId::new(5).unwrap()).is_none());
    }
    // Same payload and ordinals, but a separately held source.
    assert_eq!(
        recipe
            .prepare_linked_character_stacks(&original, &restored_links, &bindings)
            .err()
            .unwrap()
            .to_string(),
        "different character inventory sources"
    );

    // The last target resolves, but an additional association still refuses the batch.
    let bad = DecodedImportCandidate::decode(&input(&[(13, 9), (0, 0), (1, 0)])[..]).unwrap();
    let players = bad.prepare_players().unwrap();
    let links = bad.prepare_character_container_links().unwrap();
    assert_eq!(
        recipe
            .prepare_linked_character_stacks(&players, &links, &bindings)
            .err()
            .unwrap()
            .to_string(),
        "unresolved character item link"
    );
}

#[test]
fn linked_catalog_stacks_use_distinct_character_and_container_row_rules_after_reopen() {
    use icarus_bevy::import_plan::{CharacterContainerTarget, ContainerCapacity};
    use icarus_bevy::native_inventory::StackId;
    let recipe = recipe();
    let catalog = ContentCatalog::parse(&format!(
        "{BAG_CATALOG}D_ItemsStatic = ['ORE', 'Ore', 'Token']\n"
    ))
    .unwrap();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[
            (&units("Ore"), "ore", SavedQuantity::ItemableStack),
            (&units("Token"), "token", SavedQuantity::Singleton),
        ],
    };
    let bytes = inventory_replay::source(8);
    let direct = DecodedImportCandidate::decode(&bytes[..]).unwrap();
    let reopened = DecodedImportCandidate::from_preserved(reopen_store(&bytes)).unwrap();
    let types = CharacterInventoryTypes {
        inventories: CONTAINER_DATA,
        ..item_types()
    };
    let capacities = [ContainerCapacity {
        name: &units("Bag"),
        expected_row: 0,
        slots: 3,
    }];
    let direct_containers = direct
        .prepare_container_inventories(&catalog, &types, &capacities)
        .unwrap();
    let restored_containers = reopened
        .prepare_container_inventories(&catalog, &types, &capacities)
        .unwrap();
    let original = direct.prepare_players().unwrap();
    let restored = PreparedPlayerRecords::from_preserved(reopened.preserved()).unwrap();
    let direct_links = direct.prepare_character_container_links().unwrap();
    let restored_links = reopened.prepare_character_container_links().unwrap();
    let prepare = |players, links, containers, rows| {
        recipe.prepare_catalog_linked_character_stacks(players, links, containers, &bindings, rows)
    };
    for (players, links, containers) in [
        (&original, &direct_links, &direct_containers),
        (&restored, &restored_links, &restored_containers),
    ] {
        let batch = prepare(players, links, containers, &[0, 2]).unwrap();
        let id = StackId::new(1).unwrap();
        let target = batch.container(id).unwrap();
        assert!(std::ptr::eq(
            target,
            &containers.managers()[0].containers[0]
        ));
        assert_eq!((target.index, target.items[0].item_row), (9, 1));
        assert_eq!(batch.characters().row_index(id), Some(0));
        let bags = batch.characters().stacks().bags();
        assert_eq!(bags.next_stack_id(), 4);
        assert_eq!(bags.characters()[0].initial_totals.items[0].count, 4);
        for (n, expected) in [
            (2, CharacterContainerTarget::Omitted),
            (3, CharacterContainerTarget::ExplicitNoLink),
        ] {
            let id = StackId::new(n).unwrap();
            assert!(batch.container_link(id).unwrap().target == expected);
            assert!(batch.container(id).is_none());
        }
    }
    // Both pairings have identical bytes, but one input was reopened separately.
    for (links, containers) in [
        (&direct_links, &restored_containers),
        (&restored_links, &direct_containers),
    ] {
        assert_eq!(
            prepare(&original, links, containers, &[0, 2])
                .err()
                .unwrap()
                .to_string(),
            "different character inventory sources"
        );
    }
    assert_eq!(
        prepare(&original, &direct_links, &direct_containers, &[1, 2])
            .err()
            .unwrap()
            .to_string(),
        "character item row index mismatch"
    );
}

#[test]
fn invalid_last_item_refuses_all_character_stacks() {
    let recipe = recipe();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[
            (&units("Ore"), "ore", SavedQuantity::ItemableStack),
            (&units("Token"), "token", SavedQuantity::Singleton),
        ],
    };
    let accepts = |last| {
        let bytes = link_prospect(
            2,
            &[character(&[slot(2, "Ore", &[(7, 1)])]), character(&[last])],
        );
        let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
        let players = candidate.prepare_players().unwrap();
        recipe.prepare_character_stacks(&players, &bindings).is_ok()
    };
    let with_stat = |index, name: &[u8], extra: Vec<Vec<u8>>| {
        let mut fields = item_fields(1, "Ore", &[(7, 2)]);
        let mut stat = vec![
            int_tag("Index", index),
            tag("Name", "StrProperty", &[0], name),
        ];
        stat.extend(extra);
        fields.push(struct_array(
            "AdditionalStats",
            "InventorySlotStatData",
            &[struct_element(&stat)],
        ));
        struct_element(&fields)
    };
    let name = fstring("Test");
    let value = || vec![int_tag("Value", 0)];
    assert!(accepts(with_stat(-1, &name, value())));
    assert!(!accepts(with_stat(0, &name, value())));
    assert!(!accepts(with_stat(-1, &name, vec![])));
    // Right number of fields, but a second Index in place of Value.
    assert!(!accepts(with_stat(-1, &name, vec![int_tag("Index", -1)])));
    let surrogate = [(-2_i32).to_le_bytes(), [0, 0xd8, 0, 0]].concat();
    for bad in [fstring(""), surrogate] {
        assert!(!accepts(with_stat(-1, &bad, value())));
    }
    let mut altered = item_fields(1, "Ore", &[(7, 2)]);
    let empty = tag("Name", "StrProperty", &[0], &fstring(""));
    altered.push(struct_array(
        "Alterations",
        "InventorySlotAlterationData",
        &[struct_element(&[empty])],
    ));
    assert!(!accepts(struct_element(&altered)));
    assert!(!accepts(slot(0, "Token", &[(7, 1)])));
    assert!(!accepts(slot(1, "Ore", &[(7, 2), (13, -1), (13, -1)])));
    for extra in [(263, 2), (14, 1), (256, 2), (13, 0), (269, -1)] {
        assert!(!accepts(slot(1, "Ore", &[(7, 2), extra])), "{extra:?}");
    }
}

#[test]
fn character_bag_rejects_unrepresentable_items_instead_of_deferring_them() {
    let recipe = recipe();
    let bindings = CharacterInventoryBindings {
        types: item_types(),
        inventories: &[(2, "bag")],
        items: &[(&units("Ore"), "ore", SavedQuantity::ItemableStack)],
    };
    let mut identified = item_fields(2, "Ore", &[(7, 1)]);
    identified.push(tag(
        "ItemGuid",
        "StrProperty",
        &[0],
        &fstring("PrivateGuid"),
    ));
    let mut repeated = item_fields(2, "Ore", &[(7, 1)]);
    repeated.push(int_tag("Location", 0));
    let mut wrong_array = item_fields(2, "Ore", &[]);
    wrong_array.pop();
    wrong_array.push(struct_array(
        "DynamicData",
        "OtherData",
        &[struct_element(&[int_tag("Index", 7), int_tag("Value", 1)])],
    ));
    let accepts = |second| {
        let bytes = link_prospect(2, &[character(&[slot(1, "Ore", &[(7, 4)]), second])]);
        let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
        let players = candidate.prepare_players().unwrap();
        recipe
            .prepare_character_inventory(&players, 0, &bindings)
            .is_ok()
    };
    let with_living_header = |kind| {
        let mut fields = item_fields(2, "Ore", &[(7, 1)]);
        fields.push(struct_array("LivingItemSlots", kind, &[]));
        struct_element(&fields)
    };
    assert!(accepts(with_living_header("AuthoredLivingSlot")));
    for (case, bad) in [
        with_living_header("OtherLivingSlot"),
        struct_element(&repeated),
        struct_element(&wrong_array),
        struct_element(&identified),
        slot(0, "Ore", &[(7, 1)]), // Ineligible.
        slot(1, "Ore", &[(7, 1)]), // Already occupied.
        slot(3, "Ore", &[(7, 1)]), // Outside the initial slots.
        slot(2, "ore", &[(7, 1)]),
        slot(2, "Ore", &[]),
        slot(2, "Ore", &[(7, 1), (263, 2)]),
        slot(2, "Ore", &[(7, 0)]),
        slot(2, "Ore", &[(7, 11)]),
        slot(2, "Ore", &[(6, 1)]),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            !accepts(bad),
            "invalid second stack accepted in case {case}"
        );
    }
}
