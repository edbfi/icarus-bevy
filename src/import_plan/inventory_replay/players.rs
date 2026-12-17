//! Private baseline records for an explicitly assigned offline replay.
//! Keep the existing snapshot decoder as the only reader of account data.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, de::Error};

use crate::{
    experimental::restore_rules::recorded_level,
    import_candidate::{PlayerAssignment, PreparedPlayerCheckpoints, PreparedPlayerRecords},
    import_plan::{ImportIssueCategory, IssueCollector},
    native_inventory::{Budget, InventoryDecodeScope},
    native_inventory_restore::sequence,
    native_players::{MAX_PLAYER_BYTES, MAX_PLAYERS, PlayerSnapshot, validate_release},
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
    /// The caller has established the same XYZ axes, centimetres and origin.
    #[serde(default)]
    use_saved_locations_cm: bool,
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
    pub(super) fn prepare<'a>(
        mut self,
        players: &'a PreparedPlayerRecords<'_>,
        assignments: &'a mut Vec<PlayerAssignment>,
        issues: Option<&mut IssueCollector>,
    ) -> Result<PreparedPlayerCheckpoints<'a>> {
        let baselines = &mut self.baselines;
        ensure!(
            baselines.len() == self.recorder_indices.len()
                && baselines.high_water == baselines.len() as u64,
            "player baseline count mismatch"
        );
        baselines.records.sort_unstable_by_key(|r| r.id);
        assignments.reserve_exact(baselines.len());
        for (recorder_index, record) in self
            .recorder_indices
            .iter()
            .copied()
            .zip(&baselines.records)
        {
            ensure!(record.revision == 1, "expected fresh player baselines");
            assignments.push(PlayerAssignment {
                recorder_index,
                key: record.key,
                baseline: record.checkpoint,
            });
        }
        let result = self.project(players, assignments);
        if result.is_err()
            && let Some(issues) = issues
        {
            self.report_invalid_fields(players, issues);
        }
        result
    }

    fn project<'a>(
        &self,
        players: &'a PreparedPlayerRecords<'_>,
        assignments: &'a mut [PlayerAssignment],
    ) -> Result<PreparedPlayerCheckpoints<'a>> {
        let baselines = &self.baselines;
        if self.use_saved_locations_cm {
            // Staging guarantees unique scalar fields. Override only private
            // copies before the usual ordinal, slot and checkpoint validation.
            for (assignment, (index, saved)) in assignments.iter_mut().zip(players.characters()) {
                assignment.baseline.location_cm = saved
                    .state
                    .location
                    .with_context(|| format!("missing character location at recorder {index}"))?
                    .map(f64::from);
            }
        }
        players.prepare_player_checkpoints(
            self.source_sha256,
            baselines.context(),
            baselines
                .written_under()
                .context("missing baseline release")?,
            assignments,
        )
    }

    fn report_invalid_fields(
        &self,
        players: &PreparedPlayerRecords<'_>,
        issues: &mut IssueCollector,
    ) {
        // A bad value can stop projection before even the last key is checked.
        // Never attribute any field until the entire batch matches the source.
        let baselines = &self.baselines;
        if self.source_sha256 != players.source().encoded_sha256()
            || !baselines
                .written_under()
                .is_some_and(|release| validate_release(release).is_ok())
            || baselines.len() != players.characters().len()
            || self
                .recorder_indices
                .iter()
                .zip(&baselines.records)
                .zip(players.characters())
                .any(|((&ordinal, record), (index, saved))| {
                    ordinal != *index || record.key.slot != saved.chr_slot
                })
        {
            return;
        }
        for (record, (index, saved)) in baselines.records.iter().zip(players.characters()) {
            let mut reject = |field| {
                issues.push(
                    Some(*index),
                    field,
                    ImportIssueCategory::InvalidCharacterProjection,
                )
            };
            // Start with the validated baseline, even after a missing vector.
            let mut checkpoint = record.checkpoint;
            if self.use_saved_locations_cm
                && !saved.state.location.is_some_and(|position| {
                    checkpoint.location_cm = position.map(f64::from);
                    checkpoint.validate().is_ok()
                })
            {
                reject("character.location");
            }
            if saved.state.is_alive == Some(false) {
                reject("character.is_alive");
            }
            // Inherited zero health also blocks a living projection, but it
            // isn't a bad saved field. Only diagnose explicitly recorded levels.
            let state = &saved.state;
            let v = checkpoint.vitals;
            for (field, level, bounds) in [
                ("character.health", state.health, 1..=v.max_health),
                ("character.oxygen", state.oxygen_level, 0..=v.max_oxygen),
                ("character.water", state.water_level, 0..=v.max_water),
                ("character.food", state.food_level, 0..=v.max_food),
            ] {
                if level
                    .and_then(recorded_level)
                    .is_some_and(|value| !bounds.contains(&value))
                {
                    reject(field);
                }
            }
        }
    }
}
