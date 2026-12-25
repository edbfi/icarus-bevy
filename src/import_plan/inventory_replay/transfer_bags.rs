use super::{AssignedInventories, AssignedItemBalance};
use crate::{
    native_inventory::{Budget, ItemTotalV1},
    native_player_inventory::{
        CompiledPlayerInventoryRecipe, PlayerBagV2, PlayerInventoryOwnerV1,
        PlayerInventorySnapshotV2, PlayerStartingTotals, PreparedAssignedBags,
    },
};
use anyhow::{Context, Result, bail, ensure};

// Staging can suggest a different storage policy for this refusal alone.
#[derive(Debug)]
pub(super) struct StartingTotalsMismatch(usize);

impl std::fmt::Display for StartingTotalsMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "inventory starting totals differ at recorder {}", self.0)
    }
}

impl AssignedInventories<'_> {
    /// Stage the complete set of plain character bags for offline use with
    /// `players()`. Schema 16 binds one starting balance for every player.
    /// Reuse the saved slots, never issue starter items to satisfy that rule.
    ///
    /// This projects inventory only. Keep the verified checkpoint for the
    /// original records and fields. It grants no account or publication authority.
    pub fn prepare_transfer_bags(
        &self,
        recipe: &CompiledPlayerInventoryRecipe,
    ) -> Result<PlayerInventorySnapshotV2> {
        let (result, _) = self.project_bags(recipe, None)?;
        result.validate(self.players())?;
        Ok(result)
    }

    /// Stage plain character bags with their own saved starting counts.
    /// This does not grant account authority, create a store or replace the
    /// verified checkpoint for fields outside the inventory projection.
    pub fn prepare_assigned_bags(
        &self,
        recipe: &CompiledPlayerInventoryRecipe,
    ) -> Result<PreparedAssignedBags> {
        let mut starting = Vec::new();
        let (transfers, budget) = self.project_bags(recipe, Some(&mut starting))?;
        PreparedAssignedBags::prepare(transfers, starting, self.players(), budget)
    }

    fn project_bags(
        &self,
        recipe: &CompiledPlayerInventoryRecipe,
        mut starting: Option<&mut Vec<PlayerStartingTotals>>,
    ) -> Result<(PlayerInventorySnapshotV2, Budget)> {
        let assignments = self.checkpoints.assignments();
        let candidate = self.containers.source().source();
        ensure!(
            !assignments.is_empty() && candidate.recorders().len() == assignments.len(),
            "transfer bags require only retained character records"
        );
        ensure!(
            self.linked.characters().stacks().bags().recipe_id() == recipe.identity(),
            "transfer bag recipe mismatch"
        );

        // The replay, a single player's balance rows and the output coexist.
        // Charge slot copies before cloning. In-memory projections defer
        // the additional runtime and reload allowance to store preflight.
        let mut budget = Budget::default();
        budget.array::<u8>(self.replay_bytes)?;
        recipe.charge_replay_recipe(&mut budget)?;
        let mut result = recipe.empty_v2();
        let retained = budget.bytes();
        budget.array::<AssignedItemBalance>(result.baseline.items.len())?;
        let balance_bytes = budget.bytes() - retained;
        result.bags = budget.import_buffer(assignments.len())?;
        if let Some(rows) = starting.as_deref_mut() {
            *rows = budget.import_buffer(assignments.len())?;
        }
        // The same quantity may occupy fewer stacks than the recipe issues.
        // Reserve the schema's ID range without adding items or renumbering.
        result.next_stack_id = (self.splits.first + self.splits.originals.len() as u64)
            .max(result.recipe.minimum_next_stack_id(assignments.len())?);
        // IDs follow retained recorder order, independently of key order (F-1497).
        for (index, assignment) in assignments.iter().enumerate() {
            let owner = PlayerInventoryOwnerV1 {
                player_id: index as u64 + 1,
                incarnation: 1,
            };
            let recorder = assignment.recorder_index;
            let bag = self
                .bags
                .bag(assignment.key, owner)
                .with_context(|| format!("inventory owner mismatch at recorder {recorder}"))?;
            ensure!(
                starting.is_some() || bag.initial_totals == result.baseline,
                StartingTotalsMismatch(recorder)
            );
            for (inventory, saved) in bag.saved.inventories.iter().enumerate() {
                for (slot, item) in saved.items.iter().enumerate() {
                    if let Some(field) = super::extra_stack_field(item) {
                        bail!(
                            "unsupported {field} at recorder {recorder} inventory {inventory} item {slot}"
                        );
                    }
                }
            }
            // Replay already owns the dense per-character totals. Store
            // only positive starting counts when staging distinct balances.
            budget.retain_inventories(&bag.inventories)?;
            let rows = self.balances(assignment.key, owner)?;
            if let Some(totals) = &mut starting {
                totals.push(PlayerStartingTotals {
                    owner,
                    items: sparse_totals(&mut budget, &rows, |row| row.initial)?,
                });
            }
            result.bags.push(PlayerBagV2 {
                owner,
                revision: 1,
                consumed: Vec::new(),
                received: sparse_totals(&mut budget, &rows, |row| row.received)?,
                sent: sparse_totals(&mut budget, &rows, |row| row.sent)?,
                inventories: bag.inventories.clone(),
            });
        }
        budget.release(balance_bytes)?;
        Ok((result, budget))
    }
}

fn sparse_totals(
    budget: &mut Budget,
    rows: &[AssignedItemBalance<'_>],
    count: impl Fn(&AssignedItemBalance<'_>) -> u64,
) -> Result<Vec<ItemTotalV1>> {
    let mut totals = budget.import_buffer(rows.iter().filter(|row| count(row) != 0).count())?;
    for row in rows {
        let count = count(row);
        if count != 0 {
            budget.array::<u8>(row.item.len())?;
            totals.push(ItemTotalV1 {
                item: row.item.to_owned(),
                count,
            });
        }
    }
    Ok(totals)
}
