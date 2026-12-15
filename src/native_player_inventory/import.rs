//! Exact placement of representable saved C026 inventories.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};

use super::{CompiledPlayerInventoryRecipe, handle};
use crate::{
    experimental::{
        prospect_info::{SavedItem, saved_struct_array},
        recorders::SavedPlayerCharacter,
        restore_rules::DynamicItemPropertyKind,
        tagged::{MAX_HEADER_STRING_UNITS, TagProfile, is_name, read_framed_header},
        typed_value::{TypedTree, Value},
    },
    import_candidate::PreparedPlayerRecords,
    import_plan::MAX_CATALOG_REFERENCE_UNITS,
    native_inventory::{
        Budget, CompiledInventoryContractsV1, InitialInventoryItemV1, InitialInventoryItemsV1,
        InventoryDefinitionV1, InventoryInitialTotalsV1, InventoryLiveOwnersV1, InventoryStateV1,
        MAX_INVENTORY_INSTANCES, MAX_INVENTORY_STACKS, prepare_initial_inventory_from,
    },
    native_players::MAX_PLAYERS,
    preservation::PreservedSection,
};

/// Exact element type names for the six struct arrays in a character bag.
/// These come from the caller's layout, never from diagnostic labels.
#[derive(Default)]
pub struct CharacterInventoryTypes<T> {
    pub inventories: T,
    pub slots: T,
    pub dynamic_data: T,
    pub additional_stats: T,
    pub alterations: T,
    pub living_item_slots: T,
}

pub(crate) type InventoryShape = CharacterInventoryTypes<Option<String>>;

impl InventoryShape {
    pub(crate) fn check(&self, types: &CharacterInventoryTypes<&str>) -> Result<()> {
        for (observed, expected) in [
            (&self.inventories, types.inventories),
            (&self.slots, types.slots),
            (&self.dynamic_data, types.dynamic_data),
            (&self.additional_stats, types.additional_stats),
            (&self.alterations, types.alterations),
            (&self.living_item_slots, types.living_item_slots),
        ] {
            ensure!(
                !expected.is_empty()
                    && expected
                        .encode_utf16()
                        .take(MAX_HEADER_STRING_UNITS)
                        .count()
                        < MAX_HEADER_STRING_UNITS
                    && !expected.contains('\0')
                    && observed.as_deref().is_none_or(|name| name == expected),
                "invalid or mismatched character inventory layout"
            );
        }
        Ok(())
    }
}

// Keep at most one element type per field. Repeated arrays must have the
// same shared header type, even if an array has no elements.
pub(crate) fn inventory_shape(tree: &TypedTree) -> Result<InventoryShape> {
    fn fields(tree: &TypedTree, names: &[&str]) -> Result<()> {
        let mut seen = BTreeSet::new();
        for field in &tree.properties {
            ensure!(
                names.iter().any(|name| is_name(&field.name, name))
                    && seen.insert(&field.name)
                    && read_framed_header(&field.header, TagProfile::MemoryArchive522)?.index == 0,
                "unsupported saved inventory field"
            );
        }
        Ok(())
    }
    fn array<'a>(
        tree: &'a TypedTree,
        name: &str,
        observed: &mut Option<String>,
    ) -> Result<&'a [TypedTree]> {
        let Some(property) = tree.get(name) else {
            return Ok(&[]);
        };
        let kind = if let Some(kind) = observed {
            kind
        } else {
            let Value::StructArray { type_name, .. } = &property.value else {
                bail!("expected a character inventory array");
            };
            observed.insert(String::from_utf16(type_name).context("invalid inventory type")?)
        };
        Ok(saved_struct_array(property, name, kind)?.1)
    }
    let mut shape = InventoryShape::default();
    // Staging already checks top-level uniqueness and index zero.
    for inv in array(tree, "SavedInventories", &mut shape.inventories)? {
        fields(inv, &["InventoryID", "Slots"])?;
        for item in array(inv, "Slots", &mut shape.slots)? {
            fields(
                item,
                &[
                    "Location",
                    "ItemOwnerLookupId",
                    "ItemStaticData",
                    "ItemGuid",
                    "DynamicData",
                    "AdditionalStats",
                    "Alterations",
                    "LivingItemSlots",
                ],
            )?;
            for entry in array(item, "DynamicData", &mut shape.dynamic_data)? {
                fields(entry, &["Index", "Value"])?;
            }
            array(item, "AdditionalStats", &mut shape.additional_stats)?;
            array(item, "Alterations", &mut shape.alterations)?;
            array(item, "LivingItemSlots", &mut shape.living_item_slots)?;
        }
    }
    Ok(shape)
}

/// An explicit quantity rule for a single source row.
#[derive(Clone, Copy)]
pub enum SavedQuantity {
    Singleton,
    ItemableStack,
}

