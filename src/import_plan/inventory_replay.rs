//! Inventory replay from a single verified candidate. The receipt
//! commits to the source payload, exact input file, effective inventory rows
//! and both ordered native projections. It conveys no publication authority.
use std::io::Write;

mod checkpoint;
mod players;
mod transfer_bags;
pub(crate) use checkpoint::move_inventory_stack;
pub use checkpoint::{
    inspect_inventory_checkpoint, open_inventory_players, prepare_inventory_player_snapshot,
    with_assigned_inventories, with_saved_containers, with_saved_inventories,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::{
    CONTAINER_MANAGER, CharacterContainerLink, CharacterContainerTarget, ContainerCapacity,
    ContainerInventoryBinding, ContainerItemBinding, ContentCatalog, MAX_CATALOG_REFERENCE_UNITS,
    PreparedContainerManager, PreparedContainerStacks, RecorderRowScope,
};
use crate::{
    experimental::{
        prospect_info::{SavedActorInventory, SavedItem},
        recorders::SavedPlayerCharacter,
        tagged::is_name,
    },
    import_candidate::{DecodedImportCandidate, PreparedPlayerCheckpoints},
    json::JsonObject,
    native_inventory::{
        CompiledInventoryContractsV1, InventoryContractsV1, InventoryDecodeScope,
        InventoryDefinitionV1, InventoryStateV1, MAX_INVENTORY_STACKS, MAX_INVENTORY_STATE_BYTES,
        PlayerInventoryRecipe, StackId, StackV1,
    },
    native_inventory_restore::sequence,
    native_player_inventory::{
        AssignedPlayerBags, AssignedTransfer, CharacterInventoryBindings, CharacterInventoryTypes,
        CompiledPlayerInventoryRecipe, PlayerInventoryOwnerV1,
        PreparedCatalogLinkedCharacterStacks, SavedQuantity, UnresolvedItems,
    },
    native_players::{PlayerKey, PlayerSnapshot},
    native_world::{CompiledNativeCatalog, NativeCatalogDefinition},
};

pub const MAX_INVENTORY_REPLAY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MOVES: usize = 256;

/// Fresh player IDs are in 1..=MAX_PLAYERS (F-1497). Older moves
/// name only the current player and a destination on that same player.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssignedDestination {
    pub player_id: std::num::NonZeroU16,
    pub inventory_id: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_player_id: Option<std::num::NonZeroU16>,
}

/// One step after initial placement. IDs are unique across the joint replay.
/// A split leaves the original ID in place and gives the moved part a new ID.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InventoryMove {
    pub recorder_index: u16,
    pub stack_id: StackId,
    pub from_slot: u16,
    pub to_slot: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned: Option<AssignedDestination>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_count: Option<std::num::NonZeroU32>,
}

// All valid recorder ordinals fit. Keep the existing 256-step allocation
// charge even for histories written before cross-player transfers.
const _: () = assert!(crate::experimental::recorders::MAX_RECORDERS <= u16::MAX as usize);
#[cfg(target_arch = "x86_64")]
const _: () = assert!(size_of::<InventoryMove>() == 24);

impl InventoryMove {
    pub(crate) fn matches(self, inventory: &InventoryStateV1) -> bool {
        inventory
            .slots
            .get(usize::from(self.from_slot))
            .and_then(Option::as_ref)
            .is_some_and(|s| s.id == self.stack_id)
    }

