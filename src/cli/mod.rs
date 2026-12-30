use std::{
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use bevy::time::TimeUpdateStrategy;
use clap::{Parser, Subcommand};
use icarus_bevy::{
    config::{ConfigOptions, NetworkConfig, ServerConfig},
    experimental::release::ReleaseProfile,
    import_plan::ImportIssueReport,
    leave_runtime_proof::PrivateLeaveProof,
    native_player_runtime::CheckpointWriter,
    network,
    persistence::{SaveReceipt, SaveWorkerDisconnected, SnapshotStore},
    simulation::{
        IncompleteDomainEntity, RunClock, SimulationClock, TickMetrics, build_app, capture,
    },
};
use serde_json::json;

#[path = "private_leave_proof_config.rs"]
mod private_leave_proof_config;

#[derive(Parser)]
#[command(
    version,
    about = "Independent headless Bevy foundation; ICARUS connectivity is not implemented"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the headless foundation. Opens no socket unless the experimental,
    /// loopback-only `[network]` session layer is enabled; no gameplay runs.
    Run {
        #[command(flatten)]
        options: ConfigOptions,
        /// Exit after this many additional simulation ticks (smoke testing).
        #[arg(long)]
        max_ticks: Option<u64>,
        /// Qualification only: run the ticks as simulated time, one fixed step
        /// per update without pacing; autosave and status intervals count
        /// simulated seconds and a due autosave awaits one still in flight.
        #[arg(long, requires = "max_ticks")]
        compressed: bool,
        /// Private, case-bound leave/restart experiment. The descriptor must
        /// be confined beneath the owned current directory; INVOCATION_ID is
        /// supplied by the service manager. Disabled unless explicitly set.
        #[arg(long, conflicts_with = "compressed")]
        private_leave_proof: Option<PathBuf>,
    },
    /// Fetch the basic data the server needs from the free official ICARUS
    /// dedicated server (Steam app 2089300) anonymously, without steamcmd,
    /// into `<data-dir>/official/` (F-828, F-831). Verify and install the
    /// runtime row identities and retain the source pak for explicit use.
    InstallOfficialData {
        #[arg(long)]
        data_dir: PathBuf,
        /// Steam branch of the official server.
        #[arg(long, default_value = "public")]
        branch: String,
        /// Complete release profile whose pinned app and build must match the
        /// fetched public branch before any file is written. The default path
        /// is relative to the current working directory.
        #[arg(long, default_value = "config/release.toml")]
        release_profile: PathBuf,
    },
    /// Validate and print effective native configuration without writing files.
    CheckConfig {
        #[command(flatten)]
        options: ConfigOptions,
        /// Check fresh-session entry inputs offline and print a limited JSON report.
        #[arg(long)]
        preflight_entry: bool,
    },
    /// Prepare every placement in an independently authored native map.
    /// This creates spatial state, not an imported or gameplay-ready world.
    CreateNativeWorld {
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long)]
        map: String,
        /// Independently authored identities, capabilities and foundation links.
        #[arg(long)]
        relationships: Option<PathBuf>,
        /// Authored owner slots, initial presence and recorder components.
        #[arg(long)]
        lifecycle: Option<PathBuf>,
        /// Apply one complete authored owner restore batch before publication.
        #[arg(long, requires = "lifecycle")]
        restore: Option<PathBuf>,
        /// Enable empty modifier state on every live owner (authored schema 11,
        /// extending schema 7). No C001 import or official semantics are implied.
        #[arg(long, requires = "lifecycle")]
        modifiers: bool,
        /// Independently authored inventory declarations (schema 12).
        #[arg(long, requires_all = ["lifecycle", "inventory_items"], conflicts_with = "modifiers")]
        inventory_contracts: Option<PathBuf>,
        /// Bounded JSON initial-item recipe; owner IDs follow authored placement order.
        #[arg(long, requires = "inventory_contracts")]
        inventory_items: Option<PathBuf>,
        #[arg(long)]
        data_dir: PathBuf,
        /// Validate and report counts without opening the destination store.
        #[arg(long)]
        dry_run: bool,
    },
    /// Apply one strict authored modifier request to an existing native world.
    /// Publication follows complete validation, runtime application and capture.
    ApplyNativeModifier {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        data_dir: PathBuf,
    },
    /// Apply one private transfer to an exclusively locked schema 16 or 17 store.
    ApplyPlayerInventoryTransfer {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Apply one private local transaction to a locked schema 15, 16 or 17 store.
    ApplyPlayerInventory {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Validate and apply one inventory transaction to an existing authored world.
    ApplyNativeInventory {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        data_dir: PathBuf,
        /// Prepare the action without publishing a generation or creating files.
        #[arg(long)]
        dry_run: bool,
    },
    /// Restore owners and inventories together in an existing authored schema-10 world.
    RestoreNativeInventoryOwners {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        data_dir: PathBuf,
        /// Validate the complete batch without publishing a generation.
        #[arg(long)]
        dry_run: bool,
    },
    /// Materialize only the explicitly bound, authored C001 inert fixture
    /// contract. This does not enable ordinary ICARUS save import.
    CreateC001InertFixture {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long)]
        bindings: PathBuf,
        /// Independently authored links; these do not interpret source relationships.
        #[arg(long)]
        relationships: Option<PathBuf>,
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Restore an explicitly bound authored C001 fixture through native owner
    /// find, spawn and replacement. Ordinary ICARUS save import stays closed.
    CreateC001OwnerFixture {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long)]
        lifecycle: PathBuf,
        #[arg(long)]
        bindings: PathBuf,
        /// Independently authored links; source relationship state is unsupported.
        #[arg(long)]
        relationships: Option<PathBuf>,
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Restore an authored Bool/I32 owner contract with a native limited-use consumer.
    CreateC001ScalarOwnerFixture {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long)]
        lifecycle: PathBuf,
        #[arg(long)]
        contracts: PathBuf,
        #[arg(long)]
        bindings: PathBuf,
        #[arg(long)]
        relationships: Option<PathBuf>,
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Restore an authored inventory and scalar owner contract from a strict fixture.
    CreateC001InventoryOwnerFixture {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long)]
        lifecycle: PathBuf,
        #[arg(long)]
        scalar_contracts: PathBuf,
        #[arg(long)]
        inventory_contracts: PathBuf,
        #[arg(long)]
        bindings: PathBuf,
        #[arg(long)]
        relationships: Option<PathBuf>,
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Inspect an experimental prospect envelope without importing or writing state.
    InspectSave {
        #[arg(long)]
        source: PathBuf,
        /// Also frame opaque root properties with the experimental memory-522 profile.
        #[arg(long)]
        inner_tags: bool,
        /// Also frame recorder fields, leaving component bytes opaque; implies root framing.
        #[arg(long)]
        recorders: bool,
        /// Compare complete encoded recorder elements with another prospect envelope.
        ///
        /// Counts include duplicates up to the smaller multiplicity and ignore array order.
        /// They measure representation and assign no identity to changed entries.
        #[arg(
            long,
            conflicts_with_all = [
                "inner_tags", "recorders", "stage_check", "expect_prospect_name",
                "preserve_check", "typed_check", "candidate_check"
            ]
        )]
        compare_recorders: Option<PathBuf>,
        /// Stage and validate the `FProspectSaveState` root schema, version
        /// migration (`F-715`), `ProspectInfo` inner tags (`F-726`), and bounded
        /// base-component framing of every `StateRecorderBlob` (`F-403`, `F-733`)
        /// without importing or writing state.
        #[arg(
            long,
            conflicts_with_all = ["inner_tags", "recorders", "preserve_check"]
        )]
        stage_check: bool,
        /// Optional expected prospect name (normalizes an ASCII case-insensitive
        /// `.json` suffix via `F-715`) to compare against `ProspectInfo.ProspectID`
        /// (`F-899`) during `--stage-check`.
        #[arg(long, requires = "stage_check")]
        expect_prospect_name: Option<String>,
        /// Preserve the payload losslessly, then save and reload it through a
        /// temporary native schema-3 store; reports counts, sizes, timings and
        /// the resident set with and without the decoded tree (Linux only).
        #[arg(
            long,
            conflicts_with_all = ["inner_tags", "recorders", "stage_check"]
        )]
        preserve_check: bool,
        /// Stage the prospect, then type every recorder body's values and
        /// require each to re-encode exactly; reports typed and uninterpreted
        /// leaf counts per class pseudonym without importing or writing state.
        #[arg(
            long,
            conflicts_with_all = ["inner_tags", "recorders", "stage_check", "preserve_check"]
        )]
        typed_check: bool,
        /// Decode one import candidate under default allocation allowances;
        /// report counts and remaining allowance, not RSS or import readiness.
        #[arg(
            long,
            conflicts_with_all = ["inner_tags", "recorders", "stage_check", "preserve_check", "typed_check", "expect_prospect_name"]
        )]
        candidate_check: bool,
        /// Read both retained player lists together. Report only counts,
        /// without publishing a world or attaching a player.
        #[arg(
            long,
            conflicts_with_all = [
                "inner_tags", "recorders", "compare_recorders", "stage_check",
                "expect_prospect_name", "preserve_check", "typed_check", "candidate_check"
            ]
        )]
        player_check: bool,
    },
    /// Seed a NEW native world whose only content is the lossless, value-opaque
    /// preservation of a supplied prospect. Nothing is interpreted or imported;
    /// an existing world is never overwritten.
    PreserveSave {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        data_dir: PathBuf,
    },
    /// Record a verified replay in a new offline directory. This cannot host a world.
    CheckpointInventories {
        #[arg(long)]
        snapshot_dir: PathBuf,
        #[arg(long)]
        inventory_replay: PathBuf,
        #[arg(long)]
        expect_inventory_sha256: String,
        #[arg(long)]
        destination: PathBuf,
        #[command(flatten)]
        inputs: ImportCatalogOptions,
    },
    /// Rebuild and compare a private inventory checkpoint with a retained receipt.
    InspectInventoryCheckpoint {
        #[arg(long)]
        checkpoint: PathBuf,
        #[arg(long)]
        expect_inventory_sha256: String,
    },
    /// Preview or save a stack move in an offline inventory checkpoint.
    MoveInventoryStack {
        #[arg(long)]
        checkpoint: PathBuf,
        #[arg(long)]
        expect_inventory_sha256: String,
        #[arg(long)]
        recorder_index: usize,
        #[arg(long)]
        stack_id: u64,
        #[arg(long)]
        from_slot: u16,
        #[arg(long)]
        to_slot: u16,
        /// Current holder's fresh player ID, required to change inventories.
        #[arg(long, requires = "to_inventory_id")]
        player_id: Option<std::num::NonZeroU16>,
        /// Another assigned player to receive the stack. Omit for a local move.
        #[arg(long, requires = "player_id")]
        to_player_id: Option<std::num::NonZeroU16>,
        /// Saved inventory ID on the receiving character.
        #[arg(long, requires = "player_id")]
        to_inventory_id: Option<u16>,
        /// Move this many units of a plain assigned stack, leaving the rest in place.
        #[arg(long)]
        split_count: Option<std::num::NonZeroU32>,
        #[arg(long, conflicts_with_all = ["destination", "expect_result_sha256"])]
        dry_run: bool,
        #[arg(long, required_unless_present = "dry_run")]
        destination: Option<PathBuf>,
        #[arg(long, required_unless_present = "dry_run")]
        expect_result_sha256: Option<String>,
    },
    /// Plan a native import of a supplied prospect. `--dry-run` prints the
    /// plan. Without it, the command always refuses publication.
    /// `--catalog` resolves references against a native content
    /// catalog file. `--installed-data-dir` adds receipt-verified row
    /// identities for the selected release.
    /// Catalog format 2 scopes paths/tiles to maps and variables to classes.
    /// A map can opt into input-pinned, in-memory C001 inert preparation.
    /// Nothing is ever written; the destination is not touched.
    ImportSave {
        #[arg(
            long,
            required_unless_present = "snapshot_dir",
            conflicts_with = "snapshot_dir"
        )]
        source: Option<PathBuf>,
        /// Rebuild the plan from a current schema-3 preserved store without the save file.
        #[arg(long, requires = "dry_run")]
        snapshot_dir: Option<PathBuf>,
        /// Check inventory placement (JSON format 1) or include assigned players (format 2).
        #[arg(long, requires = "snapshot_dir")]
        inventory_replay: Option<PathBuf>,
        /// Refuse a different inventory replay receipt.
        #[arg(long, requires = "inventory_replay")]
        expect_inventory_sha256: Option<String>,
        #[arg(long)]
        destination: PathBuf,
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        inputs: ImportCatalogOptions,
        #[arg(long, hide = true)]
        data_pak: Option<PathBuf>,
    },
}

#[derive(Debug)]
struct ImportRejection {
    blockers: String,
    issues: ImportIssueReport,
}

impl std::fmt::Display for ImportRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "import blocked by {}; run with --dry-run for the plan; no files were written",
            self.blockers
        )
    }
}

impl std::error::Error for ImportRejection {}

#[derive(Debug)]
struct EntryPreflightFailure(&'static str);

impl std::fmt::Display for EntryPreflightFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("entry preflight failed")
    }
}

impl std::error::Error for EntryPreflightFailure {}

