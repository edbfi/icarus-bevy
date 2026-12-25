//! An offline checkpoint holds the same canonical stream as the replay receipt.
//! Inputs are the first three catalog frames and, in v2, the last frame of
//! ordered moves. Reconstruct the entire stream, including all final slots.
use std::path::Path;

use super::*;
use crate::{
    data_pak::MAX_TABLE_ROWS, import_plan::RecorderRowTable, native_players::StoreRefusal,
    persistence::inventory_checkpoint,
};

impl DecodedImportCandidate {
    /// Write a new private offline directory only for the previously checked
    /// receipt. Existing destinations are never replaced. As for world saves,
    /// a failed parent sync can leave a visible but unacknowledged directory.
    pub(crate) fn write_inventory_checkpoint(
        &self,
        catalog: &ContentCatalog,
        replay: &[u8],
        expected: &str,
        destination: inventory_checkpoint::Destination,
    ) -> Result<InventoryReplayReceipt> {
        self.render_checkpoint(catalog, replay, &[], Some((destination, expected)))
    }

    fn render_checkpoint(
        &self,
        catalog: &ContentCatalog,
        replay: &[u8],
        moves: &[InventoryMove],
        publish: Option<(inventory_checkpoint::Destination, &str)>,
    ) -> Result<InventoryReplayReceipt> {
        let mut frames = Vec::new();
        let receipt = self.write_replay(
            catalog,
            replay,
            moves,
            publish.is_some().then_some(&mut frames),
            None,
            |receipt, _, _| Ok(receipt),
        )?;
        if let Some((destination, expected)) = publish {
            ensure!(
                receipt.sha256() == expected,
                "inventory checkpoint mismatch"
            );
            inventory_checkpoint::publish(
                destination,
                self.preserved(),
                replay,
                &frames,
                &receipt,
            )?;
        }
        Ok(receipt)
    }
}

#[derive(Deserialize)]
struct Rows(#[serde(deserialize_with = "sequence::<_,_,MAX_TABLE_ROWS>")] Vec<Vec<u16>>);

fn checkpoint_catalog(slots: &[u8]) -> Result<ContentCatalog> {
    let mut frames = slots.split(|b| *b == b'\n');
    let mut next = || frames.next().context("missing inventory checkpoint frame");
    // Only the installed inventory ID count and fingerprint were used during
    // placement. The two ordered tables below require exact row spellings.
    // Keep this tuple in step with the first frame in DecodedImportCandidate::receipt.
    type Header<'a> = (&'a str, &'a str, &'a str, Option<(usize, [u8; 32])>);
    let (_, _, _, ids): Header<'_> = serde_json::from_slice(next()?)?;
    ensure!(
        ids.is_none_or(|(n, _)| n <= MAX_TABLE_ROWS),
        "inventory ID limit"
    );
    let mut catalog = ContentCatalog::empty();
    catalog.inventory_id_rows = ids;
    let _scope = InventoryDecodeScope::enter();
    for table in [
        RecorderRowTable::InventoryInfo,
        RecorderRowTable::ItemsStatic,
    ] {
        let Rows(rows) = serde_json::from_slice(next()?)?;
        // Both catalog sources require nonempty strings. Installed names
        // can exceed the authored length limit, and authored names can repeat.
        for row in &rows {
            ensure!(
                !row.is_empty() && char::decode_utf16(row.iter().copied()).all(|c| c.is_ok()),
                "invalid inventory checkpoint row"
            );
        }
        catalog.recorder_rows.attach_names(table, rows);
    }
    Ok(catalog)
}

/// Verify an offline checkpoint against a receipt kept outside its directory.
/// This neither grants ownership nor opens a playable world.
pub fn inspect_inventory_checkpoint(root: &Path, expected: &str) -> Result<InventoryReplayReceipt> {
    let directory = inventory_checkpoint::Directory::open(root)?;
    Ok(verify(&directory, expected, |receipt, _, _| Ok(receipt))?.result)
}

/// Read all original container positions and their saved items after full
/// verification. These are source slots, even in a checkpoint with moves.
pub fn with_saved_containers<T>(
    root: &Path,
    expected: &str,
    read: impl FnOnce(InventoryReplayReceipt, &[PreparedContainerManager]) -> Result<T>,
) -> Result<T> {
    with_saved_inventories(root, expected, |receipt, saved| {
        read(receipt, saved.managers)
    })
}

