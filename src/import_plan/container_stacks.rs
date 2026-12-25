//! Owner-free conversion of checked C016 positions. A class selects an
//! authored inventory layout only. No actor, player or attachment is inferred.
use anyhow::{Context, Result, ensure};

use super::{
    PreparedContainerInventories, PreparedContainerInventory, PreparedContainerItem,
    RecorderRowScope, container_inventories::row,
};
use crate::{
    native_inventory::{
        Budget, CompiledInventoryContractsV1, ExactSlot, InventoryInitialTotalsV1,
        InventoryStateV1, MAX_INVENTORY_INSTANCES, MAX_INVENTORY_STACKS, StackId,
    },
    native_player_inventory::{PreparedCharacterInventories, SavedQuantity},
};

/// An exact D_InventoryInfo row and its authored inventory definition.
#[derive(Clone, Copy)]
pub struct ContainerInventoryBinding<'a> {
    pub name: &'a [u16],
    pub expected_row: u8,
    pub native_class: &'a str,
    pub inventory: &'a str,
}

/// An exact D_ItemsStatic row and its independently supplied counting rule.
pub struct ContainerItemBinding<'a> {
    pub name: &'a [u16],
    pub expected_row: u16,
    pub item: &'a str,
    pub quantity: SavedQuantity,
}

pub(super) struct ContainerReplay<'a> {
    pub bags: &'a PreparedCharacterInventories<'a>,
    pub associations: Option<&'a mut usize>,
    pub zero_quantities: Option<&'a mut usize>,
    pub issues: Option<&'a mut super::IssueCollector>,
}

/// One occupied position in saved order. The class selects a layout only.
pub struct PreparedContainerSlots<'a> {
    pub recorder_index: usize,
    pub container_ordinal: usize,
    pub saved: &'a PreparedContainerInventory,
    pub native_class: &'a str,
    pub inventory: InventoryStateV1,
    pub initial_totals: InventoryInitialTotalsV1,
}

/// Immutable, in manager and saved array order. IDs are local to this batch.
pub struct PreparedContainerStacks<'a> {
    source: &'a PreparedContainerInventories<'a>,
    contract_id: &'a str,
    first_stack_id: u64,
    containers: Vec<PreparedContainerSlots<'a>>,
    items: Vec<&'a PreparedContainerItem>,
}

impl<'a> PreparedContainerStacks<'a> {
    pub(super) fn move_stack(
        &mut self,
        contracts: &CompiledInventoryContractsV1,
        step: super::InventoryMove,
    ) -> Result<()> {
        ensure!(
            contracts.identity() == self.contract_id,
            "different container contract"
        );
        let entry = self
            .containers
            .iter_mut()
            .find(|c| {
                c.recorder_index == usize::from(step.recorder_index) && step.matches(&c.inventory)
            })
            .context("missing container stack")?;
        let class = contracts
            .definition()
            .classes
            .iter()
            .find(|c| c.native_class == entry.native_class)
            .context("missing container class")?;
        step.apply(&mut entry.inventory, None, &class.inventories, None)
    }

    pub fn source(&self) -> &'a PreparedContainerInventories<'a> {
        self.source
    }

    pub fn contract_id(&self) -> &'a str {
        self.contract_id
    }

    pub fn containers(&self) -> &[PreparedContainerSlots<'a>] {
        &self.containers
    }

    pub fn saved_item(&self, id: StackId) -> Option<&'a PreparedContainerItem> {
        let index = usize::try_from(id.get().checked_sub(self.first_stack_id)?).ok()?;
        self.items.get(index).copied()
    }

    pub fn next_stack_id(&self) -> u64 {
        self.first_stack_id + self.items.len() as u64
    }
}

