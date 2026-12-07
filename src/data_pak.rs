//! Data tables from the official dedicated server's `Icarus/Content/Data/data.pak`.
//!
//! The free, public dedicated server ships its data tables as JSON members of
//! an unencrypted Unreal pak (version 11, F-829). Runtime use is restricted
//! to row names and ordering; gameplay values come from an independently
//! authored profile. A replicated row handle's index is the row's position in its
//! table's `Rows` array (F-830). This reader is independently authored from
//! the pak layout the repository's own pak metadata tool reads; it accepts
//! only unencrypted version-11 paks with stored or Zlib members, within fixed
//! bounds, and reports names and counts only in its errors.
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

mod row_catalog;

pub use row_catalog::{ProtocolRowCatalog, RowCatalogSource};

/// Largest accepted pak file.
pub const MAX_PAK_BYTES: u64 = 256 * 1024 * 1024;
/// Largest accepted pak index or directory index.
pub const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;
/// Largest accepted member, stored or decompressed.
pub const MAX_MEMBER_BYTES: u64 = 64 * 1024 * 1024;
/// Most members a pak may list.
pub const MAX_MEMBERS: usize = 100_000;
/// Most rows a table may hold.
pub const MAX_TABLE_ROWS: usize = 65_536;
/// Largest independently authored gameplay profile.
pub const MAX_GAMEPLAY_BYTES: u64 = 8 * 1024 * 1024;
/// Aggregate catalog rows a sparse schema-2 recipe may expand into objects.
/// This bounds per-row allocations independently of the recipe's byte size.
pub const MAX_NORMALIZED_GAMEPLAY_ROWS: usize = 262_144;
/// Aggregate UTF-8 catalog row-name bytes copied by schema-2 normalization.
pub const MAX_NORMALIZED_GAMEPLAY_NAME_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct NormalizedGameplayBudget {
    rows: usize,
    name_bytes: usize,
}

impl NormalizedGameplayBudget {
    fn charge(&mut self, rows: usize, name_bytes: usize) -> Result<()> {
        let rows = self
            .rows
            .checked_add(rows)
            .context("authored gameplay normalized row limit")?;
        let name_bytes = self
            .name_bytes
            .checked_add(name_bytes)
            .context("authored gameplay normalized name byte limit")?;
        ensure!(
            rows <= MAX_NORMALIZED_GAMEPLAY_ROWS,
            "authored gameplay normalized row limit"
        );
        ensure!(
            name_bytes <= MAX_NORMALIZED_GAMEPLAY_NAME_BYTES,
            "authored gameplay normalized name byte limit"
        );
        self.rows = rows;
        self.name_bytes = name_bytes;
        Ok(())
    }
}

type TableObjects = Vec<serde_json::Map<String, serde_json::Value>>;

/// A runtime catalog is a row-identity input, so every name must identify one
/// position unambiguously. Empty or repeated names would make a row handle
/// depend on the first-match traversal used by consumers (F-830, F-993).
fn validate_catalog_rows(table: &str, rows: &[String]) -> Result<()> {
    let mut names = std::collections::BTreeSet::new();
    for row in rows {
        ensure!(
            !row.is_empty(),
            "catalog table {table} has an empty row name"
        );
        ensure!(
            names.insert(row),
            "catalog table {table} has duplicate row names"
        );
    }
    Ok(())
}

/// Gameplay definitions authored separately from the official identity catalog.
/// Schema 1 supplies every catalog row in order. Schema 2 supplies overrides
/// by exact row name; unlisted catalog rows have only their name, so native
/// parser defaults apply. Neither schema fills omitted tables from the pak.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthoredGameplay {
    schema_version: u32,
    tables: BTreeMap<String, TableObjects>,
}

const FOOTER_BYTES: u64 = 221;
const PAK_MAGIC: u32 = 0x5A6F_12E1;
const PAK_VERSION: u32 = 11;
/// The serialized member header without compression blocks.
const MEMBER_HEADER_BYTES: u64 = 53;

/// One member's location and encoding, from the encoded index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    offset: u64,
    size: u64,
    uncompressed: u64,
    /// 0 for stored, else a 1-based index into the footer's method names.
    method: u32,
    blocks: u32,
}