/// Run the `icarus-server` command-line interface.
pub fn run_cli() -> std::process::ExitCode {
    // Clap can echo a rejected value. A private proof request redacts parse
    // failures too, before any descriptor or configuration can be opened.
    let proof_requested = std::env::args_os().any(|arg| {
        arg == "--private-leave-proof"
            || arg
                .to_str()
                .is_some_and(|value| value.starts_with("--private-leave-proof="))
    });
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    let checkpoint_requested = matches!(
        command.as_deref().and_then(|c| c.to_str()),
        Some("checkpoint-inventories" | "inspect-inventory-checkpoint" | "move-inventory-stack")
    );
    let snapshot_plan_requested = command.as_deref() == Some("import-save".as_ref())
        && args.any(|arg| {
            let flag = arg.as_encoded_bytes().split(|&b| b == b'=').next();
            matches!(
                flag,
                Some(b"--snapshot-dir" | b"--inventory-replay" | b"--expect-inventory-sha256")
            )
        });
    let player_check_requested = command.as_deref() == Some("inspect-save".as_ref())
        && args.any(|arg| {
            arg == "--player-check" || arg.as_encoded_bytes().starts_with(b"--player-check=")
        });
    let entry_preflight_requested = command.as_deref() == Some("check-config".as_ref())
        && args.any(|arg| {
            arg == "--preflight-entry" || arg.as_encoded_bytes().starts_with(b"--preflight-entry=")
        });
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if proof_requested
                && !matches!(
                    error.kind(),
                    clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
                ) =>
        {
            eprintln!(
                "{}",
                json!({"event": "fatal", "error": "private leave proof failed"})
            );
            return std::process::ExitCode::FAILURE;
        }
        Err(error)
            if entry_preflight_requested
                && !matches!(
                    error.kind(),
                    clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
                ) =>
        {
            eprintln!(
                "{}",
                json!({"event": "fatal", "error": "entry preflight failed", "stage": "arguments"})
            );
            return std::process::ExitCode::FAILURE;
        }
        Err(error) if checkpoint_requested && error.use_stderr() => {
            eprintln!(
                "{}",
                json!({"event": "fatal", "error": "invalid inventory checkpoint arguments"})
            );
            return std::process::ExitCode::from(2);
        }
        Err(error) if snapshot_plan_requested && error.use_stderr() => {
            eprintln!(
                "{}",
                json!({"event": "fatal", "error": "invalid snapshot plan arguments"})
            );
            return std::process::ExitCode::from(2);
        }
        Err(error) if player_check_requested && error.use_stderr() => {
            eprintln!(
                "{}",
                json!({"event": "fatal", "error": "invalid player check arguments"})
            );
            return std::process::ExitCode::from(2);
        }
        Err(error) => error.exit(),
    };
    let private_proof = matches!(
        &cli.command,
        Command::Run {
            private_leave_proof: Some(_),
            ..
        }
    );
    let snapshot_plan = matches!(
        &cli.command,
        Command::ImportSave {
            snapshot_dir: Some(_),
            ..
        }
    );
    match execute(cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) if checkpoint_requested => {
            eprintln!(
                "{}",
                json!({"event": "fatal", "error": "inventory checkpoint failed"})
            );
            std::process::ExitCode::FAILURE
        }
        Err(error) => {
            let mut fatal = json!({"event": "fatal", "error": if private_proof {
                "private leave proof failed".to_owned()
            } else if snapshot_plan {
                "snapshot import planning failed".to_owned()
            } else { format!("{error:#}") }});
            if !private_proof
                && let Some(rejection) = error.downcast_ref::<ImportRejection>()
                && !rejection.issues.is_empty()
            {
                fatal["issues"] = json!(rejection.issues);
            }
            if !private_proof && let Some(failure) = error.downcast_ref::<EntryPreflightFailure>() {
                fatal["stage"] = json!(failure.0);
            }
            eprintln!("{fatal}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn execute(cli: Cli) -> Result<()> {
    match cli.command {
        Command::InstallOfficialData {
            data_dir,
            branch,
            release_profile,
        } => {
            println!(
                "{}",
                install_official_data(&data_dir, &branch, &release_profile)?
            );
            Ok(())
        }
        Command::CheckConfig {
            options,
            preflight_entry,
        } => {
            if preflight_entry {
                println!("{}", entry_preflight(&options)?);
            } else {
                println!("{}", toml::to_string_pretty(&options.resolve()?)?);
            }
            Ok(())
        }
        Command::CreateNativeWorld {
            catalog,
            map,
            relationships,
            lifecycle,
            restore,
            modifiers,
            inventory_contracts,
            inventory_items,
            data_dir,
            dry_run,
        } => {
            use icarus_bevy::native_world::{CompiledNativeCatalog, prepare_authored_world};
            // All semantic rejection precedes the destination lock/directory.
            let catalog = Arc::new(CompiledNativeCatalog::load(&catalog)?);
            let prepared = prepare_authored_world(Arc::clone(&catalog), &map)?;
            let base = prepared.initial_snapshot();
            let related = relationships
                .map(|path| {
                    use icarus_bevy::native_relationships::{
                        CompiledNativeRelationships, prepare_relationship_world,
                    };
                    let declarations = CompiledNativeRelationships::load(&path, &catalog)?;
                    prepare_relationship_world(base.clone(), &declarations)
                })
                .transpose()?;
            let snapshot = related
                .as_ref()
                .map_or(&base, |prepared| prepared.snapshot());
            let with_lifecycle = lifecycle
                .map(|path| {
                    use icarus_bevy::native_lifecycle::{
                        CompiledNativeLifecycle, prepare_lifecycle_world,
                    };
                    let declarations = CompiledNativeLifecycle::load(&path, &catalog)?;
                    prepare_lifecycle_world(snapshot.clone(), &declarations)
                })
                .transpose()?;
            let snapshot = with_lifecycle
                .as_ref()
                .map_or(snapshot, |prepared| prepared.snapshot());
            let restored = restore
                .map(|path| {
                    use icarus_bevy::native_lifecycle::{RestoreBatch, prepare_owner_restore};
                    prepare_owner_restore(snapshot, &RestoreBatch::load(&path)?)
                })
                .transpose()?;
            let snapshot = restored
                .as_ref()
                .map_or(snapshot, |prepared| prepared.snapshot());
            let with_modifiers = modifiers
                .then(|| icarus_bevy::native_modifiers::enable_modifier_owners(snapshot.clone()))
                .transpose()?;
            let snapshot = with_modifiers.as_ref().unwrap_or(snapshot);
            let with_inventory = inventory_contracts
                .map(|path| {
                    use icarus_bevy::native_inventory::{
                        CompiledInventoryContractsV1, InitialInventoryItemsV1,
                        enable_inventory_owners,
                    };
                    let contracts = CompiledInventoryContractsV1::load(&path, &catalog)?;
                    let items = InitialInventoryItemsV1::load(
                        inventory_items
                            .as_ref()
                            .context("inventory recipe required")?,
                    )?;
                    enable_inventory_owners(
                        snapshot.clone(),
                        contracts.snapshot().as_ref().clone(),
                        items,
                    )
                })
                .transpose()?;
            let snapshot = with_inventory.as_ref().unwrap_or(snapshot);
            SnapshotStore::preflight(snapshot)?;
            let actors = prepared.snapshot().actors.len();
            let live_actors = snapshot.native_lifecycle.as_ref().map(|lifecycle| {
                lifecycle
                    .slots
                    .iter()
                    .filter(|slot| slot.presence == icarus_bevy::native_lifecycle::Presence::Live)
                    .count()
            });
            if dry_run {
                let mut report = json!({"event": "native_world_prepared", "actors": actors,
                    "schema_version": snapshot.schema_version, "dry_run": true,
                    "world_imported": false, "gameplay_ready": false});
                if let Some(live_actors) = live_actors {
                    report["live_actors"] = json!(live_actors);
                }
                println!("{report}");
            } else {
                let mut store = SnapshotStore::open(&data_dir)?;
                let receipt = store.save_new(snapshot)?;
                let mut report = json!({"event": "native_world_created", "actors": actors,
                    "schema_version": snapshot.schema_version, "receipt": receipt,
                    "world_imported": false, "gameplay_ready": false});
                if let Some(live_actors) = live_actors {
                    report["live_actors"] = json!(live_actors);
                }
                println!("{report}");
            }
            Ok(())
        }
        Command::ApplyNativeModifier { request, data_dir } => {
            let request = read_native_modifier_request(&request)?;
            ensure!(
                data_dir.is_dir(),
                "modifier command requires an existing store"
            );
            let mut store = SnapshotStore::open_existing(&data_dir)
                .map_err(|_| anyhow::anyhow!("open existing native modifier store failed"))?;
            let loaded = store
                .load()
                .map_err(|_| anyhow::anyhow!("load native modifier world failed"))?
                .context("modifier command requires an existing committed world")?;
            let mut app = build_app(
                &icarus_bevy::config::ServerConfig::default(),
                &loaded.snapshot,
            )
            .map_err(|_| anyhow::anyhow!("activate native modifier world failed"))?;
            icarus_bevy::native_lifecycle_runtime::apply_native_modifier(app.world_mut(), &request)
                .map_err(|_| anyhow::anyhow!("native modifier request rejected"))?;
            let snapshot = capture(app.world_mut())
                .map_err(|_| anyhow::anyhow!("capture native modifier world failed"))?;
            let receipt = store
                .save(&snapshot)
                .map_err(|_| anyhow::anyhow!("save native modifier world failed"))?;
            println!(
                "{}",
                json!({"event": "native_modifier_applied", "receipt": receipt,
                    "world_imported": false, "gameplay_ready": false})
            );
            Ok(())
        }
        Command::ApplyPlayerInventoryTransfer {
            request,
            data_dir,
            dry_run,
        } => {
            let request: icarus_bevy::native_player_inventory::PlayerInventoryTransferRequestV1 =
                read_native_action_request(&request, "player inventory transfer")
                    .map_err(|_| anyhow::anyhow!("invalid player inventory transfer request"))?;
            let mut store = SnapshotStore::open_existing(&data_dir)
                .map_err(|_| anyhow::anyhow!("open player inventory transfer store failed"))?;
            let loaded = store
                .load()
                .map_err(|_| anyhow::anyhow!("load player inventory transfer store failed"))?
                .context("player inventory transfer requires existing state")?;
            let (snapshot, result) =
                icarus_bevy::native_player_inventory::prepare_transfer_offline(
                    &loaded.snapshot,
                    &request,
                )
                .map_err(|_| anyhow::anyhow!("player inventory transfer request rejected"))?;
            let receipt = if dry_run {
                None
            } else {
                Some(store.save(&snapshot).map_err(|_|anyhow::anyhow!("save player inventory transfer failed; publication may be uncertain; reopen before retry"))?)
            };
            let mut report = json!({
                "event": "player_inventory_transfer_result",
                "outcome": "applied",
                "dry_run": dry_run,
                "published": receipt.is_some(),
                "recovered_previous": loaded.recovered_previous,
                "source_player_revision": result.source_player_revision,
                "source_bag_revision": result.source_bag_revision,
                "destination_player_revision": result.destination_player_revision,
                "destination_bag_revision": result.destination_bag_revision,
                "inventory_revision": result.inventory_revision,
            });
            if let Some(receipt) = receipt {
                report["receipt"] = json!(receipt);
            }
            println!("{report}");
            Ok(())
        }
        Command::ApplyPlayerInventory {
            request,
            data_dir,
            dry_run,
        } => {
            use icarus_bevy::native_inventory::InventoryActionOutcomeV1;
            let request = read_native_action_request(&request, "player inventory")?;
            let mut store = SnapshotStore::open_existing(&data_dir)
                .map_err(|_| anyhow::anyhow!("open existing player inventory store failed"))?;
            let loaded = store
                .load()
                .map_err(|_| anyhow::anyhow!("load player inventory store failed"))?
                .context("player inventory command requires existing state")?;
            let (snapshot, outcome) =
                icarus_bevy::native_player_inventory::prepare_offline(&loaded.snapshot, &request)
                    .map_err(|_| anyhow::anyhow!("player inventory request rejected"))?;
            let inventory = snapshot
                .player_inventory
                .as_ref()
                .context("player inventory missing")?;
            let bag = inventory
                .bag(request.player_id)
                .context("player bag missing")?;
            let player_revision = snapshot
                .native_players
                .as_ref()
                .context("players missing")?
                .projection_by_id(request.player_id)
                .context("player missing")?
                .revision;
            let receipt = if !dry_run && outcome == InventoryActionOutcomeV1::Applied {
                Some(store.save(&snapshot).map_err(|_| {
                    anyhow::anyhow!("save player inventory failed; publication may be uncertain")
                })?)
            } else {
                None
            };
            let mut report = json!({
                "event": "player_inventory_result",
                "outcome": outcome,
                "dry_run": dry_run,
                "published": receipt.is_some(),
                "recovered_previous": loaded.recovered_previous,
                "player_revision": player_revision,
                "bag_revision": bag.revision,
                "inventory_revision": inventory.revision(),
            });
            if let Some(receipt) = receipt {
                report["receipt"] = json!(receipt);
            }
            println!("{report}");
            Ok(())
        }
        Command::ApplyNativeInventory {
            request,
            data_dir,
            dry_run,
        } => {
            use icarus_bevy::native_inventory::{
                InventoryActionOutcomeV1, InventoryActionRequestV1,
            };
            let request: InventoryActionRequestV1 =
                read_native_action_request(&request, "inventory")?;
            let mut store = SnapshotStore::open_existing(&data_dir)
                .map_err(|_| anyhow::anyhow!("open existing native inventory store failed"))?;
            let loaded = store
                .load()
                .map_err(|_| anyhow::anyhow!("load native inventory world failed"))?
                .context("inventory command requires an existing committed world")?;
            ensure!(
                loaded.snapshot.schema_version
                    == icarus_bevy::simulation::SNAPSHOT_SCHEMA_INVENTORY_OWNERS,
                "inventory command requires authored schema 12"
            );
            let mut app = build_app(
                &icarus_bevy::config::ServerConfig::default(),
                &loaded.snapshot,
            )
            .map_err(|_| anyhow::anyhow!("activate native inventory world failed"))?;
            let outcome = icarus_bevy::native_lifecycle_runtime::apply_native_inventory_action(
                app.world_mut(),
                &request,
            )
            .map_err(|_| anyhow::anyhow!("native inventory request rejected"))?;
            let snapshot = capture(app.world_mut())
                .map_err(|_| anyhow::anyhow!("capture native inventory world failed"))?;
            SnapshotStore::preflight(&snapshot)
                .map_err(|_| anyhow::anyhow!("preflight native inventory world failed"))?;
            let revision = snapshot
                .native_inventories
                .as_ref()
                .context("inventory state missing")?
                .revision;
            let receipt = if !dry_run && outcome == InventoryActionOutcomeV1::Applied {
                Some(
                    store
                        .save(&snapshot)
                        .map_err(|_| anyhow::anyhow!("save native inventory world failed"))?,
                )
            } else {
                None
            };
            let event = if dry_run {
                "native_inventory_prepared"
            } else if receipt.is_some() {
                "native_inventory_applied"
            } else {
                "native_inventory_unchanged"
            };
            let mut report = json!({"event":event,"dry_run":dry_run,"published":receipt.is_some(),
                "outcome":outcome,"revision":revision,"recovered_previous":loaded.recovered_previous,
                "world_imported":false,"gameplay_ready":false});
            if let Some(receipt) = receipt {
                report["receipt"] = json!(receipt);
            }
            println!("{report}");
            Ok(())
        }
        Command::RestoreNativeInventoryOwners {
            request,
            data_dir,
            dry_run,
        } => {
            use icarus_bevy::{
                native_inventory_restore::prepare_inventory_owner_restore,
                simulation::SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS,
            };

            let (request_file, request_directory) =
                open_native_action_request(&request, "inventory owner restore").map_err(|_| {
                    anyhow::anyhow!("native inventory owner restore request invalid")
                })?;
            let request_name = request
                .file_name()
                .context("native inventory owner restore request invalid")?;
            let batch = read_inventory_owner_restore(&request_file)
                .map_err(|_| anyhow::anyhow!("native inventory owner restore request invalid"))?;
            let mut store = SnapshotStore::open_existing(&data_dir).map_err(|_| {
                anyhow::anyhow!("open existing native inventory owner store failed")
            })?;
            let overlaps = store
                .input_overlaps_managed_files(&request_directory, request_name, &request_file)
                .map_err(|_| {
                    anyhow::anyhow!(
                        "inspect native inventory owner restore request location failed"
                    )
                })?;
            ensure!(
                !overlaps,
                "native inventory owner restore request overlaps managed snapshot store files"
            );
            let loaded = store
                .load()
                .map_err(|_| anyhow::anyhow!("load native inventory owner world failed"))?
                .context("inventory owner restore requires an existing committed world")?;
            ensure!(
                loaded.snapshot.schema_version == SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS,
                "inventory owner restore requires authored schema 10"
            );
            let prepared = prepare_inventory_owner_restore(&loaded.snapshot, &batch)
                .map_err(|_| anyhow::anyhow!("native inventory owner restore rejected"))?;
            let snapshot = prepared.snapshot();
            let restore_sequence = snapshot
                .native_lifecycle
                .as_ref()
                .context("prepared restore lifecycle missing")?
                .restore_sequence;
            let inventory_revision = snapshot
                .native_inventories
                .as_ref()
                .context("prepared restore inventory missing")?
                .revision;
            let (outcome, receipt) = if prepared.already_completed() {
                if !dry_run {
                    store.sync_publication().map_err(|_| {
                        anyhow::anyhow!("synchronize native inventory owner restore failed; publication may be uncertain")
                    })?;
                }
                ("already_completed", None)
            } else if dry_run {
                ("prepared", None)
            } else {
                let receipt = store.save(snapshot).map_err(|_| {
                    anyhow::anyhow!(
                        "save native inventory owner restore failed; publication may be uncertain"
                    )
                })?;
                ("applied", Some(receipt))
            };
            let mut report = json!({
                "event": "native_inventory_owners_restore_result",
                "outcome": outcome,
                "dry_run": dry_run,
                "published": receipt.is_some(),
                "restore_sequence": restore_sequence,
                "inventory_revision": inventory_revision,
                "recovered_previous": loaded.recovered_previous,
                "world_imported": false,
                "gameplay_ready": false,
            });
            if let Some(receipt) = receipt {
                report["receipt"] = json!(receipt);
            }
            println!("{report}");
            Ok(())
        }
        Command::CreateC001InertFixture {
            source,
            catalog,
            bindings,
            relationships,
            data_dir,
            dry_run,
        } => {
            use icarus_bevy::{
                import_candidate::DecodedImportCandidate,
                native_import::{
                    CompiledC001InertBindings, prepare_c001_inert_import,
                    publish_new_c001_inert_import,
                },
                native_world::CompiledNativeCatalog,
            };
            let inputs = [catalog.as_path(), bindings.as_path()]
                .into_iter()
                .chain(relationships.as_deref());
            let catalog = Arc::new(CompiledNativeCatalog::load(&catalog)?);
            let bindings = CompiledC001InertBindings::load(&bindings)?;
            let source_file = open_regular_source(&source)?;
            let candidate = DecodedImportCandidate::decode(&source_file)?;
            let prepared = prepare_c001_inert_import(&candidate, Arc::clone(&catalog), &bindings)?;
            let related = relationships
                .as_deref()
                .map(|path| {
                    use icarus_bevy::native_relationships::{
                        CompiledNativeRelationships, prepare_relationship_world,
                    };
                    let declarations = CompiledNativeRelationships::load(path, &catalog)?;
                    prepare_relationship_world(prepared.snapshot().clone(), &declarations)
                })
                .transpose()?;
            let schema_version = related
                .as_ref()
                .map_or(prepared.snapshot().schema_version, |prepared| {
                    prepared.snapshot().schema_version
                });
            let inspection = prepared.inspection();
            if dry_run {
                println!(
                    "{}",
                    json!({"event": "c001_inert_fixture_prepared", "dry_run": true,
                    "inspection": inspection, "schema_version": schema_version,
                    "world_imported": false, "gameplay_ready": false})
                );
            } else {
                let snapshot = related
                    .as_ref()
                    .map_or(prepared.snapshot(), |r| r.snapshot());
                SnapshotStore::ensure_initial_inputs_preserved(
                    &data_dir,
                    snapshot,
                    (&source, &source_file),
                    inputs,
                )?;
                let receipt = if let Some(related) = related {
                    icarus_bevy::native_relationships::publish_new_relationship_world(
                        related, &data_dir,
                    )?
                } else {
                    publish_new_c001_inert_import(prepared, &data_dir)?
                };
                println!(
                    "{}",
                    json!({"event": "c001_inert_fixture_materialized", "inspection": inspection,
                    "receipt": receipt, "schema_version": schema_version,
                    "world_imported": false, "gameplay_ready": false})
                );
            }
            Ok(())
        }
        Command::CreateC001OwnerFixture {
            source,
            catalog,
            lifecycle,
            bindings,
            relationships,
            data_dir,
            dry_run,
        } => {
            use icarus_bevy::{
                import_candidate::DecodedImportCandidate,
                native_c001_owners::{
                    CompiledC001OwnerBindings, prepare_c001_owner_import,
                    publish_new_c001_owner_import,
                },
                native_lifecycle::{CompiledNativeLifecycle, prepare_lifecycle_world},
                native_relationships::{CompiledNativeRelationships, prepare_relationship_world},
                native_world::{CompiledNativeCatalog, prepare_authored_world},
            };
            let inputs = [catalog.as_path(), lifecycle.as_path(), bindings.as_path()]
                .into_iter()
                .chain(relationships.as_deref());
            let catalog = Arc::new(CompiledNativeCatalog::load(&catalog)?);
            let bindings = CompiledC001OwnerBindings::load(&bindings)?;
            let mut base =
                prepare_authored_world(Arc::clone(&catalog), &bindings.definition().native_map)?
                    .initial_snapshot();
            if let Some(path) = relationships.as_deref() {
                let declarations = CompiledNativeRelationships::load(path, &catalog)?;
                base = prepare_relationship_world(base, &declarations)?
                    .snapshot()
                    .clone();
            }
            let declarations = CompiledNativeLifecycle::load(&lifecycle, &catalog)?;
            let base = prepare_lifecycle_world(base, &declarations)?.into_snapshot();
            let source_file = open_regular_source(&source)?;
            let candidate = DecodedImportCandidate::decode(&source_file)?;
            let prepared = prepare_c001_owner_import(&candidate, base, &bindings)?;
            let inspection = prepared.inspection();
            let schema_version = prepared.snapshot().schema_version;
            if dry_run {
                println!(
                    "{}",
                    json!({"event": "c001_owner_fixture_prepared", "dry_run": true,
                    "inspection": inspection, "schema_version": schema_version,
                    "world_imported": false, "gameplay_ready": false})
                );
            } else {
                SnapshotStore::ensure_initial_inputs_preserved(
                    &data_dir,
                    prepared.snapshot(),
                    (&source, &source_file),
                    inputs,
                )?;
                let receipt = publish_new_c001_owner_import(prepared, &data_dir)?;
                println!(
                    "{}",
                    json!({"event": "c001_owner_fixture_materialized",
                    "inspection": inspection, "receipt": receipt, "schema_version": schema_version,
                    "world_imported": false, "gameplay_ready": false})
                );
            }
            Ok(())
        }
        Command::CreateC001ScalarOwnerFixture {
            source,
            catalog,
            lifecycle,
            contracts,
            bindings,
            relationships,
            data_dir,
            dry_run,
        } => {
            use icarus_bevy::{
                import_candidate::DecodedImportCandidate,
                native_c001_scalar_owners::{
                    CompiledC001ScalarOwnerBindings, prepare_c001_scalar_owner_import,
                    publish_new_c001_scalar_owner_import,
                },
                native_lifecycle::{CompiledNativeLifecycle, prepare_lifecycle_world},
                native_relationships::{CompiledNativeRelationships, prepare_relationship_world},
                native_scalar_owners::CompiledScalarOwnerContracts,
                native_world::{CompiledNativeCatalog, prepare_authored_world},
            };
            let inputs = [
                catalog.as_path(),
                lifecycle.as_path(),
                contracts.as_path(),
                bindings.as_path(),
            ]
            .into_iter()
            .chain(relationships.as_deref());
            let catalog = Arc::new(CompiledNativeCatalog::load(&catalog)?);
            let bindings = CompiledC001ScalarOwnerBindings::load(&bindings)?;
            let contracts = CompiledScalarOwnerContracts::load(&contracts, &catalog)?;
            let mut base =
                prepare_authored_world(Arc::clone(&catalog), &bindings.definition().native_map)?
                    .initial_snapshot();
            if let Some(path) = relationships.as_deref() {
                let declarations = CompiledNativeRelationships::load(path, &catalog)?;
                base = prepare_relationship_world(base, &declarations)?
                    .snapshot()
                    .clone();
            }
            let declarations = CompiledNativeLifecycle::load(&lifecycle, &catalog)?;
            let base = prepare_lifecycle_world(base, &declarations)?.into_snapshot();
            let source_file = open_regular_source(&source)?;
            let candidate = DecodedImportCandidate::decode(&source_file)?;
            let prepared =
                prepare_c001_scalar_owner_import(&candidate, base, &bindings, &contracts)?;
            let inspection = serde_json::to_value(prepared.inspection())?;
            let schema_version = prepared.snapshot().schema_version;
            if dry_run {
                println!(
                    "{}",
                    json!({"event":"c001_scalar_owner_fixture_prepared", "dry_run":true,
                    "inspection":inspection,"schema_version":schema_version,"world_imported":false,"gameplay_ready":false})
                );
            } else {
                SnapshotStore::ensure_initial_inputs_preserved(
                    &data_dir,
                    prepared.snapshot(),
                    (&source, &source_file),
                    inputs,
                )?;
                let receipt = publish_new_c001_scalar_owner_import(prepared, &data_dir)?;
                println!(
                    "{}",
                    json!({"event":"c001_scalar_owner_fixture_materialized", "receipt":receipt,
                    "inspection":inspection,"schema_version":schema_version,"world_imported":false,"gameplay_ready":false})
                );
            }
            Ok(())
        }
        Command::CreateC001InventoryOwnerFixture {
            source,
            catalog,
            lifecycle,
            scalar_contracts,
            inventory_contracts,
            bindings,
            relationships,
            data_dir,
            dry_run,
        } => {
            use icarus_bevy::{
                import_candidate::DecodedImportCandidate,
                native_c001_inventory_owners::{
                    CompiledC001InventoryOwnerBindings, prepare_c001_inventory_owner_import,
                    publish_new_c001_inventory_owner_import,
                },
                native_inventory::CompiledInventoryContractsV1,
                native_lifecycle::{CompiledNativeLifecycle, prepare_lifecycle_world},
                native_relationships::{CompiledNativeRelationships, prepare_relationship_world},
                native_scalar_owners::CompiledScalarOwnerContracts,
                native_world::{CompiledNativeCatalog, prepare_authored_world},
            };
            let inputs = [
                catalog.as_path(),
                lifecycle.as_path(),
                scalar_contracts.as_path(),
                inventory_contracts.as_path(),
                bindings.as_path(),
            ]
            .into_iter()
            .chain(relationships.as_deref());
            let catalog = Arc::new(CompiledNativeCatalog::load(&catalog)?);
            let bindings = CompiledC001InventoryOwnerBindings::load(&bindings)?;
            let scalar = CompiledScalarOwnerContracts::load(&scalar_contracts, &catalog)?;
            let inventory = CompiledInventoryContractsV1::load(&inventory_contracts, &catalog)?;
            let mut base =
                prepare_authored_world(Arc::clone(&catalog), &bindings.definition().native_map)?
                    .initial_snapshot();
            if let Some(path) = relationships.as_deref() {
                let declarations = CompiledNativeRelationships::load(path, &catalog)?;
                base = prepare_relationship_world(base, &declarations)?
                    .snapshot()
                    .clone();
            }
            let lifecycle = CompiledNativeLifecycle::load(&lifecycle, &catalog)?;
            let base = prepare_lifecycle_world(base, &lifecycle)?.into_snapshot();
            let source_file = open_regular_source(&source)?;
            let candidate = DecodedImportCandidate::decode(&source_file)?;
            let prepared = prepare_c001_inventory_owner_import(
                &candidate, base, &bindings, &scalar, &inventory,
            )?;
            let inspection = serde_json::to_value(prepared.inspection())?;
            let schema_version = prepared.snapshot().schema_version;
            if dry_run {
                println!(
                    "{}",
                    json!({"event":"c001_inventory_owner_fixture_prepared", "dry_run":true,
                    "inspection":inspection,"schema_version":schema_version,"world_imported":false,"gameplay_ready":false})
                );
            } else {
                SnapshotStore::ensure_initial_inputs_preserved(
                    &data_dir,
                    prepared.snapshot(),
                    (&source, &source_file),
                    inputs,
                )?;
                let receipt = publish_new_c001_inventory_owner_import(prepared, &data_dir)?;
                println!(
                    "{}",
                    json!({"event":"c001_inventory_owner_fixture_materialized", "receipt":receipt,
                    "inspection":inspection,"schema_version":schema_version,"world_imported":false,"gameplay_ready":false})
                );
            }
            Ok(())
        }
        Command::PreserveSave { source, data_dir } => {
            println!("{}", preserve_save(&source, &data_dir)?);
            Ok(())
        }
        Command::CheckpointInventories {
            snapshot_dir,
            inventory_replay,
            expect_inventory_sha256,
            destination,
            inputs,
        } => {
            use crate::persistence::inventory_checkpoint::Directory;
            let source = Directory::open(&snapshot_dir)?;
            let destination = source.destination(&destination)?;
            let catalog = inputs.load()?;
            let store = SnapshotStore::open_existing(&source.path())?;
            let (candidate, _) = preserved_candidate(&store)?;
            let receipt = candidate.write_inventory_checkpoint(
                &catalog,
                &read_inventory_replay(&inventory_replay)?,
                &expect_inventory_sha256,
                destination,
            )?;
            println!("{}", serde_json::to_string(&receipt)?);
            Ok(())
        }
        Command::InspectInventoryCheckpoint {
            checkpoint,
            expect_inventory_sha256,
        } => {
            let receipt = icarus_bevy::import_plan::inspect_inventory_checkpoint(
                &checkpoint,
                &expect_inventory_sha256,
            )?;
            println!("{}", serde_json::to_string(&receipt)?);
            Ok(())
        }
        Command::MoveInventoryStack {
            checkpoint,
            expect_inventory_sha256,
            recorder_index,
            stack_id,
            from_slot,
            to_slot,
            player_id,
            to_player_id,
            to_inventory_id,
            split_count,
            dry_run,
            destination,
            expect_result_sha256,
        } => {
            let publish = match (
                dry_run,
                destination.as_deref(),
                expect_result_sha256.as_deref(),
            ) {
                (true, None, None) => None,
                (false, Some(path), Some(digest)) => Some((path, digest)),
                _ => bail!("invalid inventory move destination"),
            };
            let assigned = player_id
                .zip(to_inventory_id)
                .map(
                    |(player_id, inventory_id)| crate::import_plan::AssignedDestination {
                        player_id,
                        inventory_id,
                        to_player_id,
                    },
                );
            let receipt = crate::import_plan::move_inventory_stack(
                &checkpoint,
                &expect_inventory_sha256,
                crate::import_plan::InventoryMove {
                    recorder_index: u16::try_from(recorder_index)?,
                    stack_id: crate::native_inventory::StackId::new(stack_id)?,
                    from_slot,
                    to_slot,
                    assigned,
                    split_count,
                },
                publish,
            )?;
            println!("{}", serde_json::to_string(&receipt)?);
            Ok(())
        }
        Command::ImportSave {
            source,
            snapshot_dir,
            inventory_replay,
            expect_inventory_sha256,
            dry_run,
            inputs,
            data_pak,
            ..
        } => {
            use icarus_bevy::import_plan::{plan_decoded_import, plan_import};
            ensure!(
                data_pak.is_none(),
                "import-save no longer accepts --data-pak. Run install-official-data with --data-dir DIR, then use --installed-data-dir DIR with the same --release-profile, or supply an independently authored --catalog"
            );
            let catalog = inputs.load()?;
            if let Some(dir) = snapshot_dir {
                let store = SnapshotStore::open_existing(&dir)?;
                let (candidate, snapshot) = preserved_candidate(&store)?;
                let mut report = serde_json::to_value(plan_decoded_import(&candidate, &catalog)?)?;
                if let Some(path) = inventory_replay {
                    let bytes = read_inventory_replay(&path)?;
                    let receipt = if let Some(expected) = expect_inventory_sha256 {
                        let receipt = candidate.replay_inventories(&catalog, &bytes)?;
                        ensure!(expected == receipt.sha256(), "inventory replay mismatch");
                        receipt
                    } else {
                        candidate
                            .preview_inventories(&catalog, &bytes)
                            .map_err(|issues| ImportRejection {
                                blockers: "inventory replay".to_owned(),
                                issues,
                            })?
                    };
                    report["inventory_replay"] = serde_json::to_value(receipt)?;
                }
                report["snapshot"] = snapshot;
                println!("{report}");
                return Ok(());
            }
            let file = open_regular_source(&source.context("missing save source")?)?;
            let plan = plan_import(file, &catalog)?;
            if dry_run {
                println!("{}", serde_json::to_string(&plan)?);
                return Ok(());
            }
            if !plan.importable {
                return Err(ImportRejection {
                    blockers: serde_json::to_string(&plan.blockers)?,
                    issues: plan.issues,
                }
                .into());
            }
            bail!("native world import writing is not implemented; no files were written")
        }
        Command::InspectSave {
            source,
            inner_tags,
            recorders,
            compare_recorders,
            stage_check,
            expect_prospect_name,
            preserve_check,
            typed_check,
            candidate_check,
            player_check,
        } => {
            // Check the opened handle: a path can change to a FIFO after a
            // regular-file precheck. Normal regular-file symlinks still work.
            let file = open_regular_source(&source)?;
            let output = if let Some(path) = compare_recorders {
                let comparison = open_regular_source(&path).context("comparison input")?;
                serde_json::to_string(&icarus_bevy::prospect::compare_recorders(file, comparison)?)?
            } else if player_check {
                // Opaque preservation avoids typing unrelated recorder bodies.
                use icarus_bevy::{
                    import_candidate::PreparedPlayerRecords, preservation::PreserveLimits,
                };
                let saved = icarus_bevy::prospect::preserve(
                    file,
                    PreserveLimits {
                        component_bytes: 1,
                        ..PreserveLimits::default()
                    },
                )
                .map_err(|_| anyhow::anyhow!("player source preservation failed"))?;
                let players = PreparedPlayerRecords::from_preserved(&saved.preserved)
                    .map_err(|_| anyhow::anyhow!("player preparation failed"))?;
                let roster = players.roster();
                json!({
                    "validation": "player_readback_only",
                    "controllers": players.controllers().len(),
                    "characters": players.characters().len(),
                    "dropped_controllers": players.dropped_controllers().len(),
                    "dropped_characters": players.dropped_characters().len(),
                    "roster": {
                        "identities": roster.len(),
                        "controller_only": roster.iter().filter(|g| g.characters.is_empty()).count(),
                        "character_only": roster.iter().filter(|g| g.controllers.is_empty()).count(),
                        "multiple_controllers": roster.iter().filter(|g| g.controllers.len() > 1).count(),
                        "multiple_characters": roster.iter().filter(|g| g.characters.len() > 1).count(),
                    },
                    "world_imported": false,
                    "gameplay_ready": false,
                })
                .to_string()
            } else if candidate_check {
                let candidate =
                    icarus_bevy::import_candidate::DecodedImportCandidate::decode(file)?;
                serde_json::to_string(&candidate.inspection())?
            } else if typed_check {
                serde_json::to_string(&icarus_bevy::prospect::typed_check(file)?)?
            } else if preserve_check {
                serde_json::to_string(&preserve_check_report(file)?)?
            } else if stage_check {
                serde_json::to_string(&icarus_bevy::prospect::stage_prospect(
                    file,
                    icarus_bevy::experimental::component::MAX_BOUNDED_COMPONENT_BYTES,
                    expect_prospect_name.as_deref(),
                )?)?
            } else if recorders {
                serde_json::to_string(&icarus_bevy::prospect::inspect_with_recorders(file)?)?
            } else if inner_tags {
                serde_json::to_string(&icarus_bevy::prospect::inspect_with_inner_tags(file)?)?
            } else {
                serde_json::to_string(&icarus_bevy::prospect::inspect(file)?)?
            };
            println!("{output}");
            Ok(())
        }
        Command::Run {
            options,
            max_ticks,
            compressed,
            private_leave_proof,
        } => run(options, max_ticks, compressed, private_leave_proof),
    }
}

/// Store files after a save: current generation bytes and every sidecar's
/// (name, bytes, inode, modification time in nanoseconds).
type StoreFiles = (u64, Vec<(String, u64, u64, i128)>);

fn store_files(root: &std::path::Path, generation: u64) -> Result<StoreFiles> {
    use std::os::unix::fs::MetadataExt;

    let generation_bytes =
        std::fs::metadata(root.join(format!("snapshot-{generation}.json")))?.len();
    let mut sidecars = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if icarus_bevy::preservation::is_sidecar_name(&name) {
            let metadata = entry.metadata()?;
            let modified =
                i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
            sidecars.push((name, metadata.len(), metadata.ino(), modified));
        }
    }
    Ok((generation_bytes, sidecars))
}

