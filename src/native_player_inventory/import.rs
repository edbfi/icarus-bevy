//! Exact placement of representable saved C026 inventories.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};

use super::{CompiledPlayerInventoryRecipe, PlayerInventoryOwnerV1, handle};
use crate::import_plan::{PreparedContainerInventories, PreparedContainerInventory};
use crate::{
    experimental::{
        prospect_info::{SavedInventoryContainer, SavedItem, saved_struct_array},
        recorders::SavedPlayerCharacter,
        restore_rules::DynamicItemPropertyKind,
        tagged::{MAX_HEADER_STRING_UNITS, TagProfile, is_name, read_framed_header},
        typed_value::{TypedTree, Value},
    },
    import_candidate::{PlayerAssignment, PreparedPlayerCheckpoints, PreparedPlayerRecords},
    import_plan::{
        CharacterContainerLink, CharacterContainerTarget, ContentCatalog,
        MAX_CATALOG_REFERENCE_UNITS, PreparedCharacterContainerLinks, valid_inventory_name,
    },
    native_inventory::{
        Budget, CompiledInventoryContractsV1, InitialInventoryItemV1, InitialInventoryItemsV1,
        InventoryDefinitionV1, InventoryInitialTotalsV1, InventoryLiveOwnersV1, InventoryStateV1,
        MAX_INVENTORY_INSTANCES, MAX_INVENTORY_STACKS, StackId, prepare_initial_inventory_from,
    },
    native_players::{MAX_PLAYERS, PlayerKey},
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

fn inventory_array<'a>(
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
            bail!("expected a saved inventory array");
        };
        observed.insert(String::from_utf16(type_name).context("invalid inventory type")?)
    };
    Ok(saved_struct_array(property, name, kind)?.1)
}

// Keep at most one element type per field. Repeated arrays must have the
// same shared header type, even if an array has no elements.
pub(crate) fn inventory_shape(tree: &TypedTree) -> Result<InventoryShape> {
    let mut shape = InventoryShape::default();
    // Staging already checks top-level uniqueness and index zero.
    for inv in inventory_array(tree, "SavedInventories", &mut shape.inventories)? {
        // The general reader fills an absent integer with zero. Require
        // the field itself before accepting zero alongside an opaque GUID.
        for item in shape.observe_inventory(inv)? {
            ensure!(
                item.get("ItemOwnerLookupId").is_some(),
                "missing character item owner field"
            );
        }
    }
    Ok(shape)
}

impl InventoryShape {
    pub(crate) fn check_fields(tree: &TypedTree, names: &[&str]) -> Result<()> {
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

    pub(crate) fn observe_inventory<'a>(&mut self, inv: &'a TypedTree) -> Result<&'a [TypedTree]> {
        Self::check_fields(inv, &["InventoryID", "Slots"])?;
        let slots = inventory_array(inv, "Slots", &mut self.slots)?;
        for item in slots {
            Self::check_fields(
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
            // These entries have no implicit fields in the conversion. The
            // general reader otherwise fills absent integers and strings.
            for (name, observed, names) in [
                (
                    "DynamicData",
                    &mut self.dynamic_data,
                    &["Index", "Value"][..],
                ),
                (
                    "AdditionalStats",
                    &mut self.additional_stats,
                    &["Index", "Name", "Value"],
                ),
                ("Alterations", &mut self.alterations, &["Name"]),
            ] {
                for entry in inventory_array(item, name, observed)? {
                    ensure!(
                        entry.properties.len() == names.len(),
                        "incomplete saved item entry"
                    );
                    Self::check_fields(entry, names)?;
                }
            }
            inventory_array(item, "LivingItemSlots", &mut self.living_item_slots)?;
        }
        Ok(slots)
    }
}

/// An explicit quantity rule for a single source row.
#[derive(Clone, Copy)]
pub enum SavedQuantity {
    Singleton,
    ItemableStack,
}

/// Only offline replay can opt in. Each enabled count starts at zero.
#[derive(Default)]
pub(crate) struct UnresolvedItems {
    pub associations: Option<usize>,
    pub owners: Option<usize>,
}