/// An opened data pak: its member paths (mount-relative) and entries.
pub struct DataPak {
    file: File,
    file_bytes: u64,
    methods: Vec<String>,
    members: BTreeMap<String, Entry>,
}

impl std::fmt::Debug for DataPak {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DataPak")
            .field("members", &self.members.len())
            .finish_non_exhaustive()
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .context("pak index truncated")?;
        let taken = &self.bytes[self.at..end];
        self.at = end;
        Ok(taken)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }

    /// An `FString`: positive counts are narrow bytes, negative UTF-16
    /// units, both with a terminator.
    fn string(&mut self) -> Result<String> {
        let count = self.i32()?;
        if count >= 0 {
            let count = usize::try_from(count)?;
            ensure!(count <= 4096, "pak string too long");
            let bytes = self.take(count)?;
            let text = bytes
                .strip_suffix(&[0])
                .context("pak string unterminated")?;
            Ok(std::str::from_utf8(text)
                .context("pak string is not UTF-8")?
                .to_owned())
        } else {
            let units = usize::try_from(count.unsigned_abs())?;
            ensure!(units <= 4096, "pak string too long");
            let bytes = self.take(units * 2)?;
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            let text = units
                .strip_suffix(&[0])
                .context("pak string unterminated")?;
            String::from_utf16(text).context("pak string is not UTF-16")
        }
    }
}

fn read_at(file: &mut File, offset: u64, length: u64) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; usize::try_from(length)?];
    file.read_exact(&mut bytes).context("pak read truncated")?;
    Ok(bytes)
}

/// Decode one encoded index entry at `location`.
fn decode_entry(encoded: &[u8], location: usize) -> Result<Entry> {
    let mut cursor = Cursor {
        bytes: encoded,
        at: location,
    };
    let bits = cursor.u32()?;
    if bits & 63 == 63 {
        cursor.u32()?;
    }
    ensure!(
        (bits >> 22) & 1 == 0,
        "encrypted pak members are unsupported"
    );
    let method = (bits >> 23) & 63;
    let blocks = (bits >> 6) & 0xFFFF;
    let offset = if bits >> 31 == 1 {
        u64::from(cursor.u32()?)
    } else {
        cursor.u64()?
    };
    let uncompressed = if bits & 0x4000_0000 != 0 {
        u64::from(cursor.u32()?)
    } else {
        cursor.u64()?
    };
    let size = if method == 0 {
        uncompressed
    } else if bits & 0x2000_0000 != 0 {
        u64::from(cursor.u32()?)
    } else {
        cursor.u64()?
    };
    ensure!(
        uncompressed <= MAX_MEMBER_BYTES && size <= MAX_MEMBER_BYTES,
        "pak member exceeds the member bound"
    );
    ensure!(method != 0 || blocks == 0, "stored pak member lists blocks");
    Ok(Entry {
        offset,
        size,
        uncompressed,
        method,
        blocks,
    })
}