    pub(crate) fn apply(
        self,
        inventory: &mut InventoryStateV1,
        destination: Option<&mut InventoryStateV1>,
        layouts: &[InventoryDefinitionV1],
        split_id: Option<StackId>,
    ) -> Result<()> {
        let target = destination.as_deref().unwrap_or(inventory);
        let layout = layouts
            .iter()
            .find(|r| r.key == target.key)
            .context("missing inventory layout")?;
        let from = usize::from(self.from_slot);
        let to = usize::from(self.to_slot);
        let stack = inventory
            .slots
            .get(from)
            .and_then(Option::as_ref)
            .filter(|s| s.id == self.stack_id)
            .context("inventory move source mismatch")?;
        target.check_destination(layout, to, &stack.item)?;
        if let Some(count) = self.split_count {
            let count = count.get();
            ensure!(count < stack.count, "expected a partial stack");
            let part = StackV1 {
                id: split_id.context("missing split identity")?,
                item: stack.item.clone(),
                count,
            };
            inventory.slots[from].as_mut().unwrap().count -= count;
            destination.unwrap_or(inventory).slots[to] = Some(part);
        } else if let Some(other) = destination {
            std::mem::swap(&mut inventory.slots[from], &mut other.slots[to]);
        } else {
            inventory.slots.swap(from, to);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    inventories: String,
    slots: String,
    dynamic_data: String,
    additional_stats: String,
    alterations: String,
    living_item_slots: String,
}

impl Layout {
    fn types(&self) -> CharacterInventoryTypes<&str> {
        CharacterInventoryTypes {
            inventories: &self.inventories,
            slots: &self.slots,
            dynamic_data: &self.dynamic_data,
            additional_stats: &self.additional_stats,
            alterations: &self.alterations,
            living_item_slots: &self.living_item_slots,
        }
    }
}

fn name<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u16>, D::Error> {
    let name = String::deserialize(d)?;
    if name.encode_utf16().count() > MAX_CATALOG_REFERENCE_UNITS {
        return Err(serde::de::Error::custom("inventory name too long"));
    }
    Ok(name.encode_utf16().collect())
}

fn quantity<'de, D: Deserializer<'de>>(d: D) -> Result<SavedQuantity, D::Error> {
    match String::deserialize(d)?.as_str() {
        "singleton" => Ok(SavedQuantity::Singleton),
        "itemable_stack" => Ok(SavedQuantity::ItemableStack),
        _ => Err(serde::de::Error::custom("invalid quantity rule")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    #[serde(deserialize_with = "name")]
    name: Vec<u16>,
    expected_row: u16,
    item: String,
    #[serde(deserialize_with = "quantity")]
    quantity: SavedQuantity,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Container {
    #[serde(deserialize_with = "name")]
    name: Vec<u16>,
    expected_row: u8,
    slots: u16,
    native_class: String,
    inventory: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    format: u32,
    #[serde(default, deserialize_with = "players::batch")]
    players: Option<players::Batch>,
    #[serde(default)]
    preserve_unresolved_character_associations: bool,
    #[serde(default)]
    preserve_unresolved_character_item_owners: bool,
    #[serde(default)]
    preserve_unresolved_container_associations: bool,
    #[serde(default)]
    preserve_container_zero_quantities: bool,
    player_recipe: PlayerInventoryRecipe,
    native_world: NativeCatalogDefinition,
    container_contracts: InventoryContractsV1,
    #[serde(deserialize_with = "crate::json::object")]
    character_types: Layout,
    #[serde(deserialize_with = "crate::json::object")]
    container_types: Layout,
    #[serde(deserialize_with = "sequence::<_,_,8>")]
    character_inventories: Vec<(u16, String)>,
    #[serde(deserialize_with = "sequence::<_,_,1024>")]
    character_items: Vec<JsonObject<Item>>,
    #[serde(deserialize_with = "sequence::<_,_,256>")]
    container_inventories: Vec<JsonObject<Container>>,
    #[serde(deserialize_with = "sequence::<_,_,1024>")]
    container_items: Vec<JsonObject<Item>>,
}

/// Counts and a reproducible fingerprint for the retained C026/C016 inventories.
#[derive(Serialize)]
pub struct InventoryReplayReceipt {
    format: u32,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    moves: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unresolved_character_associations: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unresolved_character_item_owners: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unresolved_container_associations: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preserved_container_zero_quantities: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    assigned_players: Option<usize>,
    characters: usize,
    dropped_characters: usize,
    character_inventories: usize,
    character_stacks: usize,
    linked_stacks: usize,
    managers: usize,
    dropped_managers: usize,
    containers: usize,
    container_stacks: usize,
    next_stack_id: u64,
}

impl InventoryReplayReceipt {
    pub(crate) fn format(&self) -> u32 {
        self.format
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Opaque association pairs retained on character items. A nonzero
    /// count prevents all moves, including moves inside a linked container.
    pub fn unresolved_character_associations(&self) -> usize {
        self.unresolved_character_associations.unwrap_or_default()
    }

    /// Items with a preserved GUID and owner lookup, never an ownership grant.
    /// A nonzero count prevents all moves.
    pub fn unresolved_character_item_owners(&self) -> usize {
        self.unresolved_character_item_owners.unwrap_or_default()
    }

    /// Opaque association pairs retained on container items. A nonzero
    /// count prevents all moves, including moves in character inventories.
    pub fn unresolved_container_associations(&self) -> usize {
        self.unresolved_container_associations.unwrap_or_default()
    }

    /// Occupied saved slots with no native stack. Blocks moves and assigned readback.
    pub fn preserved_container_zero_quantities(&self) -> usize {
        self.preserved_container_zero_quantities.unwrap_or_default()
    }
}

// Frame each canonical JSON value with a newline. No input strings or native
// slot arrays need to be copied into an intermediate report.
struct Fingerprint<'a> {
    digest: Sha256,
    output: Option<&'a mut Vec<u8>>,
    remaining: usize,
}

impl Write for Fingerprint<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or_else(|| std::io::Error::other("inventory checkpoint size"))?;
        if let Some(output) = &mut self.output {
            output.extend_from_slice(bytes);
        }
        self.digest.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Fingerprint<'_> {
    fn add(&mut self, value: impl Serialize) -> Result<()> {
        serde_json::to_writer(&mut *self, &value)?;
        self.write_all(b"\n")?;
        Ok(())
    }
}

// Planning otherwise retains just the length of the installed D_InventoryID.
// Keep its ordering and exact spelling bound without retaining another table.
pub(super) fn inventory_ids(rows: &[String]) -> Result<[u8; 32]> {
    let mut hash = Fingerprint {
        digest: Sha256::new(),
        output: None,
        remaining: usize::MAX,
    };
    hash.add(rows)?;
    Ok(hash.digest.finalize().into())
}

/// One recipe item in a verified character bag. Sent and received are
/// cumulative, so returning a stack contributes to both (F-1512).
pub struct AssignedItemBalance<'a> {
    pub item: &'a str,
    pub initial: u64,
    pub sent: u64,
    pub received: u64,
    pub current: u64,
}

// Split IDs follow both ranges of saved stacks. Store the original ID
// directly so splitting a split never requires walking a chain.
struct Splits {
    first: u64,
    originals: Vec<StackId>,
}

// Replay already rejected living slots and validated the literal no-link
// selector. Keep that selector on the saved item in the checkpoint.
fn extra_stack_field(item: &SavedItem) -> Option<&'static str> {
    if !item.guid.is_empty() || item.owner_lookup_id != -1 {
        Some("ownership")
    } else if !item.stats.is_empty() {
        Some("stats")
    } else if !item.alterations.is_empty() {
        Some("alterations")
    } else if item
        .dynamic
        .iter()
        .any(|&(i, v)| i != 7 && (i, v) != (13, -1))
    {
        Some("dynamic property")
    } else {
        None
    }
}

impl Splits {
    fn original(&self, id: StackId) -> Option<StackId> {
        match id.get().checked_sub(self.first) {
            Some(index) => self.originals.get(usize::try_from(index).ok()?).copied(),
            None => Some(id),
        }
    }

    fn allocate(
        &mut self,
        linked: &PreparedCatalogLinkedCharacterStacks<'_>,
        id: StackId,
    ) -> Result<StackId> {
        let original = self.original(id).context("unknown split source")?;
        let saved = linked
            .characters()
            .stacks()
            .saved_item(original)
            .context("expected character stack")?;
        ensure!(
            extra_stack_field(saved).is_none(),
            "expected plain character stack"
        );
        let next = StackId::new(self.first + self.originals.len() as u64)?;
        self.originals.push(original);
        Ok(next)
    }
}

/// Original inventory records before moves or splits, including occupied
/// container slots that have no native stack (F-1525). Keep these data private.
pub struct SavedInventories<'a> {
    characters: &'a [(usize, SavedPlayerCharacter)],
    /// One checked link per original character item, in saved array order.
    pub links: &'a [CharacterContainerLink],
    pub managers: &'a [PreparedContainerManager],
}

impl SavedInventories<'_> {
    /// Retained recorder indices and their inventories, including empty ones.
    pub fn characters(&self) -> impl ExactSizeIterator<Item = (usize, &[SavedActorInventory])> {
        self.characters
            .iter()
            .map(|(index, saved)| (*index, saved.inventories.as_slice()))
    }
}

