use super::{AssignedInventories, AssignedItemBalance};
use crate::{
    native_inventory::{Budget, ItemTotalV1},
    native_player_inventory::{
        CompiledPlayerInventoryRecipe, PlayerBagV2, PlayerInventoryOwnerV1,
        PlayerInventorySnapshotV2,
    },
};
use anyhow::{Context, Result, bail, ensure};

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
        // Charge the slot copies before cloning. The final validation also
        // checks the native snapshot's full runtime and reload allowance.
        let mut budget = Budget::default();
        budget.array::<u8>(self.replay_bytes)?;
        recipe.charge_replay_recipe(&mut budget)?;
        let mut result = recipe.empty_v2();
        budget.array::<AssignedItemBalance>(result.baseline.items.len())?;
        result.bags = budget.import_buffer(assignments.len())?;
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
                bag.initial_totals == result.baseline,
                "inventory starting totals differ at recorder {recorder}"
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
            // Replay already owns the per-character totals. Schema 16
            // stores one shared baseline, charged with the recipe above.
            budget.retain_inventories(&bag.inventories)?;
            let rows = self.balances(assignment.key, owner)?;
            result.bags.push(PlayerBagV2 {
                owner,
                revision: 1,
                consumed: Vec::new(),
                received: sparse_flow(&mut budget, &rows, |row| row.received)?,
                sent: sparse_flow(&mut budget, &rows, |row| row.sent)?,
                inventories: bag.inventories.clone(),
            });
        }
        result.validate(self.players())?;
        Ok(result)
    }
}

fn sparse_flow(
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