#[derive(clap::Args)]
struct ImportCatalogOptions {
    #[arg(long)]
    catalog: Option<PathBuf>,
    /// Independently authored native world catalog for format-2 owner bindings.
    #[arg(long, requires = "catalog")]
    native_world_catalog: Option<PathBuf>,
    /// Native server data directory containing the installed row catalog.
    #[arg(long)]
    installed_data_dir: Option<PathBuf>,
    /// Pin for the installed row catalog. Defaults to config/release.toml.
    #[arg(long, requires = "installed_data_dir")]
    release_profile: Option<PathBuf>,
}

impl ImportCatalogOptions {
    fn load(self) -> Result<icarus_bevy::import_plan::ContentCatalog> {
        use icarus_bevy::import_plan::ContentCatalog;
        let Self {
            catalog,
            native_world_catalog,
            installed_data_dir,
            release_profile,
        } = self;
        let mut catalog = match catalog {
            Some(path) => ContentCatalog::load(&path)?,
            None => ContentCatalog::empty(),
        };
        if let Some(path) = native_world_catalog {
            use icarus_bevy::native_world::CompiledNativeCatalog;
            catalog = catalog.with_native_world_catalog(CompiledNativeCatalog::load(&path)?)?;
        }
        if let Some(data_dir) = installed_data_dir {
            let profile = network::release_profile(&NetworkConfig {
                release_profile: Some(
                    release_profile.unwrap_or_else(|| "config/release.toml".into()),
                ),
                ..NetworkConfig::default()
            })?
            .context("missing release profile for installed row identities")?;
            catalog = catalog
                .with_installed_row_catalog(&data_dir, &profile)
                .with_context(|| format!("load --installed-data-dir {}", data_dir.display()))?;
        }
        Ok(catalog)
    }
}