// Both directions must be unambiguous. Keep the two small binding tables
// sorted by saved row for lookup, with no allocation by sparse row number.
fn order<R: Ord, K: Ord, V>(entries: &mut [(R, V)], key: impl Fn(&V) -> K) -> Result<()> {
    entries.sort_unstable_by_key(|e| key(&e.1));
    ensure!(
        entries.windows(2).all(|p| key(&p[0].1) != key(&p[1].1)),
        "duplicate native container binding"
    );
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    ensure!(
        entries.windows(2).all(|p| p[0].0 != p[1].0),
        "duplicate saved container row"
    );
    Ok(())
}

impl PreparedContainerInventories<'_> {
    /// Place all saved items in their original slots. Both sets of declarations
    /// must match the exact ordered rows used in preparation (F-1442, F-1483).
    pub fn prepare_stacks<'a>(
        &'a self,
        contracts: &'a CompiledInventoryContractsV1,
        inventories: &[ContainerInventoryBinding<'_>],
        items: &[ContainerItemBinding<'_>],
    ) -> Result<PreparedContainerStacks<'a>> {
        self.prepare_stacks_after(
            contracts,
            inventories.iter().map(|&binding| (binding, None)),
            items,
            None,
            &mut Self::stack_budget(contracts)?,
        )
    }

    pub(super) fn stack_budget(contracts: &CompiledInventoryContractsV1) -> Result<Budget> {
        Budget::for_import(contracts, size_of::<PreparedContainerStacks>())
    }

    pub(super) fn prepare_stacks_after<'a, 'b>(
        &'a self,
        contracts: &'a CompiledInventoryContractsV1,
        inventories: impl ExactSizeIterator<Item = (ContainerInventoryBinding<'b>, Option<u16>)>,
        items: &[ContainerItemBinding<'_>],
        replay: Option<ContainerReplay<'_>>,
        budget: &mut Budget,
    ) -> Result<PreparedContainerStacks<'a>> {
        let (first_stack_id, prior_count) = replay.as_ref().map_or((1, 0usize), |r| {
            let bags = r.bags;
            (
                bags.next_stack_id(),
                bags.characters()
                    .iter()
                    .map(|bag| bag.inventories.len())
                    .sum(),
            )
        });
        let definition = contracts.definition();
        ensure!(
            inventories.len() <= 256 && items.len() <= definition.items.len(),
            "too many container bindings"
        );
        let mut layouts = budget.import_buffer(inventories.len())?;
        for (binding, capacity) in inventories {
            ensure!(
                row(
                    self.catalog(),
                    RecorderRowScope::InventoryInfo,
                    binding.name
                )? == usize::from(binding.expected_row),
                "container inventory row mismatch"
            );
            let class = definition
                .classes
                .binary_search_by(|c| c.native_class.as_str().cmp(binding.native_class))
                .ok()
                .context("unknown container class")?;
            let layout = definition.classes[class]
                .inventories
                .binary_search_by(|i| i.key.as_str().cmp(binding.inventory))
                .ok()
                .context("unknown container inventory")?;
            // Replay declares a capacity even for rows absent from the save.
            if let Some(slots) = capacity {
                ensure!(
                    definition.classes[class].inventories[layout].initial_slots == slots,
                    "container capacity mismatch"
                );
            }
            layouts.push((binding.expected_row, (class, layout)));
        }
        order(&mut layouts, |key| *key)?;
        let mut rows = budget.import_buffer(items.len())?;
        for binding in items {
            ensure!(
                row(
                    self.catalog(),
                    RecorderRowScope::ContainerSlot,
                    binding.name
                )? == usize::from(binding.expected_row),
                "container item row mismatch"
            );
            let item = definition
                .items
                .binary_search_by(|i| i.key.as_str().cmp(binding.item))
                .ok()
                .context("unknown container item")?;
            rows.push((binding.expected_row, (item, binding.quantity)));
        }
        order(&mut rows, |key| key.0)?;

        // Count occupied entries only. A manager can declare i32::MAX positions.
        let prior_stacks = usize::try_from(first_stack_id - 1)?;
        let mut count = prior_count;
        let mut stacks = prior_stacks;
        for manager in self.managers() {
            count = count
                .checked_add(manager.containers.len())
                .filter(|&n| n <= MAX_INVENTORY_INSTANCES)
                .context("container inventory limit")?;
            for entry in &manager.containers {
                stacks = stacks
                    .checked_add(entry.items.len())
                    .filter(|&n| n <= MAX_INVENTORY_STACKS)
                    .context("container stack limit")?;
            }
        }
        let resolve = |item: &PreparedContainerItem| -> Result<_> {
            let i = rows
                .binary_search_by_key(&item.item_row, |r| r.0)
                .ok()
                .context("unbound container item")?;
            Ok(rows[i].1)
        };
        let preserve_zero = replay.as_ref().is_some_and(|r| r.zero_quantities.is_some());
        let invalid_quantities = || {
            // Replay already required a capacity for each layout. A late
            // missing item binding discards all provisional issues.
            let mut invalid = super::IssueCollector::default();
            for manager in self.managers() {
                for entry in &manager.containers {
                    for item in &entry.items {
                        let (index, rule) = resolve(item).ok()?;
                        let limit = definition.items[index].stack_limit;
                        if !rule
                            .quantity_only(&item.saved, preserve_zero)
                            .is_ok_and(|n| n <= limit)
                        {
                            invalid.push(
                                Some(manager.recorder_index),
                                "container.item.quantity",
                                super::ImportIssueCategory::UnsupportedContainerItem,
                            );
                        }
                    }
                }
            }
            Some(invalid)
        };
        let (mut associations, mut zero_quantities, mut issues) = replay
            .map(|r| (r.associations, r.zero_quantities, r.issues))
            .unwrap_or_default();
        let mut containers = budget.import_buffer(count - prior_count)?;
        let mut sources = budget.import_buffer(stacks - prior_stacks)?;
        for manager in self.managers() {
            for (container_ordinal, saved) in manager.containers.iter().enumerate() {
                let index = layouts
                    .binary_search_by_key(&saved.info_row, |r| r.0)
                    .ok()
                    .context("unbound container inventory")?;
                let (class, layout) = layouts[index].1;
                let template = &definition.classes[class];
                let recipe = &template.inventories[layout];
                ensure!(
                    recipe.initial_slots == saved.capacity,
                    "container capacity mismatch"
                );
                let first_id = first_stack_id + sources.len() as u64;
                let entries = saved
                    .items
                    .iter()
                    .map(|item| -> Result<_> {
                        let (item_index, quantity) = resolve(item)?;
                        let slot = usize::try_from(item.saved.location)?;
                        let count = quantity.container_count(
                            &item.saved,
                            associations.as_deref_mut(),
                            preserve_zero,
                        )?;
                        if count == 0 {
                            // Preparation already checked slot bounds and uniqueness.
                            // Keep this occupied slot only on the saved item (F-1520).
                            ensure!(
                                crate::native_inventory::eligible(
                                    recipe,
                                    slot,
                                    &definition.items[item_index].key
                                ),
                                "inventory slot refused"
                            );
                            *zero_quantities
                                .as_deref_mut()
                                .context("unexpected zero quantity")? += 1;
                            return Ok(None);
                        }
                        sources.push(item);
                        Ok(Some(ExactSlot {
                            slot,
                            item_index,
                            count,
                        }))
                    })
                    .filter_map(Result::transpose);
                let (inventory, initial_totals) = contracts
                    .prepare_exact_slots(recipe, budget, first_id, entries)
                    .inspect_err(|_| {
                        if let Some(issues) = issues.take()
                            && let Some(invalid) = invalid_quantities()
                        {
                            *issues = invalid;
                        }
                    })?;
                containers.push(PreparedContainerSlots {
                    recorder_index: manager.recorder_index,
                    container_ordinal,
                    saved,
                    native_class: &template.native_class,
                    inventory,
                    initial_totals,
                });
            }
        }
        Ok(PreparedContainerStacks {
            source: self,
            contract_id: contracts.identity(),
            first_stack_id,
            containers,
            items: sources,
        })
    }
}