impl SavedQuantity {
    fn count(self, item: &SavedItem) -> Result<u32> {
        ensure!(
            item.owner_lookup_id == -1
                && item.guid.is_empty()
                && item.stats.is_empty()
                && item.alterations.is_empty()
                && item.living_slots == 0,
            "unsupported character item state"
        );
        match (self, item.dynamic.as_slice()) {
            (Self::Singleton, []) => Ok(1),
            // Same low byte as the returning character reader (F-1459).
            (Self::ItemableStack, [(index, value)])
                if DynamicItemPropertyKind::from_saved_index(*index)
                    == Some(DynamicItemPropertyKind::ItemableStack)
                    && *value > 0 =>
            {
                Ok(*value as u32)
            }
            _ => bail!("unsupported character item quantity"),
        }
    }
}

/// One-to-one bindings to an independently compiled player recipe.
pub struct CharacterInventoryBindings<'a> {
    pub types: CharacterInventoryTypes<&'a str>,
    /// Saved inventory ID and native inventory key. Slot numbers stay unchanged.
    pub inventories: &'a [(u16, &'a str)],
    /// Exact saved row spelling, native item key and quantity rule.
    pub items: &'a [(&'a [u16], &'a str, SavedQuantity)],
}

/// One character's projection. A standalone conversion starts stack IDs at one.
pub struct PreparedCharacterInventory<'a> {
    pub source: &'a PreservedSection,
    pub recorder_index: usize,
    pub saved: &'a SavedPlayerCharacter,
    pub recipe_id: &'a str,
    pub inventories: Vec<InventoryStateV1>,
    pub initial_totals: InventoryInitialTotalsV1,
}

/// All retained characters in source order. The borrowed bindings and verified
/// source identify the inputs needed to reproduce this in-memory projection.
pub struct PreparedCharacterInventories<'a> {
    source: &'a PreservedSection,
    bindings: &'a CharacterInventoryBindings<'a>,
    recipe_id: &'a str,
    characters: Vec<PreparedCharacterInventory<'a>>,
    next_stack_id: u64,
}

impl PreparedCharacterInventories<'_> {
    pub fn source(&self) -> &PreservedSection {
        self.source
    }

    pub fn bindings(&self) -> &CharacterInventoryBindings<'_> {
        self.bindings
    }

    pub fn recipe_id(&self) -> &str {
        self.recipe_id
    }

    pub fn characters(&self) -> &[PreparedCharacterInventory<'_>] {
        &self.characters
    }

    pub fn next_stack_id(&self) -> u64 {
        self.next_stack_id
    }
}

impl CompiledPlayerInventoryRecipe {
    /// Convert one retained character by original recorder index. Never add
    /// starters, assign an account or change the shared player baseline.
    pub fn prepare_character_inventory<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        recorder_index: usize,
        bindings: &CharacterInventoryBindings<'_>,
    ) -> Result<PreparedCharacterInventory<'a>> {
        let router = CharacterRouter::new(self, bindings)?;
        let budget = Budget::for_characters(&router.contracts, 0)?;
        Ok(router.prepare(players, recorder_index, &budget, 1)?.0)
    }

    /// Keep a separate baseline for every retained recorder and one stack
    /// allocator across all of them. A failure returns no partial results.
    pub fn prepare_character_inventories<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        bindings: &'a CharacterInventoryBindings<'a>,
    ) -> Result<PreparedCharacterInventories<'a>> {
        let count = players.characters().len();
        ensure!(count <= MAX_PLAYERS, "character inventory player limit");
        ensure!(
            count
                .checked_mul(self.recipe().inventories().len())
                .is_some_and(|n| n <= MAX_INVENTORY_INSTANCES),
            "character inventory instance limit"
        );
        // Every source occurrence must become exactly one stack.
        let mut remaining = MAX_INVENTORY_STACKS;
        for (_, saved) in players.characters() {
            for inventory in &saved.inventories {
                remaining = remaining
                    .checked_sub(inventory.items.len())
                    .context("character inventory stack limit")?;
            }
        }
        let router = CharacterRouter::new(self, bindings)?;
        let mut characters = Vec::with_capacity(count);
        let storage = size_of::<PreparedCharacterInventories>()
            + characters.capacity() * size_of::<PreparedCharacterInventory>();
        let mut budget = Budget::for_characters(&router.contracts, storage)?;
        let mut next_stack_id = 1;
        for &(index, _) in players.characters() {
            let (bag, next) = router.prepare(players, index, &budget, next_stack_id)?;
            budget.retain(&bag.inventories, &bag.initial_totals)?;
            next_stack_id = next;
            characters.push(bag);
        }
        Ok(PreparedCharacterInventories {
            source: players.source(),
            bindings,
            recipe_id: self.identity(),
            characters,
            next_stack_id,
        })
    }
}

