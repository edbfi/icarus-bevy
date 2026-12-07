//! Install-time projection of ordered public dedicated-server row identities.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de};
use sha2::{Digest, Sha256};

use super::{DataPak, FOOTER_BYTES, MAX_PAK_BYTES, MAX_TABLE_ROWS, validate_catalog_rows};
use crate::experimental::release::DEDICATED_SERVER_APP_ID;

/// Maximum JSON size before the install-time row identity catalog is parsed.
pub const MAX_ROW_CATALOG_BYTES: u64 = 8 * 1024 * 1024;
const SCHEMA_VERSION: u32 = 1;
const MAX_TABLES: usize = 64;
const MAX_TABLE_NAME_BYTES: usize = 128;
const MAX_ROWS: usize = 262_144;
const MAX_NAME_BYTES: usize = 8 * 1024 * 1024;

type SurveyedTables = BTreeMap<String, Option<Vec<String>>>;

/// Source identity from the install receipt. The installer binds the app and
/// build to its release profile before download.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RowCatalogSource {
    pub app: u32,
    pub build_id: u64,
    pub size: u64,
    pub sha256: String,
}

impl RowCatalogSource {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.app == DEDICATED_SERVER_APP_ID && self.build_id != 0,
            "row identity catalog requires an official dedicated server build"
        );
        ensure!(
            (FOOTER_BYTES..=MAX_PAK_BYTES).contains(&self.size) && valid_sha256(&self.sha256),
            "row identity catalog source size or SHA-256 is invalid"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RowCatalogFile {
    schema_version: u32,
    source: RowCatalogSource,
    #[serde(deserialize_with = "decode_tables")]
    tables: SurveyedTables,
}

/// Validated identity-only catalog. Each surveyed table has an ordered name
/// list, including an empty list for a present empty table, or null for a
/// table absent from the source. Unsurveyed tables have no entry.
#[derive(Debug)]
pub struct ProtocolRowCatalog(RowCatalogFile);

impl ProtocolRowCatalog {
    /// Survey the selected names in a pak opened against its receipt digest.
    /// Only the typed Name-only table reader supplies artifact data.
    pub fn project(path: &Path, source: RowCatalogSource, selected: &[&str]) -> Result<Self> {
        source.validate()?;
        let selected = checked_selection(selected)?;
        let mut pak = DataPak::open_with_digest(path, Some((source.size, &source.sha256)))?;
        let mut tables = BTreeMap::new();
        let mut budget = CatalogBudget::default();
        for table in selected {
            let rows = if pak.has(&format!("{table}.json")) {
                let rows = pak
                    .table_rows(table)
                    .with_context(|| format!("project row identity table {table}"))?;
                budget.check_rows(table, &rows)?;
                Some(rows)
            } else {
                None
            };
            tables.insert(table.to_owned(), rows);
        }
        Ok(Self(RowCatalogFile {
            schema_version: SCHEMA_VERSION,
            source,
            tables,
        }))
    }

    /// Bytes to publish atomically and hash into the install receipt.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.0)?;
        ensure!(
            bytes.len() as u64 <= MAX_ROW_CATALOG_BYTES,
            "row identity catalog exceeds 8 MiB"
        );
        Ok(bytes)
    }

    /// Hash and decode the same bounded read. The caller must supply source
    /// metadata from an install receipt already matched to the release pin.
    pub fn load(
        path: &Path,
        artifact: (u64, &str),
        source: &RowCatalogSource,
        required_tables: &[&str],
    ) -> Result<Self> {
        source.validate()?;
        let required = checked_selection(required_tables)?;
        let (size, sha256) = artifact;
        ensure!(
            (1..=MAX_ROW_CATALOG_BYTES).contains(&size) && valid_sha256(sha256),
            "row identity catalog receipt size or SHA-256 is invalid"
        );
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(crate::nonblocking_flag())
            .open(path)
            .context("open row identity catalog")?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file(),
            "row identity catalog must be a regular file"
        );
        ensure!(
            metadata.len() == size,
            "row identity catalog size differs from its receipt"
        );
        let mut bytes = Vec::new();
        file.take(size + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == size,
            "row identity catalog size differs from its receipt"
        );
        ensure!(
            crate::hex_lower(&Sha256::digest(&bytes)) == sha256,
            "row identity catalog SHA-256 differs from its receipt"
        );
        let file: RowCatalogFile = serde_json::from_slice(&bytes)
            .map_err(|error| crate::json_parse_error("row identity catalog JSON", error))?;
        ensure!(
            file.schema_version == SCHEMA_VERSION,
            "unsupported row identity catalog schema"
        );
        ensure!(
            file.source == *source,
            "row identity catalog source differs from its receipt"
        );
        for table in required {
            ensure!(
                file.tables.contains_key(table),
                "row identity catalog lacks surveyed table {table}"
            );
        }
        Ok(Self(file))
    }

    pub(super) fn rows(&self, table: &str) -> Result<&[String]> {
        match self.0.tables.get(table) {
            Some(Some(rows)) => Ok(rows),
            Some(None) => bail!("row identity table {table} is absent from the source pak"),
            None => bail!("row identity table {table} was not surveyed"),
        }
    }

    pub(super) fn has_table(&self, table: &str) -> bool {
        matches!(self.0.tables.get(table), Some(Some(_)))
    }
}