enum ItemState<'a> {
    Plain,
    Saved(Option<&'a mut usize>),
    WithContainerLink(CharacterContainerTarget, &'a mut UnresolvedItems),
}

struct LinkCursor<'a> {
    entries: std::slice::Iter<'a, CharacterContainerLink>,
    unresolved: &'a mut UnresolvedItems,
}

impl SavedQuantity {
    fn record_count(
        count: &mut Option<u32>,
        index: i32,
        value: i32,
        preserve_zero: bool,
    ) -> Result<()> {
        ensure!(
            count.is_none() && (value > 0 || (preserve_zero && (index, value) == (7, 0))),
            "invalid character stack count"
        );
        *count = Some(value as u32);
        Ok(())
    }

    fn units(self, count: Option<u32>) -> Result<u32> {
        match (self, count) {
            (Self::Singleton, None) => Ok(1),
            (Self::ItemableStack, Some(n)) => Ok(n),
            _ => bail!("unsupported character item quantity"),
        }
    }

    /// Check the row's quantity rule independently of links and ownership.
    pub(crate) fn quantity_only(self, item: &SavedItem, preserve_zero: bool) -> Result<u32> {
        use DynamicItemPropertyKind as Kind;
        let mut count = None;
        for &(index, value) in &item.dynamic {
            if matches!(Kind::from_saved_index(index), Some(Kind::ItemableStack)) {
                Self::record_count(&mut count, index, value, preserve_zero)?;
            }
        }
        self.units(count)
    }

    pub(crate) fn container_count(
        self,
        item: &SavedItem,
        associations: Option<&mut usize>,
        preserve_zero: bool,
    ) -> Result<u32> {
        self.count(item, ItemState::Saved(associations), preserve_zero)
            .map_err(|_| anyhow::anyhow!("unsupported container item state or quantity"))
    }

    fn count(self, item: &SavedItem, mut state: ItemState<'_>, preserve_zero: bool) -> Result<u32> {
        use DynamicItemPropertyKind as Kind;

        let keep_state = !matches!(state, ItemState::Plain);
        ensure!(item.living_slots == 0, "unsupported character item state");
        if item.owner_lookup_id != -1 || !item.guid.is_empty() {
            let ItemState::WithContainerLink(_, unresolved) = &mut state else {
                bail!("unsupported character item state");
            };
            ensure!(
                item.owner_lookup_id != -1 && valid_inventory_name(&item.guid),
                "incomplete character item ownership"
            );
            *unresolved
                .owners
                .as_mut()
                .context("unsupported character item state")? += 1;
        }
        if keep_state {
            ensure!(
                item.stats
                    .iter()
                    .all(|(index, name, _)| *index == -1 && valid_inventory_name(name))
                    && item
                        .alterations
                        .iter()
                        .all(|name| valid_inventory_name(name)),
                "unsupported character item metadata"
            );
        } else {
            ensure!(
                item.stats.is_empty() && item.alterations.is_empty(),
                "unsupported character item state"
            );
        }
        let mut count = None;
        let mut selector = None;
        let mut association = match &mut state {
            ItemState::WithContainerLink(_, unresolved) => unresolved.associations.as_mut(),
            ItemState::Saved(counter) => counter.as_deref_mut(),
            ItemState::Plain => None,
        };
        let mut properties = item.dynamic.iter();
        while let Some(&(index, value)) = properties.next() {
            // Interpret the low byte (F-1459), retaining the original signed
            // pair on the item. Container selectors must be literal and unique.
            match Kind::from_saved_index(index).context("unknown character item property")? {
                Kind::ItemableStack => Self::record_count(&mut count, index, value, preserve_zero)?,
                Kind::InventoryContainerLinkedInventoryId
                    if keep_state && index == 13 && selector.is_none() =>
                {
                    selector = Some(value)
                }
                // F-1479 (3.0.39) does not establish a meaning for zero.
                // Keep one literal, consecutive pair on the original SavedItem.
                Kind::AssociatedItemInventoryId if index == 0 => {
                    let total = association
                        .take()
                        .context("unresolved character item link")?;
                    ensure!(
                        matches!(properties.next(), Some((1, _))),
                        "incomplete character item association"
                    );
                    *total += 1;
                }
                Kind::AssociatedItemInventoryId
                | Kind::AssociatedItemInventorySlot
                | Kind::InventoryContainerLinkedInventoryId => {
                    bail!("unresolved character item link")
                }
                _ => ensure!(keep_state, "unsupported character item state"),
            }
        }
        use CharacterContainerTarget::{ExplicitNoLink, Linked, Omitted};
        let resolved = match state {
            ItemState::WithContainerLink(Omitted, _) => selector.is_none(),
            ItemState::WithContainerLink(ExplicitNoLink, _) => selector == Some(-1),
            ItemState::WithContainerLink(
                Linked {
                    inventory_index, ..
                },
                _,
            ) => selector == Some(inventory_index),
            ItemState::Plain | ItemState::Saved(_) => matches!(selector, None | Some(-1)),
        };
        ensure!(resolved, "unresolved character item link");
        self.units(count)
    }
}