/// One verified offline projection. Stack IDs belong to this replay only.
/// The original item data and links stay attached to the IDs after moves.
/// No account authority or live inventory is inferred.
pub struct AssignedInventories<'a> {
    checkpoints: PreparedPlayerCheckpoints<'a>,
    replay_bytes: usize,
    contracts: &'a InventoryContractsV1,
    bags: AssignedPlayerBags<'a>,
    transfers: &'a [Option<AssignedTransfer>],
    splits: &'a Splits,
    linked: &'a PreparedCatalogLinkedCharacterStacks<'a>,
    containers: &'a PreparedContainerStacks<'a>,
}

impl AssignedInventories<'_> {
    pub fn players(&self) -> &PlayerSnapshot {
        self.checkpoints.snapshot()
    }

    /// Resolve restored targets using the assignments verified by this
    /// replay, even after transfers. Stack ownership is independent of
    /// controller identity (F-1510, F-1576). No live authority is granted.
    pub fn controller_links(
        &self,
        snapshot: &crate::simulation::WorldSnapshot,
        catalog: &ContentCatalog,
        roles: &[(&str, super::ControllerTargetRole)],
        expected_payload_sha256: [u8; 32],
        expected_lifecycle_id: &str,
    ) -> Result<super::AssignedControllerLinks> {
        ensure!(
            snapshot.native_world.as_ref().is_some_and(|world| {
                world.catalog_id == self.contracts.native_catalog_id
                    && world.map == self.contracts.native_map
            }),
            "controller inventory world mismatch"
        );
        super::prepare_assigned_controller_links(
            snapshot,
            catalog,
            roles,
            expected_payload_sha256,
            expected_lifecycle_id,
            &self.checkpoints,
        )
    }

    pub fn bags(&self) -> &AssignedPlayerBags<'_> {
        &self.bags
    }

    /// Reconcile the original quantities with the final slots for one
    /// assigned player. Includes zero quantities and excludes containers.
    pub fn balances(
        &self,
        key: PlayerKey,
        owner: PlayerInventoryOwnerV1,
    ) -> Result<Vec<AssignedItemBalance<'_>>> {
        let bag = self
            .bags
            .bag(key, owner)
            .context("inventory owner mismatch")?;
        let mut rows: Vec<_> = bag
            .initial_totals
            .items
            .iter()
            .map(|row| AssignedItemBalance {
                item: &row.item,
                initial: row.count,
                sent: 0,
                received: 0,
                current: 0,
            })
            .collect();
        // At most 256 transfers and 65,536 stacks, each count a u32.
        for transfer in self.transfers.iter().flatten() {
            let row = &mut rows[transfer.item_index];
            if u64::from(transfer.sender.get()) == owner.player_id {
                row.sent += u64::from(transfer.count);
            } else if u64::from(transfer.recipient.get()) == owner.player_id {
                row.received += u64::from(transfer.count);
            }
        }
        for stack in bag
            .inventories
            .iter()
            .flat_map(|inv| inv.slots.iter().flatten())
        {
            let index = rows
                .binary_search_by_key(&stack.item.as_str(), |row| row.item)
                .ok()
                .context("missing character item")?;
            rows[index].current += u64::from(stack.count);
        }
        ensure!(
            rows.iter()
                .all(|r| r.initial + r.received == r.current + r.sent),
            "inventory balance mismatch"
        );
        Ok(rows)
    }

    /// The container ID range ends before any split character stacks.
    pub fn containers(&self) -> &PreparedContainerStacks<'_> {
        self.containers
    }

    /// Original stack ID and saved character item occurrence (F-1516).
    /// Split parts retain shared metadata (F-1514) across transfers. The recorder
    /// identifies the source character, independent of the current holder.
    /// Container stacks and unknown IDs have no character origin.
    pub fn character_origin(&self, id: StackId) -> Option<(StackId, &CharacterContainerLink)> {
        let original = self.splits.original(id)?;
        Some((original, self.linked.container_link(original)?))
    }

    /// Character and container stacks have disjoint IDs in this replay.
    /// Split stacks share the original saved item, including its original
    /// count and location. Use the final slots for current quantities.
    /// Check the receipt for unresolved item owners and associations before
    /// interpreting item properties. Their values remain opaque (F-1498).
    pub fn saved_item(&self, id: StackId) -> Option<&SavedItem> {
        let id = self.splits.original(id)?;
        self.linked
            .characters()
            .stacks()
            .saved_item(id)
            .or_else(|| self.containers.saved_item(id).map(|item| &item.saved))
    }

    /// Resolve a character stack's original link to its container's final
    /// slots. Explicit links require a single manager and use saved order.
    pub fn linked_container(&self, id: StackId) -> Option<&super::PreparedContainerSlots<'_>> {
        let CharacterContainerTarget::Linked {
            container_ordinal, ..
        } = self.linked.container_link(id)?.target
        else {
            return None;
        };
        let entry = self.containers.containers().get(container_ordinal)?;
        std::ptr::eq(entry.saved, self.linked.container(id)?).then_some(entry)
    }
}

