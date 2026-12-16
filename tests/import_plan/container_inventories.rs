use super::*;
use character_inventory::{item_types, reopen_store, slot};
use icarus_bevy::import_plan::{ContainerCapacity, ContainerInventoryTypes};

fn layout() -> ContainerInventoryTypes<&'static str> {
    ContainerInventoryTypes {
        inventories: CONTAINER_DATA,
        ..item_types()
    }
}

fn catalog() -> ContentCatalog {
    ContentCatalog::parse(&format!("{BAG_CATALOG}D_ItemsStatic = ['TOOL', 'Tool']\n")).unwrap()
}

fn manager(count: i32, entries: &[Vec<u8>]) -> Vec<u8> {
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
            container_recorder(CONTAINER_MANAGER, Some(1), &[None]),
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