/// One-to-one bindings to an independently compiled player recipe.
pub struct CharacterInventoryBindings<'a> {
    pub types: CharacterInventoryTypes<&'a str>,
    /// Saved inventory ID and native inventory key. Slot numbers stay unchanged.
    pub inventories: &'a [(u16, &'a str)],
    /// Row spelling, native item key and quantity rule. Spelling is exact
    /// unless the caller explicitly selects ordered catalog rows.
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

    /// Bind all retained bags to the fresh player IDs from the same preserved
    /// section (F-1474, F-1497). Saved character identities can repeat.
    pub fn assign_to<'a>(
        &'a self,
        players: &PreparedPlayerCheckpoints<'a>,
    ) -> Result<AssignedPlayerBags<'a>> {
        let assignments = players.assignments();
        ensure!(
            std::ptr::eq(self.source, players.source())
                && self.characters.len() == assignments.len()
                && self
                    .characters
                    .iter()
                    .zip(assignments)
                    .all(|(bag, assignment)| bag.recorder_index == assignment.recorder_index),
            "character bag assignment source mismatch"
        );
        // Check the source-order ID invariant against the actual records,
        // which are stored in key order. Validated IDs are unique.
        let assigned = AssignedPlayerBags {
            assignments,
            bags: &self.characters,
        };
        let snapshot = players.snapshot();
        ensure!(
            snapshot.len() == assignments.len()
                && snapshot
                    .records
                    .iter()
                    .all(|record| assigned.lookup(record.key, record.id).is_some()),
            "character bag assignment identity mismatch"
        );
        Ok(assigned)
    }
}

/// Offline view of the prepared slots and initial per-character totals,
/// including empty bags. Slots reflect any replayed moves. This grants no
/// account authority and issues no starter items.
pub struct AssignedPlayerBags<'a> {
    assignments: &'a [PlayerAssignment],
    bags: &'a [PreparedCharacterInventory<'a>],
}

impl<'a> AssignedPlayerBags<'a> {
    /// Both the key and owner must belong to this fresh player batch.
    pub fn bag(
        &self,
        key: PlayerKey,
        owner: PlayerInventoryOwnerV1,
    ) -> Option<&'a PreparedCharacterInventory<'a>> {
        if owner.incarnation != 1 {
            return None;
        }
        self.lookup(key, owner.player_id)
    }

    fn lookup(&self, key: PlayerKey, id: u64) -> Option<&'a PreparedCharacterInventory<'a>> {
        let index = usize::try_from(id.checked_sub(1)?).ok()?;
        if self.assignments.get(index)?.key != key {
            return None;
        }
        self.bags.get(index)
    }
}

/// Native bags and the ordered, unmodified item data for every initial
/// stack. IDs are local to this preparation, including after replay.
pub struct PreparedCharacterStacks<'a> {
    bags: PreparedCharacterInventories<'a>,
    items: Vec<&'a SavedItem>,
}

