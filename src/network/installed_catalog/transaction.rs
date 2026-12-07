//! Crash-safe replacement of the receipt-selected runtime input.
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use super::{
    InstalledCatalogKind, OFFICIAL_DATA_PAK, OFFICIAL_INSTALL_RECORD, OFFICIAL_ROW_CATALOG,
    OFFICIAL_SERVER_APP_ID, OfficialInstallRecord, path_present, publish_official_file,
    read_configuration, stage_official_file,
};

pub(super) const INSTALL_TRANSACTION: &str = ".install-transaction.json";

pub(super) type ReceiptDigest = [u8; 32];

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallTransaction {
    previous: Option<ReceiptDigest>,
    next: ReceiptDigest,
    phase: InstallPhase,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum InstallPhase {
    Reserving,
    Publishing { backups: RollbackFiles },
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct RollbackFiles {
    pak: Option<RollbackFile>,
    rows: Option<RollbackFile>,
}

impl RollbackFiles {
    fn get(&self, kind: InstalledCatalogKind) -> Option<&RollbackFile> {
        match kind {
            InstalledCatalogKind::Pak => self.pak.as_ref(),
            InstalledCatalogKind::Rows => self.rows.as_ref(),
        }
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct RollbackFile {
    inode: u64,
    size: u64,
    mode: u32,
    mtime: i64,
    mtime_nsec: i64,
}

impl RollbackFile {
    fn new(metadata: &fs::Metadata) -> Self {
        Self {
            inode: metadata.ino(),
            size: metadata.size(),
            mode: metadata.mode(),
            mtime: metadata.mtime(),
            mtime_nsec: metadata.mtime_nsec(),
        }
    }

    fn matches(&self, metadata: &fs::Metadata) -> bool {
        // A mount's device number can change after reboot. These properties
        // identify the linked inode across remounts. The reader separately
        // verifies the bytes against the previous receipt.
        metadata.ino() == self.inode
            && metadata.size() == self.size
            && metadata.mode() == self.mode
            && metadata.mtime() == self.mtime
            && metadata.mtime_nsec() == self.mtime_nsec
    }

    fn check(&self, path: &Path) -> Result<()> {
        ensure!(
            self.matches(&fs::symlink_metadata(path).context("open official install backup")?),
            "official install backup was replaced"
        );
        Ok(())
    }
}

impl InstallTransaction {
    fn committed(&self, current: Option<ReceiptDigest>) -> Result<bool> {
        if current == Some(self.next) {
            ensure!(
                matches!(self.phase, InstallPhase::Publishing { .. }),
                "official install receipt changed before publication was prepared"
            );
            return Ok(true);
        }
        ensure!(
            current == self.previous,
            "official install receipt does not match the publication transaction"
        );
        Ok(false)
    }

    fn backups(&self) -> Option<&RollbackFiles> {
        match &self.phase {
            InstallPhase::Publishing { backups } => Some(backups),
            InstallPhase::Reserving => None,
        }
    }
}

pub(super) fn receipt_digest(bytes: &[u8]) -> ReceiptDigest {
    Sha256::digest(bytes).into()
}

fn read_transaction(official: &Path) -> Result<Option<InstallTransaction>> {
    let path = official.join(INSTALL_TRANSACTION);
    if !path_present(&path)? {
        return Ok(None);
    }
    let text = read_configuration(&path).context("read official install transaction")?;
    let transaction = serde_json::from_str(&text)
        .map_err(|error| crate::json_parse_error("official install transaction", error))?;
    Ok(Some(transaction))
}

pub(super) fn previous_catalog_path(
    official: &Path,
    receipt: ReceiptDigest,
    kind: InstalledCatalogKind,
) -> Result<Option<PathBuf>> {
    if let Some(transaction) = read_transaction(official)?
        && !transaction.committed(Some(receipt))?
        && let Some(backups) = transaction.backups()
    {
        let backup = backups
            .get(kind)
            .context("the previous install had no copy of this catalog during refresh")?;
        let path = kind.backup_path(official);
        backup.check(&path)?;
        return Ok(Some(path));
    }
    Ok(None)
}

fn save_transaction(
    official: &Path,
    directory: &fs::File,
    transaction: &InstallTransaction,
) -> Result<()> {
    let file = stage_official_file(
        official,
        ".install-transaction-",
        &serde_json::to_vec(transaction)?,
    )?;
    publish_official_file(file, &official.join(INSTALL_TRANSACTION))?;
    directory.sync_all()?;
    Ok(())
}

fn receipt_for_replacement(official: &Path) -> Result<Option<String>> {
    match read_configuration(&official.join(OFFICIAL_INSTALL_RECORD)) {
        Ok(text) => Ok(Some(text)),
        Err(error)
            if error.downcast_ref::<io::Error>().is_none_or(|error| {
                matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                )
            }) =>
        {
            // Missing, oversized, nonregular and non-text receipts do not
            // describe a usable installation. Replace them when possible.
            Ok(None)
        }
        Err(error) => Err(error).context("read previous official install receipt"),
    }
}

fn reserve_backups(official: &Path, receipt: Option<&str>) -> Result<RollbackFiles> {
    let Some(record) = receipt
        .and_then(|text| serde_json::from_str::<OfficialInstallRecord>(text).ok())
        .filter(|record| record.app == OFFICIAL_SERVER_APP_ID && record.file == OFFICIAL_DATA_PAK)
    else {
        return Ok(RollbackFiles::default());
    };
    let pak = reserve_backup(official, InstalledCatalogKind::Pak)?;
    let rows = if record
        .catalog
        .is_some_and(|catalog| catalog.file == OFFICIAL_ROW_CATALOG)
    {
        reserve_backup(official, InstalledCatalogKind::Rows)?
    } else {
        None
    };
    Ok(RollbackFiles { pak, rows })
}

fn reserve_backup(official: &Path, kind: InstalledCatalogKind) -> Result<Option<RollbackFile>> {
    let source = kind.public_path(official);
    let path = kind.backup_path(official);
    let metadata = match fs::symlink_metadata(&source) {
        Ok(metadata) if metadata.is_file() || metadata.is_symlink() => metadata,
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect previous official install"),
    };
    let backup = RollbackFile::new(&metadata);
    if !path_present(&path)? {
        fs::hard_link(&source, &path).context("preserve previous official install")?;
    }
    // A retry can reuse a link made before the prior installer advanced the
    // marker. At this phase the public artifact has yet to be replaced.
    let linked = fs::symlink_metadata(&path)?;
    ensure!(
        linked.dev() == metadata.dev() && backup.matches(&linked),
        "official install backup slot is occupied by a different file"
    );
    sync_parent(&path)?;
    Ok(Some(backup))
}

pub(super) fn sync_parent(path: &Path) -> Result<()> {
    fs::File::open(path.parent().context("official install parent missing")?)?.sync_all()?;
    Ok(())
}

fn clear_transaction(
    official: &Path,
    directory: &fs::File,
    transaction: &InstallTransaction,
) -> Result<()> {
    if let Some(backups) = transaction.backups() {
        for kind in [InstalledCatalogKind::Pak, InstalledCatalogKind::Rows] {
            if let Some(backup) = backups.get(kind) {
                let path = kind.backup_path(official);
                match fs::symlink_metadata(&path) {
                    Ok(metadata) => {
                        ensure!(
                            backup.matches(&metadata),
                            "official install backup was replaced"
                        );
                        fs::remove_file(&path)
                            .context("remove committed official install backup")?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).context("inspect official install backup"),
                }
                sync_parent(&path)?;
            }
        }
    }
    fs::remove_file(official.join(INSTALL_TRANSACTION))
        .context("remove official install transaction")?;
    directory.sync_all()?;
    Ok(())
}

pub(super) fn begin_publication(
    official: &Path,
    directory: &fs::File,
    next: ReceiptDigest,
) -> Result<Option<InstallTransaction>> {
    // A previous rename may be visible after its directory sync failed. Make
    // the observed marker and receipt durable before replacing data or
    // releasing the backup they select. The caller holds the exclusive lock.
    directory
        .sync_all()
        .context("sync official install before publication")?;
    let receipt = receipt_for_replacement(official)?;
    let current = receipt
        .as_deref()
        .map(|text| receipt_digest(text.as_bytes()));
    let mut existing = read_transaction(official)?;
    if let Some(transaction) = &existing
        && transaction.committed(current)?
    {
        clear_transaction(official, directory, transaction)?;
        existing = None;
    }
    let mut transaction = if let Some(transaction) = existing {
        transaction
    } else {
        ensure!(
            !path_present(&InstalledCatalogKind::Pak.backup_path(official))?
                && !path_present(&InstalledCatalogKind::Rows.backup_path(official))?,
            "official install backup slot is occupied without a publication transaction"
        );
        if current == Some(next) {
            // Every replacement matches the current receipt, including its
            // projection digest. No rollback is needed for an identical install.
            return Ok(None);
        }
        let transaction = InstallTransaction {
            previous: current,
            next,
            phase: InstallPhase::Reserving,
        };
        // Reserve ownership before linking anything. Until the Publishing
        // marker is durable, installers leave the public artifacts alone.
        save_transaction(official, directory, &transaction)?;
        transaction
    };

    let mut changed = false;
    if let Some(backups) = transaction.backups() {
        for kind in [InstalledCatalogKind::Pak, InstalledCatalogKind::Rows] {
            if let Some(backup) = backups.get(kind) {
                backup.check(&kind.backup_path(official))?;
            }
        }
    } else {
        let backups = reserve_backups(official, receipt.as_deref())?;
        transaction.phase = InstallPhase::Publishing { backups };
        changed = true;
    }
    if Some(next) != transaction.previous && next != transaction.next {
        transaction.next = next;
        changed = true;
    }
    if changed {
        save_transaction(official, directory, &transaction)?;
    }
    Ok(Some(transaction))
}

pub(super) fn finish_publication(
    official: &Path,
    directory: &fs::File,
    transaction: Option<InstallTransaction>,
    committed: ReceiptDigest,
) -> Result<()> {
    if let Some(mut transaction) = transaction {
        if committed != transaction.next {
            // A retry restored the previous receipt. Until this marker is
            // synced it must still be able to use the previous snapshot.
            ensure!(
                transaction.previous == Some(committed),
                "unexpected official install commit"
            );
            transaction.next = committed;
            save_transaction(official, directory, &transaction)?;
        }
        clear_transaction(official, directory, &transaction)?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn reserve_only(
    official: &Path,
    directory: &fs::File,
    next: ReceiptDigest,
    link: bool,
) -> Result<()> {
    let receipt = receipt_for_replacement(official)?;
    let reservation = InstallTransaction {
        previous: receipt
            .as_deref()
            .map(|text| receipt_digest(text.as_bytes())),
        next,
        phase: InstallPhase::Reserving,
    };
    save_transaction(official, directory, &reservation)?;
    if link {
        reserve_backups(official, receipt.as_deref())?;
    }
    Ok(())
}