impl DecodedImportCandidate {
    /// Replay all retained character and container inventories. The source,
    /// labels, contracts and ordinals are checked together (F-1483, F-1484).
    pub fn replay_inventories(
        &self,
        catalog: &ContentCatalog,
        bytes: &[u8],
    ) -> Result<InventoryReplayReceipt> {
        self.write_replay(catalog, bytes, &[], None, None, |receipt, _, _| Ok(receipt))
    }

    /// Only an unpinned snapshot preview can request field diagnostics.
    pub(crate) fn preview_inventories(
        &self,
        catalog: &ContentCatalog,
        bytes: &[u8],
    ) -> Result<InventoryReplayReceipt, super::ImportIssueReport> {
        let mut issues = super::IssueCollector::default();
        self.write_replay(
            catalog,
            bytes,
            &[],
            None,
            Some(&mut issues),
            |receipt, _, _| Ok(receipt),
        )
        .map_err(|_| issues.report)
    }

    fn write_replay<T>(
        &self,
        catalog: &ContentCatalog,
        bytes: &[u8],
        moves: &[InventoryMove],
        output: Option<&mut Vec<u8>>,
        mut issues: Option<&mut super::IssueCollector>,
        finish: impl FnOnce(
            InventoryReplayReceipt,
            Option<AssignedInventories<'_>>,
            SavedInventories<'_>,
        ) -> Result<T>,
    ) -> Result<T> {
        ensure!(
            bytes.len() as u64 <= MAX_INVENTORY_REPLAY_BYTES,
            "inventory replay size"
        );
        let JsonObject(spec) = {
            let _scope = InventoryDecodeScope::enter();
            serde_json::from_slice::<JsonObject<Replay>>(bytes)
                .map_err(|_| anyhow::anyhow!("invalid inventory replay"))?
        };
        ensure!(
            matches!(
                (spec.format, spec.players.is_some()),
                (1, false) | (2, true)
            ),
            "unsupported inventory replay format"
        );
        let world = CompiledNativeCatalog::compile(spec.native_world)?;
        ensure!(
            catalog
                .native_world
                .as_ref()
                .is_none_or(|w| w.identity() == world.identity()),
            "different native catalogs"
        );
        let contracts = CompiledInventoryContractsV1::compile(spec.container_contracts, &world)?;
        let recipe = CompiledPlayerInventoryRecipe::compile_versioned(spec.player_recipe)?;

        let players = self.prepare_players()?;
        let links = self.prepare_character_container_links()?;
        // Charge both contracts throughout routing, including its temporary
        // storage. Borrow all strings and row names from the bounded input.
        let mut budget = super::PreparedContainerInventories::stack_budget(&contracts)?;
        if let Some(batch) = &spec.players {
            batch.charge(&mut budget)?;
        }
        if !moves.is_empty() {
            ensure!(moves.len() <= MAX_MOVES, "inventory move limit");
            budget.array::<InventoryMove>(MAX_MOVES)?;
        }
        // Each split clones one item key (at most 64 bytes) into an existing slot.
        let split_count = moves
            .iter()
            .filter(|step| step.split_count.is_some())
            .count();
        budget.array::<[u8; 64]>(split_count)?;
        let originals = budget.import_buffer(split_count)?;
        recipe.charge_replay_recipe(&mut budget)?;
        let mut capacities = budget.import_buffer(spec.container_inventories.len())?;
        capacities.extend(spec.container_inventories.iter().map(|JsonObject(b)| {
            ContainerCapacity {
                name: &b.name,
                expected_row: b.expected_row,
                slots: b.slots,
            }
        }));
        let containers = self.prepare_container_inventories(
            catalog,
            &spec.container_types.types(),
            &capacities,
        )?;
        let mut inventories = budget.import_buffer(spec.character_inventories.len())?;
        inventories.extend(
            spec.character_inventories
                .iter()
                .map(|(id, key)| (*id, key.as_str())),
        );
        let mut items = budget.import_buffer(spec.character_items.len())?;
        items.extend(
            spec.character_items
                .iter()
                .map(|JsonObject(b)| (b.name.as_slice(), b.item.as_str(), b.quantity)),
        );
        let mut expected = budget.import_buffer(spec.character_items.len())?;
        expected.extend(
            spec.character_items
                .iter()
                .map(|JsonObject(b)| b.expected_row),
        );
        let bindings = CharacterInventoryBindings {
            types: spec.character_types.types(),
            inventories: &inventories,
            items: &items,
        };
        let mut unresolved = UnresolvedItems {
            associations: spec.preserve_unresolved_character_associations.then_some(0),
            owners: spec.preserve_unresolved_character_item_owners.then_some(0),
        };
        let (mut linked, mut budget) = recipe.prepare_linked_with_budget(
            &players,
            &links,
            &containers,
            (&bindings, &expected),
            &mut unresolved,
            budget,
        )?;
        // An unknown association could depend on any original slot. Enforce
        // this during replay too, including on rehashed move histories.
        ensure!(
            moves.is_empty() || unresolved.associations.unwrap_or_default() == 0,
            "unresolved character item associations prevent inventory moves"
        );
        ensure!(
            moves.is_empty() || unresolved.owners.unwrap_or_default() == 0,
            "unresolved character item owners prevent inventory moves"
        );
        let bags = linked.characters().stacks().bags();
        let layouts = spec.container_inventories.iter().map(|JsonObject(b)| {
            (
                ContainerInventoryBinding {
                    name: &b.name,
                    expected_row: b.expected_row,
                    native_class: &b.native_class,
                    inventory: &b.inventory,
                },
                Some(b.slots),
            )
        });
        let mut rows = budget.import_buffer(spec.container_items.len())?;
        rows.extend(
            spec.container_items
                .iter()
                .map(|JsonObject(b)| ContainerItemBinding {
                    name: &b.name,
                    expected_row: b.expected_row,
                    item: &b.item,
                    quantity: b.quantity,
                }),
        );
        let mut container_associations =
            spec.preserve_unresolved_container_associations.then_some(0);
        let mut zero_quantities = spec.preserve_container_zero_quantities.then_some(0);
        let mut stacks = containers.prepare_stacks_after(
            &contracts,
            layouts,
            &rows,
            Some(super::container_stacks::ContainerReplay {
                bags,
                associations: container_associations.as_mut(),
                zero_quantities: zero_quantities.as_mut(),
                issues: issues.as_deref_mut(),
            }),
            &mut budget,
        )?;
        ensure!(
            moves.is_empty() || container_associations.unwrap_or_default() == 0,
            "unresolved container item associations prevent inventory moves"
        );
        ensure!(
            moves.is_empty() || zero_quantities.unwrap_or_default() == 0,
            "preserved zero quantities prevent inventory moves"
        );

        let mut assignments = Vec::new();
        let prepared = spec
            .players
            .map(|batch| batch.prepare(&players, &mut assignments, issues))
            .transpose()?;
        let first_container = bags.next_stack_id();
        let mut splits = Splits {
            first: stacks.next_stack_id(),
            originals,
        };
        ensure!(
            splits.first - 1 + split_count as u64 <= MAX_INVENTORY_STACKS as u64,
            "inventory stack limit"
        );
        // Keep the derived counts out of the stored moves and their heap budget.
        let mut transfers = [None; MAX_MOVES];
        for (index, &step) in moves.iter().enumerate() {
            if (first_container..splits.first).contains(&step.stack_id.get()) {
                ensure!(
                    step.assigned.is_none() && step.split_count.is_none(),
                    "expected character stack"
                );
                stacks.move_stack(&contracts, step)?;
            } else {
                let split_id = if step.split_count.is_some() {
                    ensure!(prepared.is_some(), "split requires assigned players");
                    Some(splits.allocate(&linked, step.stack_id)?)
                } else {
                    None
                };
                transfers[index] = linked.move_stack(&recipe, prepared.as_ref(), step, split_id)?;
            }
        }
        // Check the final bags against all assigned keys and IDs (F-1499).
        let assigned = prepared
            .map(|players| -> Result<_> {
                let bags = linked.characters().stacks().bags().assign_to(&players)?;
                Ok((players, bags))
            })
            .transpose()?;
        // A combined preview must fit the same stream as a published copy.
        // Keep the original read-only replay range for inventory-only callers.
        let remaining = if output.is_some() || !moves.is_empty() || assigned.is_some() {
            MAX_INVENTORY_STATE_BYTES
        } else {
            usize::MAX
        };
        let mut receipt = Self::receipt(
            Fingerprint {
                digest: self.replay_digest(bytes, !moves.is_empty()),
                output,
                remaining,
            },
            world.identity(),
            players.dropped_characters(),
            &linked,
            &stacks,
            assigned.as_ref().map(|(players, _)| players.snapshot()),
            (moves, splits.originals.len()),
        )?;
        receipt.unresolved_character_associations = unresolved.associations;
        receipt.unresolved_character_item_owners = unresolved.owners;
        receipt.unresolved_container_associations = container_associations;
        receipt.preserved_container_zero_quantities = zero_quantities;
        finish(
            receipt,
            assigned.map(|(checkpoints, bags)| AssignedInventories {
                checkpoints,
                replay_bytes: budget.bytes(),
                contracts: contracts.definition(),
                bags,
                transfers: &transfers[..moves.len()],
                splits: &splits,
                linked: &linked,
                containers: &stacks,
            }),
            SavedInventories {
                characters: players.characters(),
                links: links.items(),
                managers: containers.managers(),
            },
        )
    }