impl PreparedCharacterStacks<'_> {
    pub fn bags(&self) -> &PreparedCharacterInventories<'_> {
        &self.bags
    }

    pub fn saved_item(&self, id: StackId) -> Option<&SavedItem> {
        self.items.get(stack_index(id)?).copied()
    }
}

fn stack_index(id: StackId) -> Option<usize> {
    usize::try_from(id.get().checked_sub(1)?).ok()
}

/// Stack IDs and saved container references are local to this batch.
/// Container contents remain saved records, outside the native bag totals.
pub struct PreparedLinkedCharacterStacks<'a> {
    stacks: PreparedCharacterStacks<'a>,
    links: &'a PreparedCharacterContainerLinks<'a>,
}

impl PreparedLinkedCharacterStacks<'_> {
    pub fn stacks(&self) -> &PreparedCharacterStacks<'_> {
        &self.stacks
    }

    /// Includes omitted selectors and explicit no-link entries.
    pub fn container_link(&self, id: StackId) -> Option<&CharacterContainerLink> {
        self.links.items().get(stack_index(id)?)
    }

    /// Use the saved array ordinal, independent of the sparse inventory index.
    pub fn saved_container(&self, id: StackId) -> Option<&SavedInventoryContainer> {
        let CharacterContainerTarget::Linked {
            container_ordinal, ..
        } = self.container_link(id)?.target
        else {
            return None;
        };
        self.links.manager()?.containers.get(container_ordinal)
    }
}

/// Saved stacks bound to the first matching C026 rows in one ordered catalog.
pub struct PreparedCatalogCharacterStacks<'a> {
    stacks: PreparedCharacterStacks<'a>,
    catalog: &'a ContentCatalog,
    expected_indices: &'a [u16],
}

impl PreparedCatalogCharacterStacks<'_> {
    pub fn stacks(&self) -> &PreparedCharacterStacks<'_> {
        &self.stacks
    }

    /// The expected row for each item declaration in the original bindings.
    pub fn expected_indices(&self) -> &[u16] {
        self.expected_indices
    }

    pub fn row_index(&self, id: StackId) -> Option<u16> {
        self.catalog
            .character_item_index(&self.stacks.saved_item(id)?.row_name)
    }
}

/// Character stacks and checked container rows from one preserved source.
/// Stack IDs belong to this projection. Contents stay in their saved containers.
pub struct PreparedCatalogLinkedCharacterStacks<'a> {
    characters: PreparedCatalogCharacterStacks<'a>,
    links: &'a [CharacterContainerLink],
    containers: &'a PreparedContainerInventories<'a>,
}

/// One successful transfer. All character bags have the same
/// sorted recipe keys, including items with zero initial quantity.
#[derive(Clone, Copy)]
pub(crate) struct AssignedTransfer {
    pub sender: std::num::NonZeroU16,
    pub recipient: std::num::NonZeroU16,
    pub item_index: usize,
    pub count: u32,
}