struct CharacterRouter<'a, 'b> {
    recipe_id: &'a str,
    contracts: CompiledInventoryContractsV1,
    types: &'b CharacterInventoryTypes<&'b str>,
    inventories: BTreeMap<i32, &'a InventoryDefinitionV1>,
    rows: BTreeMap<&'b [u16], (&'b str, SavedQuantity)>,
}

impl<'a, 'b> CharacterRouter<'a, 'b> {
    fn new(
        compiled: &'a CompiledPlayerInventoryRecipe,
        bindings: &'b CharacterInventoryBindings<'b>,
    ) -> Result<Self> {
        let recipe = compiled.recipe();
        InventoryShape::default().check(&bindings.types)?;
        ensure!(
            bindings.inventories.len() <= recipe.inventories().len()
                && bindings.items.len() <= recipe.items().len(),
            "too many character inventory bindings"
        );
        let mut inventories = BTreeMap::new();
        let mut keys = BTreeSet::new();
        for &(id, key) in bindings.inventories {
            let definition = recipe
                .inventories()
                .iter()
                .find(|i| i.key == key)
                .context("unknown character inventory binding")?;
            ensure!(
                inventories.insert(i32::from(id), definition).is_none() && keys.insert(key),
                "duplicate character inventory binding"
            );
        }
        let mut rows = BTreeMap::new();
        keys.clear();
        for &(row, key, quantity) in bindings.items {
            ensure!(
                !row.is_empty()
                    && row.len() <= MAX_CATALOG_REFERENCE_UNITS
                    && !row.contains(&0)
                    && char::decode_utf16(row.iter().copied()).all(|c| c.is_ok())
                    && recipe
                        .items()
                        .binary_search_by(|i| i.key.as_str().cmp(key))
                        .is_ok()
                    && rows.insert(row, (key, quantity)).is_none()
                    && keys.insert(key),
                "invalid character item binding"
            );
        }

        let recipe_id = compiled.identity();
        Ok(Self {
            recipe_id,
            contracts: CompiledInventoryContractsV1::player_bound(
                recipe,
                [1].into_iter(),
                recipe_id,
            )?,
            types: &bindings.types,
            inventories,
            rows,
        })
    }

    fn prepare(
        &self,
        players: &'a PreparedPlayerRecords<'_>,
        recorder_index: usize,
        budget: &Budget,
        start: u64,
    ) -> Result<(PreparedCharacterInventory<'a>, u64)> {
        let saved = players.inventory_character(recorder_index, self.types)?;
        // Reuse one private owner. Each call routes into a fresh empty bag.
        let owner = handle(1);
        let count = saved.inventories.iter().map(|inv| inv.items.len()).sum();
        let mut routing = budget.with_items(count)?;
        let mut items = Vec::with_capacity(count);
        let mut seen = BTreeSet::new();
        for inventory in &saved.inventories {
            let definition = self
                .inventories
                .get(&inventory.id)
                .filter(|_| seen.insert(inventory.id))
                .context("missing or repeated character inventory")?;
            ensure!(
                inventory.items.len() <= usize::from(definition.initial_slots),
                "character inventory exceeds initial capacity"
            );
            for item in &inventory.items {
                let &(key, quantity) = self
                    .rows
                    .get(item.row_name.as_slice())
                    .context("unmapped character item")?;
                let slot = u16::try_from(item.location).context("invalid character slot")?;
                ensure!(
                    slot < definition.initial_slots,
                    "character slot outside inventory"
                );
                routing.add_keys(&definition.key, key)?;
                items.push(InitialInventoryItemV1 {
                    owner: owner.id,
                    inventory: definition.key.clone(),
                    requested_slot: slot,
                    item: key.to_owned(),
                    count: quantity.count(item)?,
                });
            }
        }
        let prepared = prepare_initial_inventory_from(
            &self.contracts,
            &InventoryLiveOwnersV1 {
                owners: vec![owner],
            },
            &InitialInventoryItemsV1 { items },
            routing.bytes(),
            start,
        )?;
        let (mut state, initial_totals, _) = prepared.into_parts();
        let inventories = state
            .owners
            .pop()
            .context("missing character bag")?
            .inventories;
        // A collision or ineligible slot can otherwise succeed as deferred overflow.
        ensure!(
            inventories.iter().all(|i| i.overflow.is_empty()),
            "character slot refused"
        );
        Ok((
            PreparedCharacterInventory {
                source: players.source(),
                recorder_index,
                saved,
                recipe_id: self.recipe_id,
                inventories,
                initial_totals,
            },
            state.next_stack_id,
        ))
    }
}
