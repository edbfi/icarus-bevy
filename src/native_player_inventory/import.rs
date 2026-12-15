//! Exact placement of the representable subset of one saved C026 inventory set.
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
        CompiledInventoryContractsV1, InitialInventoryItemV1, InitialInventoryItemsV1,
        InventoryInitialTotalsV1, InventoryLiveOwnersV1, InventoryStateV1,
        prepare_initial_inventory,
    },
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

/// A source-bound projection. Stack IDs and totals are local to this character.
pub struct PreparedCharacterInventory<'a> {
    pub source: &'a PreservedSection,
    pub recorder_index: usize,
    pub saved: &'a SavedPlayerCharacter,
    pub recipe_id: &'a str,
    pub inventories: Vec<InventoryStateV1>,
    pub initial_totals: InventoryInitialTotalsV1,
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
        let saved = players.inventory_character(recorder_index, &bindings.types)?;
        let recipe = self.recipe();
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

        // Use the existing single-owner router. The temporary owner never
        // leaves this call. Bound expansion by the compiled slot counts.
        let owner = handle(1);
        let mut items = Vec::new();
        for inventory in &saved.inventories {
            let definition = inventories
                .remove(&inventory.id)
                .context("missing or repeated character inventory")?;
            ensure!(
                inventory.items.len() <= usize::from(definition.initial_slots),
                "character inventory exceeds initial capacity"
            );
            for item in &inventory.items {
                let &(key, quantity) = rows
                    .get(item.row_name.as_slice())
                    .context("unmapped character item")?;
                let slot = u16::try_from(item.location).context("invalid character slot")?;
                ensure!(
                    slot < definition.initial_slots,
                    "character slot outside inventory"
                );
                items.push(InitialInventoryItemV1 {
                    owner: owner.id,
                    inventory: definition.key.clone(),
                    requested_slot: slot,
                    item: key.to_owned(),
                    count: quantity.count(item)?,
                });
            }
        }
        let contracts =
            CompiledInventoryContractsV1::player_bound(recipe, [1].into_iter(), self.identity())?;
        let prepared = prepare_initial_inventory(
            &contracts,
            &InventoryLiveOwnersV1 {
                owners: vec![owner],
            },
            &InitialInventoryItemsV1 { items },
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
        Ok(PreparedCharacterInventory {
            source: players.source(),
            recorder_index,
            saved,
            recipe_id: self.identity(),
            inventories,
            initial_totals,
        })
    }
}