impl PreparedCatalogLinkedCharacterStacks<'_> {
    pub(crate) fn move_stack(
        &mut self,
        recipe: &CompiledPlayerInventoryRecipe,
        players: Option<&PreparedPlayerCheckpoints<'_>>,
        step: crate::import_plan::InventoryMove,
        split_id: Option<StackId>,
    ) -> Result<Option<AssignedTransfer>> {
        let bags = &mut self.characters.stacks.bags;
        ensure!(
            recipe.identity() == bags.recipe_id,
            "different player recipe"
        );
        let holder = bags
            .characters
            .iter()
            .position(|bag| bag.recorder_index == usize::from(step.recorder_index))
            .context("missing character bag")?;
        let bag = &mut bags.characters[holder];
        let source = bag
            .inventories
            .iter()
            .position(|inv| step.matches(inv))
            .context("missing character stack")?;
        let layouts = recipe.recipe().inventories();
        let Some(target) = step.assigned else {
            step.apply(&mut bag.inventories[source], None, layouts, split_id)?;
            return Ok(None);
        };
        // Source-order IDs are checked against the actual snapshot by
        // assign_to before any move history or projection is accepted.
        let index = usize::from(target.player_id.get() - 1);
        ensure!(
            players
                .and_then(|p| p.assignments().get(index))
                .is_some_and(|a| a.recorder_index == bag.recorder_index),
            "inventory move player mismatch"
        );
        let recipient = usize::from(target.to_player_id.unwrap_or(target.player_id).get() - 1);
        let receiving = bags
            .characters
            .get(recipient)
            .context("missing recipient bag")?;
        // The recipe also creates empty inventories absent from this save.
        // Only a saved inventory inside the catalog can receive a stack.
        ensure!(
            usize::from(target.inventory_id) < self.characters.catalog.inventory_id_limit()
                && receiving
                    .saved
                    .inventories
                    .iter()
                    .any(|i| i.id == i32::from(target.inventory_id)),
            "missing saved destination inventory"
        );
        let key = bags
            .bindings
            .inventories
            .iter()
            .find(|(id, _)| *id == target.inventory_id)
            .context("missing destination binding")?
            .1;
        let destination = receiving
            .inventories
            .iter()
            .position(|inv| inv.key == key)
            .context("missing destination inventory")?;
        if let Some(to_player) = target.to_player_id {
            let [from, to] = bags
                .characters
                .get_disjoint_mut([holder, recipient])
                .context("expected different players")?;
            let destination = &mut to.inventories[destination];
            step.apply(
                &mut from.inventories[source],
                Some(destination),
                layouts,
                split_id,
            )?;
            let stack = destination.slots[usize::from(step.to_slot)]
                .as_ref()
                .context("missing transferred stack")?;
            let item_index = from
                .initial_totals
                .items
                .binary_search_by(|row| row.item.cmp(&stack.item))
                .ok()
                .context("missing transferred item")?;
            return Ok(Some(AssignedTransfer {
                sender: target.player_id,
                recipient: to_player,
                item_index,
                count: stack.count,
            }));
        }
        let [from, to] = bags.characters[holder]
            .inventories
            .get_disjoint_mut([source, destination])
            .context("expected different inventories")?;
        step.apply(from, Some(to), layouts, split_id)?;
        Ok(None)
    }

    pub fn characters(&self) -> &PreparedCatalogCharacterStacks<'_> {
        &self.characters
    }

    /// Includes omitted selectors and explicit no-link entries.
    pub fn container_link(&self, id: StackId) -> Option<&CharacterContainerLink> {
        self.links.get(stack_index(id)?)
    }

    pub fn container(&self, id: StackId) -> Option<&PreparedContainerInventory> {
        self.target(self.container_link(id)?.target)
    }

    fn target(&self, target: CharacterContainerTarget) -> Option<&PreparedContainerInventory> {
        let CharacterContainerTarget::Linked {
            manager_index,
            inventory_index,
            container_ordinal,
        } = target
        else {
            return None;
        };
        let [manager] = self.containers.managers() else {
            return None;
        };
        let entry = manager.containers.get(container_ordinal)?;
        (manager.recorder_index == manager_index && entry.index == inventory_index).then_some(entry)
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
        let router = CharacterRouter::new(self, bindings, None)?;
        let budget = Budget::for_import(&router.contracts, 0)?;
        Ok(router
            .prepare(players, recorder_index, &budget, 1, None, None)?
            .0)
    }

    /// Keep a separate baseline for every retained recorder and one stack
    /// allocator across all of them. A failure returns no partial results.
    pub fn prepare_character_inventories<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        bindings: &'a CharacterInventoryBindings<'a>,
    ) -> Result<PreparedCharacterInventories<'a>> {
        Ok(self
            .prepare_batch(players, bindings, None, None, None, Budget::default())?
            .0)
    }

    /// Also preserve per-stack properties, named stats and alterations.
    /// The plain bag APIs continue to refuse items that need this data.
    pub fn prepare_character_stacks<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        bindings: &'a CharacterInventoryBindings<'a>,
    ) -> Result<PreparedCharacterStacks<'a>> {
        let mut items = Vec::new();
        let (bags, _) = self.prepare_batch(
            players,
            bindings,
            Some(&mut items),
            None,
            None,
            Budget::default(),
        )?;
        Ok(PreparedCharacterStacks { bags, items })
    }

    /// As in prepare_character_stacks, but pin each item declaration to its
    /// expected D_ItemsStatic index in bindings.items order (F-1481).
    pub fn prepare_catalog_character_stacks<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        bindings: &'a CharacterInventoryBindings<'a>,
        catalog: &'a ContentCatalog,
        expected_indices: &'a [u16],
    ) -> Result<PreparedCatalogCharacterStacks<'a>> {
        catalog.require_character_item_table()?;
        let mut items = Vec::new();
        let (bags, _) = self.prepare_batch(
            players,
            bindings,
            Some(&mut items),
            None,
            Some((catalog, expected_indices)),
            Budget::default(),
        )?;
        Ok(PreparedCatalogCharacterStacks {
            stacks: PreparedCharacterStacks { bags, items },
            catalog,
            expected_indices,
        })
    }

    /// Keep a verified saved C016 target for each linked stack (F-1477).
    /// Both preparations must borrow the very same preserved section.
    pub fn prepare_linked_character_stacks<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        links: &'a PreparedCharacterContainerLinks<'_>,
        bindings: &'a CharacterInventoryBindings<'a>,
    ) -> Result<PreparedLinkedCharacterStacks<'a>> {
        ensure!(
            std::ptr::eq(players.source(), links.source().preserved()),
            "different character inventory sources"
        );
        let mut items = Vec::new();
        let (bags, _) = self.prepare_batch(
            players,
            bindings,
            Some(&mut items),
            Some(LinkCursor {
                entries: links.items().iter(),
                unresolved: &mut UnresolvedItems::default(),
            }),
            None,
            Budget::default(),
        )?;
        Ok(PreparedLinkedCharacterStacks {
            stacks: PreparedCharacterStacks { bags, items },
            links,
        })
    }

    /// Resolve character rows against the catalog that qualified the C016
    /// containers, keeping the distinct lookup rules (F-1442). Each linked
    /// stack must reach the same saved position.
    pub fn prepare_catalog_linked_character_stacks<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        links: &'a PreparedCharacterContainerLinks<'_>,
        containers: &'a PreparedContainerInventories<'_>,
        bindings: &'a CharacterInventoryBindings<'a>,
        expected_indices: &'a [u16],
    ) -> Result<PreparedCatalogLinkedCharacterStacks<'a>> {
        Ok(self
            .prepare_linked_with_budget(
                players,
                links,
                containers,
                (bindings, expected_indices),
                &mut UnresolvedItems::default(),
                Budget::default(),
            )?
            .0)
    }

    pub(crate) fn charge_replay_recipe(&self, budget: &mut Budget) -> Result<()> {
        budget.retain_recipe(&self.recipe, &self.identity, &self.baseline)
    }

    /// Carry the retained graph into C016 placement during joint replay.
    pub(crate) fn prepare_linked_with_budget<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        links: &'a PreparedCharacterContainerLinks<'_>,
        containers: &'a PreparedContainerInventories<'_>,
        (bindings, expected_indices): (&'a CharacterInventoryBindings<'a>, &'a [u16]),
        unresolved: &mut UnresolvedItems,
        budget: Budget,
    ) -> Result<(PreparedCatalogLinkedCharacterStacks<'a>, Budget)> {
        ensure!(
            std::ptr::eq(players.source(), links.source().preserved())
                && std::ptr::eq(players.source(), containers.source().preserved()),
            "different character inventory sources"
        );
        let catalog = containers.catalog();
        let mut items = Vec::new();
        let (bags, budget) = self.prepare_batch(
            players,
            bindings,
            Some(&mut items),
            Some(LinkCursor {
                entries: links.items().iter(),
                unresolved,
            }),
            Some((catalog, expected_indices)),
            budget,
        )?;
        let batch = PreparedCatalogLinkedCharacterStacks {
            characters: PreparedCatalogCharacterStacks {
                stacks: PreparedCharacterStacks { bags, items },
                catalog,
                expected_indices,
            },
            links: links.items(),
            containers,
        };
        for link in batch.links {
            if matches!(link.target, CharacterContainerTarget::Linked { .. }) {
                ensure!(
                    batch.target(link.target).is_some(),
                    "inconsistent saved container target"
                );
            }
        }
        Ok((batch, budget))
    }

    fn prepare_batch<'a>(
        &'a self,
        players: &'a PreparedPlayerRecords<'_>,
        bindings: &'a CharacterInventoryBindings<'a>,
        mut sources: Option<&mut Vec<&'a SavedItem>>,
        mut links: Option<LinkCursor<'_>>,
        ordered: Option<(&ContentCatalog, &[u16])>,
        prior: Budget,
    ) -> Result<(PreparedCharacterInventories<'a>, Budget)> {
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
        let router = CharacterRouter::new(self, bindings, ordered)?;
        let mut characters = Vec::with_capacity(count);
        let mut storage = characters.capacity() * size_of::<PreparedCharacterInventory>();
        if let Some(items) = &mut sources {
            // At most MAX_INVENTORY_STACKS pointers. The source already
            // owns the property lists and their original UTF-16 strings.
            items.try_reserve_exact(MAX_INVENTORY_STACKS - remaining)?;
            storage += items.capacity() * size_of::<&SavedItem>();
            storage += match (links.is_some(), ordered.is_some()) {
                (true, true) => size_of::<PreparedCatalogLinkedCharacterStacks>(),
                (true, false) => size_of::<PreparedLinkedCharacterStacks>(),
                (false, true) => size_of::<PreparedCatalogCharacterStacks>(),
                (false, false) => size_of::<PreparedCharacterStacks>(),
            };
        } else {
            storage += size_of::<PreparedCharacterInventories>();
        }
        // The router owns a contract clone only while character bags are built.
        // Carry the bags and totals forward without that temporary allocation.
        let retained = prior.bytes() + storage;
        let mut budget = Budget::for_import(&router.contracts, retained)?;
        let router_bytes = budget.bytes() - retained;
        let mut next_stack_id = 1;
        for &(index, _) in players.characters() {
            let (bag, next) = router.prepare(
                players,
                index,
                &budget,
                next_stack_id,
                sources.as_deref_mut(),
                links.as_mut(),
            )?;
            budget.retain(&bag.inventories, &bag.initial_totals)?;
            next_stack_id = next;
            characters.push(bag);
        }
        ensure!(
            links.is_none_or(|it| it.entries.len() == 0),
            "extra character container link"
        );
        drop(router);
        budget.release(router_bytes)?;
        Ok((
            PreparedCharacterInventories {
                source: players.source(),
                bindings,
                recipe_id: self.identity(),
                characters,
                next_stack_id,
            },
            budget,
        ))
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum ItemRow<'a> {
    Exact(&'a [u16]),
    Ordered(u16),
}

impl<'a> ItemRow<'a> {
    fn check_name(name: &[u16]) -> Result<()> {
        ensure!(
            name.len() <= MAX_CATALOG_REFERENCE_UNITS && valid_inventory_name(name),
            "invalid character item name"
        );
        Ok(())
    }

    fn resolve(name: &'a [u16], catalog: Option<&ContentCatalog>) -> Result<Self> {
        let Some(catalog) = catalog else {
            return Ok(Self::Exact(name));
        };
        // A lossy conversion must never turn malformed input into a row match.
        Self::check_name(name)?;
        Ok(Self::Ordered(
            catalog
                .character_item_index(name)
                .context("unresolved character item row")?,
        ))
    }
}

struct CharacterRouter<'a, 'b> {
    recipe_id: &'a str,
    contracts: CompiledInventoryContractsV1,
    types: &'b CharacterInventoryTypes<&'b str>,
    inventories: BTreeMap<i32, &'a InventoryDefinitionV1>,
    catalog: Option<&'b ContentCatalog>,
    rows: BTreeMap<ItemRow<'b>, (&'b str, SavedQuantity)>,
}