impl DataPak {
    /// Open a regular pak file and read its index (no member data).
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_digest(path, None)
    }

    /// Validate the installer digest and parse the same open file. An
    /// installer can replace the pathname after this handle has been opened.
    pub(crate) fn open_with_digest(path: &Path, expected: Option<(u64, &str)>) -> Result<Self> {
        Self::from_file(Self::open_file(path)?, expected)
    }

    pub(crate) fn open_file(path: &Path) -> Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(crate::nonblocking_flag())
            .open(path)
            .context("open data pak")
    }

    pub(crate) fn from_file(mut file: File, expected: Option<(u64, &str)>) -> Result<Self> {
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "data pak must be a regular file");
        let file_bytes = metadata.len();
        ensure!(
            (FOOTER_BYTES..=MAX_PAK_BYTES).contains(&file_bytes),
            "data pak size outside 221 B..=256 MiB"
        );
        if let Some((size, sha256)) = expected {
            ensure!(
                file_bytes == size,
                "data pak size differs from install.json"
            );
            let mut input = (&mut file).take(file_bytes + 1);
            let mut hash = Sha256::new();
            let mut buffer = [0; 16 * 1024];
            let mut bytes = 0;
            loop {
                let count = match input.read(&mut buffer) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    result => result.context("hash installed data pak")?,
                };
                if count == 0 {
                    break;
                }
                hash.update(&buffer[..count]);
                bytes += count as u64;
            }
            ensure!(
                bytes == size && crate::hex_lower(&hash.finalize()) == sha256,
                "data pak SHA-256 differs from install.json"
            );
        }
        let footer = read_at(&mut file, file_bytes - FOOTER_BYTES, FOOTER_BYTES)?;
        let mut cursor = Cursor {
            bytes: &footer,
            at: 16,
        };
        ensure!(
            cursor.take(1)?[0] == 0,
            "encrypted pak indexes are unsupported"
        );
        ensure!(cursor.u32()? == PAK_MAGIC, "not a pak file");
        ensure!(cursor.u32()? == PAK_VERSION, "unsupported pak version");
        let index_offset = cursor.u64()?;
        let index_bytes = cursor.u64()?;
        cursor.take(20)?;
        let mut methods = Vec::new();
        for _ in 0..5 {
            let slot = cursor.take(32)?;
            let end = slot.iter().position(|byte| *byte == 0).unwrap_or(32);
            methods.push(String::from_utf8_lossy(&slot[..end]).into_owned());
        }
        ensure!(
            index_bytes <= MAX_INDEX_BYTES
                && index_offset
                    .checked_add(index_bytes)
                    .is_some_and(|end| end <= file_bytes - FOOTER_BYTES),
            "pak index outside the file"
        );
        let index = read_at(&mut file, index_offset, index_bytes)?;
        let mut cursor = Cursor {
            bytes: &index,
            at: 0,
        };
        cursor.string()?;
        let count = usize::try_from(cursor.i32()?).context("negative pak member count")?;
        ensure!(count <= MAX_MEMBERS, "pak lists too many members");
        cursor.u64()?;
        let mut directory = None;
        for kind in ["path hash", "directory"] {
            match cursor.u32()? {
                0 => {}
                1 => {
                    let offset = cursor.u64()?;
                    let bytes = cursor.u64()?;
                    cursor.take(20)?;
                    ensure!(
                        bytes <= MAX_INDEX_BYTES
                            && offset
                                .checked_add(bytes)
                                .is_some_and(|end| end <= file_bytes - FOOTER_BYTES),
                        "pak {kind} index outside the file"
                    );
                    if kind == "directory" {
                        directory = Some((offset, bytes));
                    }
                }
                _ => bail!("invalid pak {kind} index flag"),
            }
        }
        let encoded_bytes = usize::try_from(cursor.i32()?).context("negative pak entry size")?;
        let encoded = cursor.take(encoded_bytes)?.to_vec();
        let (offset, bytes) = directory.context("pak has no directory index")?;
        let directory = read_at(&mut file, offset, bytes)?;
        let mut cursor = Cursor {
            bytes: &directory,
            at: 0,
        };
        let directories = usize::try_from(cursor.i32()?).context("negative directory count")?;
        ensure!(directories <= MAX_MEMBERS, "pak lists too many directories");
        let mut members = BTreeMap::new();
        for _ in 0..directories {
            let parent = cursor.string()?;
            let files = usize::try_from(cursor.i32()?).context("negative file count")?;
            ensure!(
                members.len() + files <= count,
                "pak directory lists more files than the index"
            );
            for _ in 0..files {
                let name = cursor.string()?;
                let location = usize::try_from(cursor.i32()?).context("negative entry location")?;
                let path = if parent == "/" {
                    name
                } else {
                    format!("{parent}{name}")
                };
                let entry = decode_entry(&encoded, location)?;
                ensure!(
                    members.insert(path, entry).is_none(),
                    "pak lists a member twice"
                );
            }
        }
        Ok(Self {
            file,
            file_bytes,
            methods,
            members,
        })
    }

    /// Member paths relative to the pak's mount point.
    pub fn members(&self) -> impl Iterator<Item = &str> {
        self.members.keys().map(String::as_str)
    }

    /// Whether a member's path ends with `/suffix` (or is `suffix`).
    pub fn has(&self, suffix: &str) -> bool {
        let nested = format!("/{suffix}");
        self.members
            .keys()
            .any(|path| path.as_str() == suffix || path.ends_with(&nested))
    }

    /// The bytes of the one member whose path ends with `/suffix` (or is
    /// `suffix`).
    pub fn read(&mut self, suffix: &str) -> Result<Vec<u8>> {
        let mut matches = self
            .members
            .iter()
            .filter(|(path, _)| path.as_str() == suffix || path.ends_with(&format!("/{suffix}")));
        let (_, entry) = matches.next().context("data pak member not found")?;
        ensure!(matches.next().is_none(), "data pak member is ambiguous");
        self.read_entry(*entry)
    }

    fn read_entry(&mut self, entry: Entry) -> Result<Vec<u8>> {
        let header_bytes = if entry.method == 0 {
            MEMBER_HEADER_BYTES
        } else {
            MEMBER_HEADER_BYTES + 4 + 16 * u64::from(entry.blocks)
        };
        let end = entry
            .offset
            .checked_add(header_bytes)
            .and_then(|start| start.checked_add(entry.size))
            .context("pak member outside the file")?;
        ensure!(end <= self.file_bytes, "pak member outside the file");
        let header = read_at(&mut self.file, entry.offset, header_bytes)?;
        let mut cursor = Cursor {
            bytes: &header,
            at: 0,
        };
        cursor.u64()?;
        ensure!(
            cursor.u64()? == entry.size && cursor.u64()? == entry.uncompressed,
            "pak member header disagrees with the index"
        );
        ensure!(
            cursor.u32()? == entry.method,
            "pak member method disagrees with the index"
        );
        cursor.take(20)?;
        let mut blocks = Vec::new();
        if entry.method != 0 {
            ensure!(
                cursor.u32()? == entry.blocks,
                "pak member block count disagrees with the index"
            );
            for _ in 0..entry.blocks {
                blocks.push((cursor.u64()?, cursor.u64()?));
            }
        }
        let data = read_at(&mut self.file, entry.offset + header_bytes, entry.size)?;
        if entry.method == 0 {
            return Ok(data);
        }
        let method = usize::try_from(entry.method - 1)
            .ok()
            .and_then(|index| self.methods.get(index))
            .context("pak member names no compression method")?;
        ensure!(method == "Zlib", "unsupported pak compression method");
        let mut out = Vec::with_capacity(usize::try_from(entry.uncompressed)?);
        for (start, end) in blocks {
            // Block offsets are relative to the member's header (version 11).
            let start = start
                .checked_sub(header_bytes)
                .and_then(|start| usize::try_from(start).ok())
                .context("pak block before the member data")?;
            let end = end
                .checked_sub(header_bytes)
                .and_then(|end| usize::try_from(end).ok())
                .filter(|end| *end >= start && *end <= data.len())
                .context("pak block outside the member data")?;
            let mut decoder = flate2::read::ZlibDecoder::new(&data[start..end]);
            let limit = entry.uncompressed + 1 - out.len() as u64;
            (&mut decoder).take(limit).read_to_end(&mut out)?;
            ensure!(
                out.len() as u64 <= entry.uncompressed,
                "pak member inflates past its size"
            );
        }
        ensure!(
            out.len() as u64 == entry.uncompressed,
            "pak member inflates short of its size"
        );
        Ok(out)
    }

    /// The row names of data table `table` (for example `D_SessionFlags`),
    /// in `Rows` order: a row handle's index is its position (F-830).
    pub fn table_rows(&mut self, table: &str) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Table {
            #[serde(rename = "Rows")]
            rows: Vec<Row>,
        }
        #[derive(Deserialize)]
        struct Row {
            #[serde(rename = "Name")]
            name: String,
        }
        let bytes = self.read(&format!("{table}.json"))?;
        let parsed: Table = serde_json::from_slice(&bytes)
            .map_err(|error| crate::json_parse_error("invalid data table", error))?;
        ensure!(
            parsed.rows.len() <= MAX_TABLE_ROWS,
            "data table has too many rows"
        );
        Ok(parsed.rows.into_iter().map(|row| row.name).collect())
    }

    /// The row names of the member matched by path suffix, or `None` when
    /// its JSON has no `Rows` field. Read, parse and size failures are errors.
    pub fn member_rows(&mut self, suffix: &str) -> Result<Option<Vec<String>>> {
        Self::parse_member_rows(&self.read(suffix)?)
    }

    /// Read row names from an exact mount-relative path listed by `members`.
    pub(crate) fn indexed_member_rows(&mut self, path: &str) -> Result<Option<Vec<String>>> {
        let entry = *self
            .members
            .get(path)
            .context("data pak member not found")?;
        Self::parse_member_rows(&self.read_entry(entry)?)
    }

    fn parse_member_rows(bytes: &[u8]) -> Result<Option<Vec<String>>> {
        #[derive(Deserialize)]
        struct Row {
            #[serde(rename = "Name")]
            name: String,
        }
        let mut parsed: serde_json::Value = serde_json::from_slice(bytes)
            .map_err(|error| crate::json_parse_error("invalid data table member", error))?;
        let Some(rows) = parsed.get_mut("Rows").map(serde_json::Value::take) else {
            return Ok(None);
        };
        let rows: Vec<Row> = serde_json::from_value(rows)
            .map_err(|error| crate::json_parse_error("invalid data table rows", error))?;
        ensure!(rows.len() <= MAX_TABLE_ROWS, "data table has too many rows");
        Ok(Some(rows.into_iter().map(|row| row.name).collect()))
    }

    /// Every row of data table `table` as its JSON object, in `Rows` order.
    pub fn table_objects(
        &mut self,
        table: &str,
    ) -> Result<Vec<serde_json::Map<String, serde_json::Value>>> {
        #[derive(Deserialize)]
        struct Table {
            #[serde(rename = "Rows")]
            rows: Vec<serde_json::Map<String, serde_json::Value>>,
        }
        let bytes = self.read(&format!("{table}.json"))?;
        let parsed: Table = serde_json::from_slice(&bytes)
            .map_err(|error| crate::json_parse_error("invalid data table", error))?;
        ensure!(
            parsed.rows.len() <= MAX_TABLE_ROWS,
            "data table has too many rows"
        );
        Ok(parsed.rows)
    }

    /// The bool `field` of every row of data table `table`, in `Rows`
    /// order; `None` where a row omits it, so its struct default applies.
    pub fn table_bool_column(&mut self, table: &str, field: &str) -> Result<Vec<Option<bool>>> {
        self.table_objects(table)?
            .iter()
            .map(|row| match row.get(field) {
                None => Ok(None),
                Some(serde_json::Value::Bool(value)) => Ok(Some(*value)),
                Some(_) => bail!("data table {table} has a non-bool {field}"),
            })
            .collect()
    }
}

