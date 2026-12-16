use super::*;
use character_inventory::{item_types, reopen_store, slot};
use icarus_bevy::{
    import_plan::{
        ContainerCapacity, ContainerInventoryBinding, ContainerInventoryTypes, ContainerItemBinding,
    },
    native_inventory::{CompiledInventoryContractsV1, StackId},
    native_player_inventory::SavedQuantity,
    native_world::CompiledNativeCatalog,
};

pub(super) fn contracts(slots: u16) -> CompiledInventoryContractsV1 {
    let world = CompiledNativeCatalog::parse(owner_targets::NATIVE).unwrap();
    let rules: Vec<_> = (0..slots)
        .map(|i| {
            serde_json::json!({
                "allowed_items": [if i == 0 { "single" } else { "counted" }]
            })
        })
        .collect();
    let definition = serde_json::json!({
        "format": 1, "native_catalog_id": world.identity(), "native_map": "ForeignWorkshop",
        "items": [{"key":"single","stack_limit":1}, {"key":"counted","stack_limit":10}],
        "classes": [{"native_class":"NativeSign", "inventories":[{
            "key":"shelf","initial_slots":slots,"slot_rules":rules,
            "force_add_when_zero":false,"overflow_limit":2
        }]}]
    });
    CompiledInventoryContractsV1::parse(&definition.to_string(), &world).unwrap()
}

fn shelf(name: &[u16]) -> ContainerInventoryBinding<'_> {
    ContainerInventoryBinding {
        name,
        expected_row: 0,
        native_class: "NativeSign",
        inventory: "shelf",
    }
}

fn tools<'a>(counted: &'a [u16], single: &'a [u16]) -> [ContainerItemBinding<'a>; 2] {
    [
        ContainerItemBinding {
            name: counted,
            expected_row: 1,
            item: "counted",
            quantity: SavedQuantity::ItemableStack,
        },
        ContainerItemBinding {
            name: single,
            expected_row: 0,
            item: "single",
            quantity: SavedQuantity::Singleton,
        },
    ]
}

fn layout() -> ContainerInventoryTypes<&'static str> {
    ContainerInventoryTypes {
        inventories: CONTAINER_DATA,
        ..item_types()
    }
}

fn catalog() -> ContentCatalog {
    ContentCatalog::parse(&format!("{BAG_CATALOG}D_ItemsStatic = ['TOOL', 'Tool']\n")).unwrap()
}

pub(super) fn manager(count: i32, entries: &[Vec<u8>]) -> Vec<u8> {
    recorder_fields(
        CONTAINER_MANAGER,
        &[
            inventory_count(count),
            saved_inventory_containers(CONTAINER_DATA, entries),
        ],
    )
}

