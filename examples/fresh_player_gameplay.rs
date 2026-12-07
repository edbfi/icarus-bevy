//! Write a fresh-player profile for `network.authored_gameplay` (F-993).
//! Row names come from a verified installed catalog or an explicit pak.
//! Gameplay values come from the operator's flags. The generator loads the
//! written profile and reports the fresh pawn's stat count and movement stat
//! row positions. With `--skeleton TABLE`, it writes a names-only template.
use std::{io::Write, path::PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use icarus_bevy::{
    config::NetworkConfig,
    data_pak::{DataPak, DataTables},
    gameplay_profile::{
        FreshPlayerValues, SPEED_GRANTS, catalog_skeleton, catalog_skeleton_from_catalog,
        fresh_player_profile, fresh_player_profile_from_catalog,
    },
    network,
    pawn_stats::STATS_TABLE,
};
use serde_json::json;

#[derive(Parser)]
#[command(about = "Write an authored gameplay profile over a row identity catalog")]
struct Options {
    /// The official dedicated server's `Icarus/Content/Data/data.pak`.
    #[arg(
        long,
        required_unless_present = "installed_data_dir",
        conflicts_with = "installed_data_dir"
    )]
    data_pak: Option<PathBuf>,
    /// Native server data directory containing the receipt-verified row projection.
    #[arg(long)]
    installed_data_dir: Option<PathBuf>,
    /// Pin for the installed projection. Defaults to config/release.toml.
    #[arg(long, requires = "installed_data_dir")]
    release_profile: Option<PathBuf>,
    /// New profile path; an existing file is never replaced.
    #[arg(long)]
    output: PathBuf,
    /// Instead of a fresh-player profile, names-only rows of these tables.
    #[arg(long)]
    skeleton: Vec<String>,
    #[arg(long, default_value_t = FreshPlayerValues::default().walk_speed)]
    walk_speed: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().sprint_speed)]
    sprint_speed: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().crouch_speed)]
    crouch_speed: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().swim_speed)]
    swim_speed: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().swim_sprint_speed)]
    swim_sprint_speed: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().max_health)]
    max_health: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().max_stamina)]
    max_stamina: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().max_oxygen)]
    max_oxygen: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().max_water)]
    max_water: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().max_food)]
    max_food: i32,
    #[arg(long, default_value_t = FreshPlayerValues::default().weight_capacity)]
    weight_capacity: i32,
}

impl Options {
    fn values(&self) -> FreshPlayerValues {
        FreshPlayerValues {
            walk_speed: self.walk_speed,
            sprint_speed: self.sprint_speed,
            crouch_speed: self.crouch_speed,
            swim_speed: self.swim_speed,
            swim_sprint_speed: self.swim_sprint_speed,
            max_health: self.max_health,
            max_stamina: self.max_stamina,
            max_oxygen: self.max_oxygen,
            max_water: self.max_water,
            max_food: self.max_food,
            weight_capacity: self.weight_capacity,
        }
    }
}

#[cfg(test)]
#[path = "../tests/fresh_player_gameplay/generator.rs"]
mod tests;

fn main() -> Result<()> {
    println!("{}", generate(Options::parse())?);
    Ok(())
}

fn generate(options: Options) -> Result<serde_json::Value> {
    let values = options.values();
    // Refuse invalid values before opening either source or writing anything.
    values.validate()?;
    let installed = options
        .installed_data_dir
        .as_deref()
        .map(|data_dir| {
            let release = network::release_profile(&NetworkConfig {
                release_profile: Some(
                    options
                        .release_profile
                        .unwrap_or_else(|| "config/release.toml".into()),
                ),
                ..NetworkConfig::default()
            })?
            .context("missing release profile for installed row identities")?;
            network::installed_row_catalog(data_dir, &release)
        })
        .transpose()?;
    let tables: Vec<&str> = options.skeleton.iter().map(String::as_str).collect();
    let skeleton = !tables.is_empty();
    let profile = if let Some(catalog) = &installed {
        if skeleton {
            catalog_skeleton_from_catalog(catalog, &tables)?
        } else {
            fresh_player_profile_from_catalog(catalog, &values)?
        }
    } else {
        let path = options.data_pak.as_deref().context("missing --data-pak")?;
        let mut pak = DataPak::open(path).context("open --data-pak")?;
        if skeleton {
            catalog_skeleton(&mut pak, &tables)?
        } else {
            fresh_player_profile(&mut pak, &values)?
        }
    };
    let rows: serde_json::Map<String, serde_json::Value> = profile["tables"]
        .as_object()
        .context("profile tables")?
        .iter()
        .map(|(table, rows)| (table.clone(), json!(rows.as_array().map_or(0, Vec::len))))
        .collect();
    let bytes = serde_json::to_vec_pretty(&profile)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&options.output)
        .context("create --output (an existing file is never replaced)")?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    let mut summary =
        json!({"event": "gameplay_profile_written", "skeleton": skeleton, "table_rows": rows});
    if !skeleton {
        // Validate the generated profile as startup does. Use the same
        // verified projection for generation and verification during refresh.
        let verified = match installed {
            Some(catalog) => network::data_tables_from_row_catalog(catalog, &options.output),
            None => network::data_tables(&NetworkConfig {
                data_pak: options.data_pak,
                authored_gameplay: Some(options.output.clone()),
                ..NetworkConfig::default()
            })
            .and_then(|tables| tables.context("tables configured")),
        }
        .and_then(|mut tables| verify(&mut tables, &values));
        if verified.is_err() {
            std::fs::remove_file(&options.output).context("remove the refused profile")?;
        }
        let (count, ids) = verified?;
        summary["fresh_pawn_stats"] = json!(count);
        summary["movement_stat_ids"] = json!(ids);
    }
    Ok(summary)
}

/// The written profile's fresh pawn stat count and the five speed stats'
/// IDs (their `D_Stats` row positions, F-838), loaded as `run` loads it.
fn verify(
    tables: &mut DataTables,
    values: &FreshPlayerValues,
) -> Result<(usize, serde_json::Map<String, serde_json::Value>)> {
    let count = network::fresh_pawn_stat_count(Some(tables))?;
    ensure!(count > 0, "the profile gives a fresh pawn no stats");
    let names = tables.rows(STATS_TABLE)?;
    let ids = values
        .grants()
        .iter()
        .take(SPEED_GRANTS)
        .filter_map(|(_, derived, _)| {
            let id = names.iter().position(|name| name == derived)?;
            Some(((*derived).to_owned(), json!(id)))
        })
        .collect();
    Ok((count, ids))
}
