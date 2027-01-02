//! Install and verify the protocol row catalog for the pinned server release.
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

#[cfg(test)]
use anyhow::bail;
use anyhow::{Context, Result, ensure};
use rustix::fs::{FlockOperation, Mode, OFlags};
use sha2::{Digest, Sha256};

use super::{
    CHARACTER_GROWTH_TABLE, FACTION_MISSIONS_TABLE, INVENTORY_ID_TABLE, INVENTORY_INFO_TABLE,
    INVENTORY_TABLE, ITEMABLE_TABLE, ITEMS_STATIC_TABLE, MODIFIER_STATES_TABLE,
    PROSPECT_LIST_TABLE, PROSPECT_STATS_TABLE, QUESTS_TABLE, SESSION_FLAGS_TABLE,
    STARTING_STATS_TABLE, TAG_QUERIES_TABLE,
};
mod directories;
pub(crate) use directories::prepare_official_directories;
mod transaction;
use transaction::{
    INSTALL_TRANSACTION, ReceiptDigest, begin_publication, finish_publication,
    previous_catalog_path, receipt_digest, sync_parent,
};

use crate::{
    config::{MAX_CONFIG_BYTES, read_configuration},
    data_pak::{DataPak, DataTables, ProtocolRowCatalog, RowCatalogSource},
    experimental::release::{ReleasePin, ReleaseProfile},
};

/// The free official ICARUS dedicated server's Steam app (F-828).
pub use crate::experimental::release::DEDICATED_SERVER_APP_ID as OFFICIAL_SERVER_APP_ID;

/// Where `install-official-data` puts the official server's files, below
/// the data directory.
pub const OFFICIAL_DIR: &str = "official";
/// The official server's data tables (F-829).
pub const OFFICIAL_DATA_PAK: &str = "Icarus/Content/Data/data.pak";
/// A bounded projection of the official runtime protocol row identities.
pub const OFFICIAL_ROW_CATALOG: &str = "row-identities.json";
const OFFICIAL_INSTALL_RECORD: &str = "install.json";

// New installs also survey optional door identities. Keep the required
// set unchanged so pre-door installs still serve other configurations.
pub(super) const DOOR_TABLES: [&str; 2] = ["D_Interactable", "D_Interactions"];

// Keep in step with the production DataTables consumers, including optional
// restore, inventory and authored prospect tables. Surveyed absence is
// distinct from the artifact leaving a table out. Import resolves installed
// row identities only from this survey.
pub(crate) const RUNTIME_ROW_TABLES: &[&str] = &[
    SESSION_FLAGS_TABLE,
    FACTION_MISSIONS_TABLE,
    QUESTS_TABLE,
    INVENTORY_TABLE,
    INVENTORY_INFO_TABLE,
    INVENTORY_ID_TABLE,
    ITEMS_STATIC_TABLE,
    ITEMABLE_TABLE,
    TAG_QUERIES_TABLE,
    STARTING_STATS_TABLE,
    CHARACTER_GROWTH_TABLE,
    crate::pawn_stats::STATS_TABLE,
    MODIFIER_STATES_TABLE,
    "D_Decayable",
    "D_Equippable",
    "D_Armour",
    "D_ArmourSets",
    "D_ArmourSetBonus",
    "D_Alterations",
    PROSPECT_LIST_TABLE,
    PROSPECT_STATS_TABLE,
];

#[derive(Debug, serde::Deserialize)]
struct OfficialInstallRecord {
    app: u32,
    build_id: u64,
    file: String,
    size: u64,
    sha256: String,
    #[serde(default, deserialize_with = "present_row_catalog")]
    catalog: Option<InstalledRowCatalogRecord>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InstalledRowCatalogRecord {
    file: String,
    size: u64,
    sha256: String,
}

fn present_row_catalog<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<InstalledRowCatalogRecord>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

impl OfficialInstallRecord {
    fn validate_source_file(&self) -> Result<()> {
        ensure!(
            self.file == OFFICIAL_DATA_PAK,
            "official data install file does not match {}",
            OFFICIAL_DATA_PAK
        );
        Ok(())
    }