/// Read the original character and container slots together after full
/// verification. No player assignment or native inventory access is required.
pub fn with_saved_inventories<T>(
    root: &Path,
    expected: &str,
    read: impl FnOnce(InventoryReplayReceipt, SavedInventories<'_>) -> Result<T>,
) -> Result<T> {
    let directory = inventory_checkpoint::Directory::open(root)?;
    Ok(verify(&directory, expected, |receipt, _, saved| {
        read(receipt, saved)
    })?
    .result)
}

/// Recover the private player snapshot only after verifying the entire
/// checkpoint, including the saved bags and any move history. The caller
/// still has to establish account authority before any live use.
pub fn open_inventory_players(root: &Path, expected: &str) -> Result<PlayerSnapshot> {
    with_assigned_inventories(root, expected, |_, assigned| {
        Ok(assigned.checkpoints.into_snapshot())
    })
}

/// Stage a fresh offline player store from one verified assignment and bag
/// replay. Keep the checkpoint for fields outside the player projection.
/// This neither opens a destination nor authorizes accounts or world import.
pub fn prepare_inventory_player_snapshot(
    root: &Path,
    expected: &str,
    config: &crate::config::ServerConfig,
) -> Result<crate::simulation::WorldSnapshot> {
    use crate::{network, persistence::SnapshotStore};

    let net = &config.network;
    ensure!(
        !net.enabled && net.player_inventory_transfers,
        "expected offline player inventory transfers"
    );
    config.validate()?;
    let (_, prepared) = network::prepare_cli_run_in_data_dir(
        net,
        network::peer_lab_config(net),
        config.tick_hz,
        &config.data_dir,
    )?;
    let prepared = prepared.context("expected player persistence")?;
    let recipe = prepared
        .inventory
        .as_ref()
        .context("expected player inventory")?;
    let (mut players, bags) = with_assigned_inventories(root, expected, |_, view| {
        let bags: crate::native_player_inventory::PlayerInventorySnapshot =
            if net.player_inventory_assignments {
                view.prepare_assigned_bags(recipe)?.into_section().into()
            } else {
                view.prepare_transfer_bags(recipe)
                    .map_err(staging_bag_refusal)?
                    .into()
            };
        Ok((view.checkpoints.into_snapshot(), bags))
    })?;
    // Rebind growth rows by name before comparing the immutable parts of
    // each caller-supplied baseline to the configured player recipe.
    players
        .open(&prepared.context, &prepared.release)
        .map_err(staging_refusal)?;
    // Report in assignment order, independent of the private account keys.
    if let Some((id, field)) = players
        .records
        .iter()
        .filter_map(|record| {
            let field = record
                .checkpoint
                .recipe_mismatch(&prepared.initial_vitals)?;
            Some((record.id, field))
        })
        .min_by_key(|&(id, _)| id)
    {
        anyhow::bail!("player ID {id} vitals.{field} differs from startup");
    }
    let mut snapshot = network::fresh_configured_snapshot(Some(&prepared), net)?;
    snapshot.native_players = Some(players);
    snapshot.player_inventory = Some(bags);
    SnapshotStore::preflight(&snapshot)?;
    Ok(snapshot)
}

fn staging_bag_refusal(error: anyhow::Error) -> anyhow::Error {
    if error.is::<transfer_bags::StartingTotalsMismatch>() {
        anyhow::anyhow!(
            "{error} (check network.player_inventory_assignments for a fresh schema 17 store)"
        )
    } else {
        error
    }
}

// No destination has been opened. Store recovery advice would send the
// operator to the data directory that supplies the startup catalog.
fn staging_refusal(error: StoreRefusal) -> anyhow::Error {
    let fields = match error {
        StoreRefusal::Prospect => "network.player_persistence.prospect_id".to_owned(),
        StoreRefusal::Map => "network.player_persistence.map_url".to_owned(),
        StoreRefusal::Inputs(names) => {
            let mut fields = names.join(", ");
            fields.push_str(StoreRefusal::input_hint(&names));
            if names.contains(&"network.player_persistence") {
                fields.push_str(
                    " (check network.player_inventory_transfers, network.player_inventory_assignments, network.player_consumption, network.player_depletion_damage and, with survival rules enabled, tick_hz)",
                );
            }
            fields
        }
        StoreRefusal::MissingRow { table, .. } => {
            return anyhow::anyhow!(
                "checkpoint baselines reference a {table} row missing from the startup catalog"
            );
        }
        StoreRefusal::RowOutOfRange { table, .. } => {
            return anyhow::anyhow!(
                "checkpoint baselines reference a {table} row beyond index 255 in the startup catalog"
            );
        }
        StoreRefusal::Invalid(_) => return error.into(),
    };
    anyhow::anyhow!("checkpoint baselines and startup config differ at {fields}")
}

/// Read the players and final inventory state together, without copying
/// the slot arrays. Only invoke the caller after the full replay matches
/// the external receipt. Refuse inventory-only checkpoints and any saved
/// zero quantities, since native slots cannot represent those items.
pub fn with_assigned_inventories<T>(
    root: &Path,
    expected: &str,
    read: impl FnOnce(InventoryReplayReceipt, AssignedInventories<'_>) -> Result<T>,
) -> Result<T> {
    let directory = inventory_checkpoint::Directory::open(root)?;
    Ok(verify(&directory, expected, |receipt, assigned, _| {
        ensure!(
            receipt.preserved_container_zero_quantities() == 0,
            "inventory checkpoint has unplaced items"
        );
        read(
            receipt,
            assigned.context("inventory checkpoint has no assigned players")?,
        )
    })?
    .result)
}

struct Verified<T> {
    candidate: DecodedImportCandidate,
    catalog: ContentCatalog,
    replay: Vec<u8>,
    moves: Vec<InventoryMove>,
    result: T,
}

fn verify<T>(
    directory: &inventory_checkpoint::Directory,
    expected: &str,
    read: impl FnOnce(
        InventoryReplayReceipt,
        Option<AssignedInventories<'_>>,
        SavedInventories<'_>,
    ) -> Result<T>,
) -> Result<Verified<T>> {
    let record = inventory_checkpoint::read(directory, expected)?;
    let candidate = DecodedImportCandidate::from_preserved(record.source.into())?;
    let edited = record.format == 2;
    let mut digest = candidate.replay_digest(&record.replay, edited);
    digest.update(&record.slots);
    ensure!(
        crate::hex_lower(&digest.finalize()) == expected,
        "inventory checkpoint checksum"
    );
    let catalog = checkpoint_catalog(&record.slots)?;
    let moves = if edited {
        #[derive(Deserialize)]
        struct Moves(#[serde(deserialize_with = "sequence::<_,_,MAX_MOVES>")] Vec<InventoryMove>);
        let frame = record
            .slots
            .strip_suffix(b"\n")
            .and_then(|bytes| bytes.rsplit(|&b| b == b'\n').next())
            .context("missing inventory moves")?;
        let _scope = InventoryDecodeScope::enter();
        let Moves(steps) = serde_json::from_slice(frame)?;
        ensure!(!steps.is_empty(), "empty inventory moves");
        steps
    } else {
        Vec::new()
    };
    drop(record.slots);
    let result = candidate.write_replay(
        &catalog,
        &record.replay,
        &moves,
        None,
        None,
        |receipt, assigned, saved| {
            ensure!(
                receipt.sha256() == expected,
                "inventory checkpoint replay mismatch"
            );
            read(receipt, assigned, saved)
        },
    )?;
    Ok(Verified {
        candidate,
        catalog,
        replay: record.replay,
        moves,
        result,
    })
}

/// Verify the parent before deriving anything from its move history. Every
/// output stands alone, even when its parent is no longer available.
pub(crate) fn move_inventory_stack(
    root: &Path,
    expected: &str,
    step: InventoryMove,
    publish: Option<(&Path, &str)>,
) -> Result<InventoryReplayReceipt> {
    let directory = inventory_checkpoint::Directory::open(root)?;
    let mut parent = verify(&directory, expected, |_, _, _| Ok(()))?;
    ensure!(parent.moves.len() < MAX_MOVES, "inventory move limit");
    parent.moves.push(step);
    let destination = match publish {
        Some((path, digest)) => Some((directory.destination(path)?, digest)),
        None => None,
    };
    parent
        .candidate
        .render_checkpoint(&parent.catalog, &parent.replay, &parent.moves, destination)
}