fn valid_sha256(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn check_table_name(name: &str) -> Result<()> {
    ensure!(
        name.len() <= MAX_TABLE_NAME_BYTES
            && name.strip_prefix("D_").is_some_and(|suffix| {
                !suffix.is_empty()
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            }),
        "invalid row identity table name"
    );
    Ok(())
}

fn checked_selection<'a>(selected: &[&'a str]) -> Result<BTreeSet<&'a str>> {
    ensure!(
        (1..=MAX_TABLES).contains(&selected.len()),
        "row identity catalog table limit"
    );
    let mut names = BTreeSet::new();
    for &table in selected {
        check_table_name(table)?;
        ensure!(
            names.insert(table),
            "duplicate selected row identity table {table}"
        );
    }
    Ok(names)
}

#[derive(Default)]
struct CatalogBudget {
    rows: usize,
    name_bytes: usize,
}

impl CatalogBudget {
    fn check_rows(&mut self, table: &str, rows: &[String]) -> Result<()> {
        ensure!(
            rows.len() <= MAX_TABLE_ROWS,
            "row identity table {table} row limit"
        );
        for (index, row) in rows.iter().enumerate() {
            self.admit_row(table, index, row)?;
        }
        validate_catalog_rows(table, rows)
    }

    fn admit_row(&mut self, table: &str, index: usize, row: &str) -> Result<()> {
        ensure!(
            index < MAX_TABLE_ROWS,
            "row identity table {table} row limit"
        );
        ensure!(
            !row.is_empty(),
            "catalog table {table} has an empty row name"
        );
        ensure!(
            self.rows < MAX_ROWS,
            "row identity catalog aggregate row limit"
        );
        ensure!(
            row.len() <= MAX_NAME_BYTES - self.name_bytes,
            "row identity catalog aggregate name byte limit"
        );
        self.rows += 1;
        self.name_bytes += row.len();
        Ok(())
    }
}

struct RowsDecoder<'a> {
    table: &'a str,
    budget: &'a mut CatalogBudget,
}

impl<'de> de::DeserializeSeed<'de> for RowsDecoder<'_> {
    type Value = Option<Vec<String>>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_option(self)
    }
}

impl<'de> de::Visitor<'de> for RowsDecoder<'_> {
    type Value = Option<Vec<String>>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("null or a bounded ordered row-name list")
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut values: A) -> Result<Self::Value, A::Error> {
        let mut rows = Vec::new();
        while let Some(row) = values.next_element::<String>()? {
            self.budget
                .admit_row(self.table, rows.len(), &row)
                .map_err(de::Error::custom)?;
            rows.push(row);
        }
        validate_catalog_rows(self.table, &rows).map_err(de::Error::custom)?;
        Ok(Some(rows))
    }
}

