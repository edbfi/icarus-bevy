//! An offline checkpoint holds the same canonical stream as the replay receipt.
//! Inputs are the first three catalog frames and, in v2, the last frame of
//! ordered moves. Reconstruct the entire stream, including all final slots.
use std::{io, path::Path};

use super::*;
use crate::{
    data_pak::MAX_TABLE_ROWS, import_plan::RecorderRowTable,
    native_inventory::MAX_INVENTORY_STATE_BYTES, persistence::inventory_checkpoint,
};

#[derive(Default)]
struct Slots(Vec<u8>);

impl Write for Slots {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_INVENTORY_STATE_BYTES - self.0.len() {
            return Err(io::Error::other("inventory checkpoint size"));
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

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
        // A preview must fit the same stream limit as a published copy.
        let mut slots = Slots::default();
        let receipt = self.write_replay(catalog, replay, moves, &mut slots)?;
        if let Some((destination, expected)) = publish {
            ensure!(
                receipt.sha256() == expected,
                "inventory checkpoint mismatch"
            );
            inventory_checkpoint::publish(
                destination,
                self.preserved(),
                replay,
                &slots.0,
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
    Ok(verify(&directory, expected)?.receipt)
}

struct Verified {
    candidate: DecodedImportCandidate,
    catalog: ContentCatalog,
    replay: Vec<u8>,
    moves: Vec<InventoryMove>,
    receipt: InventoryReplayReceipt,
}

fn verify(directory: &inventory_checkpoint::Directory, expected: &str) -> Result<Verified> {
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
    let receipt = candidate.write_replay(&catalog, &record.replay, &moves, &mut io::sink())?;
    ensure!(
        receipt.sha256() == expected,
        "inventory checkpoint replay mismatch"
    );
    Ok(Verified {
        candidate,
        catalog,
        replay: record.replay,
        moves,
        receipt,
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
    let mut parent = verify(&directory, expected)?;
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