enum TableIdentitySource {
    Pak(DataPak),
    Installed(ProtocolRowCatalog),
}

/// Ordered table identities with authored runtime objects or research-only
/// package objects. An installed catalog has no package handle.
pub struct DataTables {
    source: TableIdentitySource,
    rows: BTreeMap<String, Vec<String>>,
    bools: BTreeMap<(String, String), Vec<Option<bool>>>,
    objects: BTreeMap<String, TableObjects>,
    /// Runtime must never fill an absent object table from the pak.
    authored_only: bool,
}

impl std::fmt::Debug for DataTables {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DataTables")
            .field("loaded", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl DataTables {
    /// Unrestricted reader for explicitly scoped research and authored fixtures.
    /// Startup uses the runtime constructors, which require authored objects.
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self::new(
            TableIdentitySource::Pak(DataPak::open(path)?),
            false,
        ))
    }

    fn new(source: TableIdentitySource, authored_only: bool) -> Self {
        Self {
            source,
            rows: BTreeMap::new(),
            bools: BTreeMap::new(),
            objects: BTreeMap::new(),
            authored_only,
        }
    }

    /// Use the pak only for row identities, and a bounded independently authored
    /// JSON file for every object value. Validate all supplied tables before use.
    pub fn runtime(pak_path: &Path, gameplay_path: &Path) -> Result<Self> {
        Self::runtime_with_catalog(gameplay_path, || DataPak::open(pak_path))
    }