    fn replay_digest(&self, bytes: &[u8], edited: bool) -> Sha256 {
        let mut hash = Sha256::new();
        hash.update(if edited {
            b"icarus/inventory-replay/v2\0"
        } else {
            b"icarus/inventory-replay/v1\0"
        });
        hash.update(self.preserved().payload_sha256());
        hash.update(Sha256::digest(bytes));
        hash
    }

    fn receipt(
        mut hash: Fingerprint<'_>,
        world_id: &str,
        dropped: &[usize],
        linked: &PreparedCatalogLinkedCharacterStacks<'_>,
        stacks: &PreparedContainerStacks<'_>,
        snapshot: Option<&PlayerSnapshot>,
        (moves, split_count): (&[InventoryMove], usize),
    ) -> Result<InventoryReplayReceipt> {
        let bags = linked.characters().stacks().bags();
        let containers = stacks.source();
        let catalog = containers.catalog();
        hash.add((
            world_id,
            bags.recipe_id(),
            stacks.contract_id(),
            catalog.inventory_id_rows,
        ))?;
        for scope in [
            RecorderRowScope::InventoryInfo,
            RecorderRowScope::ContainerSlot,
        ] {
            hash.add(
                catalog
                    .recorder_rows
                    .ordered_names(scope)
                    .context("missing inventory table")?,
            )?;
        }
        hash.add((dropped, bags.characters().len()))?;
        for bag in bags.characters() {
            hash.add((bag.recorder_index, &bag.inventories, &bag.initial_totals))?;
        }
        let character_stacks = usize::try_from(bags.next_stack_id() - 1)?;
        hash.add(character_stacks)?;
        let mut linked_stacks = 0;
        for raw in 1..bags.next_stack_id() {
            let id = StackId::new(raw)?;
            let link = linked
                .container_link(id)
                .context("missing inventory link")?;
            let row = linked
                .characters()
                .row_index(id)
                .context("missing character stack")?;
            hash.add((
                link.recorder_index,
                link.inventory_ordinal,
                link.slot_ordinal,
                row,
            ))?;
            match link.target {
                CharacterContainerTarget::Omitted => hash.add("omitted")?,
                CharacterContainerTarget::ExplicitNoLink => hash.add("no_link")?,
                CharacterContainerTarget::Linked {
                    manager_index,
                    inventory_index,
                    container_ordinal,
                } => {
                    hash.add((manager_index, inventory_index, container_ordinal))?;
                    linked_stacks += 1;
                }
            }
        }
        hash.add(containers.managers().len())?;
        for manager in containers.managers() {
            hash.add((
                manager.recorder_index,
                manager.count,
                manager.containers.len(),
            ))?;
        }
        let container_stacks = usize::try_from(stacks.next_stack_id() - bags.next_stack_id())?;
        let next = stacks.next_stack_id() + split_count as u64;
        for entry in stacks.containers() {
            let saved = entry.saved;
            hash.add((
                entry.recorder_index,
                entry.container_ordinal,
                saved.index,
                saved.inventory_id,
                saved.info_row,
                saved.capacity,
                saved.wants_tick,
                entry.native_class,
                &entry.inventory,
                &entry.initial_totals,
                saved.items.len(),
            ))?;
            for item in &saved.items {
                if item.saved.dynamic.contains(&(7, 0)) {
                    hash.add(("preserved_zero", item.item_row, item.saved.location))?;
                } else {
                    hash.add((item.item_row, item.saved.location))?;
                }
            }
        }
        hash.add(next)?;
        if let Some(snapshot) = snapshot {
            hash.add(("players", snapshot))?;
        }
        if !moves.is_empty() {
            hash.add(moves)?;
        }
        Ok(InventoryReplayReceipt {
            format: if moves.is_empty() { 1 } else { 2 },
            moves: (!moves.is_empty()).then_some(moves.len()),
            unresolved_character_associations: None,
            unresolved_character_item_owners: None,
            unresolved_container_associations: None,
            preserved_container_zero_quantities: None,
            assigned_players: snapshot.map(PlayerSnapshot::len),
            sha256: crate::hex_lower(&hash.digest.finalize()),
            characters: bags.characters().len(),
            dropped_characters: dropped.len(),
            character_inventories: bags
                .characters()
                .iter()
                .map(|bag| bag.inventories.len())
                .sum(),
            character_stacks: character_stacks + split_count,
            linked_stacks,
            managers: containers.managers().len(),
            dropped_managers: containers
                .source()
                .recorders()
                .iter()
                .filter(|r| !r.decision().retained && is_name(r.class_units(), CONTAINER_MANAGER))
                .count(),
            containers: stacks.containers().len(),
            container_stacks,
            next_stack_id: next,
        })
    }
}