fn preserved_candidate(
    store: &SnapshotStore,
) -> Result<(
    icarus_bevy::import_candidate::DecodedImportCandidate,
    serde_json::Value,
)> {
    use icarus_bevy::{
        import_candidate::DecodedImportCandidate, simulation::SNAPSHOT_SCHEMA_REFERENCED,
    };

    let loaded = store.load_current()?;
    let snapshot = loaded.snapshot;
    ensure!(
        snapshot.schema_version == SNAPSHOT_SCHEMA_REFERENCED,
        "expected current preserved snapshot"
    );
    let candidate = DecodedImportCandidate::from_preserved(
        snapshot
            .preserved_prospect
            .context("missing preserved prospect")?,
    )?;

    let metadata = json!({
        "generation": loaded.selected_generation,
        "schema_version": snapshot.schema_version,
        "tick": snapshot.tick,
    });
    Ok((candidate, metadata))
}

fn read_inventory_replay(path: &std::path::Path) -> Result<Vec<u8>> {
    use icarus_bevy::import_plan::MAX_INVENTORY_REPLAY_BYTES;
    use std::io::Read;
    let file = open_regular_source(path)?;
    ensure!(
        file.metadata()?.len() <= MAX_INVENTORY_REPLAY_BYTES,
        "inventory replay size"
    );
    let mut bytes = Vec::new();
    file.take(MAX_INVENTORY_REPLAY_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Open a supplied envelope nonblocking and admit only an opened regular file.
fn open_regular_source(source: &std::path::Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(icarus_bevy::nonblocking_flag())
        .open(source)
        .context("open prospect envelope")?;
    ensure!(file.metadata()?.is_file(), "source must be a regular file");
    Ok(file)
}

fn read_native_modifier_request(
    source: &std::path::Path,
) -> Result<icarus_bevy::native_modifiers::ModifierRequest> {
    read_native_action_request(source, "modifier")
}

fn read_inventory_owner_restore(
    file: &std::fs::File,
) -> Result<icarus_bevy::native_inventory_restore::InventoryRestoreBatchV1> {
    use icarus_bevy::native_inventory_restore::{
        InventoryRestoreBatchV1, MAX_INVENTORY_RESTORE_BYTES,
    };
    use std::io::Read;

    let limit = MAX_INVENTORY_RESTORE_BYTES as u64;
    let length = file.metadata()?.len();
    ensure!(length <= limit, "inventory restore input limit");
    let mut input = String::with_capacity(usize::try_from(length)? + 1);
    file.take(limit + 1).read_to_string(&mut input)?;
    InventoryRestoreBatchV1::parse_command_input(&input)
}

/// Resolve each component through an opened directory so intermediate symlinks
/// are refused too. NONBLOCK prevents a FIFO from stalling before the handle's
/// type check. Return the parent handle for callers that inspect entry ownership.
fn open_native_action_request(
    source: &std::path::Path,
    kind: &'static str,
) -> Result<(std::fs::File, std::fs::File)> {
    use rustix::fs::{Mode, OFlags, open, openat};

    let shared_flags = OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory_flags = shared_flags | OFlags::PATH | OFlags::DIRECTORY;
    let file_flags = shared_flags | OFlags::RDONLY | OFlags::NONBLOCK;
    // components() would discard a final separator or "/." and turn a
    // directory-only lookup into a successful request-file open.
    let path_bytes = source.as_os_str().as_encoded_bytes();
    ensure!(
        !path_bytes.ends_with(b"/") && !path_bytes.ends_with(b"/."),
        "{kind} request path requires a directory"
    );
    let mut directory = open(
        if source.is_absolute() { "/" } else { "." },
        directory_flags,
        Mode::empty(),
    )
    .map_err(|_| anyhow::anyhow!("open {kind} request directory failed"))?;
    let mut components = source
        .components()
        .filter(|component| {
            !matches!(
                component,
                std::path::Component::RootDir | std::path::Component::CurDir
            )
        })
        .peekable();
    let file = loop {
        let component = components
            .next()
            .with_context(|| format!("{kind} request path is empty"))?;
        let last = components.peek().is_none();
        let handle = openat(
            &directory,
            component.as_os_str(),
            if last { file_flags } else { directory_flags },
            Mode::empty(),
        )
        .map_err(|_| anyhow::anyhow!("open native {kind} request failed"))?;
        if last {
            break std::fs::File::from(handle);
        }
        directory = handle;
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect native {kind} request"))?;
    ensure!(metadata.is_file(), "{kind} request must be a regular file");
    Ok((file, std::fs::File::from(directory)))
}

fn read_native_action_request<T: serde::de::DeserializeOwned>(
    source: &std::path::Path,
    kind: &'static str,
) -> Result<T> {
    use std::io::Read;

    const MAX_REQUEST_BYTES: u64 = 64 * 1024;
    let (mut file, _) = open_native_action_request(source, kind)?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect native {kind} request"))?;
    ensure!(
        metadata.len() <= MAX_REQUEST_BYTES,
        "{kind} request exceeds 64 KiB limit"
    );
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_REQUEST_BYTES)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read native {kind} request"))?;
    // Recheck growth without ever reading more than the 64 KiB allowance.
    ensure!(
        file.metadata()
            .with_context(|| format!("reinspect native {kind} request"))?
            .len()
            <= MAX_REQUEST_BYTES,
        "{kind} request exceeds 64 KiB limit"
    );
    // Serde diagnostics can contain caller-controlled values and field names.
    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid native {kind} request JSON"))
}

/// Preserve a supplied envelope into a fresh native world at tick 0. The
/// directory may exist but must hold no committed world.
fn preserve_save(
    source: &std::path::Path,
    data_dir: &std::path::Path,
) -> Result<serde_json::Value> {
    use icarus_bevy::{
        preservation::PreserveLimits,
        simulation::{SNAPSHOT_SCHEMA_REFERENCED, WorldSnapshot},
    };

    let source_file = open_regular_source(source)?;
    let preserved = icarus_bevy::prospect::preserve(&source_file, PreserveLimits::default())?;
    let summary = serde_json::to_value(preserved.preserved.summary())?;
    let snapshot = WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_REFERENCED,
        preserved_prospect: Some(std::sync::Arc::new(preserved.preserved)),
        ..WorldSnapshot::default()
    };
    SnapshotStore::ensure_initial_inputs_preserved(
        data_dir,
        &snapshot,
        (source, &source_file),
        std::iter::empty(),
    )?;
    let mut store = SnapshotStore::open(data_dir)?;
    let receipt = store.save_new(&snapshot)?;
    Ok(json!({
        "event": "preserved_world_created",
        "validation": "experimental_lossless_preservation",
        "envelope": preserved.envelope,
        "preservation": summary,
        "native_schema": SNAPSHOT_SCHEMA_REFERENCED,
        "generation": receipt.generation,
        "world_imported": false,
        "gameplay_ready": false,
    }))
}

/// Resident set size of this process from `/proc/self/status` (`VmRSS`), or
/// `None` where that interface is unavailable.
fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kibibytes = line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()?;
    kibibytes.checked_mul(1024)
}