    pub(crate) fn runtime_with_catalog(
        gameplay_path: &Path,
        open_catalog: impl FnOnce() -> Result<DataPak>,
    ) -> Result<Self> {
        Self::runtime_with_catalog_bytes(&read_gameplay_file(gameplay_path)?, open_catalog)
    }

    /// Open an installed identity catalog with the same authored recipe bytes
    /// that startup can bind into its player context.
    pub fn runtime_catalog_bytes(catalog: ProtocolRowCatalog, bytes: &[u8]) -> Result<Self> {
        Self::runtime_with_source(bytes, || Ok(TableIdentitySource::Installed(catalog)))
    }

    /// Parse the same owned recipe bytes that startup binds into its player
    /// context. The caller may hash these bytes without reopening the path.
    pub fn runtime_bytes(pak_path: &Path, bytes: &[u8]) -> Result<Self> {
        Self::runtime_with_catalog_bytes(bytes, || DataPak::open(pak_path))
    }

    pub(crate) fn runtime_with_catalog_bytes(
        bytes: &[u8],
        open_catalog: impl FnOnce() -> Result<DataPak>,
    ) -> Result<Self> {
        Self::runtime_with_source(bytes, || open_catalog().map(TableIdentitySource::Pak))
    }

    fn runtime_with_source(
        bytes: &[u8],
        open_source: impl FnOnce() -> Result<TableIdentitySource>,
    ) -> Result<Self> {
        ensure!(
            bytes.len() as u64 <= MAX_GAMEPLAY_BYTES,
            "authored gameplay byte limit"
        );
        let profile: AuthoredGameplay = serde_json::from_slice(bytes)
            .map_err(|error| crate::json_parse_error("authored gameplay JSON", error))?;
        ensure!(
            matches!(profile.schema_version, 1 | 2),
            "unsupported authored gameplay schema"
        );
        let mut tables = Self::new(open_source()?, true);
        let mut normalized = NormalizedGameplayBudget::default();
        for (name, objects) in profile.tables {
            ensure!(
                objects.len() <= MAX_TABLE_ROWS,
                "authored gameplay row limit"
            );
            let rows = tables.rows(&name)?;
            validate_catalog_rows(&name, rows)?;
            let objects = if profile.schema_version == 1 {
                ensure!(
                    rows.len() == objects.len()
                        && rows.iter().zip(&objects).all(|(name, row)| {
                            row.get("Name").and_then(serde_json::Value::as_str) == Some(name)
                        }),
                    "authored gameplay rows must match catalog count, names and order"
                );
                objects
            } else {
                let name_bytes = rows
                    .iter()
                    .try_fold(0_usize, |sum, row| sum.checked_add(row.len()))
                    .context("authored gameplay normalized name byte limit")?;
                normalized.charge(rows.len(), name_bytes)?;
                let indices: BTreeMap<_, _> = rows
                    .iter()
                    .enumerate()
                    .map(|(index, row)| (row.as_str(), index))
                    .collect();
                let mut aligned: TableObjects = rows
                    .iter()
                    .map(|row| {
                        serde_json::Map::from_iter([(
                            "Name".to_owned(),
                            serde_json::Value::String(row.clone()),
                        )])
                    })
                    .collect();
                let mut supplied = std::collections::BTreeSet::new();
                for object in objects {
                    let row = object
                        .get("Name")
                        .and_then(serde_json::Value::as_str)
                        .filter(|row| !row.is_empty())
                        .with_context(|| {
                            format!(
                                "authored gameplay table {name} requires a non-empty string Name"
                            )
                        })?;
                    ensure!(
                        supplied.insert(row.to_owned()),
                        "authored gameplay table {name} has duplicate row names"
                    );
                    let index = indices.get(row).with_context(|| {
                        format!("authored gameplay table {name} row {row:?} is missing from the installed catalog")
                    })?;
                    aligned[*index] = object;
                }
                aligned
            };
            tables.objects.insert(name, objects);
        }
        Ok(tables)
    }