impl<'a, 'b> CharacterRouter<'a, 'b> {
    fn new(
        compiled: &'a CompiledPlayerInventoryRecipe,
        bindings: &'b CharacterInventoryBindings<'b>,
        ordered: Option<(&'b ContentCatalog, &[u16])>,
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
        let catalog = ordered.map(|(catalog, _)| catalog);
        if let Some((_, indices)) = ordered {
            ensure!(
                indices.len() == bindings.items.len(),
                "character item row count mismatch"
            );
        }
        for (i, &(name, key, quantity)) in bindings.items.iter().enumerate() {
            let row = ItemRow::resolve(name, catalog)?;
            if let Some((_, indices)) = ordered {
                ensure!(
                    row == ItemRow::Ordered(indices[i]),
                    "character item row index mismatch"
                );
            } else {
                ItemRow::check_name(name)?;
            }
            ensure!(
                recipe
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
            catalog,
            rows,
        })
    }

    fn prepare(
        &self,
        players: &'a PreparedPlayerRecords<'_>,
        recorder_index: usize,
        budget: &Budget,
        start: u64,
        sources: Option<&mut Vec<&'a SavedItem>>,
        mut links: Option<&mut LinkCursor<'_>>,
    ) -> Result<(PreparedCharacterInventory<'a>, u64)> {
        let saved = players.inventory_character(recorder_index, self.types)?;
        // Reuse one private owner. Each call routes into a fresh empty bag.
        let owner = handle(1);
        let count = saved.inventories.iter().map(|inv| inv.items.len()).sum();
        let mut routing = budget.with_items(count)?;
        let mut items = Vec::with_capacity(count);
        let mut seen = BTreeSet::new();
        for (inventory_ordinal, inventory) in saved.inventories.iter().enumerate() {
            let definition = self
                .inventories
                .get(&inventory.id)
                .filter(|_| seen.insert(inventory.id))
                .context("missing or repeated character inventory")?;
            ensure!(
                inventory.items.len() <= usize::from(definition.initial_slots),
                "character inventory exceeds initial capacity"
            );
            if let Some(catalog) = self.catalog {
                ensure!(
                    inventory.items.is_empty()
                        || usize::try_from(inventory.id)
                            .is_ok_and(|id| id < catalog.inventory_id_limit()),
                    "character inventory outside catalog"
                );
            }
            for (slot_ordinal, item) in inventory.items.iter().enumerate() {
                let state = if let Some(cursor) = &mut links {
                    let entry = cursor
                        .entries
                        .next()
                        .context("missing character container link")?;
                    ensure!(
                        (
                            entry.recorder_index,
                            entry.inventory_ordinal,
                            entry.slot_ordinal
                        ) == (recorder_index, inventory_ordinal, slot_ordinal),
                        "character container link order mismatch"
                    );
                    ItemState::WithContainerLink(entry.target, cursor.unresolved)
                } else if sources.is_some() {
                    ItemState::Saved(None)
                } else {
                    ItemState::Plain
                };
                let &(key, quantity) = self
                    .rows
                    .get(&ItemRow::resolve(&item.row_name, self.catalog)?)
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
                    count: quantity.count(item, state, false)?,
                });
            }
        }
        let translated = InitialInventoryItemsV1 { items };
        let prepared = prepare_initial_inventory_from(
            &self.contracts,
            &InventoryLiveOwnersV1 {
                owners: vec![owner],
            },
            &translated,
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
        if let Some(sources) = sources {
            // Routing assigns IDs in input order. Confirm that each ID
            // actually reached its requested slot before indexing by ID.
            for (item, request) in saved
                .inventories
                .iter()
                .flat_map(|inv| &inv.items)
                .zip(&translated.items)
            {
                let stack = inventories
                    .iter()
                    .find(|inv| inv.key == request.inventory)
                    .and_then(|inv| inv.slots.get(usize::from(request.requested_slot)))
                    .and_then(Option::as_ref)
                    .context("missing character stack")?;
                ensure!(
                    stack.id.get() == sources.len() as u64 + 1
                        && stack.item == request.item
                        && stack.count == request.count,
                    "character stack mismatch"
                );
                sources.push(item);
            }
            ensure!(
                state.next_stack_id == sources.len() as u64 + 1,
                "character stack count mismatch"
            );
        }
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