fn decode_tables<'de, D: de::Deserializer<'de>>(
    deserializer: D,
) -> Result<SurveyedTables, D::Error> {
    struct Tables;

    impl<'de> de::Visitor<'de> for Tables {
        type Value = SurveyedTables;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a bounded map of surveyed row identity tables")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut tables = BTreeMap::new();
            let mut budget = CatalogBudget::default();
            while let Some(table) = map.next_key::<String>()? {
                check_table_name(&table).map_err(de::Error::custom)?;
                if tables.len() == MAX_TABLES || tables.contains_key(&table) {
                    return Err(de::Error::custom(
                        "too many or duplicate row identity tables",
                    ));
                }
                let rows = map.next_value_seed(RowsDecoder {
                    table: &table,
                    budget: &mut budget,
                })?;
                tables.insert(table, rows);
            }
            if tables.is_empty() {
                return Err(de::Error::custom(
                    "row identity catalog has no surveyed tables",
                ));
            }
            Ok(tables)
        }
    }

    deserializer.deserialize_map(Tables)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{data_pak::DataTables, pak_writer::write_pak};
    use std::{fs, path::PathBuf};
    use tempfile::TempDir;

    const TABLES: &[&str] = &["D_Ordered", "D_Empty", "D_Absent"];

    fn checksum(bytes: &[u8]) -> String {
        crate::hex_lower(&Sha256::digest(bytes))
    }

    fn source(root: &TempDir, members: &[(&str, &[u8], bool)]) -> (PathBuf, RowCatalogSource) {
        let bytes = write_pak(members);
        let path = root.path().join("data.pak");
        fs::write(&path, &bytes).unwrap();
        let source = RowCatalogSource {
            app: DEDICATED_SERVER_APP_ID,
            build_id: 27051353,
            size: bytes.len() as u64,
            sha256: checksum(&bytes),
        };
        (path, source)
    }

    fn write_and_load(
        root: &TempDir,
        bytes: &[u8],
        source: &RowCatalogSource,
        required_tables: &[&str],
    ) -> Result<ProtocolRowCatalog> {
        let path = root.path().join("row-catalog.json");
        fs::write(&path, bytes)?;
        ProtocolRowCatalog::load(
            &path,
            (bytes.len() as u64, &checksum(bytes)),
            source,
            required_tables,
        )
    }

    #[test]
    fn projected_identity_runtime_retains_order_and_presence_without_the_pak() {
        let root = TempDir::new().unwrap();
        let (path, receipt) = source(&root, &[
            ("Catalog/D_Ordered.json", br#"{"Rows":[{"Name":"Second","Value":"packaged-marker"},{"Name":"First","Value":123}]}"#, true),
            ("Catalog/D_Empty.json", br#"{"Rows":[]}"#, false),
            ("Catalog/D_Unsurveyed.json", b"should never be parsed", false),
        ]);
        let catalog = ProtocolRowCatalog::project(&path, receipt.clone(), TABLES).unwrap();
        let bytes = catalog.encode().unwrap();
        let artifact: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            artifact["tables"],
            serde_json::json!({
                "D_Ordered": ["Second", "First"], "D_Empty": [], "D_Absent": null
            })
        );
        assert!(!String::from_utf8_lossy(&bytes).contains("packaged-marker"));
        fs::remove_file(path).unwrap();
        let catalog = write_and_load(&root, &bytes, &receipt, TABLES).unwrap();
        let mut tables = DataTables::runtime_catalog_bytes(catalog,
            br#"{"schema_version":2,"tables":{"D_Ordered":[{"Name":"First","InUse":true}],"D_Empty":[]}}"#,
        ).unwrap();
        assert_eq!(tables.rows("D_Ordered").unwrap(), ["Second", "First"]);
        assert_eq!(
            tables
                .row_index("D_Ordered", &"First".encode_utf16().collect::<Vec<_>>())
                .unwrap(),
            Some(1)
        );
        assert_eq!(
            tables.row_bool("D_Ordered", "InUse", 1).unwrap(),
            Some(true)
        );
        assert!(!tables.objects("D_Ordered").unwrap()[0].contains_key("Value"));
        assert!(tables.has_table("D_Empty"));
        assert!(tables.rows("D_Empty").unwrap().is_empty());
        assert!(tables.objects("D_Empty").unwrap().is_empty());
        assert!(!tables.has_table("D_Absent"));
        assert!(
            tables
                .rows("D_Absent")
                .unwrap_err()
                .to_string()
                .contains("absent from")
        );
        assert!(
            tables
                .rows("D_Unsurveyed")
                .unwrap_err()
                .to_string()
                .contains("not surveyed")
        );
        assert!(tables.objects("D_Absent").is_err());
    }

    #[test]
    fn projection_rejects_ambiguous_malformed_or_duplicate_source_rows() {
        let root = TempDir::new().unwrap();
        for (members, reason) in [
            (
                &[
                    ("A/D_Ordered.json", &br#"{"Rows":[]}"#[..], false),
                    ("B/D_Ordered.json", &b"not a table"[..], false),
                ][..],
                "ambiguous",
            ),
            (
                &[("D_Ordered.json", &br#"{"Rows":[{"Name":""}]}"#[..], false)][..],
                "empty row name",
            ),
            (
                &[(
                    "D_Ordered.json",
                    &br#"{"Rows":[{"Name":"Row"},{"Name":"Row"}]}"#[..],
                    false,
                )][..],
                "duplicate row names",
            ),
            (
                &[("D_Ordered.json", &b"{}"[..], false)][..],
                "invalid data table",
            ),
        ] {
            let (path, receipt) = source(&root, members);
            let error = ProtocolRowCatalog::project(&path, receipt, TABLES).unwrap_err();
            assert!(format!("{error:#}").contains(reason), "{error:#}");
        }
        let (path, mut receipt) = source(&root, &[("D_Ordered.json", br#"{"Rows":[]}"#, false)]);
        receipt.sha256 = "f".repeat(64);
        let error = ProtocolRowCatalog::project(&path, receipt, TABLES).unwrap_err();
        assert!(
            format!("{error:#}").contains("SHA-256 differs"),
            "{error:#}"
        );
    }

    #[test]
    fn load_rejects_different_source_missing_coverage_and_changed_bytes() {
        let root = TempDir::new().unwrap();
        let (path, receipt) = source(&root, &[("D_Ordered.json", br#"{"Rows":[]}"#, false)]);
        let bytes = ProtocolRowCatalog::project(&path, receipt.clone(), TABLES)
            .unwrap()
            .encode()
            .unwrap();
        for source in [
            RowCatalogSource {
                app: receipt.app + 1,
                ..receipt.clone()
            },
            RowCatalogSource {
                build_id: receipt.build_id + 1,
                ..receipt.clone()
            },
            RowCatalogSource {
                size: receipt.size + 1,
                ..receipt.clone()
            },
            RowCatalogSource {
                sha256: "f".repeat(64),
                ..receipt.clone()
            },
        ] {
            assert!(write_and_load(&root, &bytes, &source, TABLES).is_err());
        }
        assert!(write_and_load(&root, &bytes, &receipt, &["D_Unsurveyed"]).is_err());
        let artifact = root.path().join("row-catalog.json");
        let mut changed = bytes.clone();
        changed[0] = b'[';
        fs::write(&artifact, changed).unwrap();
        let error = ProtocolRowCatalog::load(
            &artifact,
            (bytes.len() as u64, &checksum(&bytes)),
            &receipt,
            TABLES,
        )
        .unwrap_err();
        assert!(error.to_string().contains("SHA-256 differs"), "{error:#}");
    }

    #[test]
    fn artifact_open_refuses_special_files_and_unbounded_receipts() {
        let root = TempDir::new().unwrap();
        let (_, receipt) = source(&root, &[("D_Ordered.json", br#"{"Rows":[]}"#, false)]);
        let fifo = root.path().join("row-catalog.fifo");
        rustix::fs::mkfifoat(rustix::fs::CWD, &fifo, rustix::fs::Mode::RUSR).unwrap();
        let sha256 = checksum(b"a");
        for path in [root.path(), &fifo] {
            let error = ProtocolRowCatalog::load(path, (1, &sha256), &receipt, TABLES).unwrap_err();
            assert!(
                error.to_string().contains("must be a regular file"),
                "{error:#}"
            );
        }
        let error = ProtocolRowCatalog::load(
            root.path(),
            (MAX_ROW_CATALOG_BYTES + 1, &sha256),
            &receipt,
            TABLES,
        )
        .unwrap_err();
        assert!(error.to_string().contains("receipt size"), "{error:#}");
    }

    #[test]
    fn load_rejects_unknown_manifest_version_non_identity_data_and_duplicate_tables() {
        let root = TempDir::new().unwrap();
        let (_, receipt) = source(&root, &[("D_Ordered.json", br#"{"Rows":[]}"#, false)]);
        let source = serde_json::to_string(&receipt).unwrap();
        for (version, tables) in [
            (2, r#"{"D_Ordered":[]}"#),
            (1, r#"{"D_Ordered":[{"Name":"A","Value":123}]}"#),
            (1, r#"{"D_Ordered":[],"D_Ordered":null}"#),
            (1, r#"{"D_Ordered":["Same","Same"]}"#),
            (1, r#"{"D_Ordered":[""]}"#),
        ] {
            let bytes =
                format!(r#"{{"schema_version":{version},"source":{source},"tables":{tables}}}"#);
            assert!(
                write_and_load(&root, bytes.as_bytes(), &receipt, &["D_Ordered"]).is_err(),
                "{bytes}"
            );
        }
    }

    #[test]
    fn row_catalog_budgets_are_independent() {
        assert!(checked_selection(&["D_Test"; MAX_TABLES + 1]).is_err());
        assert!(checked_selection(&["D_Test", "D_Test"]).is_err());
        let mut budget = CatalogBudget {
            rows: MAX_ROWS,
            name_bytes: 0,
        };
        assert!(budget.check_rows("D_Test", &["Row".to_owned()]).is_err());
        let mut budget = CatalogBudget {
            rows: 0,
            name_bytes: MAX_NAME_BYTES,
        };
        assert!(budget.check_rows("D_Test", &["Row".to_owned()]).is_err());
        assert!(
            CatalogBudget::default()
                .check_rows("D_Test", &vec![String::new(); MAX_TABLE_ROWS + 1])
                .is_err()
        );
    }

    #[test]
    fn artifact_decoder_stops_before_materializing_out_of_budget_rows() {
        let decode = |rows: &str, budget: &mut CatalogBudget| {
            de::DeserializeSeed::deserialize(
                RowsDecoder {
                    table: "D_Test",
                    budget,
                },
                &mut serde_json::Deserializer::from_str(rows),
            )
        };
        let mut budget = CatalogBudget::default();
        let error = decode(r#"["",{}]"#, &mut budget).unwrap_err();
        assert!(error.to_string().contains("empty row name"), "{error}");
        assert_eq!(budget.rows, 0);

        let mut budget = CatalogBudget {
            rows: MAX_ROWS,
            name_bytes: 0,
        };
        let error = decode(r#"["Row",{}]"#, &mut budget).unwrap_err();
        assert!(error.to_string().contains("aggregate row limit"), "{error}");
        assert_eq!(budget.rows, MAX_ROWS);

        let oversized = format!(
            "[{},{{}}]",
            "\"R\",".repeat(MAX_TABLE_ROWS + 1).trim_end_matches(',')
        );
        let mut budget = CatalogBudget::default();
        let error = decode(&oversized, &mut budget).unwrap_err();
        assert!(error.to_string().contains("D_Test row limit"), "{error}");
        assert_eq!(budget.rows, MAX_TABLE_ROWS);
    }
}