    /// Whether the identity source holds `table`, even if it has no rows.
    pub fn has_table(&self, table: &str) -> bool {
        match &self.source {
            TableIdentitySource::Pak(pak) => pak.has(&format!("{table}.json")),
            TableIdentitySource::Installed(catalog) => catalog.has_table(table),
        }
    }

    pub fn rows(&mut self, table: &str) -> Result<&[String]> {
        match &mut self.source {
            TableIdentitySource::Pak(pak) => {
                if !self.rows.contains_key(table) {
                    let rows = pak.table_rows(table)?;
                    self.rows.insert(table.to_owned(), rows);
                }
                Ok(&self.rows[table])
            }
            TableIdentitySource::Installed(catalog) => catalog.rows(table),
        }
    }

    /// The row index of `name` (UTF-16) in `table`, if listed.
    pub fn row_index(&mut self, table: &str, name: &[u16]) -> Result<Option<usize>> {
        let name = String::from_utf16_lossy(name);
        Ok(self.rows(table)?.iter().position(|row| *row == name))
    }

    /// Every row of `table` as its JSON object, in `Rows` order.
    pub fn objects(
        &mut self,
        table: &str,
    ) -> Result<&[serde_json::Map<String, serde_json::Value>]> {
        if !self.objects.contains_key(table) {
            let rows = match &mut self.source {
                TableIdentitySource::Pak(pak) if !self.authored_only => pak.table_objects(table)?,
                _ => bail!(
                    "missing authored gameplay table {table}; packaged gameplay fallback is forbidden"
                ),
            };
            self.objects.insert(table.to_owned(), rows);
        }
        Ok(&self.objects[table])
    }

