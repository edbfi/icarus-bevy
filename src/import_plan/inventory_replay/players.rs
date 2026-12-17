//! Private baseline records for an explicitly assigned offline replay.
//! Keep the existing snapshot decoder as the only reader of account data.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, de::Error};

use crate::{
    import_candidate::{PlayerAssignment, PreparedPlayerRecords},
    native_inventory::{Budget, InventoryDecodeScope},
    native_inventory_restore::sequence,
    native_player_inventory::{AssignedPlayerBags, PreparedCharacterInventories},
    native_players::{MAX_PLAYER_BYTES, MAX_PLAYERS, PlayerSnapshot},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Batch {
    #[serde(deserialize_with = "source_digest")]
    source_sha256: [u8; 32],
    #[serde(deserialize_with = "sequence::<_,_,MAX_PLAYERS>")]
    recorder_indices: Vec<usize>,
    #[serde(deserialize_with = "PlayerSnapshot::from_json_bytes")]
    baselines: PlayerSnapshot,
}

fn source_digest<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
    crate::preservation::parse_digest(&String::deserialize(d)?).map_err(D::Error::custom)
}

pub(super) fn batch<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Batch>, D::Error> {
    InventoryDecodeScope::charge_bytes(MAX_PLAYER_BYTES).map_err(D::Error::custom)?;
    crate::json::object(d).map(Some)
}

impl Batch {
    pub(super) fn charge(&self, budget: &mut Budget) -> Result<()> {
        // Reserve native allowances for the baseline, the projection and
        // preparation/serialization scratch before allocating inventory state.
        budget.array::<u8>(3 * MAX_PLAYER_BYTES)?;
        budget.array::<usize>(self.recorder_indices.capacity())?;
        budget.array::<PlayerAssignment>(self.baselines.len())
    }

    /// ID k explicitly selects the kth supplied recorder, regardless of
    /// account order. No existing player history can be reset here.
    pub(super) fn project<'a>(
        mut self,
        players: &'a PreparedPlayerRecords<'_>,
        bags: &'a PreparedCharacterInventories<'_>,
        assignments: &'a mut Vec<PlayerAssignment>,
    ) -> Result<(PlayerSnapshot, AssignedPlayerBags<'a>)> {
        let baselines = &mut self.baselines;
        ensure!(
            baselines.len() == self.recorder_indices.len()
                && baselines.high_water == baselines.len() as u64,
            "player baseline count mismatch"
        );
        baselines.records.sort_unstable_by_key(|r| r.id);
        assignments.reserve_exact(baselines.len());
        for (recorder_index, record) in self.recorder_indices.into_iter().zip(&baselines.records) {
            ensure!(record.revision == 1, "expected fresh player baselines");
            assignments.push(PlayerAssignment {
                recorder_index,
                key: record.key,
                baseline: record.checkpoint,
            });
        }
        let prepared = players.prepare_player_checkpoints(
            self.source_sha256,
            baselines.context(),
            baselines
                .written_under()
                .context("missing baseline release")?,
            assignments,
        )?;
        // Verify the actual final bag order and owner keys before writing
        // any frame, including when replaying an edited checkpoint (F-1499).
        let assigned = bags.assign_to(&prepared)?;
        Ok((prepared.into_snapshot(), assigned))
    }
}
