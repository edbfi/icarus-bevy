use super::*;
use icarus_bevy::{
    import_candidate::PreparedPlayerRecords,
    native_inventory::{InventoryDefinitionV1, ItemDefinitionV1, SlotRuleV1},
    native_player_inventory::{
        CharacterInventoryBindings, CharacterInventoryTypes, CompiledPlayerInventoryRecipe,
        PlayerInventoryRecipeV1, PlayerStarterItemV1, SavedQuantity,
    },
};

fn item_types() -> CharacterInventoryTypes<&'static str> {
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
    CompiledPlayerInventoryRecipe::compile(PlayerInventoryRecipeV1 {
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
    })
    .unwrap()
}

fn slot(location: i32, name: &str, data: &[(i32, i32)]) -> Vec<u8> {
    struct_element(&item_fields(location, name, data))
}

fn item_fields(location: i32, name: &str, data: &[(i32, i32)]) -> Vec<Vec<u8>> {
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

fn character(items: &[Vec<u8>]) -> Vec<u8> {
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