    /// Row `name` (UTF-8) of `table` as its JSON object, if listed.
    pub fn row(
        &mut self,
        table: &str,
        name: &str,
    ) -> Result<Option<serde_json::Map<String, serde_json::Value>>> {
        Ok(self
            .objects(table)?
            .iter()
            .find(|row| row.get("Name").and_then(serde_json::Value::as_str) == Some(name))
            .cloned())
    }

    /// The bool `field` of row `index` in `table`: `None` where the row
    /// omits it or the table has no such row.
    pub fn row_bool(&mut self, table: &str, field: &str, index: usize) -> Result<Option<bool>> {
        let key = (table.to_owned(), field.to_owned());
        if !self.bools.contains_key(&key) {
            let column = self
                .objects(table)?
                .iter()
                .map(|row| match row.get(field) {
                    None => Ok(None),
                    Some(serde_json::Value::Bool(value)) => Ok(Some(*value)),
                    Some(_) => bail!("data table {table} has a non-bool {field}"),
                })
                .collect::<Result<_>>()?;
            self.bools.insert(key.clone(), column);
        }
        Ok(self.bools[&key].get(index).copied().flatten())
    }
}

fn read_gameplay_file(path: &Path) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(crate::nonblocking_flag())
        .open(path)
        .context("open authored gameplay profile")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "authored gameplay requires a regular file"
    );
    ensure!(
        metadata.len() <= MAX_GAMEPLAY_BYTES,
        "authored gameplay byte limit"
    );
    let mut bytes = Vec::new();
    file.take(MAX_GAMEPLAY_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_GAMEPLAY_BYTES,
        "authored gameplay byte limit"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_normalization_bounds_aggregate_rows_and_name_bytes_without_overflow() {
        let mut budget = NormalizedGameplayBudget::default();
        budget
            .charge(
                MAX_NORMALIZED_GAMEPLAY_ROWS / 2,
                MAX_NORMALIZED_GAMEPLAY_NAME_BYTES / 2,
            )
            .unwrap();
        budget
            .charge(
                MAX_NORMALIZED_GAMEPLAY_ROWS / 2,
                MAX_NORMALIZED_GAMEPLAY_NAME_BYTES / 2,
            )
            .unwrap();
        for (rows, bytes, message) in [
            (1, 0, "normalized row limit"),
            (0, 1, "normalized name byte limit"),
            (usize::MAX, 0, "normalized row limit"),
            (0, usize::MAX, "normalized name byte limit"),
        ] {
            assert!(
                budget
                    .charge(rows, bytes)
                    .unwrap_err()
                    .to_string()
                    .contains(message)
            );
            assert_eq!(budget.rows, MAX_NORMALIZED_GAMEPLAY_ROWS);
            assert_eq!(budget.name_bytes, MAX_NORMALIZED_GAMEPLAY_NAME_BYTES);
        }
    }
}