/// Preserve a supplied envelope and prove the native persistence round trip in
/// a private temporary store that is removed afterwards. Nothing is imported.
/// A second save shows the write-once sidecar is reused rather than rewritten.
/// The reloaded compact section is then decoded on demand to its full tree to
/// report the resident set with and without that tree.
fn preserve_check_report(file: std::fs::File) -> Result<serde_json::Value> {
    use icarus_bevy::{
        persistence::SnapshotStore,
        preservation::PreserveLimits,
        simulation::{SNAPSHOT_SCHEMA_REFERENCED, WorldSnapshot},
    };
    use std::{sync::Arc, time::Instant};

    let started = Instant::now();
    let preserved = icarus_bevy::prospect::preserve(file, PreserveLimits::default())?;
    let preserve_ms = started.elapsed().as_millis();
    let payload_sha256 = preserved.preserved.payload_sha256();
    let summary = serde_json::to_value(preserved.preserved.summary())?;
    let mut snapshot = WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_REFERENCED,
        preserved_prospect: Some(Arc::new(preserved.preserved)),
        ..WorldSnapshot::default()
    };
    let original = snapshot
        .preserved_prospect
        .clone()
        .context("preserved section missing before save")?;
    let directory = tempfile::tempdir().context("create temporary native store")?;
    let mut store = SnapshotStore::open(directory.path())?;
    let saved = Instant::now();
    let first = store.save(&snapshot)?;
    let save_ms = saved.elapsed().as_millis();
    let (generation_bytes, sidecars) = store_files(directory.path(), first.generation)?;
    ensure!(
        sidecars.len() == 1,
        "expected exactly one preserved sidecar"
    );
    snapshot.tick += 1;
    let saved = Instant::now();
    let second = store.save(&snapshot)?;
    let second_save_ms = saved.elapsed().as_millis();
    let (second_generation_bytes, after) = store_files(directory.path(), second.generation)?;
    ensure!(
        after == sidecars,
        "second save rewrote the preserved sidecar"
    );
    let loaded_at = Instant::now();
    let loaded = store
        .load()?
        .context("saved native generation is missing")?;
    let load_ms = loaded_at.elapsed().as_millis();
    let reloaded = loaded
        .snapshot
        .preserved_prospect
        .context("reloaded generation lost its preserved section")?;
    ensure!(*reloaded == *original, "reloaded preserved section differs");
    drop((snapshot, original));
    let section_only = resident_bytes();
    let decoded_at = Instant::now();
    // Verified again: re-hashed, bounded decode and byte-identical reconstruction.
    let tree = reloaded.decode()?;
    let decode_ms = decoded_at.elapsed().as_millis();
    let with_tree = resident_bytes();
    ensure!(
        tree.payload_sha256() == payload_sha256 && tree.payload_bytes() == reloaded.payload_bytes(),
        "decoded preserved section differs"
    );
    drop(tree);
    let after_tree_dropped = resident_bytes();
    let held_section_bytes = reloaded.held_bytes();
    drop(store);
    directory.close().context("remove temporary native store")?;
    Ok(json!({
        "validation": "experimental_lossless_preservation",
        "envelope": preserved.envelope,
        "preservation": summary,
        "native_schema": SNAPSHOT_SCHEMA_REFERENCED,
        "native_generation_bytes": generation_bytes,
        "native_second_generation_bytes": second_generation_bytes,
        "native_sidecar_bytes": sidecars[0].1,
        "native_sidecar_rewritten": false,
        "native_round_trip": true,
        "preserve_ms": preserve_ms, "save_ms": save_ms,
        "second_save_ms": second_save_ms, "load_ms": load_ms, "decode_ms": decode_ms,
        "held_section_bytes": held_section_bytes,
        // Linux VmRSS; null elsewhere. Freed memory may stay with the allocator.
        "resident_bytes": {
            "section_only": section_only,
            "with_decoded_tree": with_tree,
            "after_tree_dropped": after_tree_dropped,
        },
        "world_imported": false,
    }))
}

/// `submitted` is when the committed snapshot was handed to the save worker;
/// the latency covers queueing, serialization and durable publication.
fn write_run_record(record: serde_json::Value) -> Result<()> {
    use std::io::Write;
    writeln!(std::io::stderr().lock(), "{record}").context("write native run status")
}

fn write_private_proof_ready() -> Result<()> {
    use std::io::Write;
    writeln!(
        std::io::stdout().lock(),
        "{{\"event\":\"private_proof_ready\",\"private_proof_ready\":true}}"
    )
    .context("write private proof readiness")
}

fn saved(receipt: SaveReceipt, submitted: Option<Instant>) -> Result<()> {
    write_run_record(
        json!({"event": "save_committed", "generation": receipt.generation, "tick": receipt.tick,
        "save_latency_micros": submitted.map(|time| time.elapsed().as_micros())}),
    )
}

const RECOVERY_POINT_SECONDS: u64 = 60;

/// Autosave bookkeeping shared by the loop and a compressed run's wait.
pub(crate) struct Autosave {
    last_request: Duration,
    submitted: Option<Instant>,
    last_commit: Option<Duration>,
    durable_tick: u64,
    recovery_point_overrun: bool,
    failures: u64,
    private_proof: bool,
}

impl Autosave {
    pub(crate) fn new(start_tick: u64, private_proof: bool) -> Self {
        Self {
            last_request: Duration::ZERO,
            submitted: None,
            last_commit: None,
            durable_tick: start_tick,
            recovery_point_overrun: false,
            failures: 0,
            private_proof,
        }
    }