#[test]
fn unlinked_containers_keep_sparse_positions_and_exact_rows_after_reopen() {
    let data = struct_tag(
        "InventorySaveData",
        "InventorySaveData",
        &struct_element(&[
            int_tag("InventoryID", -1),
            struct_array(
                "Slots",
                "InventorySlotSaveData",
                &[
                    slot(2, "Tool", &[(6, -7), (7, 4)]),
                    struct_element(&[
                        name_field("ItemStaticData", "TOOL"),
                        int_tag("ItemOwnerLookupId", -1),
                    ]),
                ],
            ),
        ]),
    );
    let bytes = envelope(
        2,
        &[
            recorder_fields(NO_RECORDER, &[]),
            manager(
                i32::MAX,
                &[
                    struct_element(&[inventory_index(9), bag_info(), data]),
                    struct_element(&[
                        bag_info(),
                        tag("bInventoryWantsTick", "BoolProperty", &[1, 0], &[]),
                    ]),
                ],
            ),
            manager(
                1,
                &[struct_element(&[
                    bag_info(),
                    container_inventory(&[slot(1, "Tool", &[(7, 9)])]),
                ])],
            ),
        ],
    );
    let capacities = [ContainerCapacity {
        name: &units("Bag"),
        expected_row: 0,
        slots: 3,
    }];
    let catalog = catalog();
    for candidate in [
        DecodedImportCandidate::decode(&bytes[..]).unwrap(),
        DecodedImportCandidate::from_preserved(reopen_store(&bytes)).unwrap(),
    ] {
        let prepared = candidate
            .prepare_container_inventories(&catalog, &layout(), &capacities)
            .unwrap();
        let [first, second] = prepared.managers() else {
            panic!("expected two managers")
        };
        assert_eq!((first.recorder_index, first.count), (1, i32::MAX));
        assert_eq!((second.recorder_index, second.count), (2, 1));
        assert_eq!(second.containers[0].index, 0);
        let [bag, empty] = &first.containers[..] else {
            panic!("expected two occupied positions")
        };
        assert_eq!(
            (bag.index, bag.inventory_id, bag.info_row, bag.capacity),
            (9, Some(-1), 0, 3)
        );
        assert_eq!((empty.index, empty.inventory_id), (0, None));
        assert!(empty.items.is_empty() && empty.wants_tick && !bag.wants_tick);
        let [a, b] = &bag.items[..] else {
            panic!("expected two items")
        };
        assert_eq!((a.item_row, a.saved.location), (1, 2));
        assert_eq!(a.saved.dynamic, [(6, -7), (7, 4)]);
        assert_eq!((b.item_row, b.saved.location), (0, 0));

        let contracts = contracts(3);
        let stacks = prepared
            .prepare_stacks(
                &contracts,
                &[shelf(&units("Bag"))],
                &tools(&units("Tool"), &units("TOOL")),
            )
            .unwrap();
        let [first, empty, last] = stacks.containers() else {
            panic!("expected three native inventories")
        };
        let positions = stacks
            .containers()
            .iter()
            .map(|c| (c.recorder_index, c.container_ordinal, c.saved.index))
            .collect::<Vec<_>>();
        assert_eq!(positions, [(1, 0, 9), (1, 1, 0), (2, 0, 0)]);
        assert!(empty.inventory.slots.iter().all(Option::is_none));
        assert_eq!(stacks.next_stack_id(), 4);
        for (entry, totals) in [(first, [4, 1]), (empty, [0, 0]), (last, [9, 0])] {
            assert_eq!(
                entry
                    .initial_totals
                    .items
                    .iter()
                    .map(|t| t.count)
                    .collect::<Vec<_>>(),
                totals
            );
            assert!(entry.inventory.overflow.is_empty());
        }
        for (entry, ordinal, slot, id, key, count) in [
            (first, 0, 2, 1, "counted", 4),
            (first, 1, 0, 2, "single", 1),
            (last, 0, 1, 3, "counted", 9),
        ] {
            let stack = entry.inventory.slots[slot].as_ref().unwrap();
            assert_eq!(
                (stack.id.get(), stack.item.as_str(), stack.count),
                (id, key, count)
            );
            assert!(std::ptr::eq(
                stacks.saved_item(stack.id).unwrap(),
                &entry.saved.items[ordinal]
            ));
        }
        assert!(stacks.saved_item(StackId::new(4).unwrap()).is_none());
    }
}