    fn source(&self) -> RowCatalogSource {
        RowCatalogSource {
            app: self.app,
            build_id: self.build_id,
            size: self.size,
            sha256: self.sha256.clone(),
        }
    }
}

#[derive(Debug)]
pub(super) struct OfficialDataLock {
    file: fs::File,
}

impl Drop for OfficialDataLock {
    fn drop(&mut self) {
        // A fork can retain a copy of the open file description until exec
        // even with CLOEXEC. Release the lock when its owner leaves scope.
        let _ = self.file.unlock();
    }
}

/// The installer holds an exclusive lock through publication. Startup
/// holds a shared lock while it opens and verifies the selected pair.
pub(super) fn lock_official_data(
    official: &Path,
    operation: FlockOperation,
) -> Result<OfficialDataLock> {
    let file = fs::File::from(
        rustix::fs::open(
            official,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .context("open official data directory")?,
    );
    rustix::fs::flock(&file, operation).context("lock official data directory")?;
    Ok(OfficialDataLock { file })
}

pub(crate) fn validate_official_profile(profile: &ReleaseProfile) -> Result<()> {
    ensure!(
        profile.pin.app_id == OFFICIAL_SERVER_APP_ID,
        "release profile app_id {} does not match the official server app {}",
        profile.pin.app_id,
        OFFICIAL_SERVER_APP_ID
    );
    Ok(())
}

pub(super) enum InstalledCatalog {
    Pak(DataPak),
    Rows(ProtocolRowCatalog),
}

#[derive(Clone, Copy)]
pub(crate) enum InstalledCatalogKind {
    Pak,
    Rows,
}

impl InstalledCatalogKind {
    fn public_path(self, official: &Path) -> PathBuf {
        official.join(match self {
            Self::Pak => OFFICIAL_DATA_PAK,
            Self::Rows => OFFICIAL_ROW_CATALOG,
        })
    }

    fn backup_path(self, official: &Path) -> PathBuf {
        self.public_path(official).with_file_name(match self {
            Self::Pak => ".previous-data.pak",
            Self::Rows => ".previous-row-identities.json",
        })
    }
}

impl InstalledCatalog {
    pub(super) fn into_tables(self, gameplay: &[u8]) -> Result<(DataTables, InstalledCatalogKind)> {
        match self {
            Self::Pak(pak) => Ok((
                DataTables::runtime_with_catalog_bytes(gameplay, || Ok(pak))?,
                InstalledCatalogKind::Pak,
            )),
            Self::Rows(catalog) => Ok((
                DataTables::runtime_catalog_bytes(catalog, gameplay)?,
                InstalledCatalogKind::Rows,
            )),
        }
    }
}

fn path_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

pub(super) fn installation_present(official: &Path) -> Result<bool> {
    Ok(install_metadata_present(official)? || official.join(OFFICIAL_DATA_PAK).is_file())
}

fn install_metadata_present(official: &Path) -> Result<bool> {
    Ok(path_present(&official.join(OFFICIAL_INSTALL_RECORD))?
        || path_present(&official.join(INSTALL_TRANSACTION))?
        || path_present(&official.join(OFFICIAL_ROW_CATALOG))?)
}

fn read_installed_receipt(
    official: &Path,
    pin: Option<&ReleasePin>,
) -> Result<(OfficialInstallRecord, ReceiptDigest)> {
    let record_path = official.join(OFFICIAL_INSTALL_RECORD);
    let record_text = read_configuration(&record_path).with_context(|| {
        format!(
            "read official data install record {}",
            record_path.display()
        )
    })?;
    let record: OfficialInstallRecord = serde_json::from_str(&record_text)
        .map_err(|error| crate::json_parse_error("official data install record", error))?;
    let app_id = pin.map_or(OFFICIAL_SERVER_APP_ID, |pin| pin.app_id);
    ensure!(
        app_id == OFFICIAL_SERVER_APP_ID && record.app == app_id,
        "official data install app {} does not match release app {app_id} or the official server",
        record.app,
    );
    if let Some(pin) = pin {
        ensure!(
            record.build_id == pin.build_id,
            "official data install build {} does not match release build {}",
            record.build_id,
            pin.build_id
        );
    }
    record.validate_source_file()?;
    Ok((record, receipt_digest(record_text.as_bytes())))
}

fn official_pak_directory(path: &Path) -> Option<&Path> {
    if !path.ends_with(OFFICIAL_DATA_PAK) {
        return None;
    }
    let official = path.ancestors().nth(4)?;
    if official.as_os_str().is_empty() {
        Some(Path::new("."))
    } else {
        Some(official)
    }
}

fn same_pak(path: &Path, resolved: Option<&Path>, expected: &Path) -> bool {
    path == expected
        || resolved
            .is_some_and(|resolved| fs::canonicalize(expected).ok().as_deref() == Some(resolved))
        || (path.file_name() == expected.file_name()
            && path
                .parent()
                .zip(expected.parent())
                .is_some_and(|(left, right)| {
                    fs::canonicalize(left)
                        .is_ok_and(|left| fs::canonicalize(right).is_ok_and(|right| left == right))
                }))
}

fn fold_pak_detour(path: &Path) -> Option<PathBuf> {
    let mut prefix = PathBuf::new();
    let mut components = path.components();
    while let Some(component) = components.next() {
        // An ordinary directory followed by `..` can be removed even when
        // an earlier directory is a link. Check that the kernel can search
        // through the detour before removing it.
        if component == Component::ParentDir
            && prefix.file_name().is_some()
            && fs::symlink_metadata(&prefix).is_ok_and(|metadata| metadata.is_dir())
            && fs::metadata(prefix.join("..")).is_ok()
        {
            prefix.pop();
            let suffix = components.as_path();
            if !suffix.as_os_str().is_empty() {
                prefix.push(suffix);
            }
            return Some(prefix);
        }
        prefix.push(component);
    }
    None
}

fn expand_pak_path(path: &Path, remaining_links: &mut usize) -> Option<PathBuf> {
    let mut prefix = PathBuf::new();
    let mut components = path.components();
    while let Some(component) = components.next() {
        prefix.push(component);
        if !matches!(component, Component::Normal(_)) {
            continue;
        }
        if !fs::symlink_metadata(&prefix).ok()?.is_symlink() {
            continue;
        }
        *remaining_links = remaining_links.checked_sub(1)?;
        let target = fs::read_link(&prefix).ok()?;
        prefix.pop();
        prefix.push(target);
        let suffix = components.as_path();
        if !suffix.as_os_str().is_empty() {
            prefix.push(suffix);
        }
        return Some(prefix);
    }
    None
}

fn requires_directory(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.ends_with(b"/") || bytes.ends_with(b"/.")
}

// Use the working directory's name to recognize a shortened managed slot,
// but open its receipt relative to the caller's directory. Its ancestors
// need not be searchable by absolute path.
fn configured_slot(path: &Path, cwd: Option<&Path>) -> Option<PathBuf> {
    if let Some(official) = official_pak_directory(path) {
        return Some(official.to_path_buf());
    }
    if path.is_absolute() {
        return None;
    }
    let mut name = cwd?;
    let mut relative = PathBuf::from(".");
    let mut suffix = path.strip_prefix(".").unwrap_or(path);
    while let Ok(rest) = suffix.strip_prefix("..") {
        name = name.parent().unwrap_or(name);
        relative.push("..");
        suffix = rest;
    }
    let full = name.join(suffix);
    let official = official_pak_directory(&full)?;
    for _ in name.strip_prefix(official).ok()?.components() {
        relative.push("..");
    }
    Some(relative)
}

fn configured_pak_root(
    path: &Path,
    official_hint: Option<&Path>,
    open_error: Option<io::ErrorKind>,
) -> Result<Option<PathBuf>> {
    let cwd = path
        .is_relative()
        .then(std::env::current_dir)
        .and_then(Result::ok);
    let mut candidate = path.to_path_buf();
    // A receipt can recover a missing public file. Retain the longstanding
    // direct managed-slot spelling with a directory suffix. For aliases,
    // preserve kernel lookup errors before examining receipt candidates.
    let direct_directory_suffix = open_error == Some(io::ErrorKind::NotADirectory)
        && requires_directory(path)
        && configured_slot(&candidate, cwd.as_deref()).is_some();
    if open_error.is_some_and(|kind| kind != io::ErrorKind::NotFound)
        && !direct_directory_suffix
        // A successful lookup can still lead to an unreadable public file.
        // Keep receipt recovery available when only the file open fails.
        && fs::metadata(path).is_err()
    {
        return Ok(None);
    }

    // The full path after one link expansion can still name the managed slot
    // even when a later directory link takes the file outside the install.
    // The first slot with metadata owns an explicit path through two installs.
    // Match Linux's limit on link traversals in a pathname lookup.
    let mut remaining_links = 40;
    let mut initial = true;
    loop {
        // Components omit a trailing slash or dot, which require a directory
        // when they follow a file alias. Keep the original open error in that case.
        let requires_directory = requires_directory(if initial { path } else { &candidate });
        if (initial || !requires_directory)
            && let Some(official) = configured_slot(&candidate, cwd.as_deref())
            && install_metadata_present(&official)?
        {
            return Ok(Some(official));
        }
        if requires_directory {
            break;
        }
        let Some(expanded) = fold_pak_detour(&candidate)
            .or_else(|| expand_pak_path(&candidate, &mut remaining_links))
        else {
            break;
        };
        candidate = expanded;
        initial = false;
    }

    let resolved = fs::canonicalize(path).ok();
    let physical = resolved.as_deref().and_then(official_pak_directory);
    if let Some(official) = physical
        && install_metadata_present(official)?
    {
        return Ok(Some(official.to_path_buf()));
    }
    if let Some(official) = official_hint
        && same_pak(path, resolved.as_deref(), &official.join(OFFICIAL_DATA_PAK))
    {
        return Ok(Some(official.to_path_buf()));
    }
    Ok([official_pak_directory(path), physical]
        .into_iter()
        .flatten()
        .find(|candidate| candidate.ends_with(OFFICIAL_DIR))
        .map(Path::to_path_buf))
}

/// Keep explicit choice of pak-backed tables. The compatibility path is
/// receipt-selected whenever installed metadata exists, including across a
/// failed refresh. An ordinary operator-supplied path remains independent.
pub(super) fn open_configured_data_pak(
    path: &Path,
    official_hint: Option<&Path>,
    release_pin: impl FnOnce() -> Result<Option<ReleasePin>>,
) -> Result<DataPak> {
    // Pin the raw fallback before checking whether an installer owns the path.
    // A first install can publish its marker and replace the pak during discovery.
    let raw = DataPak::open_file(path);
    let open_error = raw
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<io::Error>())
        .map(io::Error::kind);
    let Some(official) = configured_pak_root(path, official_hint, open_error)? else {
        return DataPak::from_file(raw?, None);
    };
    // A conventional path can be an ordinary explicit pak. Searching for
    // install metadata needs no directory read permission. The installer
    // publishes its marker before replacing the pak, so a metadata-free
    // read uses the handle pinned before this search, even if installation
    // starts immediately afterward.
    if !install_metadata_present(&official)? {
        return DataPak::from_file(raw?, None);
    }
    let _lock = lock_official_data(&official, FlockOperation::NonBlockingLockShared)?;
    if !install_metadata_present(&official)? {
        return DataPak::from_file(raw?, None);
    }
    let pin = release_pin()?;
    let (record, receipt) = read_installed_receipt(&official, pin.as_ref())?;
    let kind = InstalledCatalogKind::Pak;
    let path = previous_catalog_path(&official, receipt, kind)?
        .unwrap_or_else(|| kind.public_path(&official));
    open_receipt_pak(&path, &record)
}

fn open_receipt_pak(path: &Path, record: &OfficialInstallRecord) -> Result<DataPak> {
    DataPak::open_with_digest(path, Some((record.size, &record.sha256)))
        .with_context(|| format!("verify official data pak {}", path.display()))
}

pub(super) fn open_installed_catalog(
    official: &Path,
    profile: &ReleaseProfile,
    projection_required: bool,
) -> Result<InstalledCatalog> {
    validate_official_profile(profile)?;
    let _lock = lock_official_data(official, FlockOperation::NonBlockingLockShared)?;
    let (record, receipt) = read_installed_receipt(official, Some(&profile.pin))?;
    ensure!(
        !projection_required || record.catalog.is_some(),
        "official data install record has no row catalog; refresh with install-official-data"
    );
    if let Some(catalog) = &record.catalog {
        ensure!(
            catalog.file == OFFICIAL_ROW_CATALOG,
            "installed row catalog file does not match {OFFICIAL_ROW_CATALOG}"
        );
        let kind = InstalledCatalogKind::Rows;
        let path = previous_catalog_path(official, receipt, kind)?
            .unwrap_or_else(|| kind.public_path(official));
        return ProtocolRowCatalog::load(
            &path,
            (catalog.size, &catalog.sha256),
            &record.source(),
            RUNTIME_ROW_TABLES,
        )
        .map(InstalledCatalog::Rows)
        .with_context(|| format!("verify installed row catalog {}", path.display()));
    }
    let kind = InstalledCatalogKind::Pak;
    let previous = previous_catalog_path(official, receipt, kind)?;
    ensure!(
        previous.is_some() || !path_present(&official.join(OFFICIAL_ROW_CATALOG))?,
        "official data install record has no row catalog; refresh with install-official-data"
    );
    let path = previous.unwrap_or_else(|| kind.public_path(official));
    open_receipt_pak(&path, &record).map(InstalledCatalog::Pak)
}

#[cfg(test)]
pub(super) fn open_installed_data_pak(
    official: &Path,
    profile: &ReleaseProfile,
) -> Result<DataPak> {
    match open_installed_catalog(official, profile, false)? {
        InstalledCatalog::Pak(pak) => Ok(pak),
        InstalledCatalog::Rows(_) => bail!("expected a legacy pak installation"),
    }
}

fn stage_official_file(
    official: &Path,
    prefix: &str,
    bytes: &[u8],
) -> Result<tempfile::NamedTempFile> {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .permissions(fs::Permissions::from_mode(0o644))
        .tempfile_in(official)
        .with_context(|| format!("stage {prefix} in {}", official.display()))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn stage_install_record(
    official: &Path,
    record: &serde_json::Value,
) -> Result<(tempfile::NamedTempFile, ReceiptDigest)> {
    let bytes = serde_json::to_vec_pretty(record)?;
    ensure!(
        bytes.len() as u64 <= MAX_CONFIG_BYTES,
        "official data install record exceeds 64 KiB"
    );
    let file = stage_official_file(official, ".install-record-", &bytes)?;
    Ok((file, receipt_digest(&bytes)))
}

fn publish_official_file(file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    file.persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("publish {}", path.display()))?;
    Ok(())
}

struct StagedInstall {
    record: serde_json::Value,
    projection: tempfile::NamedTempFile,
    receipt: tempfile::NamedTempFile,
    digest: ReceiptDigest,
}

fn stage_install(
    official: &Path,
    staged_pak: &Path,
    mut record: serde_json::Value,
) -> Result<StagedInstall> {
    let input: OfficialInstallRecord = serde_json::from_value(record.clone())
        .map_err(|error| crate::json_parse_error("official data install record", error))?;
    input.validate_source_file()?;
    ensure!(
        input.app == OFFICIAL_SERVER_APP_ID && input.catalog.is_none(),
        "invalid staged official data install record"
    );
    let pak_path = official.join(OFFICIAL_DATA_PAK);
    ensure!(
        staged_pak != pak_path && fs::symlink_metadata(staged_pak)?.is_file(),
        "staged official pak must be a separate regular file"
    );
    let survey = [RUNTIME_ROW_TABLES, &DOOR_TABLES].concat();
    let bytes = ProtocolRowCatalog::project(staged_pak, input.source(), &survey)?.encode()?;
    record["catalog"] = serde_json::json!({
        "file": OFFICIAL_ROW_CATALOG,
        "size": bytes.len(),
        "sha256": crate::hex_lower(&Sha256::digest(&bytes)),
    });
    let projection = stage_official_file(official, ".row-catalog-", &bytes)?;
    let (receipt, digest) = stage_install_record(official, &record)?;
    Ok(StagedInstall {
        record,
        projection,
        receipt,
        digest,
    })
}

/// Stage a row-identity projection from the verified download, then publish
/// it, the compatibility pak and the receipt under the same directory lock.
/// The caller owns the staged pak, which must be on the same filesystem as
/// the final pak. The receipt is written last to commit the checked pair.
pub fn publish_official_row_catalog(
    official: &Path,
    staged_pak: &Path,
    record: serde_json::Value,
) -> Result<serde_json::Value> {
    ensure!(official.is_dir(), "official install directory missing");
    let StagedInstall {
        record,
        projection,
        receipt,
        digest,
    } = stage_install(official, staged_pak, record)?;
    fs::File::open(staged_pak)?
        .sync_all()
        .context("sync staged official pak")?;
    let pak_path = official.join(OFFICIAL_DATA_PAK);
    prepare_official_directories(official)?;

    let lock = lock_official_data(official, FlockOperation::NonBlockingLockExclusive)?;
    let directory = &lock.file;
    let transaction = begin_publication(official, directory, digest)?;
    publish_official_file(projection, &official.join(OFFICIAL_ROW_CATALOG))?;
    directory.sync_all()?;
    fs::rename(staged_pak, &pak_path).context("publish official data pak")?;
    sync_parent(&pak_path)?;
    publish_official_file(receipt, &official.join(OFFICIAL_INSTALL_RECORD))?;
    directory.sync_all()?;
    finish_publication(official, directory, transaction, digest)?;
    Ok(record)
}

/// Write `record` as `install.json` in `official` durably: a synced
/// temporary file renamed into place, then the directory synced, so a
/// crash leaves the old record or the new one, never a partial file.
/// A caller replacing an installed pair holds the exclusive catalog lock.
pub fn write_install_record(official: &Path, record: &serde_json::Value) -> Result<()> {
    let (receipt, _) = stage_install_record(official, record)?;
    publish_official_file(receipt, &official.join(OFFICIAL_INSTALL_RECORD))?;
    fs::File::open(official)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