    pub(crate) fn run_due(
        &mut self,
        writer: &mut CheckpointWriter,
        world: &mut bevy::prelude::World,
        clock: &RunClock,
        interval: Duration,
        stopping: &AtomicBool,
    ) -> Result<()> {
        let tick = world.resource::<SimulationClock>().tick;
        let now = clock.elapsed(tick);
        let checkpoint_due = world
            .get_resource_mut::<icarus_bevy::native_player_runtime::PlayerRegistry>()
            .is_some_and(|mut registry| registry.checkpoint_save_needed(Instant::now()));
        let periodic_due = now.saturating_sub(self.last_request) >= interval;
        if !checkpoint_due && !periodic_due {
            return Ok(());
        }
        // Compressed time advances only with simulation ticks. Await an in-flight
        // write on a periodic boundary so the compressed run keeps its cadence.
        while clock.compressed
            && periodic_due
            && writer.is_busy()
            && !self.observe(writer.poll(world), now)?
        {
            if stopping.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        if stopping.load(Ordering::SeqCst) {
            return Ok(());
        }
        // An ACK from the compressed wait can rearm the alarm before the next tick.
        if clock.compressed {
            self.report_recovery_point(tick, RECOVERY_POINT_SECONDS * u64::from(clock.tick_hz))?;
        }
        if writer.is_busy() {
            return Ok(());
        }
        let result = if self.private_proof {
            writer.submit(world)
        } else {
            writer.submit_autosave(world)
        };
        match result {
            Ok(()) => {
                self.submitted = Some(Instant::now());
                self.last_request = clock.elapsed(tick);
            }
            Err(error) if error.is::<IncompleteDomainEntity>() && !self.private_proof => {
                self.report_failure(error)?;
                // A failed prompt checkpoint must leave the next periodic save on time.
                if periodic_due {
                    self.last_request = clock.elapsed(tick);
                }
            }
            // Writer transport, queue invariants, capture contracts, and private
            // proof failures must still reach the runner's fatal error path.
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn report_failure(&mut self, error: anyhow::Error) -> Result<()> {
        self.submitted = None;
        self.failures += 1;
        write_run_record(
            json!({"event": "save_failed", "error": if self.private_proof {
            "private proof save failed".to_owned()
        } else { format!("{error:#}") }}),
        )
    }

    /// Reports one poll result; only a lost worker is fatal.
    fn observe(&mut self, polled: Result<Option<SaveReceipt>>, now: Duration) -> Result<bool> {
        match polled {
            Ok(Some(receipt)) => {
                self.last_commit = Some(now);
                self.durable_tick = receipt.tick;
                saved(receipt, self.submitted.take())?;
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(error) => {
                if error.is::<SaveWorkerDisconnected>() {
                    return Err(error.context("stop simulation after terminal save-worker failure"));
                }
                self.report_failure(error)?;
                Ok(true)
            }
        }
    }

    fn unsaved_ticks(&self, tick: u64) -> u64 {
        tick.saturating_sub(self.durable_tick)
    }

    fn over_limit(&self, tick: u64, limit_ticks: u64) -> bool {
        self.unsaved_ticks(tick) > limit_ticks
    }

    fn entered_recovery_point_overrun(&mut self, tick: u64, limit_ticks: u64) -> bool {
        let overrun = self.over_limit(tick, limit_ticks);
        let entered = overrun && !self.recovery_point_overrun;
        self.recovery_point_overrun = overrun;
        entered
    }

    fn report_recovery_point(&mut self, tick: u64, limit_ticks: u64) -> Result<()> {
        if self.entered_recovery_point_overrun(tick, limit_ticks) {
            write_run_record(json!({
                "event": "recovery_point_overrun",
                "tick": tick,
                "durable_tick": self.durable_tick,
                "unsaved_ticks": self.unsaved_ticks(tick),
                "limit_ticks": limit_ticks,
            }))?;
        }
        Ok(())
    }
}

/// Verify and project a staged download before publishing the installed
/// row identities, compatibility pak and receipt.
fn install_official_data(
    data_dir: &std::path::Path,
    branch: &str,
    release_profile: &std::path::Path,
) -> Result<serde_json::Value> {
    use icarus_bevy::steam_fetch::{FetchRequest, hex, resolve};
    let profile = ReleaseProfile::load(release_profile)
        .with_context(|| format!("load release profile {}", release_profile.display()))?;
    network::validate_official_profile(&profile)?;
    let request = FetchRequest::new(
        network::OFFICIAL_SERVER_APP_ID,
        branch,
        Some(network::OFFICIAL_DATA_PAK),
    );
    let progress =
        |message: &str| eprintln!("{}", json!({"event": "fetch_progress", "message": message}));
    let resolved = resolve(&request, &progress)?;
    let build_id = validate_official_install(&profile, resolved.build_id)?;
    let file = resolved
        .file(&request)?
        .context("the official server lists no data.pak")?;
    let official = data_dir.join(network::OFFICIAL_DIR);
    let pak = official.join(network::OFFICIAL_DATA_PAK);
    let pak_dir = pak.parent().context("official pak parent missing")?;
    network::prepare_official_directories(&official)?;
    let sha1 = hex(&file.sha_content);
    let staging = tempfile::Builder::new()
        .prefix(".official-download-")
        .tempdir_in(pak_dir)
        .context("stage the official data download")?;
    let written = resolved.download(&request, staging.path())?;
    let record = json!({
        "event": "official_data_installed",
        "app": network::OFFICIAL_SERVER_APP_ID,
        "branch": branch,
        "build_id": build_id,
        "depot": resolved.depot_id,
        "manifest_gid": resolved.manifest_gid.to_string(),
        "file": network::OFFICIAL_DATA_PAK,
        "size": written.size,
        "sha1": sha1,
        "sha256": written.sha256,
    });
    network::publish_official_row_catalog(&official, &written.path, record)
}

/// Bind an anonymous public-branch response to the release profile before the
/// installer creates or replaces any destination files.
fn validate_official_install(profile: &ReleaseProfile, fetched_build: Option<u64>) -> Result<u64> {
    let fetched_build =
        fetched_build.context("the public branch response did not include a build id")?;
    ensure!(
        fetched_build == profile.pin.build_id,
        "fetched Steam build {fetched_build} does not match pinned release build {}",
        profile.pin.build_id
    );
    Ok(fetched_build)
}

fn with_native_replication_counts(
    mut record: serde_json::Value,
    world: &bevy::prelude::World,
) -> serde_json::Value {
    if let Some(counts) =
        world.get_resource::<icarus_bevy::native_replication::NativeReplicationCounts>()
    {
        record["native_replication"] = json!(counts);
    }
    if matches!(record["event"].as_str(), Some("status" | "stopped"))
        && let Some(occupancy) = world.get_resource::<icarus_bevy::simulation::WorldOccupancy>()
    {
        record["world_occupancy"] = occupancy.record(Instant::now());
    }
    if matches!(record["event"].as_str(), Some("status" | "stopped"))
        && network::session_counts(world).is_some_and(|counts| counts.controller_leave.is_some())
        && let Some(registry) =
            world.get_resource::<icarus_bevy::native_player_runtime::PlayerRegistry>()
    {
        record["player_leave"] = json!(registry.leave_counts());
    }
    record
}

fn prepare_entry_inputs(
    config: &ServerConfig,
) -> Result<(
    Option<network::PreparedSession>,
    Option<network::PreparedPlayers>,
)> {
    network::prepare_cli_run_in_data_dir(
        &config.network,
        network::peer_lab_config(&config.network),
        config.tick_hz,
        &config.data_dir,
    )
}

fn prepare_entry_advert(
    config: &ServerConfig,
    prepared: Option<&mut network::PreparedSession>,
) -> Result<Option<icarus_bevy::steam_presence::Advert>> {
    config
        .network
        .hosting
        .as_ref()
        .map(|hosting| {
            hosting.advert(
                &config.network,
                prepared
                    .context("hosting session missing")?
                    .session_mut()
                    .release
                    .as_ref()
                    .context("hosting release missing")?,
            )
        })
        .transpose()
}

fn entry_preflight(options: &ConfigOptions) -> Result<serde_json::Value> {
    let config = options
        .resolve()
        .map_err(|_| EntryPreflightFailure("configuration"))?;
    if !config.network.enabled {
        return Err(EntryPreflightFailure("entry_plan").into());
    }
    let (prepared, players) =
        prepare_entry_inputs(&config).map_err(|_| EntryPreflightFailure("inputs"))?;
    let mut prepared = prepared.ok_or(EntryPreflightFailure("entry_plan"))?;
    let catalog_source = match prepared.installed_catalog {
        Some(network::InstalledCatalogKind::Rows) => "installed_rows",
        Some(network::InstalledCatalogKind::Pak) => "installed_pak",
        None if config.network.data_pak.is_some() => "configured_pak",
        None => return Err(EntryPreflightFailure("entry_plan").into()),
    };
    let session = prepared.session_mut();
    let release_build_id = session
        .release
        .as_ref()
        .ok_or(EntryPreflightFailure("entry_plan"))?
        .build_id;
    // The records plan exists only with controller, pawn, player-state and
    // game-state opens. Also require the possession and movement-release steps.
    let release_delay = session
        .lab
        .frozen_movement_release_delay()
        .ok_or(EntryPreflightFailure("entry_plan"))?;
    if session.tables.is_none()
        || !session.lab.has_connected_player_records()
        || !session.lab.has_controller_possession_properties()
    {
        return Err(EntryPreflightFailure("entry_plan").into());
    }
    prepared
        .prepare_runtime(config.autosave_seconds)
        .map_err(|_| EntryPreflightFailure("runtime"))?;
    let hosting = prepare_entry_advert(&config, Some(&mut prepared))
        .map_err(|_| EntryPreflightFailure("advert"))?
        .is_some();

    let lab = &prepared.session_mut().lab;
    Ok(json!({
        "event": "entry_preflight",
        "release_build_id": release_build_id,
        "catalog_source": catalog_source,
        "hosting": hosting,
        "spawn_points": lab.spawn_point_count(),
        "server_frozen_movement_release_delay_ms": release_delay.as_millis(),
        "pawn_move_acks": lab.has_pawn_move_acks(),
        "player_persistence": players.is_some(),
        "icarus_compatible": false,
        "gameplay_ready": false,
    }))
}

fn run(
    options: ConfigOptions,
    max_ticks: Option<u64>,
    compressed: bool,
    private_leave_proof: Option<PathBuf>,
) -> Result<()> {
    let config = options.resolve()?;
    if private_leave_proof.is_some() {
        ensure!(!compressed, "private proof requires real-time simulation");
        private_leave_proof_config::validate_config(&config)?;
    }
    ensure!(max_ticks != Some(0), "max_ticks must be positive");
    ensure!(
        !compressed || max_ticks.is_some(),
        "a compressed run needs max_ticks"
    );
    // A paused empty world completes no tick, so a tick target would never be
    // reached and compressed time (derived from ticks) would never advance.
    ensure!(
        max_ticks.is_none() || !config.network.pause_when_empty,
        "network.pause_when_empty refuses --max-ticks: an empty world never reaches a tick target; stop the run with a signal"
    );
    ensure!(
        !compressed || config.network.hosting.is_none(),
        "hosting requires real-time simulation"
    );
    // Prepare owned inputs and every pure lab plan before world storage or listeners.
    let (mut prepared, players) = prepare_entry_inputs(&config)?;
    let installed_catalog = prepared
        .as_ref()
        .and_then(|session| session.installed_catalog);
    let official = config.data_dir.join(network::OFFICIAL_DIR);
    let (data_pak, data_pak_source, row_identity_catalog) = match installed_catalog {
        Some(network::InstalledCatalogKind::Rows) => (
            None,
            None,
            Some(official.join(network::OFFICIAL_ROW_CATALOG)),
        ),
        Some(network::InstalledCatalogKind::Pak) => (
            Some(official.join(network::OFFICIAL_DATA_PAK)),
            Some("installed"),
            None,
        ),
        None => (
            config.network.data_pak.clone(),
            config.network.data_pak.as_ref().map(|_| "configured"),
            None,
        ),
    };
    if let Some(prepared) = &mut prepared {
        prepared.prepare_runtime(config.autosave_seconds)?;
    }
    // Resolve the actual recipe and bound its journal cost before consuming an
    // exclusive sink. The manager binds this CWD to the reviewed owned case;
    // never derive root authority from the supplied descriptor pathname.
    let proof = private_leave_proof
        .as_ref()
        .map(|descriptor| {
            private_leave_proof_config::validate_initial_vitals(
                players
                    .as_ref()
                    .context("private proof player plan missing")?
                    .initial_vitals,
            )?;
            PrivateLeaveProof::open(descriptor, &std::env::current_dir()?)
                .map_err(anyhow::Error::from)
        })
        .transpose()?;
    let pinned_build = prepared.as_mut().and_then(|prepared| {
        prepared
            .session_mut()
            .release
            .as_ref()
            .map(|pin| pin.build_id)
    });
    let advert = prepare_entry_advert(&config, prepared.as_mut())?;
    // A restored directory need not contain the process lock. Look for state,
    // then recheck under the lock below before using a fresh prepared world.
    let existing_state = match std::fs::read_dir(&config.data_dir) {
        Ok(entries) => {
            let mut found = false;
            for entry in entries {
                let name = entry?.file_name();
                found |= name == "manifest.json" || name.to_string_lossy().starts_with("snapshot-");
            }
            found
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error).context("inspect native state directory"),
    };
    let mut fresh_app = if !existing_state {
        let initial = network::fresh_configured_snapshot(players.as_ref(), &config.network)?;
        let mut app = build_app(&config, &initial)?;
        network::install_player_registry(app.world_mut(), players.as_ref(), &config.network)?;
        if let Some(prepared) = &mut prepared {
            prepared.prepare_app(&mut app)?;
        }
        Some(app)
    } else {
        None
    };
    let store = if config.data_dir.join("server.lock").exists() {
        SnapshotStore::open_existing(&config.data_dir)?
    } else {
        SnapshotStore::open(&config.data_dir)?
    };
    let loaded = store.load()?;
    if let Some(proof) = &proof {
        proof.observe_load(loaded.as_ref())?;
    }
    ensure!(
        fresh_app.is_none() || loaded.is_none(),
        "state appeared during fresh-session preflight; restart to load it"
    );
    if loaded
        .as_ref()
        .is_some_and(|loaded| loaded.recovered_previous)
    {
        eprintln!(
            "{}",
            json!({"event": "recovered_previous_generation", "warning": "current snapshot was unusable; restored preceding committed state"})
        );
    }
    let reopened = loaded.is_some();
    let mut snapshot = match loaded {
        Some(loaded) => loaded.snapshot,
        None => network::fresh_configured_snapshot(players.as_ref(), &config.network)?,
    };
    let last_release = network::open_player_snapshot(&mut snapshot, players.as_ref())?;
    if let Some(proof) = &proof {
        proof.observe_opened(&snapshot)?;
    }
    if let (true, Some(players)) = (reopened, &players) {
        // Provenance only: a store reopens under any release.
        if proof.is_some() {
            write_run_record(json!({"event": "player_store_reopened", "reopened": true}))?;
        } else {
            eprintln!(
                "{}",
                json!({
                    "event": "player_store_reopened",
                    "last_written_build_id": last_release.as_ref().map(|pin| pin.build_id),
                    "last_written_project_version": last_release.as_ref().map(|pin| pin.project_version.as_str()),
                    "build_id": players.release.build_id,
                    "project_version": players.release.project_version,
                })
            );
        }
    }
    // Hosted CLI preparation skips legacy pawn restore tables because this guard rejects preserved worlds.
    ensure!(
        config.network.hosting.is_none() || snapshot.preserved_prospect.is_none(),
        "hosting preserved worlds require a qualified saved-map binding; only fresh authored hosting is supported"
    );
    // Fresh checkpoint players only: a preserved world's returning pawns
    // restore against the profile's inventory list, not the projected one.
    ensure!(
        !config.network.enabled
            || config.network.player_inventory_projection.is_none()
            || snapshot.preserved_prospect.is_none(),
        "network.player_inventory_projection serves fresh checkpoint players only and refuses a preserved world"
    );
    if config.network.enabled
        && let Some(world) = &config.network.authored_world
    {
        world.validate_preserved_prospect(snapshot.preserved_prospect.is_some())?;
    }
    let target_tick = max_ticks
        .map(|ticks| {
            snapshot
                .tick
                .checked_add(ticks)
                .context("max_ticks overflows simulation clock")
        })
        .transpose()?;
    let mut app = match fresh_app.take() {
        Some(app) => app,
        None => build_app(&config, &snapshot)?,
    };
    network::install_player_registry(app.world_mut(), players.as_ref(), &config.network)?;
    if compressed {
        app.insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
    }
    let mut bound = prepared.as_mut().map(|prepared| prepared.session_mut());
    if let (Some(bound), Some(section)) = (&mut bound, &snapshot.preserved_prospect)
        && bound.lab.has_actor_uids()
    {
        let payload = section.verified_payload()?;
        let uids = icarus_bevy::prospect::saved_actor_uids_from_payload(&payload)
            .context("read the loaded world's actor UID namespace")?;
        bound
            .lab
            .seed_actor_uids(uids)
            .context("seed the loaded world's actor UID namespace")?;
        // History and pawn restoration make independent decisions. Read both
        // lists before enabling either so a failed read cannot look like absence.
        let (characters, controllers) = icarus_bevy::prospect::saved_players_from_payload(&payload)
            .and_then(|players| Ok((players.characters?, players.controllers?)))
            .map_err(|_| anyhow::anyhow!("saved player readback failed"))?;
        let character_count = characters.len();
        let controller_count = controllers.len();
        bound.lab.enable_returning_characters(characters)?;
        bound.lab.enable_saved_player_controllers(controllers)?;
        eprintln!(
            "{}",
            json!({"event": "returning_characters_loaded", "characters": character_count})
        );
        eprintln!(
            "{}",
            json!({"event": "saved_player_controllers_loaded", "controllers": controller_count})
        );
    }
    let default_history = bound.as_ref().and_then(|bound| {
        bound
            .saved_managers
            .iter()
            .find(|(slot, _)| {
                *slot == icarus_bevy::experimental::manager_open::ManagerSlot::PlayerHistory
            })
            .map(|(_, plan)| plan.clone())
    });
    if let (Some(bound), Some(section)) = (&mut bound, &snapshot.preserved_prospect)
        && bound.lab.has_game_state_open()
    {
        // A loaded world's prospect and game mode record replicate in the
        // GameState open; a prospect that cannot supply them leaves the
        // lab's values alone.
        match network::apply_saved_game_state(
            &mut bound.lab,
            section,
            bound.tables.as_mut(),
            std::mem::take(&mut bound.saved_managers),
        ) {
            Ok(applied) => {
                let channel = |wanted| {
                    applied
                        .saved_managers
                        .iter()
                        .find_map(|(slot, channel)| (*slot == wanted).then_some(*channel))
                };
                eprintln!(
                    "{}",
                    json!({"event": "active_prospect_replicated", "unmapped_session_flags": applied.unmapped_session_flags, "locked_missions": applied.locked_missions, "quest_channels": applied.quest_channels, "skipped_quests": applied.skipped_quests.as_ref().map(|(count, reason)| json!({"count": count, "reason": reason})), "quest_manager_channel": channel(icarus_bevy::experimental::manager_open::ManagerSlot::Quest), "player_history_channel": channel(icarus_bevy::experimental::manager_open::ManagerSlot::PlayerHistory), "container_manager_channel": channel(icarus_bevy::experimental::manager_open::ManagerSlot::InventoryContainer), "flod_channel": channel(icarus_bevy::experimental::manager_open::ManagerSlot::Flod), "skipped_managers": applied.skipped_managers.iter().map(|(slot, reason)| json!({"manager": format!("{slot:?}"), "reason": reason})).collect::<Vec<_>>()})
                );
            }
            // Reader errors name fields and kinds, never saved values.
            Err(error) => eprintln!(
                "{}",
                json!({"event": "active_prospect_unavailable", "warning": "the preserved prospect supplies no replicated active prospect", "error": format!("{error:#}")})
            ),
        }
    }
    // New players need a tracker even in a fresh world or when strict save
    // staging supplied no C024 history. A successfully loaded history wins.
    if let (Some(bound), Some(plan)) = (&mut bound, default_history)
        && !bound.lab.has_player_history_open()
    {
        bound.lab.add_manager_open(
            icarus_bevy::experimental::manager_open::ManagerSlot::PlayerHistory,
            plan,
        )?;
    }
    if let Some(prepared) = &mut prepared {
        prepared.prepare_app(&mut app)?;
    }
    if let Some(proof) = &proof {
        app.world_mut()
            .get_resource_mut::<icarus_bevy::native_player_runtime::PlayerRegistry>()
            .context("private proof player owner missing")?
            .enable_private_leave_proof(proof.clone())?;
        prepared
            .as_mut()
            .context("private proof network owner missing")?
            .session_mut()
            .lab
            .enable_private_leave_proof(proof.clone())?;
        proof.health()?;
    }
    let (mut hosting, bound) = if let Some((hosting_config, advert)) =
        config.network.hosting.as_ref().zip(advert)
    {
        let (bound, hosting) = prepared
            .context("hosting session missing")?
            .bind_hosted(|| {
                let hosting =
                    icarus_bevy::native_hosting::NativeHosting::start(hosting_config, advert)?;
                Ok((hosting.client(), hosting))
            })?;
        (Some(hosting), Some(bound))
    } else {
        (
            None,
            prepared.map(network::PreparedSession::bind).transpose()?,
        )
    };
    let network_address = bound
        .map(|bound| network::install_configured(&mut app, bound, &config.network))
        .transpose()?;
    app.finish();
    app.cleanup();
    let start_tick = snapshot.tick;
    let native_schema = snapshot.schema_version;
    // The world owns the installed state. Release startup copies before the
    // save worker and live transactions can retain additional generations.
    drop(snapshot);
    drop(players);
    let mut writer = CheckpointWriter::spawn(store)?;
    let stopping = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stopping);
    ctrlc::set_handler(move || signal.store(true, Ordering::SeqCst))
        .context("install SIGINT/SIGTERM handler")?;
    let activation_result = hosting
        .as_mut()
        .map(|hosting| hosting.activate())
        .transpose();

    let clock = RunClock {
        compressed,
        start: Instant::now(),
        start_tick,
        tick_hz: config.tick_hz,
    };
    let mut last_status = Duration::ZERO;
    let mut autosave = Autosave::new(start_tick, proof.is_some());
    let mut clamped_frames = 0_u64;
    let mut previous_frame = Instant::now();
    let mut proof_ready_reported = false;
    let interval = config.tick_interval();
    let recovery_point_limit_ticks = RECOVERY_POINT_SECONDS * u64::from(config.tick_hz);
    let run_result = (|| -> Result<()> {
        activation_result?;
        write_run_record(
            json!({"event": "started", "tick": start_tick, "tick_hz": config.tick_hz,
        "icarus_compatible": false, "gameplay_ready": false,
        "native_schema": native_schema, "compressed": compressed,
        "network_enabled": network_address.is_some()}),
        )?;
        if let Some(address) = network_address {
            // The server's own bound address, configured limits and pinned build;
            // never a client-supplied value.
            let mut record = json!({"event": "network_listening", "experimental": true,
            "address": address.to_string(), "max_players": config.network.max_players,
            "session_timeout_seconds": config.network.session_timeout_seconds,
            "version_check": pinned_build.is_some(), "release_build_id": pinned_build,
            "data_pak": data_pak.as_ref().map(|path| path.display().to_string()),
            "data_pak_source": data_pak_source,
            "row_identity_catalog": row_identity_catalog.as_ref().map(|path| path.display().to_string()),
            "controller_startup": config.network.controller_startup,
            "spawn_points": config.network.spawn.points.len(),
            // Whether one is set; never the password.
            "join_password": config.network.join_password.is_set(),
            "icarus_compatible": false, "gameplay_ready": false});
            if let Some(world) = &config.network.authored_world {
                record["authored_world"] = json!(world);
            }
            if config.network.begin_timeout_seconds != 0 {
                record["begin_timeout_seconds"] = json!(config.network.begin_timeout_seconds);
            }
            if config.network.checkpoint_pawn_before_identity {
                record["checkpoint_pawn_before_identity"] = json!(true);
            }
            if config.network.checkpoint_saved_locations {
                record["checkpoint_saved_locations"] = json!(true);
            }
            if config.network.checkpoint_location_correction {
                record["checkpoint_location_correction"] = json!(true);
            }
            if config.network.refused_walk_correction {
                record["refused_walk_correction"] = json!(true);
            }
            if config.network.player_inventory_projection.is_some() {
                record["player_inventory_projection"] = json!(true);
            }
            if let Some(hosting) = &config.network.hosting {
                record["hosting"] = json!({"seconds": hosting.seconds,
                    "auth_request_budget": icarus_bevy::steam_service::ServiceLimits::default().max_requests,
                    "query_port": hosting.query_port});
            }
            if proof.is_some() {
                // Proof-mode public startup output is an explicit count/bool
                // allowlist. Keep paths, addresses and configured values out.
                record = json!({"event": "network_listening", "experimental": true,
                    "max_players": config.network.max_players,
                    "release_build_id": pinned_build,
                    "spawn_points": config.network.spawn.points.len(),
                    "private_leave_proof": true,
                    "icarus_compatible": false, "gameplay_ready": false});
            }
            write_run_record(with_native_replication_counts(record, app.world()))?;
        }
        loop {
            if let Some(proof) = &proof {
                proof.health()?;
            }
            if stopping.load(Ordering::SeqCst)
                || hosting.as_ref().is_some_and(|hosting| hosting.stopped())
            {
                network::stop_admission(app.world_mut());
                break;
            }
            let frame = Instant::now();
            if !compressed
                && frame.duration_since(previous_frame) > interval * config.max_catch_up_ticks
            {
                clamped_frames += 1;
            }
            previous_frame = frame;
            // Manual runner still executes Bevy's complete app schedules and clocks.
            app.update();
            if let Some(proof) = &proof {
                proof.health()?;
            }
            icarus_bevy::native_lifecycle_runtime::modifier_runtime_health(app.world())?;
            icarus_bevy::native_player_runtime::consumption_runtime_health(app.world())?;
            network::authored_clock_runtime_health(app.world())?;
            let tick = app.world().resource::<SimulationClock>().tick;
            let now = clock.elapsed(tick);
            autosave.observe(writer.poll(app.world_mut()), now)?;
            autosave.report_recovery_point(tick, recovery_point_limit_ticks)?;
            if let Some(proof) = &proof {
                proof.health()?;
                // This synchronizes the terminal receipt only after the core's
                // exact chain is complete. Menu confirmation stays external.
                if proof.phase_ready()? && !proof_ready_reported {
                    write_private_proof_ready()?;
                    proof_ready_reported = true;
                }
            }
            if let Some(hosting) = &hosting {
                let membership = app
                    .world_mut()
                    .get_resource_mut::<icarus_bevy::experimental::peer_lab::PeerLab>()
                    .context("hosting session missing")?
                    .authenticated_membership()?;
                hosting.membership(membership)?;
            }
            if stopping.load(Ordering::SeqCst)
                || target_tick.is_some_and(|target| tick >= target)
                || hosting.as_ref().is_some_and(|hosting| hosting.stopped())
            {
                // Admission stops before any drain or final-save work.
                network::stop_admission(app.world_mut());
                break;
            }
            autosave.run_due(
                &mut writer,
                app.world_mut(),
                &clock,
                Duration::from_secs(config.autosave_seconds),
                &stopping,
            )?;
            if stopping.load(Ordering::SeqCst) {
                network::stop_admission(app.world_mut());
                break;
            }
            if now.saturating_sub(last_status)
                >= Duration::from_secs(config.status_interval_seconds)
            {
                let metrics = app.world().resource::<TickMetrics>();
                write_run_record(with_native_replication_counts(
                    json!({"event": "status", "tick": tick,
                "gameplay_ready": false, "save_in_flight": writer.is_busy(),
                "save_failures": autosave.failures,
                "durable_tick": autosave.durable_tick,
                "unsaved_ticks": autosave.unsaved_ticks(tick),
                "recovery_point_overrun": autosave.over_limit(tick, recovery_point_limit_ticks),
                "seconds_since_save": autosave.last_commit.map(|time| now.saturating_sub(time).as_secs()),
                "clamped_frames": (!compressed).then_some(clamped_frames),
                "tick_deadline_misses": metrics.deadline_misses,
                "last_tick_micros": metrics.last_tick_micros,
                "max_tick_micros": metrics.max_tick_micros,
                "tick_p50_micros": metrics.tick_micros.quantile_micros(50),
                "tick_p99_micros": metrics.tick_micros.quantile_micros(99),
                "sessions": network::session_counts(app.world()),
                "controller_receive": network::controller_receive_diagnostics(app.world()),
                "pawn_receive": network::pawn_receive_diagnostics(app.world()),
                "readiness": app.world().get_resource::<icarus_bevy::experimental::peer_lab::PeerLab>().map(|lab| lab.readiness_counts())}),
                    app.world(),
                ))?;
                last_status = now;
            }
            if !compressed {
                thread::sleep(interval.saturating_sub(frame.elapsed()));
            }
        }
        Ok(())
    })();

    // Idempotent: admission is already stopped; close every session and drop
    // the socket before the bounded drain and final save.
    network::stop_admission(app.world_mut());
    network::drain_player_bridge(app.world_mut());
    let readiness = app
        .world()
        .get_resource::<icarus_bevy::experimental::peer_lab::PeerLab>()
        .map(|lab| lab.readiness_counts());
    let sessions = network::teardown(app.world_mut());
    let hosting_result = hosting
        .take()
        .map(|hosting| hosting.stop_and_join())
        .transpose();
    let leave_diagnostics = network::session_counts(app.world())
        .is_some_and(|counts| counts.controller_leave.is_some());
    let stopped = |world: &bevy::prelude::World| {
        write_run_record(with_native_replication_counts(
            json!({"event": "stopped", "tick": world.resource::<SimulationClock>().tick,
        "gameplay_ready": false, "sessions": &sessions,
        "controller_receive": network::controller_receive_diagnostics(world),
        "pawn_receive": network::pawn_receive_diagnostics(world),
        "readiness_before_shutdown": &readiness}),
            world,
        ))
    };
    // Always attempt persistence, but retain the earlier failure if shutdown
    // also fails (for example, an already-disconnected save worker).
    let finalization_result = (|| -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(config.shutdown_timeout_seconds);
        // A failed in-flight autosave is reported as in the loop; the final save still runs.
        let shutdown_output = match writer.settle_before(app.world_mut(), deadline)? {
            Some(Ok(receipt)) => saved(receipt, autosave.submitted.take()),
            Some(Err(error)) => {
                write_run_record(json!({"event": "save_failed", "error": if proof.is_some() {
                    "private proof save failed".to_owned()
                } else { format!("{error:#}") }}))
            }
            None => Ok(()),
        };
        ensure!(
            Instant::now() < deadline,
            "snapshot shutdown deadline exceeded before final capture"
        );
        let final_submitted = Instant::now();
        writer.submit_before(app.world_mut(), deadline)?;
        let final_output = writer
            .finish_before(app.world_mut(), deadline)?
            .map(|receipt| saved(receipt, Some(final_submitted)))
            .transpose();
        // Preserve the existing output/error ordering when leave is disabled.
        let stopped_output = if leave_diagnostics {
            Ok(())
        } else {
            stopped(app.world())
        };
        shutdown_output?;
        final_output?;
        stopped_output?;
        if let Some(proof) = &proof {
            proof.finish()?;
        }
        Ok(())
    })();
    // Keep final aggregate leave failures visible even when writer drain or
    // final capture fails. The registry outlives network teardown and owns
    // the exact submission observations; retained sessions own transport totals.
    let stopped_output = if leave_diagnostics {
        stopped(app.world())
    } else {
        Ok(())
    };
    // Keep secondary failures observable without letting a failed diagnostic
    // replace the original error. Run records already go to stderr.
    if run_result.is_err()
        && let Err(error) = &hosting_result
    {
        let _ = write_run_record(json!({"event": "shutdown_failed", "phase": "hosting",
            "error": if proof.is_some() { "private proof hosting failed".to_owned() } else { format!("{error:#}") }}));
    }
    if (run_result.is_err() || hosting_result.is_err())
        && let Err(error) = &finalization_result
    {
        let _ = write_run_record(json!({"event": "shutdown_failed", "phase": "finalization",
            "error": if proof.is_some() { "private proof finalization failed".to_owned() } else { format!("{error:#}") }}));
    }
    run_result?;
    hosting_result?;
    finalization_result?;
    stopped_output
}

#[cfg(test)]
mod autosave_tests {
    use super::*;

    use crate::simulation::{DomainId, Position, WorldSnapshot};

    const INTERVAL: Duration = Duration::from_secs(10);

    struct CaptureFixture {
        app: bevy::app::App,
        incomplete: bevy::prelude::Entity,
        writer: CheckpointWriter,
        _directory: tempfile::TempDir,
    }

    impl CaptureFixture {
        fn new() -> Self {
            let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
            app.world_mut().resource_mut::<SimulationClock>().tick = 10;
            let incomplete = app.world_mut().spawn(DomainId(42)).id();
            let directory = tempfile::tempdir().unwrap();
            let writer =
                CheckpointWriter::spawn(SnapshotStore::open(directory.path()).unwrap()).unwrap();
            Self {
                app,
                incomplete,
                writer,
                _directory: directory,
            }
        }

        fn run_due(&mut self, autosave: &mut Autosave) -> Result<()> {
            let clock = RunClock {
                start: Instant::now(),
                start_tick: 0,
                tick_hz: 1,
                compressed: true,
            };
            autosave.run_due(
                &mut self.writer,
                self.app.world_mut(),
                &clock,
                INTERVAL,
                &AtomicBool::new(false),
            )
        }
    }

    #[test]
    fn proof_and_final_capture_reject_a_missing_position() {
        let mut fixture = CaptureFixture::new();
        let mut proof = Autosave::new(0, true);
        assert!(
            fixture
                .run_due(&mut proof)
                .unwrap_err()
                .is::<IncompleteDomainEntity>()
        );
        assert_eq!(proof.failures, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        assert!(
            fixture
                .writer
                .submit_before(fixture.app.world_mut(), deadline)
                .unwrap_err()
                .is::<IncompleteDomainEntity>()
        );
    }

    #[test]
    fn a_missing_position_does_not_hide_other_fatal_capture_errors() {
        let mut fixture = CaptureFixture::new();
        let mut normal = Autosave::new(0, false);
        for (id, position) in [
            (0, None),
            (42, None),
            (42, Some(Position([0.; 3]))),
            (43, Some(Position([f32::NAN, 0., 0.]))),
        ] {
            let other = fixture.app.world_mut().spawn(DomainId(id)).id();
            if let Some(position) = position {
                fixture.app.world_mut().entity_mut(other).insert(position);
            }
            let fatal = fixture.run_due(&mut normal).unwrap_err();
            assert!(!fatal.is::<IncompleteDomainEntity>());
            assert_eq!(normal.failures, 0);
            fixture.app.world_mut().despawn(other);
        }
    }

    #[test]
    fn only_normal_autosave_defers_missing_position_until_the_next_interval() {
        let mut fixture = CaptureFixture::new();
        let mut normal = Autosave::new(0, false);
        fixture.run_due(&mut normal).unwrap();
        assert_eq!(normal.failures, 1);
        assert_eq!(normal.durable_tick, 0);
        assert!(normal.submitted.is_none());
        assert!(!fixture.writer.is_busy());

        fixture
            .app
            .world_mut()
            .entity_mut(fixture.incomplete)
            .insert(Position([f32::NAN, 0., 0.]));
        fixture
            .app
            .world_mut()
            .resource_mut::<SimulationClock>()
            .tick = 19;
        fixture.run_due(&mut normal).unwrap();
        fixture
            .app
            .world_mut()
            .resource_mut::<SimulationClock>()
            .tick = 20;
        let invalid = fixture.run_due(&mut normal).unwrap_err();
        assert!(!invalid.is::<IncompleteDomainEntity>());
        assert_eq!(normal.failures, 1);

        fixture
            .app
            .world_mut()
            .entity_mut(fixture.incomplete)
            .insert(Position([0.; 3]));
        fixture.run_due(&mut normal).unwrap();
        let receipt = fixture
            .writer
            .finish_before(
                fixture.app.world_mut(),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap();
        assert!(normal.observe(Ok(receipt), INTERVAL * 2).unwrap());
        assert_eq!(normal.durable_tick, 20);
        assert_eq!(normal.last_commit, Some(INTERVAL * 2));
        assert_eq!(normal.failures, 1);
    }

    #[test]
    fn worker_loss_is_fatal_to_autosave() {
        let mut autosave = Autosave::new(0, false);
        assert!(
            autosave
                .observe(Err(SaveWorkerDisconnected.into()), INTERVAL)
                .is_err()
        );
    }

    #[test]
    fn only_a_receipt_within_the_limit_rearms_the_recovery_point_alarm() {
        let mut autosave = Autosave::new(10, false);
        let now = Duration::from_secs(100);
        assert!(autosave.entered_recovery_point_overrun(90, 60));
        autosave
            .observe(Err(anyhow::anyhow!("write failed")), now)
            .unwrap();
        assert_eq!(autosave.durable_tick, 10);
        assert!(!autosave.entered_recovery_point_overrun(91, 60));

        autosave
            .observe(
                Ok(Some(SaveReceipt {
                    generation: 1,
                    tick: 20,
                })),
                now,
            )
            .unwrap();
        assert_eq!(autosave.last_commit, Some(now));
        assert_eq!(autosave.unsaved_ticks(92), 72);
        assert!(!autosave.entered_recovery_point_overrun(92, 60));

        autosave
            .observe(
                Ok(Some(SaveReceipt {
                    generation: 2,
                    tick: 40,
                })),
                now,
            )
            .unwrap();
        assert!(!autosave.entered_recovery_point_overrun(100, 60));
        assert!(autosave.entered_recovery_point_overrun(101, 60));
    }
}

#[cfg(test)]
mod installer_profile_tests {
    use super::*;

    #[test]
    fn installer_accepts_the_pinned_build_only() {
        let profile = ReleaseProfile::fixture("3.0.38");
        assert_eq!(
            validate_official_install(&profile, Some(profile.pin.build_id)).unwrap(),
            profile.pin.build_id
        );
        assert!(validate_official_install(&profile, None).is_err());
        assert!(validate_official_install(&profile, Some(profile.pin.build_id + 1)).is_err());
    }

    #[test]
    fn installer_rejects_a_profile_for_another_app() {
        let mut profile = ReleaseProfile::fixture("3.0.38");
        profile.pin.app_id += 1;
        assert!(network::validate_official_profile(&profile).is_err());
    }
}

#[cfg(test)]
mod leave_diagnostics_tests {
    use super::*;
    use icarus_bevy::{
        config::{NetworkConfig, ServerConfig},
        experimental::{pawn_open::CharacterVitals, release::ReleaseProfile},
        native_player_runtime::PlayerRegistry,
        native_players::{
            PlayerCheckpoint, PlayerContext, PlayerInputs, PlayerKey, PlayerSnapshot,
        },
        simulation::{SNAPSHOT_SCHEMA_PLAYERS, WorldSnapshot},
    };

    #[test]
    fn status_and_stopped_counts_are_opt_in_aggregate_and_survive_teardown() {
        const ACCOUNT: u64 = 76561197960265770;
        for enabled in [false, true] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
            let profile = ReleaseProfile::load(&path).unwrap();
            let network = NetworkConfig {
                enabled: true,
                port: 0,
                release_profile: Some(path),
                ..Default::default()
            };
            let mut lab = network::prepare_session(&network, network::peer_lab_config(&network))
                .unwrap()
                .unwrap()
                .bind()
                .unwrap()
                .lab;
            let vitals = CharacterVitals {
                health: 100,
                max_health: 100,
                stamina: 100,
                max_stamina: 100,
                oxygen: 100,
                max_oxygen: 100,
                water: 100,
                max_water: 100,
                food: 100,
                max_food: 100,
                biome_row: 0,
                growth_row: 0,
            };
            lab.enable_player_checkpoints(vitals).unwrap();
            if enabled {
                lab.enable_authored_controller_leave(
                    profile.controller_leave_plan().unwrap().unwrap(),
                )
                .unwrap();
            }
            let context = PlayerContext::new(
                "PRIVATE-PROSPECT-SENTINEL".encode_utf16().collect(),
                "/Authored/Map".into(),
                PlayerInputs {
                    authored_gameplay: [7; 32],
                    spawn: [7; 32],
                    authored_world: [7; 32],
                    declaration: [7; 32],
                    initial_values: [7; 32],
                },
                vec!["Player".into()],
            )
            .unwrap();
            let mut registry =
                PlayerRegistry::new(PlayerSnapshot::empty(context.clone()), &context, 1).unwrap();
            let key = PlayerKey::new(ACCOUNT, 3).unwrap();
            registry
                .reserve(
                    key,
                    1,
                    PlayerCheckpoint {
                        location_cm: [123., 456., 789.],
                        vitals,
                    },
                )
                .unwrap();
            registry.activate(1).unwrap();
            registry
                .request_leave(key, 1, 1, Instant::now(), Duration::from_secs(60))
                .unwrap();
            let snapshot = WorldSnapshot {
                schema_version: SNAPSHOT_SCHEMA_PLAYERS,
                native_players: Some(registry.snapshot()),
                ..Default::default()
            };
            let mut app = build_app(&ServerConfig::default(), &snapshot).unwrap();
            app.insert_resource(registry).insert_resource(lab);
            for event in ["status", "network_listening"] {
                let record = with_native_replication_counts(json!({"event": event}), app.world());
                assert_eq!(
                    record.get("player_leave").is_some(),
                    enabled && event == "status"
                );
            }
            network::teardown(app.world_mut());
            let directory = tempfile::tempdir().unwrap();
            let mut writer =
                CheckpointWriter::spawn(SnapshotStore::open(directory.path()).unwrap()).unwrap();
            writer.submit(app.world_mut()).unwrap();
            writer
                .finish_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
                .unwrap()
                .unwrap();
            let record = with_native_replication_counts(
                json!({"event": "stopped", "sessions": network::session_counts(app.world())}),
                app.world(),
            );
            if enabled {
                assert_eq!(record["player_leave"]["cutoffs_accepted"], 1);
                assert_eq!(record["player_leave"]["durable"], 1);
                assert_eq!(record["player_leave"]["pending"], 0);
                assert!(record["sessions"]["controller_leave"].is_object());
            } else {
                assert!(record.get("player_leave").is_none());
                assert!(record["sessions"].get("controller_leave").is_none());
            }
            let text = record.to_string();
            assert!(!text.contains(&ACCOUNT.to_string()));
            assert!(!text.contains("PRIVATE-PROSPECT-SENTINEL"));
            for key in [
                "epoch",
                "revision",
                "checkpoint",
                "location",
                "vitals",
                "ticket",
                "account",
            ] {
                assert!(!text.contains(&format!("\"{key}\"")));
            }
        }
    }
}