#[test]
fn container_stacks_refuse_a_bad_last_item_or_binding() {
    let catalog = catalog();
    let contracts = contracts(3);
    let bag = units("Bag");
    let layouts = [shelf(&bag)];
    let prepare = |last,
                   slots,
                   layouts: &[ContainerInventoryBinding<'_>],
                   bindings: &[ContainerItemBinding<'_>]| {
        let bytes = envelope(
            2,
            &[manager(
                2,
                &[
                    struct_element(&[bag_info()]),
                    struct_element(&[inventory_index(1), bag_info(), container_inventory(&[last])]),
                ],
            )],
        );
        let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
        let source = candidate
            .prepare_container_inventories(
                &catalog,
                &layout(),
                &[ContainerCapacity {
                    name: &bag,
                    expected_row: 0,
                    slots,
                }],
            )
            .unwrap();
        source
            .prepare_stacks(&contracts, layouts, bindings)
            .err()
            .map(|e| e.to_string())
    };
    let names = (units("Tool"), units("TOOL"));
    let bindings = || tools(&names.0, &names.1);
    let valid = || slot(1, "Tool", &[(7, 4), (13, -1)]);
    let check = |last, items: &[ContainerItemBinding<'_>]| prepare(last, 3, &layouts, items);
    assert_eq!(check(valid(), &bindings()), None);
    assert_eq!(
        prepare(valid(), 3, &[], &bindings()).as_deref(),
        Some("unbound container inventory")
    );
    assert_eq!(
        prepare(valid(), 4, &layouts, &bindings()).as_deref(),
        Some("container capacity mismatch")
    );
    let mut same_key = bindings();
    same_key[1].item = "counted";
    assert_eq!(
        check(valid(), &same_key).as_deref(),
        Some("duplicate native container binding")
    );
    let mut same_row = bindings();
    same_row[1].name = &names.0;
    same_row[1].expected_row = 1;
    assert_eq!(
        check(valid(), &same_row).as_deref(),
        Some("duplicate saved container row")
    );
    let mut stale = bindings();
    stale[0].expected_row = 0;
    assert_eq!(
        check(valid(), &stale).as_deref(),
        Some("container item row mismatch")
    );
    for (item, error) in [
        (slot(0, "Tool", &[(7, 4)]), "inventory slot refused"),
        (slot(1, "Tool", &[(7, 11)]), "inventory stack count invalid"),
        (
            slot(1, "Tool", &[(7, 4), (13, 0)]),
            "unsupported container item state or quantity",
        ),
        (
            slot(0, "TOOL", &[(7, 1)]),
            "unsupported container item state or quantity",
        ),
    ] {
        assert_eq!(check(item, &bindings()).as_deref(), Some(error));
    }
}

#[test]
fn invalid_last_container_refuses_the_whole_projection() {
    let catalog = catalog();
    let accepts = |last, slots| {
        let data = container_inventory(&[slot(0, "Tool", &[]), last]);
        let bytes = envelope(
            2,
            &[
                container_recorder(CONTAINER_MANAGER, Some(1), &[None]),
                manager(1, &[struct_element(&[bag_info(), data])]),
            ],
        );
        let candidate = DecodedImportCandidate::decode(&bytes[..]).unwrap();
        candidate
            .prepare_container_inventories(
                &catalog,
                &layout(),
                &[ContainerCapacity {
                    name: &units("Bag"),
                    expected_row: 0,
                    slots,
                }],
            )
            .is_ok()
    };
    let with = |extra| {
        struct_element(&[
            name_field("ItemStaticData", "Tool"),
            int_tag("ItemOwnerLookupId", -1),
            int_tag("Location", 2),
            extra,
        ])
    };
    assert!(accepts(slot(2, "Tool", &[]), 3));
    assert!(!accepts(slot(2, "Tool", &[]), 2));
    for (reason, item) in [
        ("case", slot(2, "tool", &[])),
        ("occupied", slot(0, "Tool", &[])),
        (
            "missing owner",
            struct_element(&[name_field("ItemStaticData", "Tool"), int_tag("Location", 2)]),
        ),
        ("duplicate", with(int_tag("Location", 2))),
        (
            "header",
            with(struct_array("AdditionalStats", "OtherStats", &[])),
        ),
        (
            "missing value",
            with(struct_array(
                "DynamicData",
                "InventorySlotDynamicData",
                &[struct_element(&[int_tag("Index", 7)])],
            )),
        ),
    ] {
        assert!(!accepts(item, 3), "{reason}");
    }
}
