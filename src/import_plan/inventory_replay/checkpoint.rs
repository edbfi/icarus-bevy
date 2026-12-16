//! An offline checkpoint holds the same canonical stream as the replay receipt.
//! Only the first three frames are inputs to replay. All remaining frames must
//! match what the preserved payload and declarations produce.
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
        let mut slots = Slots::default();
        let receipt = self.write_replay(catalog, replay, &mut slots)?;
        ensure!(
            receipt.sha256() == expected,
            "inventory checkpoint mismatch"
        );
        inventory_checkpoint::publish(destination, self.preserved(), replay, &slots.0, expected)?;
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
    let record = inventory_checkpoint::read(root, expected)?;
    let candidate = DecodedImportCandidate::from_preserved(record.source.into())?;
    let mut digest = candidate.replay_digest(&record.replay);
    digest.update(&record.slots);
    ensure!(
        crate::hex_lower(&digest.finalize()) == expected,
        "inventory checkpoint checksum"
    );
    let catalog = checkpoint_catalog(&record.slots)?;
    drop(record.slots);
    let receipt = candidate.replay_inventories(&catalog, &record.replay)?;
    ensure!(
        receipt.sha256() == expected,
        "inventory checkpoint replay mismatch"
    );
    Ok(receipt)
}
