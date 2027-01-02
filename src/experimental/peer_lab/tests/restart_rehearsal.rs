//! Production-path restart rehearsal: the default-off player options together
//! (`checkpoint_pawn_before_identity`, `pawn_move_acks`,
//! `checkpoint_saved_locations`, `checkpoint_location_correction`,
//! `authored_controller_leave`, consumption and optional inventory
//! projection, transfers and shared objects), driven as `icarus-server run` drives
//! them: an authored configuration file, `ConfigOptions::resolve`,
//! the checkpoint preparation shared with the CLI, the Bevy app with its installed
//! systems, the run loop's save passes against the durable store, `run`'s
//! shutdown (admission stop, bridge drain, teardown, final save), and a
//! second start that reads everything back from the data directory.
//!
//! [`Server`] mirrors `run` step by step through the same library functions
//! (its docs list what it leaves out). Two substitutions sit at the Steam
//! boundary only: `AuthClient::test_bridge` stands in for the hosting
//! service's client, and an accepted ticket is set at the asynchronous
//! validation boundary, as `pending_auth_peer` does, since an authored
//! ticket cannot pass signature validation. Loopback UDP only.
//!
//! [`StockClient`] speaks real datagrams through the repository's own codecs
//! and readers. Its order is an assumption about a stock client, not a
//! recorded fact: Begin only after a ClientRestart naming its pawn (the
//! order F-1201 infers), moves only after the frozen-movement release,
//! nothing after a completed leave. No game-client behaviour is claimed.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    net::{SocketAddr, SocketAddrV4, UdpSocket},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use bevy::{prelude::App, time::TimeUpdateStrategy};

use super::super::lossy_join::frozen_release;
use super::super::move_acks::{
    authored_move, authored_move_with_yaw, move_bunch_payload, unreliable_bunch,
};
use super::bag_projection_tests::{
    BagDelta, bag_deltas_in, endpoint, revisions, slot_endpoint, slot_properties,
};
use super::*;
use crate::{
    config::{ConfigOptions, ServerConfig},
    experimental::{
        actor_channel::{
            ActorBunchBody, BlockTarget, ContentBlock, NetGuidRef, SpawnVector, SubObjectClass,
            encode_actor_bunch_body, read_actor_bunch_body, read_spawn,
        },
        archive::ByteOrder,
        character_move::{
            MOVEMENT_MODE_FALLING, MOVEMENT_MODE_WALKING, MoveCorrection, MoveResponse,
            move_response_codec, read_move_response,
        },
        control_messages::{
            ArchiveText, ControlCodec, ControlMessage, Decoded, NetIdType, NetIdValue, UniqueNetId,
            encode_control_message, read_control_messages,
        },
        handshake::{decode, initial_request},
        manager_open::PLAYER_HISTORY_HANDLE,
        packet::{
            BitWriter, Bunch, BunchHeader, Name, Packet, PacketConfig, Payload, Receiver,
            read_packet, write_packet,
        },
        packet_lab::client_cookie_seeds,
        pawn_open::{
            InventorySlot, PAWN_CHANNEL_INDEX, PawnOpenPlan, SlotItem, character_state_handle,
            handle as pawn_handle, remote_pawn_movement,
        },
        probe_initialise::{
            ActorBunch, ActorChannelTracker, authored_character_profile, authored_user_profile,
            begin_player_initialisation_field, bestiary_response_payload,
            friends_list_updated_field, initialise_codec, loadout_response_payload,
        },
        release::{ControllerLeavePlan, ReleaseProfile},
        rep_layout::{
            RepCommand, RepLayoutCodec, RepValue, parse_rep_properties, read_rep_properties,
        },
        rep_rpc::{
            self, BACKEND_PROXY_FIELD_INDEX_BOUND, BESTIARY_MANAGER_FIELD_INDEX_BOUND,
            BP_ICARUS_PLAYER_CHARACTER_SURVIVAL_FIELD_INDEX_BOUND as PAWN_FIELD_BOUND,
            BP_ICARUS_PLAYER_CONTROLLER_SURVIVAL_FIELD_INDEX_BOUND as CONTROLLER_FIELD_BOUND,
            CLIENT_MOVE_RESPONSE_PACKED_FIELD_INDEX, CLIENT_PREPARE_LOADOUT,
            CLIENT_REQUEST_BESTIARY_DATA, CLIENT_REQUEST_GET_CHARACTER_PROFILE,
            CLIENT_REQUEST_GET_USER_PROFILE, ControllerLeaveRequest, FieldHeader,
            LeaveProspectSessionType, PLAYER_DATA_FIELD_INDEX_BOUND,
            SERVER_BEGIN_PLAYER_INITIALISATION_FIELD_INDEX, SERVER_MOVE_PACKED_FIELD_INDEX,
            encode_controller_leave_request, parse_rpc_payload, player_controller_rpc_parameters,
            read_field_header, write_field_header,
        },
        sequencing::{
            PacketSequencer, ReliableChannel, ReliableReceive, is_newer, sequence_difference,
            wire_reliable_sequence,
        },
        session_open::{
            ACTOR_CHANNEL_NAME_INDEX, CONTROLLER_HANDLE_ICARUS_PLAYER_CHARACTER,
            CONTROLLER_HANDLE_PAWN, PLAYER_CONTROLLER_CHANNEL_INDEX, PLAYER_STATE_CHANNEL_INDEX,
            PlayerControllerOpenPlan, actor_codec, quantize_spawn_vector,
        },
        steam_auth::{SteamAuthMessage, decode_datagram},
    },
    native_inventory::InventoryActionOutcomeV1,
    native_player_inventory::{PlayerInventoryActionV1, PlayerInventoryRequestV1},
    native_player_runtime::{
        CheckpointWriter, ConsumptionConfig, LeavePhase, PlayerRegistry, activate_player,
        apply_player_inventory_action,
    },
    native_players::{PlayerCheckpoint, PlayerKey, PlayerProjection},
    network,
    persistence::{SaveWorkerDisconnected, SnapshotStore},
    simulation::{RunClock, SimulationClock, build_app, capture},
    steam_auth::{AuthEvent, AuthOutcome},
    steam_service::{AuthClient, TestBackend},
};

/// The operator's one spawn point (centimetres).
const SPAWN: [f32; 3] = [1_000.0, -2_000.0, 300.0];
const HOSTED_MAP_URL: &str = "/Authored/Maps/Workshop";
/// Character slot every client begins with.
const SLOT: i32 = 3;
/// `network.session_timeout_seconds` of every scenario.
const SESSION_TIMEOUT: Duration = Duration::from_secs(3);
/// `network.begin_timeout_seconds` where a scenario sets it: its smallest
/// accepted value. An authored test value, not a measured client timing.
const BEGIN_TIMEOUT: Duration = Duration::from_secs(5);
/// `autosave_seconds` of the authored config. Durable scenarios run periodic
/// saves beside the leave saves.
const AUTOSAVE: Duration = Duration::from_secs(3);
/// The saved-location clearance (F-1139) a relocation target adds to z.
const CLEARANCE_CM: f32 = 50.0;
/// Session one's walk: moves of 50 cm per 0.1 s of client time (5 m/s),
/// sent one per run-loop step, 30 m along +x in all.
const WALK_MOVES: u16 = 60;
const WALK_STEP_CM: f32 = 50.0;
const MOVE_SECONDS: f32 = 0.1;
const WATER_PER_USE: i32 = 25;
const WATER_ITEM_WEIGHT: i32 = 5;
const RATION_ITEM_WEIGHT: i32 = 7;

// ------------------------------------------------------------------ inputs

/// One scenario's authored inputs and the configuration file naming them.
struct Inputs {
    _directory: tempfile::TempDir,
    config: PathBuf,
    /// What a client of this build knows: its network checksum and, where
    /// qualified, the controller's leave layout.
    network_version: u32,
    leave: Option<ControllerLeavePlan>,
}

impl Inputs {
    /// Scenario 1's configuration; `bag` adds `player_inventory` and
    /// `player_inventory_projection` over an authored recipe and binding.
    fn new(bag: bool) -> Self {
        Self::with_begin_timeout(bag, None)
    }

    /// [`Self::new`], with `network.begin_timeout_seconds` when `begin` is set.
    fn with_begin_timeout(bag: bool, begin: Option<Duration>) -> Self {
        Self::with_options(
            bag,
            begin,
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml"),
            &[],
            true,
        )
    }

    fn with_release(
        bag: bool,
        begin: Option<Duration>,
        release: &Path,
        extra_tables: &[(&str, Vec<u8>)],
    ) -> Self {
        Self::with_options(bag, begin, release, extra_tables, false)
    }

    fn with_options(
        bag: bool,
        begin: Option<Duration>,
        release: &Path,
        extra_tables: &[(&str, Vec<u8>)],
        controller_leave: bool,
    ) -> Self {
        use crate::pak_writer::{fresh_join_pak_with, table_json};
        let release_profile = ReleaseProfile::load(release).unwrap();
        let leave = release_profile.controller_leave_plan().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        let quoted = |path: &Path| toml::Value::String(path.display().to_string()).to_string();
        let mut extra = vec![(
            "Prospects/D_ProspectList.json",
            table_json(&["AuthoredWorkshop"]),
        )];
        if bag {
            extra.push((
                "Items/D_ItemsStatic.json",
                table_json(&["ItemZero", "AuthoredWater", "AuthoredRation"]),
            ));
        }
        extra.extend_from_slice(extra_tables);
        let pak = path("authored.pak");
        std::fs::write(&pak, fresh_join_pak_with(&extra)).unwrap();
        let gameplay = path("authored-gameplay.json");
        let profile = crate::gameplay_profile::fresh_player_profile(
            &mut crate::data_pak::DataPak::open(&pak).unwrap(),
            &crate::gameplay_profile::FreshPlayerValues::default(),
        )
        .unwrap();
        std::fs::write(&gameplay, serde_json::to_vec(&profile).unwrap()).unwrap();
        let mut inventory = String::new();
        if bag {
            let recipe = path("bag-recipe.json");
            std::fs::write(
                &recipe,
                serde_json::to_vec(&serde_json::json!({
                    "format": 2,
                    "items": [{"key": "water", "stack_limit": 10},
                              {"key": "ration", "stack_limit": 1}],
                    "inventories": [{
                        "key": "bag", "initial_slots": 2,
                        "slot_rules": [{"allowed_items": ["water", "ration"]},
                                       {"allowed_items": ["water", "ration"]}],
                        "force_add_when_zero": false, "overflow_limit": 0
                    }],
                    "starter": [
                        {"inventory": "bag", "requested_slot": 0, "item": "water", "count": 3},
                        {"inventory": "bag", "requested_slot": 1, "item": "ration", "count": 1}
                    ],
                    "consumables": [{"item": "water", "oxygen": 0, "water": WATER_PER_USE, "food": 0}]
                }))
                .unwrap(),
            )
            .unwrap();
            let binding = path("bag-binding.json");
            std::fs::write(
                &binding,
                serde_json::to_vec(&serde_json::json!({
                    "format": 2,
                    "inventories": [{"inventory": "bag", "info_row": "Unused",
                                     "slot_queries": ["Any", "Any"]}],
                    "items": [
                        {"item": "water", "row": "AuthoredWater", "count_property": true,
                         "dynamic": [], "unit_weight": WATER_ITEM_WEIGHT},
                        {"item": "ration", "row": "AuthoredRation", "count_property": false,
                         "dynamic": [], "unit_weight": RATION_ITEM_WEIGHT}
                    ]
                }))
                .unwrap(),
            )
            .unwrap();
            inventory = format!(
                "player_inventory = {}\nplayer_inventory_projection = {}\n",
                quoted(&recipe),
                quoted(&binding)
            );
        }
        // An ephemeral loopback game port, released for the server to bind;
        // the hosting query port is validated but never bound here.
        let port = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let query = if port == 27_015 { 27_016 } else { 27_015 };
        let data_dir = path("state");
        let begin = begin
            .map(|limit| format!("begin_timeout_seconds = {}\n", limit.as_secs()))
            .unwrap_or_default();
        let text = format!(
            r#"# Authored rehearsal configuration: every player option together.
data_dir = {data_dir}
tick_hz = 30
max_catch_up_ticks = 4
autosave_seconds = {autosave}
shutdown_timeout_seconds = 10
status_interval_seconds = 10

[network]
enabled = true
bind = "127.0.0.1"
port = {port}
max_players = 8
session_timeout_seconds = {timeout}
{begin}release_profile = {release}
data_pak = {pak}
authored_gameplay = {gameplay}
controller_startup = ["restart-pawn"]
authored_controller_leave = {controller_leave}
checkpoint_pawn_before_identity = true
pawn_move_acks = true
checkpoint_saved_locations = true
checkpoint_location_correction = true
{inventory}
[network.player_persistence]
prospect_id = "rehearsal-workshop"
map_url = "{HOSTED_MAP_URL}"
prospect_row = "AuthoredWorkshop"
difficulty = 2

[network.player_consumption]
oxygen = 0
water = 2
food = 5

[network.authored_world]
seed = 42
seed_initialised = true
flod_tile_count = 0

[network.spawn]
points = [{{ x = {x:.1}, y = {y:.1}, z = {z:.1}, yaw = 90.0 }}]

[network.hosting]
query_bind = "127.0.0.1"
query_port = {query}
private_ip = "127.0.0.1"
seconds = 600
name = "Rehearsal workshop"
map_url = "{HOSTED_MAP_URL}"
prospect_id = "rehearsal-workshop"
prospect_row = "AuthoredWorkshop"
lobby_name = "Workshop"
difficulty = 2
"#,
            data_dir = quoted(&data_dir),
            autosave = AUTOSAVE.as_secs(),
            timeout = SESSION_TIMEOUT.as_secs(),
            release = quoted(release),
            pak = quoted(&pak),
            gameplay = quoted(&gameplay),
            x = SPAWN[0],
            y = SPAWN[1],
            z = SPAWN[2],
        );
        let config = path("server.toml");
        std::fs::write(&config, text).unwrap();
        Self {
            config,
            network_version: release_profile.pin.network_checksum,
            leave,
            _directory: directory,
        }
    }
}

fn entry_close_config(inputs: &Inputs) -> ServerConfig {
    let mut config = Server::resolve_config(&inputs.config);
    config.network.authored_controller_leave = false;
    config.network.player_consumption = None;
    config.network.pawn_move_acks = false;
    config.network.checkpoint_saved_locations = false;
    config.network.checkpoint_location_correction = false;
    config.network.server_frozen_movement_release_delay_ms = 0;
    config
}

// ------------------------------------------------------------------ server

/// What `run`'s shutdown left: the `stopped` record's network part and the
/// save outcomes.
struct Stopped {
    record: serde_json::Value,
    commits: u64,
    save_failures: u64,
    players: crate::native_players::PlayerSnapshot,
}

#[derive(Clone, Copy)]
enum SnapshotMode {
    Durable,
    InMemory,
}

/// One server process, as `run` starts, steps and stops it, through the same
/// library calls in the same order. Not covered here: CLI parsing, the
/// private leave proof, automatic official data discovery (the pak or row catalog is selected explicitly),
/// `--max-ticks`/compressed time, `NativeHosting` (Steam advert, start,
/// activation, membership publication and stop), the SIGINT/SIGTERM handler,
/// run-record printing, clamped-frame and tick metrics, and the periodic
/// status cadence (the record's network fields are composed on demand).
/// The entry-close tests use in-memory snapshots and skip the save loop.
struct Server {
    app: App,
    writer: Option<CheckpointWriter>,
    config: ServerConfig,
    clock: RunClock,
    last_save_request: Duration,
    auth: AuthClient,
    address: SocketAddrV4,
    reopened: bool,
    initial_vitals: Option<crate::experimental::pawn_open::CharacterVitals>,
    save_submissions: u64,
    commits: u64,
    save_failures: u64,
    /// Last: its drop fails the shared queue, which the lab treats as lost
    /// Steam service, so it must outlive the app.
    backend: TestBackend,
}

impl Server {
    /// `run`'s startup, from configuration to the listening app.
    fn start(config: &Path) -> Self {
        Self::start_config(Self::resolve_config(config), None, SnapshotMode::Durable)
    }

    fn resolve_config(config: &Path) -> ServerConfig {
        ConfigOptions {
            config: Some(config.to_path_buf()),
            ..ConfigOptions::default()
        }
        .resolve()
        .unwrap()
    }

    fn start_config(
        mut config: ServerConfig,
        checkpoint_health: Option<i32>,
        snapshot_mode: SnapshotMode,
    ) -> Self {
        let mut bind_retries = 2;
        let mut reserved_port = None;
        loop {
            match Self::try_start_config(
                &config,
                checkpoint_health,
                snapshot_mode,
                reserved_port.take(),
            ) {
                Ok(server) => return server,
                Err(error) => {
                    let address_in_use = error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|cause| cause.kind() == ErrorKind::AddrInUse)
                    });
                    assert!(
                        bind_retries > 0 && address_in_use,
                        "bind rehearsal game listener: {error:#}"
                    );
                    bind_retries -= 1;
                    // Hosting preflight needs an explicit port. Keep the replacement
                    // reserved through preflight, then release it for the real bind.
                    let socket =
                        UdpSocket::bind(SocketAddrV4::new(config.network.bind, 0)).unwrap();
                    let port = socket.local_addr().unwrap().port();
                    config.network.port = port;
                    let hosting = config.network.hosting.as_mut().unwrap();
                    if hosting.query_port == port {
                        hosting.query_port = if port == 27_015 { 27_016 } else { 27_015 };
                    }
                    reserved_port = Some(socket);
                }
            }
        }
    }

    /// Propagate only the authenticated bind error. A retry starts after
    /// this attempt drops the app and any store lock, before a writer starts.
    fn try_start_config(
        config: &ServerConfig,
        checkpoint_health: Option<i32>,
        snapshot_mode: SnapshotMode,
        reserved_port: Option<UdpSocket>,
    ) -> anyhow::Result<Self> {
        assert!(config.network.enabled);
        let (mut prepared, players) = network::prepare_run_in_data_dir(
            &config.network,
            network::peer_lab_config(&config.network),
            config.tick_hz,
            &config.data_dir,
        )
        .unwrap();
        if config.network.installed_row_catalog {
            assert!(matches!(
                prepared.as_ref().unwrap().installed_catalog,
                Some(network::InstalledCatalogKind::Rows)
            ));
        }
        prepared
            .as_mut()
            .unwrap()
            .prepare_runtime(config.autosave_seconds)
            .unwrap();
        let initial_vitals = players.as_ref().map(|players| players.initial_vitals);
        let durable = !matches!(snapshot_mode, SnapshotMode::InMemory);
        let existing_state = durable
            && match std::fs::read_dir(&config.data_dir) {
                Ok(entries) => entries.map(|entry| entry.unwrap().file_name()).any(|name| {
                    name == "manifest.json" || name.to_string_lossy().starts_with("snapshot-")
                }),
                Err(error) if error.kind() == ErrorKind::NotFound => false,
                Err(error) => panic!("inspect native state directory: {error}"),
            };
        let mut initial =
            network::fresh_configured_snapshot(players.as_ref(), &config.network).unwrap();
        if let Some(health) = checkpoint_health {
            assert!(!existing_state);
            // Seed the authored fixture before building the live registry.
            // The live checkpoint bridge reserves and activates it normally.
            let mut vitals = initial_vitals.unwrap();
            assert_ne!(health, vitals.health);
            vitals.health = health;
            let mut registry = PlayerRegistry::new(
                initial.native_players.take().unwrap(),
                &players.as_ref().unwrap().context,
                config.network.max_players as usize,
            )
            .unwrap();
            registry
                .reserve(
                    PlayerKey::new(ACCOUNT, SLOT).unwrap(),
                    1,
                    PlayerCheckpoint {
                        location_cm: SPAWN.map(f64::from),
                        vitals,
                    },
                )
                .unwrap();
            registry.activate(1).unwrap();
            initial.native_players = Some(registry.snapshot());
        }
        let mut fresh_app = (!existing_state).then(|| {
            let mut app = build_app(config, &initial).unwrap();
            network::install_player_registry(app.world_mut(), players.as_ref(), &config.network)
                .unwrap();
            prepared.as_mut().unwrap().prepare_app(&mut app).unwrap();
            app
        });
        let store = durable.then(|| {
            if config.data_dir.join("server.lock").exists() {
                SnapshotStore::open_existing(&config.data_dir)
            } else {
                SnapshotStore::open(&config.data_dir)
            }
            .unwrap()
        });
        let loaded = store.as_ref().and_then(|store| store.load().unwrap());
        assert!(fresh_app.is_none() || loaded.is_none());
        assert!(
            !loaded
                .as_ref()
                .is_some_and(|loaded| loaded.recovered_previous),
            "the current generation must load"
        );
        let reopened = loaded.is_some();
        let mut snapshot = loaded.map_or(initial, |loaded| loaded.snapshot);
        network::open_player_snapshot(&mut snapshot, players.as_ref()).unwrap();
        // `run`'s hosting and projection guards refuse a preserved world.
        assert!(snapshot.preserved_prospect.is_none());
        config
            .network
            .authored_world
            .as_ref()
            .unwrap()
            .validate_preserved_prospect(false)
            .unwrap();
        let mut app = match fresh_app.take() {
            Some(app) => app,
            None => build_app(config, &snapshot).unwrap(),
        };
        network::install_player_registry(app.world_mut(), players.as_ref(), &config.network)
            .unwrap();
        {
            // `run`'s preserved-prospect branches need a preserved world.
            let bound = prepared.as_mut().unwrap().session_mut();
            let history = bound
                .saved_managers
                .iter()
                .find(|(slot, _)| *slot == ManagerSlot::PlayerHistory)
                .map(|(_, plan)| plan.clone());
            if let Some(plan) = history
                && !bound.lab.has_player_history_open()
            {
                bound
                    .lab
                    .add_manager_open(ManagerSlot::PlayerHistory, plan)
                    .unwrap();
            }
        }
        prepared.as_mut().unwrap().prepare_app(&mut app).unwrap();
        // The Steam boundary: the hosting service's client is replaced.
        let (auth, backend) = AuthClient::test_bridge(64);
        drop(reserved_port);
        let bound = prepared.unwrap().bind_authenticated(
            SocketAddrV4::new(config.network.bind, config.network.port),
            auth.clone(),
        )?;
        let SocketAddr::V4(address) =
            network::install_configured(&mut app, bound, &config.network).unwrap()
        else {
            unreachable!("IPv4 loopback")
        };
        app.finish();
        app.cleanup();
        let start_tick = snapshot.tick;
        drop(snapshot);
        drop(players);
        let writer = store.map(|store| CheckpointWriter::spawn(store).unwrap());
        let clock = RunClock {
            compressed: false,
            start: Instant::now(),
            start_tick,
            tick_hz: config.tick_hz,
        };
        Ok(Self {
            app,
            writer,
            config: config.clone(),
            clock,
            last_save_request: Duration::ZERO,
            auth,
            address,
            reopened,
            initial_vitals,
            save_submissions: 0,
            commits: 0,
            save_failures: 0,
            backend,
        })
    }

    /// One iteration of `run`'s real-time loop body.
    fn step(&mut self) {
        let frame = Instant::now();
        self.app.update();
        crate::native_lifecycle_runtime::modifier_runtime_health(self.app.world()).unwrap();
        crate::native_player_runtime::consumption_runtime_health(self.app.world()).unwrap();
        network::authored_clock_runtime_health(self.app.world()).unwrap();
        let tick = self.app.world().resource::<SimulationClock>().tick;
        let now = self.clock.elapsed(tick);
        if let Some(writer) = &mut self.writer {
            match writer.poll(self.app.world_mut()) {
                Ok(Some(_)) => self.commits += 1,
                Ok(None) => {}
                Err(error) => {
                    assert!(!error.is::<SaveWorkerDisconnected>(), "{error:#}");
                    self.save_failures += 1;
                }
            }
        }
        // `run` publishes this membership to the Steam service.
        self.app
            .world_mut()
            .resource_mut::<PeerLab>()
            .authenticated_membership()
            .unwrap();
        if let Some(writer) = &mut self.writer {
            let checkpoint_due =
                network::checkpoint_save_needed(self.app.world_mut(), Instant::now());
            let periodic_due = now.saturating_sub(self.last_save_request)
                >= Duration::from_secs(self.config.autosave_seconds);
            if (checkpoint_due || periodic_due) && !writer.is_busy() {
                writer.submit(self.app.world_mut()).unwrap();
                self.last_save_request = self.clock.elapsed(tick);
                self.save_submissions += 1;
            }
        }
        std::thread::sleep(self.config.tick_interval().saturating_sub(frame.elapsed()));
    }

    fn lab(&self) -> &PeerLab {
        self.app.world().resource::<PeerLab>()
    }

    fn sessions(&self) -> crate::experimental::peer_lab::SessionCounts {
        network::session_counts(self.app.world()).unwrap()
    }

    fn registry(&self) -> &PlayerRegistry {
        self.app.world().resource::<PlayerRegistry>()
    }

    fn stored(&self, key: PlayerKey) -> Option<PlayerProjection> {
        self.registry().snapshot().projection(key)
    }

    /// The Steam boundary: the client's ticket is taken as validated for
    /// `account` and the backend accepts it, as the hosting service would
    /// report a CM acceptance.
    fn accept_ticket(&mut self, address: SocketAddrV4, account: u64) {
        let request = self.auth.allocate_request_id().unwrap();
        {
            let mut lab = self.app.world_mut().resource_mut::<PeerLab>();
            let entry = lab.peers.get_mut(&address).unwrap();
            entry.auth_request = Some(request);
            entry.auth_identity = Some(account);
            entry.auth_ticket_expires_at = Some(u64::MAX);
        }
        self.backend
            .event(AuthEvent {
                request_id: request,
                outcome: AuthOutcome::Accepted,
            })
            .unwrap();
    }

    /// The network fields of `run`'s `status` record.
    fn status(&self) -> serde_json::Value {
        let world = self.app.world();
        let mut record = serde_json::json!({
            "event": "status",
            "save_failures": self.save_failures,
            "sessions": network::session_counts(world),
            "controller_receive": network::controller_receive_diagnostics(world),
            "pawn_receive": network::pawn_receive_diagnostics(world),
            "readiness": world.get_resource::<PeerLab>().map(|lab| lab.readiness_counts()),
        });
        with_player_leave(&mut record, world);
        record
    }

    /// `run`'s stop: admission stops, the bridge drains, the network owner is
    /// torn down, the writer settles and the final save commits before its
    /// deadline. Then the process ends: the app is dropped and the writer's
    /// thread releases the store's lock.
    fn shutdown(mut self) -> Stopped {
        let mut writer = self.writer.take().expect("durable rehearsal");
        let world = self.app.world_mut();
        // The loop's stop request, then the idempotent post-loop sequence.
        network::stop_admission(world);
        network::stop_admission(world);
        network::drain_player_bridge(world);
        let readiness = world
            .get_resource::<PeerLab>()
            .map(|lab| lab.readiness_counts());
        let sessions = network::teardown(world);
        let deadline = Instant::now() + Duration::from_secs(self.config.shutdown_timeout_seconds);
        match writer.settle_before(world, deadline).unwrap() {
            Some(Ok(_)) => self.commits += 1,
            Some(Err(_)) => self.save_failures += 1,
            None => {}
        }
        assert!(Instant::now() < deadline, "final capture deadline");
        writer.submit_before(world, deadline).unwrap();
        writer
            .finish_before(world, deadline)
            .unwrap()
            .expect("the final save commits");
        self.commits += 1;
        let mut record = serde_json::json!({
            "event": "stopped",
            "tick": world.resource::<SimulationClock>().tick,
            "sessions": &sessions,
            "controller_receive": network::controller_receive_diagnostics(world),
            "pawn_receive": network::pawn_receive_diagnostics(world),
            "readiness_before_shutdown": &readiness,
        });
        with_player_leave(&mut record, world);
        let players = world.resource::<PlayerRegistry>().snapshot();
        let data_dir = self.config.data_dir.clone();
        let Self {
            app,
            commits,
            save_failures,
            backend,
            ..
        } = self;
        drop(writer);
        drop(app);
        drop(backend);
        wait_for_store_unlock(&data_dir);
        Stopped {
            record,
            commits,
            save_failures,
            players,
        }
    }
}

fn wait_for_store_unlock(data_dir: &Path) {
    // The worker releases the lock once it sees its queue closed.
    let deadline = Instant::now() + Duration::from_secs(5);
    let file = std::fs::File::open(data_dir.join("server.lock")).unwrap();
    while file.try_lock().is_err() {
        assert!(
            Instant::now() < deadline,
            "the store lock was never released"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `run` adds the registry's leave totals to `status` and `stopped` when
/// authored leave diagnostics exist.
fn with_player_leave(record: &mut serde_json::Value, world: &bevy::prelude::World) {
    if network::session_counts(world).is_some_and(|counts| counts.controller_leave.is_some())
        && let Some(registry) = world.get_resource::<PlayerRegistry>()
    {
        record["player_leave"] = serde_json::json!(registry.leave_counts());
    }
}

// ------------------------------------------------------------------ client

/// One reliable bunch the client owes until a positive ACK.
struct OutReliable {
    bunch: Bunch,
    packet: Option<u32>,
    resend: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Component {
    BackendProxy,
    PlayerData,
    Bestiary,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Possession {
    pawn: Option<u32>,
    player_character: Option<u32>,
}

/// What the client decoded, in its own delivery order.
#[derive(Default)]
struct Observed {
    log: Vec<String>,
    /// When each logged event was decoded or sent.
    at: Vec<Instant>,
    welcome_map_url: Option<String>,
    /// Includes partial opening bunches, even before reassembly.
    saw_controller_bunch: bool,
    saw_pawn_bunch: bool,
    /// The controller actor's GUID from its open.
    controller: Option<u32>,
    player_state: Option<u32>,
    pawn: Option<u32>,
    pawn_location: Option<SpawnVector>,
    pawn_character_state: Option<u32>,
    pawn_open_vitals: BTreeMap<u32, RepValue>,
    /// The first pawn's spawn level resolved from received exports at open.
    pawn_level_path: Option<String>,
    /// The pawn a controller ClientRestart (field 40) named.
    restart: Option<u32>,
    /// The two references decoded together in each possession block.
    possessions: Vec<Possession>,
    /// Decoded History values on the tracker channel.
    histories: Vec<RepValue>,
    begin_sent: bool,
    released: bool,
    /// Wire packet completing the decoded own-record bunch.
    own_record_packet: Option<u16>,
    /// Reliable non-open pawn update bodies, in delivery order.
    pawn_updates: Vec<Payload>,
    /// Wire packet sequence for the last received reliable pawn update.
    last_pawn_update_packet: Option<u16>,
    /// Wire packet sequence for each part of the decoded held pawn update.
    pawn_update_packets: Vec<u16>,
    responses: Vec<MoveResponse>,
    completions: Vec<u32>,
    /// Whole bunches of other players' actors and the optional shared object.
    others: Vec<ActorBunch>,
    /// Another player's character state as its updates changed it since their
    /// pawn's open, by handle.
    other_vitals: BTreeMap<u32, RepValue>,
    /// The record GUIDs the last received connected-player list names.
    listed: Vec<u32>,
    /// A control-channel close from the server.
    closed_by_server: bool,
    /// A Failure or Upgrade reply, as debug text.
    refused: Option<String>,
}

impl Observed {
    fn assert_hosted_map(&self) {
        assert_eq!(
            self.welcome_map_url.as_deref(),
            Some(HOSTED_MAP_URL),
            "Welcome names the configured hosted map"
        );
        assert_eq!(
            self.pawn_level_path.as_deref(),
            Some("/Authored/Maps/Workshop.Workshop.PersistentLevel"),
            "the first pawn's level GUID resolves to the hosted map's PersistentLevel"
        );
    }

    fn position(&self, event: &str) -> usize {
        self.log
            .iter()
            .position(|logged| logged == event)
            .unwrap_or_else(|| panic!("no {event} in {:?}", self.log))
    }

    fn pawn_updates_before_record(&self) -> &[Payload] {
        let count = self.log[..self.position("record")]
            .iter()
            .filter(|event| *event == "pawn update")
            .count();
        &self.pawn_updates[..count]
    }

    /// The time from the first `from` to the first `to`.
    fn between(&self, from: &str, to: &str) -> Duration {
        self.at[self.position(to)].duration_since(self.at[self.position(from)])
    }

    fn acks(&self) -> Vec<f32> {
        self.responses
            .iter()
            .filter_map(|response| match response {
                MoveResponse::Ack(timestamp) => Some(*timestamp),
                MoveResponse::Correction(_) => None,
            })
            .collect()
    }
}

/// A synthetic client on its own loopback socket.
struct StockClient {
    socket: UdpSocket,
    address: SocketAddrV4,
    sequencer: PacketSequencer,
    write: PacketConfig,
    read: PacketConfig,
    control_codec: ControlCodec,
    control_in: ReliableChannel<Vec<Decoded>>,
    tracker: ActorChannelTracker,
    codec: RepLayoutCodec,
    engine: u32,
    initial_out_reliable: u32,
    next_reliable: BTreeMap<u32, u32>,
    outgoing: Vec<OutReliable>,
    account: u64,
    leave: Option<ControllerLeavePlan>,
    /// Whether this client sends Begin at all.
    begins: bool,
    /// Report reliable pawn updates as missing while decoding them for the rehearsal.
    hold_pawn_updates: bool,
    /// Wire packet sequence for each update part awaiting reassembly.
    held_pawn_parts: Vec<u16>,
    /// Packet delivery decisions to include with the control close.
    deferred_acks: Vec<(u16, bool)>,
    seen: Observed,
}

fn drain(socket: &UdpSocket) -> Vec<Vec<u8>> {
    let mut datagrams = Vec::new();
    loop {
        let mut buffer = [0; 4096];
        match socket.recv(&mut buffer) {
            Ok(length) => datagrams.push(buffer[..length].to_vec()),
            Err(error) if error.kind() == ErrorKind::WouldBlock => return datagrams,
            Err(error) => panic!("{error}"),
        }
    }
}

impl StockClient {
    /// The stateless handshake, the Steam boundary, then a queued Hello.
    fn connect(server: &mut Server, inputs: &Inputs, account: u64, begins: bool) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.connect(server.address).unwrap();
        socket.set_nonblocking(true).unwrap();
        let SocketAddr::V4(address) = socket.local_addr().unwrap() else {
            unreachable!("IPv4 loopback")
        };
        socket.send(&initial_request()).unwrap();
        server.step();
        let challenge = drain(&socket).pop().expect("a challenge");
        let cookie = decode(&challenge).unwrap().cookie;
        socket.send(&challenge).unwrap();
        server.step();
        let acknowledged = drain(&socket).pop().expect("a handshake acknowledgement");
        assert_eq!(decode(&acknowledged).unwrap().cookie, cookie);
        // Game packets are gated until Steam accepts the ticket.
        server.accept_ticket(address, account);
        server.step();
        let results: Vec<_> = drain(&socket)
            .iter()
            .map(|bytes| decode_datagram(bytes, ByteOrder::Little, 0, 0).unwrap())
            .collect();
        assert_eq!(results, [SteamAuthMessage::Result { accepted: true }]);
        let (incoming, outgoing) = client_cookie_seeds(&cookie);
        let sequencer = PacketSequencer::new(incoming, outgoing, 1_024).unwrap();
        let lab = server.lab();
        let engine = lab
            .player_controller_open
            .as_ref()
            .unwrap()
            .engine_net_version;
        let codec = initialise_codec(engine);
        let write = lab.config.packet.packet;
        let read = PacketConfig {
            receiver: Receiver::Client,
            ..write
        };
        let (initial_in, initial_out) = sequencer.initial_reliable();
        let mut client = Self {
            socket,
            address,
            control_in: sequencer.new_channel(),
            tracker: ActorChannelTracker::new(read, codec.actor, initial_in),
            sequencer,
            write,
            read,
            control_codec: ControlCodec::default(),
            codec,
            engine,
            initial_out_reliable: initial_out,
            next_reliable: BTreeMap::new(),
            outgoing: Vec::new(),
            account,
            leave: inputs.leave.clone(),
            begins,
            hold_pawn_updates: false,
            held_pawn_parts: Vec::new(),
            deferred_acks: Vec::new(),
            seen: Observed::default(),
        };
        client.queue_control(
            ControlMessage::Hello {
                first_field: 1,
                version: inputs.network_version,
                token: ArchiveText::text("").unwrap(),
            },
            true,
        );
        client
    }

    fn note(&mut self, event: impl Into<String>) {
        self.seen.log.push(event.into());
        self.seen.at.push(Instant::now());
    }

    fn reliable_header(&mut self, channel: u32, control: bool, open: bool) -> BunchHeader {
        let last = self
            .next_reliable
            .get(&channel)
            .copied()
            .unwrap_or(self.initial_out_reliable);
        let sequence = last + 1;
        self.next_reliable.insert(channel, sequence);
        BunchHeader {
            control,
            open,
            close: false,
            close_reason: None,
            paused: false,
            reliable: true,
            channel_index: channel,
            has_package_map_exports: false,
            has_must_be_mapped_guids: false,
            partial: false,
            reliable_sequence_raw: Some(wire_reliable_sequence(sequence)),
            partial_initial: false,
            partial_final: false,
            channel_name: Some(Name::Hardcoded(if channel == 0 {
                255
            } else {
                ACTOR_CHANNEL_NAME_INDEX
            })),
        }
    }

    fn queue(&mut self, bunch: Bunch) {
        self.outgoing.push(OutReliable {
            bunch,
            packet: None,
            resend: true,
        });
    }

    fn queue_control(&mut self, message: ControlMessage, open: bool) {
        let header = self.reliable_header(0, open, open);
        let mut payload = BitWriter::new();
        payload.write_bytes(&encode_control_message(&message, &self.control_codec).unwrap());
        self.queue(Bunch {
            header,
            payload: Payload::from_writer(payload),
        });
    }

    fn queue_close(&mut self) {
        for (sequence, delivered) in self.deferred_acks.drain(..) {
            self.sequencer.ack_seq(sequence, delivered).unwrap();
        }
        let mut header = self.reliable_header(0, true, false);
        header.close = true;
        header.close_reason = Some(CLOSE_REASON_DESTROYED);
        self.queue(Bunch {
            header,
            payload: Payload::from_writer(BitWriter::new()),
        });
    }

    /// One controller RPC block, reliable on the controller's channel.
    fn queue_rpc(&mut self, target: BlockTarget, field: &FieldHeader, bound: u32) {
        let mut fields = BitWriter::new();
        write_field_header(&mut fields, field, bound).unwrap();
        let payload = encode_actor_bunch_body(
            &ActorBunchBody {
                spawn: None,
                blocks: vec![ContentBlock {
                    has_rep_layout: false,
                    target,
                    payload: Payload::from_writer(fields),
                }],
            },
            &self.codec.actor,
        )
        .unwrap();
        let header = self.reliable_header(PLAYER_CONTROLLER_CHANNEL_INDEX, false, false);
        self.queue(Bunch { header, payload });
    }

    /// A normal leave of `kind` on the pinned controller layout.
    fn queue_leave(&mut self, kind: LeaveProspectSessionType) {
        self.queue_leave_request(ControllerLeaveRequest::Normal(Some(kind)));
    }

    fn queue_leave_request(&mut self, request: ControllerLeaveRequest) {
        let leave = self.leave.as_ref().expect("a qualified leave fixture");
        let codec = RepLayoutCodec {
            actor: actor_codec(leave.engine_net_version(), ByteOrder::Little),
            checksums: false,
            limits: Default::default(),
        };
        let field = encode_controller_leave_request(request, leave, &codec).unwrap();
        let bound = leave.field_index_bound();
        self.queue_rpc(BlockTarget::Actor, &field, bound);
        self.note("leave");
    }

    /// One client packet: every reliable bunch owed (resends first), then
    /// `moves` as unreliable pawn bunches, and the ACK state.
    fn send(&mut self, moves: &[Payload]) -> Vec<u8> {
        let header = self.sequencer.header().unwrap();
        let mut bunches = Vec::new();
        let mut carried = Vec::new();
        let mut bits = 0;
        for (position, out) in self.outgoing.iter().enumerate() {
            if !out.resend {
                continue;
            }
            let size = out.bunch.payload.bit_len();
            if !bunches.is_empty() && (bits + size > 6_000 || bunches.len() >= 16) {
                break;
            }
            bits += size;
            bunches.push(out.bunch.clone());
            carried.push(position);
        }
        for field in moves {
            bunches.push(unreliable_bunch(
                PAWN_CHANNEL_INDEX,
                move_bunch_payload(field.clone(), self.engine),
            ));
        }
        let bytes = write_packet(
            &Packet {
                magic: 0,
                header,
                info: None,
                bunches,
            },
            &self.write,
        )
        .unwrap();
        let packet = self.sequencer.commit().unwrap();
        for position in carried {
            self.outgoing[position].packet = Some(packet);
            self.outgoing[position].resend = false;
        }
        self.socket.send(&bytes).unwrap();
        bytes
    }

    /// Send, let the server run one loop step, then read what it sent.
    fn exchange(&mut self, server: &mut Server, moves: &[Payload]) -> Vec<u8> {
        let sent = self.send(moves);
        server.step();
        for bytes in drain(&self.socket) {
            self.receive(Some(server.lab()), &bytes);
        }
        sent
    }

    /// Keep exchanging (ACKs only) until `done`, within `limit` of real time.
    fn until(
        &mut self,
        server: &mut Server,
        limit: Duration,
        what: &str,
        done: impl Fn(&Observed, &Server) -> bool,
    ) {
        let deadline = Instant::now() + limit;
        while !done(&self.seen, server) {
            assert!(
                self.seen.refused.is_none() && !self.seen.closed_by_server,
                "the server closed the session while waiting for {what}: {:?}",
                self.seen.refused
            );
            assert!(
                Instant::now() < deadline,
                "gave up waiting for {what}; client log {:?}",
                self.seen.log
            );
            self.exchange(server, &[]);
        }
    }

    /// Read one server datagram; actor bunches need the server's plans, so
    /// after teardown (`lab` absent) only the control channel is read.
    fn receive(&mut self, lab: Option<&PeerLab>, bytes: &[u8]) {
        let packet = read_packet(bytes, &self.read).unwrap();
        for bunch in &packet.bunches {
            self.seen.saw_controller_bunch |=
                bunch.header.channel_index == PLAYER_CONTROLLER_CHANNEL_INDEX;
            self.seen.saw_pawn_bunch |= bunch.header.channel_index == PAWN_CHANNEL_INDEX;
        }
        let Some(received) = self.sequencer.receive(&packet.header).unwrap() else {
            return;
        };
        // The tracker still decodes these packets. Once the pawn open has been
        // reassembled, report each reliable update part as missing.
        let previous_parts = self.held_pawn_parts.len();
        if self.hold_pawn_updates && self.seen.pawn.is_some() {
            self.held_pawn_parts
                .extend(packet.bunches.iter().filter_map(|bunch| {
                    let header = &bunch.header;
                    (header.channel_index == PAWN_CHANNEL_INDEX && header.reliable && !header.open)
                        .then_some(received.sequence)
                }));
        }
        let hold = self.held_pawn_parts.len() != previous_parts;
        if hold || !self.deferred_acks.is_empty() {
            // Advancing past a missing packet would immediately NAK it,
            // even if we skipped the explicit decision for that sequence.
            // Keep the preceding watermark while sending entry replies.
            self.deferred_acks.push((received.sequence, !hold));
        } else {
            self.sequencer.ack_seq(received.sequence, true).unwrap();
        }
        for notification in &received.notifications {
            for out in &mut self.outgoing {
                if out.packet == Some(notification.packet_id) && !out.resend {
                    if notification.delivered {
                        out.packet = None;
                    } else {
                        out.resend = true;
                    }
                }
            }
            self.outgoing
                .retain(|out| out.resend || out.packet.is_some());
        }
        for bunch in packet
            .bunches
            .iter()
            .filter(|b| b.header.channel_index == 0)
        {
            if bunch.header.close {
                self.seen.closed_by_server = true;
                self.note("control close");
            }
            let Some(raw) = bunch
                .header
                .reliable_sequence_raw
                .filter(|_| bunch.header.reliable)
            else {
                continue;
            };
            let Ok(decoded) =
                read_control_messages(&mut bunch.payload.reader(), &self.control_codec)
            else {
                continue;
            };
            if let Ok(ReliableReceive::Delivered(batches)) =
                self.control_in.receive_reliable(raw, decoded)
            {
                for message in batches.into_iter().flatten() {
                    if let Decoded::Message(message) = message {
                        self.on_control(&message);
                    }
                }
            }
        }
        let Some(lab) = lab else {
            return;
        };
        let mut notes = Vec::new();
        for bunch in self.tracker.feed_packet(packet, &mut notes) {
            self.on_actor(lab, &bunch, received.sequence);
        }
        assert!(notes.is_empty(), "client tracker: {notes:?}");
    }

    fn on_control(&mut self, message: &ControlMessage) {
        match message {
            ControlMessage::Challenge { .. } => {
                self.note("challenge");
                // A Steam login ID: the accepted ticket's account, in decimal.
                let login = ControlMessage::Login {
                    response: ArchiveText::text("0").unwrap(),
                    url: ArchiveText::text("?Name=Rehearsal").unwrap(),
                    unique_net_id: UniqueNetId {
                        kind: NetIdType::Indexed(3),
                        value: NetIdValue::Text(
                            ArchiveText::text(&self.account.to_string()).unwrap(),
                        ),
                    },
                    platform: ArchiveText::text("").unwrap(),
                };
                self.queue_control(login, false);
            }
            ControlMessage::Welcome { map_url, .. } => {
                self.seen.welcome_map_url = Some(String::from_utf16(map_url.units()).unwrap());
                self.note("welcome");
                self.queue_control(ControlMessage::Netspeed { rate: 100_000 }, false);
                self.queue_control(ControlMessage::Join, false);
            }
            ControlMessage::Failure { .. } | ControlMessage::Upgrade { .. } => {
                self.seen.refused = Some(format!("{message:?}"));
                self.note("failure");
            }
            _ => {}
        }
    }

    fn component(&self, guid: u32) -> Option<Component> {
        let name = self.tracker.package_map().resolve_path(guid)?;
        [
            ("BackendProxyComponent", Component::BackendProxy),
            ("PlayerDataComponent", Component::PlayerData),
            ("BestiaryManagerComponent", Component::Bestiary),
        ]
        .into_iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, component)| component)
    }

    fn on_actor(&mut self, lab: &PeerLab, bunch: &ActorBunch, packet: u16) {
        if lab.has_remote_player_pawns()
            && bunch.channel_index == super::super::game_state_channel(lab)
            && bunch.reliable
            && !bunch.open
        {
            let codec = super::super::record_codec();
            let body =
                read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec.actor).unwrap();
            for block in &body.blocks {
                if matches!(
                    &block.target,
                    BlockTarget::SubObject {
                        class: SubObjectClass::StablyNamed,
                        ..
                    }
                ) {
                    self.seen.listed = super::super::listed_records(lab, block);
                }
            }
        }
        match bunch.channel_index {
            PLAYER_CONTROLLER_CHANNEL_INDEX => {
                self.on_controller(bunch, lab.player_controller_open.as_ref().unwrap())
            }
            PAWN_CHANNEL_INDEX => self.on_pawn(lab, bunch, packet),
            PLAYER_STATE_CHANNEL_INDEX if bunch.open => {
                let spawn = read_spawn(&mut bunch.payload.reader(), &self.codec.actor).unwrap();
                self.seen.player_state = Some(spawn.actor.guid);
                self.note("player state open");
            }
            channel
                if lab
                    .game_state_open
                    .as_ref()
                    .is_some_and(|session| session.channel_index == channel)
                    && self.is_own_record(lab, bunch) =>
            {
                self.seen.own_record_packet = Some(packet);
                self.note("record");
            }
            channel => {
                if let Some((_, plan, _)) = lab.manager_opens.iter().find(|(key, _, index)| {
                    *key == ManagerSlot::PlayerHistory.key() && *index == channel
                }) {
                    self.on_history(bunch, plan);
                } else if lab.has_remote_player_pawns()
                    && lab
                        .reserved_session_channels()
                        .iter()
                        .all(|own| channel > *own)
                {
                    if !bunch.reliable || bunch.open || bunch.close {
                        self.seen.others.push(bunch.clone());
                        return;
                    }
                    // The update must name the component that pawn's own open
                    // on this channel referenced.
                    let plan = &lab.pawn_open.as_ref().unwrap().0;
                    let mut opens = self.seen.others.iter().rev();
                    let open = opens
                        .find(|other| other.open && other.channel_index == channel)
                        .expect("an update follows its pawn's open");
                    if read_spawn(&mut open.payload.reader(), &self.codec.actor)
                        .unwrap()
                        .dynamic
                        .is_some_and(|spawn| {
                            self.tracker
                                .package_map()
                                .resolve_path(spawn.archetype.guid)
                                == Some("Default__BP_Door_Wood_C")
                        })
                    {
                        self.seen.others.push(bunch.clone());
                        return;
                    }
                    let (guid, _) = opened_character_state(plan, &self.codec, open);
                    let values = vitals_update(lab, &bunch.payload, guid);
                    self.seen.other_vitals.extend(values);
                }
            }
        }
    }

    fn on_history(&mut self, bunch: &ActorBunch, plan: &ManagerOpenPlan) {
        if bunch.close {
            return;
        }
        assert!(bunch.reliable);
        if bunch.open {
            self.note("history open");
        }
        let body =
            read_actor_bunch_body(&mut bunch.payload.reader(), bunch.open, &self.codec.actor)
                .unwrap();
        for block in body.blocks {
            if block.target != BlockTarget::Actor || !block.has_rep_layout {
                continue;
            }
            let values = parse_rep_properties(&block.payload, &plan.layout, &self.codec).unwrap();
            for entry in values.entries {
                if entry.handle == PLAYER_HISTORY_HANDLE {
                    self.seen.histories.push(entry.value);
                    self.note("history");
                }
            }
        }
    }

    fn on_controller(&mut self, bunch: &ActorBunch, plan: &PlayerControllerOpenPlan) {
        if bunch.open {
            let spawn = read_spawn(&mut bunch.payload.reader(), &self.codec.actor).unwrap();
            self.seen.controller = Some(spawn.actor.guid);
            self.note("controller open");
            return;
        }
        if bunch.close {
            self.note("controller close");
            return;
        }
        let body =
            read_actor_bunch_body(&mut bunch.payload.reader(), false, &self.codec.actor).unwrap();
        for block in &body.blocks {
            self.on_controller_block(block, bunch.reliable, plan);
        }
    }

    fn on_controller_block(
        &mut self,
        block: &ContentBlock,
        reliable: bool,
        plan: &PlayerControllerOpenPlan,
    ) {
        if block.has_rep_layout {
            if block.target != BlockTarget::Actor {
                return;
            }
            // Possession updates and leave completions share the actor layout.
            let codec = RepLayoutCodec {
                actor: actor_codec(plan.engine_net_version, ByteOrder::Little),
                checksums: false,
                limits: Default::default(),
            };
            let Ok(values) =
                read_rep_properties(&mut block.payload.reader(), &plan.actor_layout, &codec)
            else {
                return;
            };
            let mut possession = Possession::default();
            for entry in values.entries {
                match (entry.handle, entry.value) {
                    (26, RepValue::Enum(value)) => {
                        self.seen.completions.push(value);
                        self.note("leave completion");
                    }
                    (CONTROLLER_HANDLE_PAWN, RepValue::Object(pawn)) => {
                        possession.pawn = Some(pawn.guid);
                    }
                    (CONTROLLER_HANDLE_ICARUS_PLAYER_CHARACTER, RepValue::Object(pawn)) => {
                        possession.player_character = Some(pawn.guid);
                    }
                    _ => {}
                }
            }
            if possession.pawn.is_some() || possession.player_character.is_some() {
                assert!(reliable);
                self.seen.possessions.push(possession);
                self.note("possession");
            }
            return;
        }
        let (target, bound) = match &block.target {
            BlockTarget::Actor => (None, CONTROLLER_FIELD_BOUND),
            BlockTarget::SubObject { object, .. } => {
                let Some(component) = self.component(object.guid) else {
                    return;
                };
                let bound = match component {
                    Component::BackendProxy => BACKEND_PROXY_FIELD_INDEX_BOUND,
                    Component::PlayerData => PLAYER_DATA_FIELD_INDEX_BOUND,
                    Component::Bestiary => BESTIARY_MANAGER_FIELD_INDEX_BOUND,
                };
                (Some((component, object.guid)), bound)
            }
        };
        let mut reader = block.payload.reader();
        while !reader.at_end() {
            let field =
                read_field_header(&mut reader, bound, self.codec.actor.limits.max_payload_bits)
                    .unwrap();
            match (target, field.index) {
                (None, 40) => self.on_restart(&field.payload),
                (None, 118) if field.payload.bit_len() == 0 => {
                    self.note("friends query");
                    let answer = friends_list_updated_field(&self.codec).unwrap();
                    self.queue_rpc(BlockTarget::Actor, &answer, CONTROLLER_FIELD_BOUND);
                }
                (Some((Component::BackendProxy, guid)), index)
                    if index == CLIENT_REQUEST_GET_USER_PROFILE
                        || index == CLIENT_REQUEST_GET_CHARACTER_PROFILE =>
                {
                    let character = index == CLIENT_REQUEST_GET_CHARACTER_PROFILE;
                    self.note(if character {
                        "character profile request"
                    } else {
                        "user profile request"
                    });
                    let mut items = vec![RpcItem::Value(RepValue::Bool(true))];
                    items.extend(if character {
                        authored_character_profile(SLOT).unwrap()
                    } else {
                        authored_user_profile().unwrap()
                    });
                    let answer = FieldHeader {
                        index: if character {
                            rep_rpc::RESPONSE_GET_CHARACTER_PROFILE
                        } else {
                            rep_rpc::RESPONSE_GET_USER_PROFILE
                        },
                        payload: rep_rpc::encode_rpc_payload(
                            &rep_rpc::backend_profile_response_parameters(character),
                            &[RpcArgument::Sent(items)],
                            &self.codec,
                        )
                        .unwrap(),
                    };
                    self.queue_rpc(sent_to(guid), &answer, BACKEND_PROXY_FIELD_INDEX_BOUND);
                }
                (Some((Component::PlayerData, guid)), CLIENT_PREPARE_LOADOUT) => {
                    self.note("loadout request");
                    let answer = FieldHeader {
                        index: rep_rpc::SERVER_RECEIVE_LOADOUT,
                        payload: loadout_response_payload(&self.codec).unwrap(),
                    };
                    self.queue_rpc(sent_to(guid), &answer, PLAYER_DATA_FIELD_INDEX_BOUND);
                }
                (Some((Component::Bestiary, guid)), CLIENT_REQUEST_BESTIARY_DATA) => {
                    self.note("bestiary request");
                    let answer = FieldHeader {
                        index: rep_rpc::SERVER_RECEIVE_BESTIARY_DATA,
                        payload: bestiary_response_payload(&self.codec).unwrap(),
                    };
                    self.queue_rpc(sent_to(guid), &answer, BESTIARY_MANAGER_FIELD_INDEX_BOUND);
                }
                _ => {}
            }
        }
    }

    /// A controller ClientRestart (field 40): Begin follows only when it
    /// names the pawn this client opened.
    fn on_restart(&mut self, payload: &Payload) {
        let parameters = player_controller_rpc_parameters(40).unwrap();
        let arguments = parse_rpc_payload(payload, &parameters, &self.codec).unwrap();
        let [RpcArgument::Sent(items)] = arguments.as_slice() else {
            panic!("ClientRestart sends its pawn: {arguments:?}");
        };
        let [RpcItem::Value(RepValue::Object(pawn))] = items.as_slice() else {
            panic!("ClientRestart names one object: {items:?}");
        };
        self.seen.restart = Some(pawn.guid);
        self.note("restart");
        if self.begins && !self.seen.begin_sent && self.seen.pawn == Some(pawn.guid) {
            let field = begin_player_initialisation_field(SLOT, &self.codec).unwrap();
            self.queue_rpc(BlockTarget::Actor, &field, CONTROLLER_FIELD_BOUND);
            self.seen.begin_sent = true;
            self.note("begin");
        }
    }

    fn on_pawn(&mut self, lab: &PeerLab, bunch: &ActorBunch, packet: u16) {
        if bunch.open {
            let plan = &lab.pawn_open.as_ref().unwrap().0;
            let body = read_actor_bunch_body(&mut bunch.payload.reader(), true, &self.codec.actor)
                .unwrap();
            let spawn = body.spawn.unwrap();
            let actor = &body.blocks[0];
            assert_eq!(actor.target, BlockTarget::Actor);
            assert!(actor.has_rep_layout);
            let state_handle = plan
                .layout_version
                .wire_handle(pawn_handle::ACTOR_STATE)
                .unwrap();
            let actor_properties =
                parse_rep_properties(&actor.payload, &plan.layout, &self.codec).unwrap();
            let state_guid = actor_properties
                .entries
                .iter()
                .find_map(|entry| match &entry.value {
                    RepValue::Object(state) if entry.handle == state_handle => Some(state.guid),
                    _ => None,
                })
                .expect("the open pawn references its CharacterState");
            let state = body
                .blocks
                .iter()
                .find(|block| is_character_state(block, state_guid))
                .expect("the open pawn carries its CharacterState block");
            self.seen.pawn_open_vitals = parse_rep_properties(
                &state.payload,
                &plan.content.character_state_layout,
                &self.codec,
            )
            .unwrap()
            .entries
            .into_iter()
            .map(|entry| (entry.handle, entry.value))
            .collect();
            assert!(
                matches!(
                    self.seen
                        .pawn_open_vitals
                        .get(&character_state_handle::HEALTH),
                    Some(RepValue::Int(_))
                ),
                "the open CharacterState carries health"
            );
            if self.seen.pawn.is_none() {
                self.seen.pawn_level_path = spawn
                    .dynamic
                    .as_ref()
                    .and_then(|dynamic| dynamic.level.as_ref())
                    .and_then(|level| self.tracker.package_map().resolve_full_path(level.guid));
            }
            self.seen.pawn = Some(spawn.actor.guid);
            self.seen.pawn_location = spawn.dynamic.and_then(|dynamic| dynamic.location);
            self.seen.pawn_character_state = Some(state_guid);
            self.note("pawn open");
            return;
        }
        if bunch.reliable {
            if self.hold_pawn_updates {
                assert_eq!(
                    self.held_pawn_parts.len(),
                    bunch.parts,
                    "wire parts for this decoded pawn update",
                );
                self.seen
                    .pawn_update_packets
                    .append(&mut self.held_pawn_parts);
            }
            self.seen.pawn_updates.push(bunch.payload.clone());
            self.seen.last_pawn_update_packet = Some(packet);
            self.note("pawn update");
            return;
        }
        if let Some(response) = move_response(self.engine, &bunch.payload) {
            self.note(match response {
                MoveResponse::Ack(_) => "ack",
                MoveResponse::Correction(_) => "correction",
            });
            self.seen.responses.push(response);
        } else if frozen_release(lab, &bunch.payload) {
            self.seen.released = true;
            self.note("frozen release");
        }
    }

    /// Whether a GameState bunch creates this client's own connected-player
    /// record (handle 3 naming its controller).
    fn is_own_record(&self, lab: &PeerLab, bunch: &ActorBunch) -> bool {
        let (Some(plan), Some(controller)) = (&lab.connected_players, self.seen.controller) else {
            return false;
        };
        if !bunch.reliable || bunch.open {
            return false;
        }
        let codec = super::super::record_codec();
        let body = read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec.actor)
            .expect("decode the reliable GameState update");
        let record_class = plan
            .record_class
            .iter()
            .rev()
            .map(|segment| segment.path.as_str())
            .collect::<Vec<_>>()
            .join(".");
        body.blocks.iter().any(|block| {
            let BlockTarget::SubObject {
                class: SubObjectClass::Class(class),
                ..
            } = &block.target
            else {
                return false;
            };
            if self
                .tracker
                .package_map()
                .resolve_full_path(class.guid)
                .as_deref()
                != Some(record_class.as_str())
            {
                return false;
            }
            assert!(
                block.has_rep_layout,
                "connected-player record requires a property layout"
            );
            let values = parse_rep_properties(&block.payload, &plan.record_layout, &codec)
                .expect("decode the connected-player record");
            let guid = |handle| {
                values.entries.iter().find_map(|entry| match &entry.value {
                    RepValue::Object(reference) if entry.handle == handle => Some(reference.guid),
                    _ => None,
                })
            };
            if guid(3) != Some(controller) {
                return false;
            }
            assert_eq!(guid(4), self.seen.pawn);
            assert_eq!(guid(5), self.seen.player_state);
            true
        })
    }
}

fn sent_to(guid: u32) -> BlockTarget {
    BlockTarget::SubObject {
        object: NetGuidRef::plain(guid),
        class: SubObjectClass::ClientSent,
    }
}

/// A field-30 move response alone in an unreliable pawn bunch, read strictly.
fn move_response(engine: u32, payload: &Payload) -> Option<MoveResponse> {
    let codec = move_response_codec(engine, ByteOrder::Little);
    let body = read_actor_bunch_body(&mut payload.reader(), false, &codec.actor).ok()?;
    let [block] = body.blocks.as_slice() else {
        return None;
    };
    if block.has_rep_layout || block.target != BlockTarget::Actor {
        return None;
    }
    let mut reader = block.payload.reader();
    let field = read_field_header(&mut reader, PAWN_FIELD_BOUND, usize::MAX).ok()?;
    (reader.at_end() && field.index == CLIENT_MOVE_RESPONSE_PACKED_FIELD_INDEX)
        .then(|| read_move_response(&field.payload, &codec).unwrap())
}

fn is_character_state(block: &ContentBlock, guid: u32) -> bool {
    block.has_rep_layout
        && matches!(
            &block.target,
            BlockTarget::SubObject { object, class: SubObjectClass::StablyNamed }
                if object.guid == guid
        )
}

/// The values of an update to the CharacterState named by the receiver's pawn open.
fn vitals_update(lab: &PeerLab, payload: &Payload, guid: u32) -> BTreeMap<u32, RepValue> {
    let plan = &lab.pawn_open.as_ref().expect("configured pawn open").0;
    let codec = RepLayoutCodec {
        actor: actor_codec(plan.engine_net_version, ByteOrder::Little),
        checksums: false,
        limits: Default::default(),
    };
    let body = read_actor_bunch_body(&mut payload.reader(), false, &codec.actor)
        .expect("decode the reliable pawn update");
    let [block] = body.blocks.as_slice() else {
        panic!("one CharacterState block expected");
    };
    assert!(
        is_character_state(block, guid),
        "update must target the pawn's CharacterState"
    );
    parse_rep_properties(&block.payload, &plan.content.character_state_layout, &codec)
        .expect("decode the complete CharacterState property stream")
        .entries
        .into_iter()
        .map(|entry| (entry.handle, entry.value))
        .collect()
}

/// The client's projected slots and weight after the deltas among `payloads`:
/// opened empty at F-978's key (2 + slots), each delta checked against the
/// key it holds. Subobject indices follow the content's own inventories.
fn projected_bag(
    lab: &PeerLab,
    connection: u32,
    payloads: &[Payload],
) -> (Vec<BTreeMap<u32, RepValue>>, i32) {
    let content = &lab.pawn_open.as_ref().unwrap().2;
    let bound = lab
        .player_bag_projection
        .as_ref()
        .unwrap()
        .0
        .opened_inventories()
        .len();
    assert_eq!(bound, 1, "one bound inventory");
    let first = u32::try_from(content.inventories.len() - bound).unwrap();
    // Query row 1 is D_TagQueries `Any` in the authored pak.
    let mut slots: Vec<_> = (0..2)
        .map(|index| slot_properties(&InventorySlot::empty(1, index)))
        .collect();
    let mut key = 2 + 2;
    let mut current_weight = 0;
    for BagDelta {
        inventory,
        weight,
        slots: delta,
    } in bag_deltas_in(lab, connection, first..first + 1, payloads.to_vec())
    {
        assert_eq!(inventory, 0);
        if let Some(weight) = weight {
            assert_ne!(weight, current_weight);
            current_weight = weight;
        }
        assert_eq!(delta.base_replication_key, key, "base is the held key");
        assert_eq!(
            delta.array_replication_key,
            key + delta.changed.len() as i32,
            "one key per changed slot"
        );
        assert!(delta.deleted_ids.is_empty());
        key = delta.array_replication_key;
        for (id, item) in &delta.changed {
            let crate::experimental::rep_rpc::FastArrayItem::Delta(stream) = item else {
                panic!("delta items");
            };
            let slot = &mut slots[usize::try_from(id - 1).unwrap()];
            for entry in &stream.entries {
                slot.insert(entry.handle, entry.value.clone());
            }
        }
    }
    (slots, current_weight)
}

/// The authored bag by literal identities: `AuthoredWater` is
/// D_ItemsStatic row 1 with its count as dynamic property 7,
/// `AuthoredRation` row 2 without a count; both slots query row 1 (`Any`).
fn bag_literal(water_count: i32) -> Vec<BTreeMap<u32, RepValue>> {
    let slot = |index: i32, row: u16, dynamic: Vec<(u32, i32)>| {
        slot_properties(&InventorySlot {
            query_row: 1,
            index,
            item: Some(SlotItem {
                dynamic,
                ..SlotItem::new(row).unwrap()
            }),
        })
    };
    vec![slot(0, 1, vec![(7, water_count)]), slot(1, 2, Vec::new())]
}

// ------------------------------------------------------------------ steps

/// Stock order to the frozen release: Hello, Login, Join, then the opens;
/// Begin only after ClientRestart names the pawn; each profile, loadout,
/// bestiary and friends request answered as it arrives.
fn enter(server: &mut Server, inputs: &Inputs, limit: Duration) -> StockClient {
    let mut client = StockClient::connect(server, inputs, ACCOUNT, true);
    client.until(server, limit, "the frozen release", |seen, _| seen.released);
    assert_entry_order(&client.seen);
    assert!(client.seen.position("record") < client.seen.position("frozen release"));
    client
}

fn assert_entry_order(seen: &Observed) {
    assert_eq!(
        seen.restart, seen.pawn,
        "ClientRestart names the opened pawn"
    );
    for (before, after) in [
        ("welcome", "controller open"),
        ("controller open", "pawn open"),
        ("pawn open", "restart"),
        ("restart", "begin"),
        ("begin", "user profile request"),
        ("begin", "character profile request"),
        ("begin", "loadout request"),
        ("begin", "bestiary request"),
        ("begin", "friends query"),
        ("user profile request", "record"),
        ("character profile request", "record"),
        ("loadout request", "record"),
        ("bestiary request", "record"),
        ("friends query", "record"),
    ] {
        assert!(
            seen.position(before) < seen.position(after),
            "{before} precedes {after}: {:?}",
            seen.log
        );
    }
}

fn assert_entry_close(
    client: &mut StockClient,
    server: &mut Server,
    pawn: ReleasePawnState,
    checkpoint_pawn_update_pending: bool,
) {
    let seen = &client.seen;
    assert!(!seen.released);
    assert!(
        client.held_pawn_parts.is_empty(),
        "incomplete held pawn update"
    );
    let before = server.sessions();
    assert_eq!(before.players_finalised, 1);
    assert_eq!(before.connected_player_record_creations_sent, 1);
    assert_eq!(before.connected_player_record_creations_acked, 0);
    assert_eq!(before.frozen_movement_releases_scheduled, 0);
    assert_eq!(before.frozen_movement_releases_sent, 0);
    let peer = &server.lab().peers[&client.address].peer;
    assert_eq!(
        peer.actor_channel_settled(PAWN_CHANNEL_INDEX),
        pawn == ReleasePawnState::Settled
    );

    // Replay the close header from the receiver's prior watermark. PacketNotify
    // emits a disposition the first time the watermark crosses a sequence.
    // The NAK can queue repair; this checks the pawn lane at close.
    let mut notify = peer.sequencer().notify().clone();
    let record_packet = seen.own_record_packet.unwrap();
    let held_packets: BTreeSet<_> = seen.pawn_update_packets.iter().copied().collect();
    let pawn_updates = seen.pawn_updates.len();
    let accepted = server.lab().stats().data_accepted;
    client.queue_close();
    let bytes = client.exchange(server, &[]);
    let close = read_packet(&bytes, &client.write).unwrap();
    assert!(close.bunches.iter().any(|bunch| {
        let header = &bunch.header;
        header.channel_index == 0 && header.reliable && header.close
    }));
    let mut notifications = BTreeMap::new();
    notify
        .update(&close.header, |sequence, delivered| {
            notifications.insert(sequence, delivered);
            Ok(())
        })
        .unwrap();
    let expected = std::iter::once((record_packet, true))
        .chain(held_packets.iter().map(|&sequence| (sequence, false)));
    for (sequence, delivered) in expected {
        let bit = usize::from(sequence_difference(close.header.acked_sequence, sequence));
        assert!(
            bit < close.header.history.len() * u32::BITS as usize,
            "packet {sequence} must have a bit in the transmitted close history",
        );
        assert_eq!(
            notifications.get(&sequence),
            Some(&delivered),
            "the close must first report delivery={delivered} for packet {sequence}",
        );
    }
    let missing_packets: BTreeSet<_> = notifications
        .into_iter()
        .filter_map(|(sequence, delivered)| (!delivered).then_some(sequence))
        .collect();
    assert_eq!(
        missing_packets, held_packets,
        "the close reports only deliberately held packets as missing"
    );
    assert_eq!(client.seen.pawn_updates.len(), pawn_updates);
    assert!(client.held_pawn_parts.is_empty());
    assert_eq!(
        client
            .seen
            .log
            .iter()
            .filter(|event| *event == "record")
            .count(),
        1
    );

    let after = server.sessions();
    assert_eq!(server.lab().stats().data_accepted, accepted + 1);
    assert_eq!(after.active_peers, 0);
    assert_eq!(after.closed_by_client, 1);
    assert_eq!(after.connected_player_record_creations_acked, 1);
    assert_eq!(after.frozen_movement_releases_scheduled, 1);
    assert_eq!(after.frozen_movement_releases_sent, 0);
    assert!(!client.seen.released);
    assert_eq!(
        after.last_client_control_close,
        Some(ClientControlClose {
            reason: Some(CLOSE_REASON_DESTROYED),
            phase: PlayerEntryPhase::Finalised,
            checkpoint_pawn_update_pending,
            own_record_ack: Some(OwnRecordAck::InClosePacket),
            frozen_movement_release: Some(FrozenReleaseAtClose {
                state: FrozenReleaseState::Due,
                sent: false,
                pawn: Some(pawn),
                relocation_held: false,
                deferred: false,
                service_pass_reached: Some(false),
            }),
        }),
    );
}

/// A normal leave, its completion, and the server's removal of the session
/// once the completion's prefix is acknowledged.
fn leave(client: &mut StockClient, server: &mut Server) {
    client.queue_leave(LeaveProspectSessionType::ReturnToTitlescreen);
    finish_leave(client, server);
}

fn finish_leave(client: &mut StockClient, server: &mut Server) {
    client.until(
        server,
        Duration::from_secs(5),
        "the leave completion",
        |seen, _| !seen.completions.is_empty(),
    );
    assert_eq!(
        client.seen.completions,
        [LeaveProspectSessionType::ReturnToTitlescreen as u32]
    );
    let address = client.address;
    client.until(
        server,
        Duration::from_secs(3),
        "the session's removal",
        |_, server| !server.lab().peers.contains_key(&address),
    );
}

fn controller_field(record: &serde_json::Value, index: u32) -> &serde_json::Value {
    record["controller_receive"]["fields"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["index"] == index && entry["target"] == "Actor")
        .unwrap_or_else(|| panic!("no controller field {index}: {record}"))
}

fn movement_row(record: &serde_json::Value) -> &serde_json::Value {
    let rows = record["pawn_receive"]["fields"]["movement"]
        .as_array()
        .unwrap();
    let [row] = rows.as_slice() else {
        panic!("one movement row: {record}");
    };
    assert_eq!(row["index"], SERVER_MOVE_PACKED_FIELD_INDEX);
    assert_eq!(row["reliable"], false);
    assert_eq!(row["disposition"], "Recognized");
    row
}

/// Read what `run`'s teardown sent this still-connected client.
fn after_shutdown(client: &mut StockClient) {
    for bytes in drain(&client.socket) {
        client.receive(None, &bytes);
    }
}

fn wait_lab(server: &mut Server, limit: Duration, what: &str, done: impl Fn(&PeerLab) -> bool) {
    let deadline = Instant::now() + limit;
    while !done(server.lab()) {
        assert!(Instant::now() < deadline, "gave up waiting for {what}");
        server.step();
    }
}

// ------------------------------------------------------------------ scenarios

/// Two players on the current release's production start: each one gets the
/// other's PlayerState and pawn, follows their walk, and loses both actors
/// when they close. The client resolves every GUID from what it received.
#[test]
fn current_release_shows_two_players_to_each_other() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.remote_player_pawns = true;
    let limit = Duration::from_secs(10);
    let mut server = Server::start_config(config, None, SnapshotMode::Durable);
    let mut first = enter(&mut server, &inputs, limit);
    assert!(first.seen.others.is_empty(), "nobody else is here");

    let mut second = StockClient::connect(&mut server, &inputs, ACCOUNT + 1, true);
    let deadline = Instant::now() + limit;
    let opens = |client: &StockClient| client.seen.others.iter().filter(|b| b.open).count();
    // Each one's record follows once the client has ACKed both opens.
    while !(second.seen.released
        && [&first, &second]
            .iter()
            .all(|client| opens(client) == 2 && client.seen.listed.len() == 2))
    {
        assert!(Instant::now() < deadline, "log {:?}", second.seen.log);
        first.exchange(&mut server, &[]);
        second.exchange(&mut server, &[]);
    }
    assert_entry_order(&second.seen);

    // Both lists name the first player's record, then the second's.
    let records = {
        let lab = server.lab();
        let key = lab.game_state_open.as_ref().unwrap().state.key;
        let mut cache = lab.guid_cache.clone();
        [&first, &second].map(|client| {
            let record = lab.peers[&client.address].connected_player.as_ref();
            cache.subobject_guid(key, record.unwrap().index).unwrap()
        })
    };
    assert_ne!(records[0], records[1]);
    for client in [&first, &second] {
        assert_eq!(client.seen.listed, records);
    }

    for (viewer, shown) in [(&first, &second), (&second, &first)] {
        let lab = server.lab();
        let [state, pawn] = viewer.seen.others.as_slice() else {
            panic!("two opens and nothing else before anyone moves");
        };
        let open = |bunch: &ActorBunch, layout: &[RepCommand]| {
            assert!(bunch.open && bunch.reliable);
            let body =
                read_actor_bunch_body(&mut bunch.payload.reader(), true, &viewer.codec.actor)
                    .unwrap();
            let values = parse_rep_properties(&body.blocks[0].payload, layout, &viewer.codec)
                .unwrap()
                .entries
                .into_iter()
                .map(|entry| (entry.handle, entry.value))
                .collect::<BTreeMap<_, _>>();
            // The archetype resolves from the paths this client was sent.
            let spawn = body.spawn.unwrap();
            let archetype = spawn.dynamic.unwrap().archetype.guid;
            let paths = viewer.tracker.package_map();
            assert!(paths.resolve_full_path(archetype).is_some());
            (Some(spawn.actor.guid), values, body.blocks)
        };
        let (guid, values, _) = open(state, &lab.player_state_open.as_ref().unwrap().layout);
        assert_eq!(guid, shown.seen.player_state);
        // The character profile and its identity came with the open.
        assert!((33..=78).all(|handle| values.contains_key(&handle)));
        let plan = &lab.pawn_open.as_ref().unwrap().0;
        let (guid, values, blocks) = open(pawn, &plan.layout);
        assert_eq!(guid, shown.seen.pawn);
        assert_eq!(values[&pawn_handle::REMOTE_ROLE], RepValue::Byte(1));
        assert!(
            [pawn_handle::OWNER, pawn_handle::CONTROLLER]
                .iter()
                .all(|handle| !values.contains_key(handle))
        );
        assert_eq!(
            values[&pawn_handle::PLAYER_STATE],
            RepValue::Object(NetGuidRef::plain(shown.seen.player_state.unwrap()))
        );
        assert_no_private_subobjects(&blocks);
    }

    let mut location = SPAWN;
    for step in 1..=10_u8 {
        location[0] += WALK_STEP_CM;
        let timestamp = 10.0 + f32::from(step) * MOVE_SECONDS;
        let walk = authored_move(timestamp, location, Some(MOVEMENT_MODE_WALKING));
        first.exchange(&mut server, &[walk]);
        second.exchange(&mut server, &[]);
    }
    let deadline = Instant::now() + limit;
    while !other_stands_at(server.lab(), &second, &first, location) {
        assert!(Instant::now() < deadline, "the walk never arrived");
        first.exchange(&mut server, &[]);
        second.exchange(&mut server, &[]);
    }
    assert_eq!(first.seen.others.len(), 2, "the second player stood still");

    // Hunger and thirst keep changing the first player's stored vitals; the
    // second one's client is told the same numbers.
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let start = server.stored(key).unwrap().checkpoint.vitals;
    let deadline = Instant::now() + limit;
    loop {
        assert!(Instant::now() < deadline, "the vitals never arrived");
        first.exchange(&mut server, &[]);
        second.exchange(&mut server, &[]);
        let now = server.stored(key).unwrap().checkpoint.vitals;
        let told = |handle| second.seen.other_vitals.get(&handle);
        if now.food < start.food
            && told(character_state_handle::FOOD) == Some(&RepValue::Int(now.food))
            && told(character_state_handle::WATER) == Some(&RepValue::Int(now.water))
        {
            break;
        }
    }

    first.queue_close();
    first.exchange(&mut server, &[]);
    let closed = |client: &StockClient| client.seen.others.iter().filter(|b| b.close).count();
    second.until(
        &mut server,
        limit,
        "the first player's closes",
        |seen, _| seen.others.iter().filter(|bunch| bunch.close).count() == 2,
    );
    // The server forgets them once the client's ACKs are in.
    let viewer = second.address;
    second.until(&mut server, limit, "the closes' ACKs", |_, server| {
        let entry = &server.lab().peers[&viewer];
        entry.remote_players.is_empty()
    });
    assert_eq!(closed(&second), 2);
    assert_eq!(second.seen.listed, records[1..], "only the second player");

    // The first player returns on a new connection. Their actors take the
    // channels just released, and `receive` fails on any bunch the client
    // would drop as a duplicate.
    let channels = |client: &StockClient| -> Vec<u32> {
        let opened = client.seen.others.iter().filter(|bunch| bunch.open);
        opened.map(|bunch| bunch.channel_index).collect()
    };
    let mut again = StockClient::connect(&mut server, &inputs, ACCOUNT, true);
    let deadline = Instant::now() + limit;
    while !(opens(&second) == 4 && opens(&again) == 2) {
        assert!(Instant::now() < deadline, "log {:?}", again.seen.log);
        again.exchange(&mut server, &[]);
        second.exchange(&mut server, &[]);
    }
    let reused = channels(&second);
    assert_eq!(reused[..2], reused[2..]);
    let counts = server.sessions().remote_players.unwrap();
    assert_eq!((counts.pawns_opened, counts.errors), (4, 0));
    assert_eq!(server.shutdown().save_failures, 0);
}

/// A remote pawn opens without the owner's dynamic subobjects, including bags.
fn assert_no_private_subobjects(blocks: &[ContentBlock]) {
    assert!(blocks.iter().all(|block| !matches!(
        &block.target,
        BlockTarget::SubObject {
            class: SubObjectClass::Class(_),
            ..
        }
    )));
}

/// The character state component a pawn open references, and its values there.
fn opened_character_state(
    plan: &PawnOpenPlan,
    codec: &RepLayoutCodec,
    open: &ActorBunch,
) -> (u32, BTreeMap<u32, RepValue>) {
    let body = read_actor_bunch_body(&mut open.payload.reader(), true, &codec.actor).unwrap();
    let actor = parse_rep_properties(&body.blocks[0].payload, &plan.layout, codec).unwrap();
    let handle = plan.layout_version.wire_handle(pawn_handle::ACTOR_STATE);
    let handle = handle.unwrap();
    let guid = actor.entries.iter().find_map(|entry| match &entry.value {
        RepValue::Object(state) if entry.handle == handle => Some(state.guid),
        _ => None,
    });
    let guid = guid.expect("the open pawn references its CharacterState");
    let mut blocks = body.blocks.iter();
    let state = blocks
        .find(|block| is_character_state(block, guid))
        .unwrap();
    let layout = &plan.content.character_state_layout;
    let values = parse_rep_properties(&state.payload, layout, codec).unwrap();
    let values = values.entries.into_iter();
    (guid, values.map(|e| (e.handle, e.value)).collect())
}

#[test]
fn current_release_normal_leave_only_detaches_the_requesting_player() {
    let inputs = Inputs::new(false);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.remote_player_pawns = true;
    let mut server = Server::start_config(config, None, SnapshotMode::Durable);
    let [mut first, mut second] = join_both(&mut server, &inputs, [ACCOUNT, ACCOUNT + 1], [0, 1]);
    let second_epoch = server.lab().peers[&second.address]
        .checkpoint_epoch
        .unwrap();
    let before = server.registry().projection(second_epoch).unwrap();
    let mut at = SPAWN;
    at[0] += WALK_STEP_CM;
    first.exchange(
        &mut server,
        &[authored_move(10., at, Some(MOVEMENT_MODE_WALKING))],
    );
    leave(&mut first, &mut server);
    let first_key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let left = server.stored(first_key).unwrap().checkpoint;
    assert_eq!(left.location_cm, at.map(f64::from));
    second.exchange(
        &mut server,
        &[authored_move(10., at, Some(MOVEMENT_MODE_WALKING))],
    );
    second.until(
        &mut server,
        Duration::from_secs(5),
        "the remaining player to walk alone",
        |seen, _| seen.listed.len() == 1 && seen.acks().contains(&10.),
    );
    assert!(second.seen.completions.is_empty());
    assert_eq!(server.registry().activated_epochs(), [second_epoch]);
    assert_eq!(
        server
            .registry()
            .projection(second_epoch)
            .unwrap()
            .player_id,
        before.player_id
    );
    assert_eq!(server.registry().leave_counts().detached_settled, 1);
    let stopped = server.shutdown();
    assert_eq!(stopped.save_failures, 0);
    assert!(stopped.commits >= 2);
    assert_eq!(
        stopped.players.projection(first_key).unwrap().checkpoint,
        left
    );
}

/// Join `accounts[order[0]]` completely, then the other, and exchange until
/// each one's client has the other's actors and a list of two. The players
/// are returned in account order.
fn join_both(
    server: &mut Server,
    inputs: &Inputs,
    accounts: [u64; 2],
    order: [usize; 2],
) -> [StockClient; 2] {
    let limit = Duration::from_secs(10);
    let mut early = StockClient::connect(server, inputs, accounts[order[0]], true);
    early.until(server, limit, "the first release", |seen, _| seen.released);
    let late = StockClient::connect(server, inputs, accounts[order[1]], true);
    let mut players = [early, late];
    let expected_opens = 2 + server.config.network.shared_objects.len();
    let met = |client: &StockClient| {
        let opens = client.seen.others.iter().filter(|bunch| bunch.open);
        client.seen.released && opens.count() == expected_opens && client.seen.listed.len() == 2
    };
    let deadline = Instant::now() + limit;
    while !players.iter().all(met) {
        for player in &mut players {
            let seen = &player.seen;
            assert!(
                Instant::now() < deadline && seen.refused.is_none() && !seen.closed_by_server,
                "log {:?}",
                seen.log
            );
            player.exchange(server, &[]);
        }
    }
    // Both remote actors must be present even if an object opens first.
    for (viewer, shown) in [(&players[0], &players[1]), (&players[1], &players[0])] {
        let opens = viewer.seen.others.iter().filter(|bunch| bunch.open);
        let guids = opens.map(|open| {
            read_spawn(&mut open.payload.reader(), &viewer.codec.actor)
                .unwrap()
                .actor
                .guid
        });
        let guids: BTreeSet<_> = guids.collect();
        assert_eq!(guids.len(), expected_opens);
        assert!(guids.contains(&shown.seen.player_state.unwrap()));
        assert!(guids.contains(&shown.seen.pawn.unwrap()));
    }
    let connections = players
        .each_ref()
        .map(|player| server.lab().peers[&player.address].connection_id);
    assert!(connections[0] < connections[1], "joined in the given order");
    if order == [1, 0] {
        players.swap(0, 1);
    }
    players
}

/// The bunch that opened `shown`'s pawn on `viewer`'s connection.
fn pawn_open_of<'a>(viewer: &'a StockClient, shown: &StockClient) -> &'a ActorBunch {
    let mut opens = viewer.seen.others.iter().rev().filter(|bunch| bunch.open);
    let pawn = shown.seen.pawn.unwrap();
    opens
        .find(|bunch| {
            let spawn = read_spawn(&mut bunch.payload.reader(), &viewer.codec.actor);
            spawn.unwrap().actor.guid == pawn
        })
        .expect("the other player's pawn")
}

/// `shown`'s character state as `viewer`'s client has it now: what the pawn
/// opened with, then every update since.
fn other_state(
    lab: &PeerLab,
    viewer: &StockClient,
    shown: &StockClient,
) -> BTreeMap<u32, RepValue> {
    let plan = &lab.pawn_open.as_ref().unwrap().0;
    let open = pawn_open_of(viewer, shown);
    let (_, mut values) = opened_character_state(plan, &viewer.codec, open);
    values.extend(viewer.seen.other_vitals.clone());
    values
}

/// Whether the last movement `viewer`'s client was sent for `shown` is at
/// `location`.
fn other_stands_at(
    lab: &PeerLab,
    viewer: &StockClient,
    shown: &StockClient,
    location: [f32; 3],
) -> bool {
    let channel = pawn_open_of(viewer, shown).channel_index;
    let mut moves = viewer.seen.others.iter().rev();
    let Some(bunch) = moves.find(|bunch| bunch.channel_index == channel && !bunch.reliable) else {
        return false;
    };
    assert!(!bunch.open && !bunch.close);
    let layout = &lab.pawn_open.as_ref().unwrap().0.layout;
    let codec = &viewer.codec;
    let body = read_actor_bunch_body(&mut bunch.payload.reader(), false, &codec.actor);
    let values = parse_rep_properties(&body.unwrap().blocks[0].payload, layout, codec);
    let entries = values.unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].handle, pawn_handle::REPLICATED_MOVEMENT);
    entries[0].value == RepValue::Movement(remote_pawn_movement(location, 90.0).unwrap())
}

/// Two players with different health join, walk apart and get hungry. The
/// server stops and starts from its store. Both rejoin in the other order to
/// their own identity, place and vitals, and each is shown the other's.
#[test]
fn current_release_returns_two_players_to_their_own_state_after_a_restart() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.remote_player_pawns = true;
    let limit = Duration::from_secs(10);
    let accounts = [ACCOUNT, ACCOUNT + 1];
    let keys = accounts.map(|account| PlayerKey::new(account, SLOT).unwrap());
    let vitals = |server: &Server, player: usize| {
        let stored = server.stored(keys[player]).unwrap();
        stored.checkpoint.vitals
    };

    // Hunger runs alike for both, so the first one's health tells them apart.
    const FIRST_HEALTH: i32 = 37;
    let data_dir = config.data_dir.clone();
    let durable = SnapshotMode::Durable;
    let mut server = Server::start_config(config.clone(), Some(FIRST_HEALTH), durable);
    let fresh = server.initial_vitals.unwrap();
    let mut players = join_both(&mut server, &inputs, accounts, [0, 1]);
    let mut places = [SPAWN; 2];
    let mut timestamp = 10.0;
    for _ in 0..10 {
        timestamp += MOVE_SECONDS;
        for (axis, player) in players.iter_mut().enumerate() {
            places[axis][axis] += WALK_STEP_CM;
            let walk = authored_move(timestamp, places[axis], Some(MOVEMENT_MODE_WALKING));
            player.exchange(&mut server, &[walk]);
        }
    }
    let deadline = Instant::now() + limit;
    while !(0..2).all(|one| {
        let now = vitals(&server, one);
        players[one].seen.acks().last() == Some(&timestamp)
            && now.food < fresh.food
            && now.water < fresh.water
    }) {
        assert!(Instant::now() < deadline, "no accepted walk and hunger");
        for player in &mut players {
            player.exchange(&mut server, &[]);
        }
    }

    let before = keys.map(|key| server.stored(key).unwrap());
    let stopped = server.shutdown();
    drop(players);
    assert_eq!(stopped.save_failures, 0);
    assert_eq!(stopped.players.len(), 2);
    let saved = keys.map(|key| stopped.players.projection(key).unwrap());
    assert_ne!(saved[0].player_id, saved[1].player_id);
    let health = saved.map(|player| player.checkpoint.vitals.health);
    assert_eq!(health, [FIRST_HEALTH, fresh.health]);
    for one in 0..2 {
        assert_eq!(saved[one].player_id, before[one].player_id);
        assert_eq!(saved[one].checkpoint.vitals, before[one].checkpoint.vitals);
        let place = saved[one].checkpoint.location_cm;
        assert_eq!(place, places[one].map(f64::from));
    }

    let mut server = Server::start_config(config, None, durable);
    assert!(server.reopened);
    for one in 0..2 {
        assert_eq!(server.stored(keys[one]), Some(saved[one]));
    }
    let mut players = join_both(&mut server, &inputs, accounts, [1, 0]);
    for one in 0..2 {
        let (seen, lab) = (&players[one].seen, server.lab());
        let session = lab.peers[&players[one].address].checkpoint_projection;
        assert_eq!(session.unwrap().player_id, saved[one].player_id);
        // Their own client got the saved vitals before it was listed.
        let update = seen.pawn_updates_before_record().first().unwrap();
        assert_eq!(
            vitals_update(lab, update, seen.pawn_character_state.unwrap()),
            with_alive(saved[one].checkpoint.vitals)
        );
    }
    // The other one's client gets the same player's health, and their hunger
    // as it goes on from what was saved. Each viewer catches up on its own.
    let mut caught_up = [false; 2];
    let deadline = Instant::now() + limit;
    while caught_up != [true; 2] {
        assert!(
            Instant::now() < deadline,
            "vitals stay behind {caught_up:?}"
        );
        for viewer in 0..2 {
            let shown = 1 - viewer;
            players[viewer].exchange(&mut server, &[]);
            let told = other_state(server.lab(), &players[viewer], &players[shown]);
            let told = |handle| match told[&handle] {
                RepValue::Int(value) => value,
                _ => panic!("an integer"),
            };
            let (now, before) = (vitals(&server, shown), saved[shown].checkpoint.vitals);
            assert_eq!(told(character_state_handle::HEALTH), health[shown]);
            let hunger = [
                told(character_state_handle::FOOD),
                told(character_state_handle::WATER),
            ];
            assert!(hunger[0] <= before.food && hunger[1] <= before.water);
            caught_up[viewer] |= now.food < before.food && hunger == [now.food, now.water];
        }
    }

    // The first move brings each one the correction to their own saved place;
    // once their client is there, the other is shown it.
    let targets = places.map(|[x, y, z]| [x, y, z + CLEARANCE_CM]);
    for (one, player) in players.iter_mut().enumerate() {
        let walk = authored_move(50.0, SPAWN, Some(MOVEMENT_MODE_WALKING));
        player.exchange(&mut server, &[walk]);
        let corrected = |seen: &Observed, _: &Server| !seen.responses.is_empty();
        player.until(&mut server, limit, "the correction", corrected);
        let [MoveResponse::Correction(correction)] = player.seen.responses.as_slice() else {
            panic!("the first move is corrected once");
        };
        assert_eq!(correction.location, targets[one]);
        let there = authored_move(50.2, targets[one], Some(MOVEMENT_MODE_FALLING));
        player.exchange(&mut server, &[there]);
    }
    let deadline = Instant::now() + limit;
    while !(0..2).all(|one| {
        let (viewer, shown) = (&players[1 - one], &players[one]);
        other_stands_at(server.lab(), viewer, shown, targets[one])
    }) {
        assert!(Instant::now() < deadline, "a returned player is not shown");
        for player in &mut players {
            player.exchange(&mut server, &[]);
        }
    }
    let relocation = server.sessions().checkpoint_relocation.unwrap();
    let relocated = (relocation.applied, relocation.failed);
    assert_eq!((relocated, relocation.corrections_sent), ((2, 0), 2));
    assert_eq!(server.sessions().remote_players.unwrap().errors, 0);

    let before = keys.map(|key| server.stored(key).unwrap());
    let stopped = server.shutdown();
    assert_eq!(stopped.save_failures, 0);
    let store = SnapshotStore::open_existing(&data_dir).unwrap();
    let mut stored = store
        .load_current()
        .unwrap()
        .snapshot
        .native_players
        .unwrap();
    let written = stopped.players.written_under().unwrap();
    stored.open(stopped.players.context(), written).unwrap();
    assert_eq!(stored.len(), 2);
    for one in 0..2 {
        let returned = stored.projection(keys[one]).unwrap();
        assert_eq!(Some(returned), stopped.players.projection(keys[one]));
        assert_eq!(returned.player_id, saved[one].player_id);
        assert_eq!(returned.checkpoint.vitals, before[one].checkpoint.vitals);
        assert_eq!(returned.checkpoint.vitals.health, health[one]);
        let place = returned.checkpoint.location_cm;
        assert_eq!(place, targets[one].map(f64::from));
    }
}

/// Compare hosted entry up to the authored control close, which carries both
/// the first own-record ACK and the first NAK of the decoded checkpoint update.
#[test]
fn rehearsal_legacy_and_early_checkpoint_entry_through_own_record_ack() {
    const STAGED_HEALTH: i32 = 37;
    let inputs = Inputs::new(false);
    let config = entry_close_config(&inputs);

    let fresh_health = crate::gameplay_profile::FreshPlayerValues::default().max_health;
    let mut legacy_entry = None;
    for checkpoints in [false, true] {
        let mut config = config.clone();
        if !checkpoints {
            config.network.player_persistence = None;
            config.network.checkpoint_pawn_before_identity = false;
        }
        let mut server = Server::start_config(
            config,
            checkpoints.then_some(STAGED_HEALTH),
            SnapshotMode::InMemory,
        );
        assert!(server.lab().has_player_history_open());
        let mut client = StockClient::connect(&mut server, &inputs, ACCOUNT, true);
        client.hold_pawn_updates = true;
        client.until(
            &mut server,
            Duration::from_secs(5),
            "the own record",
            |seen, _| seen.log.iter().any(|event| event == "record"),
        );

        let seen = &client.seen;
        assert_entry_order(seen);
        seen.assert_hosted_map();
        assert_eq!(
            seen.pawn_location,
            Some(quantize_spawn_vector(SPAWN).unwrap())
        );
        assert!(seen.player_state.is_some());
        assert_eq!(
            seen.possessions,
            [Possession {
                pawn: seen.pawn,
                player_character: seen.pawn,
            }],
            "one possession block names the opened pawn with both references",
        );
        assert_eq!(
            seen.pawn_open_vitals.get(&character_state_handle::HEALTH),
            Some(&RepValue::Int(fresh_health))
        );
        assert!(seen.position("pawn open") < seen.position("possession"));
        assert!(seen.position("possession") < seen.position("record"));
        assert!(seen.position("history open") < seen.position("record"));
        let common_entry: Vec<_> = seen.log[..=seen.position("record")]
            .iter()
            .filter(|event| !matches!(event.as_str(), "pawn update" | "history"))
            .cloned()
            .collect();
        assert_eq!(
            common_entry
                .iter()
                .filter(|event| *event == "pawn open")
                .count(),
            1,
            "the arm opens one initial pawn",
        );
        let pawn = if checkpoints {
            assert_eq!(
                legacy_entry.as_ref(),
                Some(&common_entry),
                "the common decoded entry events arrive in the same order",
            );
            let [update] = seen.pawn_updates.as_slice() else {
                panic!("expected one staged pawn update: {:?}", seen.log);
            };
            let vitals = vitals_update(server.lab(), update, seen.pawn_character_state.unwrap());
            assert_eq!(
                vitals[&character_state_handle::HEALTH],
                RepValue::Int(STAGED_HEALTH)
            );
            assert!(!seen.pawn_update_packets.is_empty());
            assert!(seen.position("begin") < seen.position("pawn update"));
            assert!(seen.position("pawn update") < seen.position("record"));
            // The checkpoint finalisation path leaves the fresh tracker empty.
            assert!(seen.histories.is_empty());
            ReleasePawnState::ReliablePending
        } else {
            legacy_entry = Some(common_entry);
            assert!(seen.pawn_updates.is_empty());
            assert!(seen.pawn_update_packets.is_empty());
            let [RepValue::DynamicArray(history)] = seen.histories.as_slice() else {
                panic!("expected one History append: {:?}", seen.log);
            };
            assert_eq!(history.count, 1);
            let fields: Vec<_> = history
                .stream
                .entries
                .iter()
                .map(|entry| (entry.handle, entry.value.clone()))
                .collect();
            assert_eq!(
                fields,
                [
                    (
                        1,
                        RepValue::Str(ArchiveText::text(&ACCOUNT.to_string()).unwrap())
                    ),
                    (2, RepValue::Int(SLOT)),
                    (
                        3,
                        RepValue::Str(ArchiveText::text("authored-character").unwrap())
                    ),
                ],
            );
            assert!(seen.position("record") < seen.position("history"));
            ReleasePawnState::Settled
        };
        assert_eq!(
            server.sessions().player_history_appends,
            u64::from(!checkpoints)
        );
        assert_entry_close(&mut client, &mut server, pawn, checkpoints);
    }
}

/// At these authored entry gates, the fresh checkpoint already matches the
/// early pawn open. A later fixed tick can publish a food debit while the
/// own record is still unacknowledged.
#[test]
fn rehearsal_fresh_checkpoint_consumption_through_own_record_ack() {
    let inputs = Inputs::new(false);
    let mut config = entry_close_config(&inputs);
    config.network.player_consumption = Some(ConsumptionConfig {
        oxygen: 0,
        water: 0,
        food: i32::try_from(config.tick_hz).unwrap(), // one food unit per tick
    });

    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    for debit in [false, true] {
        let mut server = Server::start_config(config.clone(), None, SnapshotMode::InMemory);
        assert!(server.registry().snapshot().is_empty());
        let fresh = server.initial_vitals.unwrap();
        server
            .app
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
        let mut client = StockClient::connect(&mut server, &inputs, ACCOUNT, true);
        client.hold_pawn_updates = true;
        let address = client.address;
        let limit = Duration::from_secs(5);
        client.until(&mut server, limit, "the early pawn open", |seen, _| {
            seen.pawn.is_some()
        });
        assert!(server.lab().peers[&address].checkpoint_epoch.is_none());
        assert_eq!(client.seen.pawn_open_vitals, fresh.values());

        client.until(&mut server, limit, "checkpoint activation", |_, server| {
            server.lab().peers[&address].checkpoint_active
        });
        let activation_tick = server.app.world().resource::<SimulationClock>().tick;
        let epoch = server.lab().peers[&address].checkpoint_epoch.unwrap();
        assert!(server.registry().is_activated(epoch));
        let activation_vitals = server.stored(key).unwrap().checkpoint.vitals;
        assert_eq!(activation_vitals, fresh);
        // Activation runs in the bridge after consumption for that tick.
        // Network polling can finish entry with the simulation held here.
        server
            .app
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
        client.until(&mut server, limit, "the own record", |seen, _| {
            seen.own_record_packet.is_some()
        });
        assert_eq!(
            server.app.world().resource::<SimulationClock>().tick,
            activation_tick,
            "entry reaches the own record without another fixed tick"
        );
        assert_eq!(
            server.stored(key).unwrap().checkpoint.vitals,
            activation_vitals
        );
        assert_entry_order(&client.seen);
        client.seen.assert_hosted_map();
        assert!(client.seen.histories.is_empty());
        assert!(client.seen.pawn_updates.is_empty());

        // Run the chosen boundary without sending the pending record ACK.
        // The no-debit arm gets the same network poll with zero fixed ticks.
        server
            .app
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(u32::from(debit)));
        server.step();
        server
            .app
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
        let expected_tick = activation_tick + u64::from(debit);
        assert_eq!(
            server.app.world().resource::<SimulationClock>().tick,
            expected_tick
        );
        for bytes in drain(&client.socket) {
            client.receive(Some(server.lab()), &bytes);
        }

        let mut expected_vitals = activation_vitals;
        expected_vitals.food -= i32::from(debit);
        let seen = &client.seen;
        let pawn = if debit {
            let [update] = seen.pawn_updates.as_slice() else {
                panic!("expected one consumption update: {:?}", seen.log);
            };
            let [packet] = seen.pawn_update_packets.as_slice() else {
                panic!("expected one packet for the consumption update");
            };
            let values = vitals_update(server.lab(), update, seen.pawn_character_state.unwrap());
            assert_eq!(values, with_alive(expected_vitals));
            assert!(seen.position("record") < seen.position("pawn update"));
            assert!(is_newer(*packet, seen.own_record_packet.unwrap()));
            ReleasePawnState::ReliablePending
        } else {
            assert!(seen.pawn_updates.is_empty());
            assert!(seen.pawn_update_packets.is_empty());
            ReleasePawnState::Settled
        };
        assert_entry_close(&mut client, &mut server, pawn, debit);
        assert_eq!(
            server.app.world().resource::<SimulationClock>().tick,
            expected_tick,
            "the close adds no fixed ticks"
        );
        // With fixed time held, run the production eligibility cut to detach
        // the closed peer without another consumption interval.
        network::reconcile_player_authority(server.app.world_mut()).unwrap();
        assert!(server.registry().active_epochs().is_empty());
        assert_eq!(
            server.stored(key).unwrap().checkpoint.vitals,
            expected_vitals
        );
    }
}

#[test]
fn orderly_client_close_checkpoints_location_before_periodic_save_and_reopens() {
    check_orderly_close(None);
}

#[test]
fn orderly_client_close_recovers_inventory_location_after_incomplete_capture() {
    for transfers in [false, true] {
        check_orderly_close(Some(transfers));
    }
}

fn check_orderly_close(inventory_transfers: Option<bool>) {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(inventory_transfers.is_some(), None, &release, &[]);
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let limit = Duration::from_secs(5);
    let mut config = Server::resolve_config(&inputs.config);
    // Keep survival debits from advancing the revision measured at close.
    config.network.player_consumption = None;
    config.network.player_inventory_transfers = inventory_transfers.unwrap_or(false);
    config.network.pause_when_empty = true;
    config.autosave_seconds = 3600;
    let start = || Server::start_config(config.clone(), None, SnapshotMode::Durable);
    let mut server = start();
    let mut client = enter(&mut server, &inputs, limit);
    let last_periodic = Instant::now();
    server
        .app
        .world_mut()
        .resource_mut::<PeerLab>()
        .last_location_save_at = Some(last_periodic);

    let first = [SPAWN[0] + WALK_STEP_CM, SPAWN[1], SPAWN[2]];
    let timestamp = 10.0;
    client.exchange(
        &mut server,
        &[authored_move(timestamp, first, Some(MOVEMENT_MODE_WALKING))],
    );
    client.until(&mut server, limit, "the first move", |seen, _| {
        seen.acks().last() == Some(&timestamp)
    });
    let before = server.stored(key).unwrap();
    assert_eq!(before.checkpoint.location_cm, SPAWN.map(f64::from));
    let inventory = server.registry().inventory_snapshot();
    assert_eq!(
        inventory.as_ref().map(|bags| bags.as_v2().is_some()),
        inventory_transfers
    );
    let location = [first[0] + 1.0, first[1], first[2]];
    // Capture the old location; the runner has yet to observe its result.
    let writer = server.writer.as_mut().unwrap();
    writer.submit(server.app.world_mut()).unwrap();
    assert!(writer.is_busy());
    let incomplete = inventory_transfers.map(|_| {
        server
            .app
            .world_mut()
            .spawn(crate::simulation::DomainId(42))
            .id()
    });
    client.queue_close();
    client.exchange(
        &mut server,
        &[authored_move(
            timestamp + MOVE_SECONDS,
            location,
            Some(MOVEMENT_MODE_WALKING),
        )],
    );

    let sessions = server.sessions();
    assert_eq!(sessions.closed_by_client, 1);
    assert_eq!(sessions.active_peers, 0);
    assert!(server.registry().active_epochs().is_empty());
    assert_eq!(server.lab().last_location_save_at, Some(last_periodic));
    if let Some(incomplete) = incomplete {
        assert_eq!(server.stored(key), Some(before));
        assert_eq!(server.registry().inventory_snapshot(), inventory);
        assert_eq!(sessions.checkpoint_saved_locations.unwrap().refused, 1);
        assert_eq!(server.save_submissions, 0);
        // Make each normal location pass due without waiting for wall time.
        let retry = |server: &mut Server| {
            server
                .app
                .world_mut()
                .resource_mut::<PeerLab>()
                .last_location_save_at = None;
            server.step();
        };
        retry(&mut server);
        assert_eq!(server.stored(key), Some(before));
        assert_eq!(server.save_submissions, 0);
        server.app.world_mut().despawn(incomplete);
        retry(&mut server);
        assert!(server.registry().active_epochs().is_empty());
    }
    let counts = server.sessions().checkpoint_saved_locations.unwrap();
    assert_eq!(
        (counts.saved, counts.saved_at_leave, counts.refused),
        (1, 0, if incomplete.is_some() { 2 } else { 0 })
    );
    let saved = server.stored(key).unwrap();
    let mut expected = before;
    expected.revision += 1;
    expected.checkpoint.location_cm = location.map(f64::from);
    assert_eq!(saved, expected);

    let paused = |server: &Server| {
        server
            .app
            .world()
            .resource::<crate::simulation::WorldOccupancy>()
            .paused()
    };
    assert!(paused(&server));
    let paused_tick = server.app.world().resource::<SimulationClock>().tick;
    let deadline = Instant::now() + limit;
    while server.commits < 2 {
        assert!(
            Instant::now() < deadline,
            "close save did not commit while paused"
        );
        server.step();
        assert!(paused(&server));
        assert_eq!(
            server.app.world().resource::<SimulationClock>().tick,
            paused_tick
        );
    }
    assert_eq!(server.save_failures, 0);
    assert_eq!(
        server.save_submissions, 1,
        "one runner-initiated close save"
    );
    if incomplete.is_none() {
        assert_eq!(server.lab().last_location_save_at, Some(last_periodic));
    }

    // Drop the process harness without a final save. Only the acknowledged
    // worker submission can put the last location in the reopened generation.
    drop(client);
    drop(server);
    wait_for_store_unlock(&config.data_dir);
    let mut server = start();
    assert!(server.reopened);
    assert_eq!(server.stored(key), Some(saved));
    assert_eq!(server.registry().inventory_snapshot(), inventory);
    rejoin_at(&mut server, &inputs, location, limit);
    server.shutdown();
}

fn rejoin_at(
    server: &mut Server,
    inputs: &Inputs,
    location: [f32; 3],
    limit: Duration,
) -> StockClient {
    let mut returning = StockClient::connect(server, inputs, ACCOUNT, true);
    returning.until(server, limit, "the returning player record", |seen, _| {
        seen.log.iter().any(|event| event == "record")
    });
    assert_eq!(server.sessions().checkpoint_relocation.unwrap().pending, 1);
    returning.exchange(
        server,
        &[authored_move(20.0, SPAWN, Some(MOVEMENT_MODE_WALKING))],
    );
    returning.until(
        server,
        limit,
        "the stored location correction",
        |seen, _| !seen.responses.is_empty(),
    );
    let [MoveResponse::Correction(correction)] = returning.seen.responses.as_slice() else {
        panic!("one return location correction");
    };
    let target = [location[0], location[1], location[2] + CLEARANCE_CM];
    assert_eq!(correction.location, target);
    returning.exchange(
        server,
        &[authored_move(20.1, target, Some(MOVEMENT_MODE_FALLING))],
    );
    assert_eq!(server.sessions().checkpoint_relocation.unwrap().applied, 1);
    returning
}

#[test]
fn current_release_checks_the_rounded_saved_opening_before_reservation() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let limit = Duration::from_secs(5);
    // Both positions clear the bench. Only the second rounds onto its face.
    for (y, blocked) in [(-1952.1, false), (-1952.01, true)] {
        let mut config = entry_close_config(&inputs);
        config.network.checkpoint_pawn_before_identity = false;
        add_fixed_bench(&mut config);
        config.validate().unwrap();
        let mut server = Server::start_config(config, Some(37), SnapshotMode::InMemory);
        let saved = server.stored(key).unwrap();
        let mut checkpoint = saved.checkpoint;
        checkpoint.location_cm[1] = y;
        let before = server
            .app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .edit(key, saved.revision, checkpoint)
            .unwrap();
        let epoch = server.lab().next_checkpoint_epoch;
        let mut client = StockClient::connect(&mut server, &inputs, ACCOUNT, false);
        let address = client.address;
        // This scripted peer supplies identity before the pawn opens.
        client.until(&mut server, limit, "controller", |seen, _| {
            seen.controller.is_some()
        });
        let field = begin_player_initialisation_field(SLOT, &client.codec).unwrap();
        client.queue_rpc(BlockTarget::Actor, &field, CONTROLLER_FIELD_BOUND);
        client.seen.begin_sent = true;
        client.until(&mut server, limit, "saved opening", |seen, server| {
            seen.pawn.is_some() || !server.lab().peers.contains_key(&address)
        });
        assert_eq!(server.stored(key), Some(before));
        assert_eq!(
            server.sessions().checkpoint_returns_blocked,
            Some(u64::from(blocked))
        );
        if blocked {
            assert!(client.seen.pawn.is_none());
            assert_eq!(server.sessions().profile_players_failed, 1);
            assert_eq!(server.lab().next_checkpoint_epoch, epoch);
            assert!(server.registry().active_epochs().is_empty());
        } else {
            assert_eq!(client.seen.pawn_location.unwrap().decode()[1], y as f32);
        }
        network::teardown(server.app.world_mut());
    }
}

/// Stop at the first reservation attempt, optionally holding the pawn open
/// behind a full send ring.
fn reserve_gated_pawn(server: &mut Server, inputs: &Inputs, full_ring: bool) -> StockClient {
    let mut client = StockClient::connect(server, inputs, ACCOUNT, false);
    let address = client.address;
    client.until(server, Duration::from_secs(5), "controller", |seen, _| {
        seen.controller.is_some()
    });
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
    let field = begin_player_initialisation_field(SLOT, &client.codec).unwrap();
    client.queue_rpc(BlockTarget::Actor, &field, CONTROLLER_FIELD_BOUND);
    client.seen.begin_sent = true;
    client.until(
        server,
        Duration::from_secs(5),
        "character slot before reservation",
        |_, server| {
            server.lab().peers[&address]
                .profiles
                .character_slot
                .is_some()
        },
    );
    if full_ring {
        fill_ring(
            &mut server.app.world_mut().resource_mut::<PeerLab>(),
            address,
        );
    }
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
    server.step();
    client
}

#[test]
fn current_release_checks_a_fresh_default_opening_before_reservation() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    for full_ring in [false, true] {
        let mut config = Server::resolve_config(&inputs.config);
        config.network.checkpoint_location_correction = false;
        config.network.checkpoint_saved_locations = false;
        config.network.checkpoint_pawn_before_identity = false;
        config.network.spawn.points.clear();
        add_fixed_bench(&mut config);
        config.network.shared_objects[0].position_cm = network::SPAWN_LOCATION.map(|v| v as i32);
        let mut server = Server::start_config(config, None, SnapshotMode::InMemory);
        let epoch = server.lab().next_checkpoint_epoch;
        let client = reserve_gated_pawn(&mut server, &inputs, full_ring);
        assert!(
            !server.lab().peers.contains_key(&client.address),
            "full ring: {full_ring}"
        );
        assert_eq!(server.sessions().profile_players_failed, 1);
        assert_eq!(server.sessions().checkpoint_returns_blocked, Some(0));
        assert_eq!(server.sessions().pawn_spawns_default, 0);
        assert_eq!(server.sessions().pawn_opens_sent, 0);
        assert_eq!(server.lab().next_checkpoint_epoch, epoch);
        assert!(server.registry().active_epochs().is_empty());
        assert_eq!(server.registry().snapshot().len(), 0);
        network::teardown(server.app.world_mut());
    }
}

#[test]
fn current_release_checks_the_saved_opening_when_the_provisional_default_is_blocked() {
    use crate::{
        native_player_runtime::{SharedObjectMove, move_shared_object},
        simulation::{DomainId, Position},
    };

    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.checkpoint_pawn_before_identity = false;
    config.network.checkpoint_location_correction = false;
    config.network.checkpoint_saved_locations = false;
    config.network.authoritative_movement = true;
    config.network.spawn.points.clear();
    add_fixed_bench(&mut config);
    config.network.shared_objects[0].position_cm = [0; 3];
    config.network.shared_objects[0].movable = true;
    let mut server = Server::start_config(config, Some(37), SnapshotMode::InMemory);
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let saved = server.stored(key).unwrap();
    let mut checkpoint = saved.checkpoint;
    let point = [0., 150., 0.];
    checkpoint.location_cm = point.map(f64::from);
    server
        .app
        .world_mut()
        .resource_mut::<PlayerRegistry>()
        .edit(key, saved.revision, checkpoint)
        .unwrap();

    // The controller can open at the provisional default. The pawn must
    // wait for the clear saved point and reach starts only after a move.
    let mut client = reserve_gated_pawn(&mut server, &inputs, false);
    let limit = Duration::from_secs(5);
    client.until(&mut server, limit, "saved pawn", |seen, _| seen.released);
    assert_eq!(client.seen.pawn_location.unwrap().decode(), point);
    let epoch = server.lab().peers[&client.address]
        .checkpoint_epoch
        .unwrap();
    assert_eq!(server.sessions().pawn_spawns_default, 0);
    assert!(server.lab().interaction_location(key, epoch).is_none());
    client.exchange(
        &mut server,
        &[authored_move(10., point, Some(MOVEMENT_MODE_WALKING))],
    );
    client.until(&mut server, limit, "move receipt", |seen, _| {
        seen.acks().last() == Some(&10.)
    });
    assert_eq!(server.sessions().pawn_move_positions_accepted, 1);
    assert_eq!(
        server.lab().interaction_location(key, epoch),
        Some(point.map(f64::from))
    );
    let clear = SharedObjectMove {
        player_id: server.registry().projection(epoch).unwrap().player_id,
        object: DomainId(44),
        expected: Position(network::SPAWN_LOCATION),
        destination: Position([0., 100., 0.]),
    };
    let world = server.app.world_mut();
    move_shared_object(world, key, epoch, &clear).unwrap();
    // With no configured points, the unoccupied default can be blocked again.
    let back = SharedObjectMove {
        expected: clear.destination,
        destination: clear.expected,
        ..clear
    };
    move_shared_object(world, key, epoch, &back).unwrap();
    move_shared_object(world, key, epoch, &clear).unwrap();
    network::teardown(world);
}

/// A server-side fixture edit, independent of the player's cart command.
fn block_default_opening(server: &mut Server) {
    use crate::simulation::{DomainId, Position};

    let world = server.app.world_mut();
    let mut objects = world.query::<(&DomainId, &mut Position)>();
    let (_, mut bench) = objects
        .iter_mut(world)
        .find(|(id, _)| **id == DomainId(44))
        .unwrap();
    bench.0 = network::SPAWN_LOCATION;
}

#[test]
fn current_release_keeps_a_second_box_off_a_blocked_default_body() {
    use crate::{
        native_player_runtime::SharedObjectMove,
        simulation::{DomainId, Position},
    };
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.spawn.points.clear();
    add_fixed_bench(&mut config);
    let mut second = config.network.shared_objects[0].clone();
    second.id = 45;
    second.position_cm = [500, 0, 0];
    config.network.shared_objects.push(second);
    let mut shape = config.network.shared_object_bounds[0];
    shape.id = 45;
    config.network.shared_object_bounds.push(shape);
    config
        .network
        .shared_objects
        .iter_mut()
        .for_each(|object| object.movable = true);
    config.network.player_body = Some(crate::config::PlayerBody {
        half_width_cm: 34,
        below_actor_cm: 90,
        above_actor_cm: 90,
        step_height_cm: None,
    });
    let mut server = Server::start_config(config, None, SnapshotMode::InMemory);
    let _client = enter(&mut server, &inputs, Duration::from_secs(5));
    let world = server.app.world_mut();
    let first = network::shared_objects::resolve(world, &server.config.network).unwrap()[0].0;
    // Two boxes that never touch can press on one body from both sides.
    world.entity_mut(first).insert(Position([-40., 0., 0.]));
    let preserves = |x| {
        world.resource::<PeerLab>().preserves_player_returns(
            world,
            &SharedObjectMove {
                player_id: 1,
                object: DomainId(45),
                expected: Position([500., 0., 0.]),
                destination: Position([x, 0., 0.]),
            },
        )
    };
    assert!(preserves(43.));
    assert!(!preserves(42.));
}

fn early_default_server(inputs: &Inputs, health: Option<i32>) -> Server {
    let mut config = Server::resolve_config(&inputs.config);
    config.network.spawn.points.clear();
    add_fixed_bench(&mut config);
    config.network.shared_objects[0].movable = true;
    Server::start_config(config, health, SnapshotMode::InMemory)
}

#[test]
fn current_release_checks_the_early_default_before_sending_either_actor() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    for health in [None, Some(37)] {
        let inputs = Inputs::with_release(false, None, &release, &[]);
        let mut server = early_default_server(&inputs, health);
        let before = server.registry().snapshot();
        let epoch = server.lab().next_checkpoint_epoch;
        // The declaration is clear. Only the live position blocks the opening.
        block_default_opening(&mut server);
        let mut client = StockClient::connect(&mut server, &inputs, ACCOUNT, false);
        let address = client.address;
        client.until(
            &mut server,
            Duration::from_secs(5),
            "early opening decision",
            |seen, server| seen.restart.is_some() || !server.lab().peers.contains_key(&address),
        );
        assert!(!client.seen.begin_sent);
        assert!(!client.seen.saw_controller_bunch);
        assert!(!client.seen.saw_pawn_bunch);
        assert!(!server.lab().peers.contains_key(&address));
        let sessions = server.sessions();
        assert_eq!(sessions.player_controller_opens_sent, 0);
        assert_eq!(sessions.pawn_opens_sent, 0);
        assert_eq!(sessions.pawn_spawns_default, 0);
        assert_eq!(sessions.profile_players_failed, 1);
        assert_eq!(sessions.checkpoint_returns_blocked, Some(0));
        assert_eq!(server.lab().next_checkpoint_epoch, epoch);
        assert!(server.registry().active_epochs().is_empty());
        assert_eq!(server.registry().snapshot(), before);
        network::teardown(server.app.world_mut());
    }
}

#[test]
fn current_release_checks_the_early_default_on_controller_retry() {
    check_early_default_retry(false);
}

#[test]
fn current_release_checks_the_early_default_on_pawn_retry() {
    check_early_default_retry(true);
}

fn check_early_default_retry(controller_fits: bool) {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    for blocked in [false, true] {
        let inputs = Inputs::with_release(false, None, &release, &[]);
        let mut server = early_default_server(&inputs, Some(37));
        let before = server.registry().snapshot();
        let epoch = server.lab().next_checkpoint_epoch;
        let claimed = server.lab().claimed_actor_uids().to_vec();
        server
            .app
            .world_mut()
            .resource_mut::<PeerLab>()
            .config
            .packet
            .sent_capacity = 16;
        let mut client = StockClient::connect(&mut server, &inputs, ACCOUNT, false);
        let address = client.address;
        client.until(&mut server, Duration::from_secs(5), "Welcome", |seen, _| {
            seen.welcome_map_url.is_some()
        });
        // Acknowledge Welcome separately so Join frees no slots. Leave
        // room for just the controller when testing a deferred pawn.
        let join = std::mem::take(&mut client.outgoing);
        client.send(&[]);
        server.step();
        client.outgoing = join;
        {
            let mut lab = server.app.world_mut().resource_mut::<PeerLab>();
            let slots = if controller_fits {
                super::super::actor_plan_admission::default_controller_packets(&lab, address)
            } else {
                0
            };
            fill_ring_leaving(&mut lab, address, slots);
        }
        client.exchange(&mut server, &[]);
        let deferred = server
            .lab()
            .readiness_counts()
            .initial_open_outcomes
            .deferred;
        assert_eq!(deferred.controller, usize::from(!controller_fits));
        assert_eq!(deferred.pawn, usize::from(controller_fits));
        assert_eq!(
            server.lab().peers[&address].pending_pawn_uid.is_some(),
            controller_fits
        );
        assert_eq!(client.seen.saw_controller_bunch, controller_fits);
        assert!(!client.seen.saw_pawn_bunch);
        if !blocked {
            client.until(
                &mut server,
                Duration::from_secs(5),
                "clear retry",
                |seen, _| seen.restart.is_some(),
            );
            assert_eq!(client.seen.restart, client.seen.pawn);
            assert_eq!(server.sessions().pawn_spawns_default, 1);
            assert_eq!(server.sessions().pawn_opens_sent, 1);
            assert_eq!(server.lab().next_checkpoint_epoch, epoch);
            network::teardown(server.app.world_mut());
            continue;
        }
        block_default_opening(&mut server);
        server
            .app
            .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
        let tick = server.app.world().resource::<SimulationClock>().tick;
        client.exchange(&mut server, &[]);
        assert_eq!(server.app.world().resource::<SimulationClock>().tick, tick);
        assert_eq!(client.seen.saw_controller_bunch, controller_fits);
        assert!(!client.seen.saw_pawn_bunch);
        assert!(!server.lab().peers.contains_key(&address));
        assert_eq!(
            server.sessions().pawn_spawns_default,
            u64::from(controller_fits)
        );
        assert_eq!(
            server.sessions().player_controller_opens_sent,
            u64::from(controller_fits)
        );
        assert_eq!(server.sessions().pawn_opens_sent, 0);
        assert_eq!(server.sessions().profile_players_failed, 1);
        assert_eq!(server.sessions().checkpoint_returns_blocked, Some(0));
        assert_eq!(server.lab().claimed_actor_uids(), claimed);
        assert_eq!(server.lab().next_checkpoint_epoch, epoch);
        assert_eq!(server.registry().snapshot(), before);
        network::teardown(server.app.world_mut());
    }
}

#[test]
fn current_release_checks_the_return_path_before_the_first_checkpoint() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    for (offset, correction, accepted) in
        [(0., true, true), (100., false, true), (100., true, false)]
    {
        let inputs = Inputs::with_release(false, None, &release, &[]);
        let mut config = Server::resolve_config(&inputs.config);
        config.network.checkpoint_saved_locations = false;
        config.network.checkpoint_location_correction = correction;
        let mut other = config.network.spawn.points[0];
        other.x += offset;
        other.yaw = None;
        config.network.spawn.points.push(other);
        // Both openings and the raised target clear. Only a drop onto
        // the first point from a different opening would cross the bench.
        add_fixed_bench(&mut config);
        config.network.shared_objects[0].position_cm = [1000, -2000, 325];
        config.validate().unwrap();
        let mut server = Server::start_config(config, None, SnapshotMode::InMemory);
        let before = server.registry().snapshot();
        let epoch = server.lab().next_checkpoint_epoch;
        let mut client = StockClient::connect(&mut server, &inputs, ACCOUNT, true);
        let address = client.address;
        client.until(
            &mut server,
            Duration::from_secs(5),
            "first checkpoint",
            |_, server| !server.lab().peers.contains_key(&address) || server.stored(key).is_some(),
        );
        assert_eq!(client.seen.pawn_location.unwrap().decode(), SPAWN);
        assert_eq!(server.stored(key).is_some(), accepted);
        if !accepted {
            assert_eq!(server.sessions().profile_players_failed, 1);
            assert_eq!(server.sessions().checkpoint_returns_blocked, Some(0));
            assert_eq!(server.lab().next_checkpoint_epoch, epoch);
            assert!(server.registry().active_epochs().is_empty());
            assert_eq!(server.registry().snapshot(), before);
        }
        network::teardown(server.app.world_mut());
    }
}

#[test]
fn current_release_refuses_an_obstructed_early_default_before_reservation() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    // The returning player's saved point is clear, but a lost correction
    // would leave the player at the obstructed opening.
    for health in [None, Some(37)] {
        let inputs = Inputs::with_release(false, None, &release, &[]);
        let mut server = early_default_server(&inputs, health);
        let before = server.registry().snapshot();
        let epoch = server.lab().next_checkpoint_epoch;
        let mut client = keepalive_client(&mut server, &inputs);
        let address = client.address;
        assert!(client.seen.saw_controller_bunch && client.seen.saw_pawn_bunch);
        assert!(!client.seen.begin_sent);
        assert!(server.lab().peers[&address].checkpoint_epoch.is_none());
        assert_eq!(
            client.seen.pawn_location.unwrap().decode(),
            network::SPAWN_LOCATION
        );
        block_default_opening(&mut server);
        let field = begin_player_initialisation_field(SLOT, &client.codec).unwrap();
        client.queue_rpc(BlockTarget::Actor, &field, CONTROLLER_FIELD_BOUND);
        client.seen.begin_sent = true;
        client.until(
            &mut server,
            Duration::from_secs(5),
            "early reservation decision",
            |_, server| {
                server
                    .lab()
                    .peers
                    .get(&address)
                    .is_none_or(|entry| entry.checkpoint_epoch.is_some())
            },
        );
        assert!(!server.lab().peers.contains_key(&address));
        assert_eq!(server.sessions().profile_players_failed, 1);
        assert_eq!(
            server.sessions().checkpoint_returns_blocked,
            Some(u64::from(health.is_some()))
        );
        assert_eq!(server.lab().next_checkpoint_epoch, epoch);
        assert_eq!(server.registry().snapshot(), before);
        network::teardown(server.app.world_mut());
    }
}

#[test]
fn current_release_checks_the_pending_pawn_requires_a_live_layout_on_retry() {
    check_pending_pawn_without_layout(None, 0);
    check_pending_pawn_without_layout(Some(37), 1);
}

fn check_pending_pawn_without_layout(health: Option<i32>, blocked_returns: u64) {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.checkpoint_pawn_before_identity = false;
    config.network.checkpoint_location_correction = false;
    config.network.checkpoint_saved_locations = false;
    add_fixed_bench(&mut config);
    let mut server = Server::start_config(config, health, SnapshotMode::InMemory);
    server
        .app
        .world_mut()
        .resource_mut::<PeerLab>()
        .config
        .packet
        .sent_capacity = 16;
    let mut expected = server.registry().snapshot();
    // A fresh reservation consumes an ID even if the pawn never opens.
    // Cancellation must leave every other field untouched.
    expected.high_water += u64::from(health.is_none());
    let claimed = server.lab().claimed_actor_uids().to_vec();
    let mut client = reserve_gated_pawn(&mut server, &inputs, true);
    let address = client.address;
    let pending = &server.lab().peers[&address];
    let epoch = pending.checkpoint_epoch.unwrap();
    assert!(pending.checkpoint_enqueued_revision.is_none());
    assert!(pending.pending_pawn_uid.is_some());
    assert!(!server.registry().is_activated(epoch));

    // ACK the queued packets through the transport alone. It cannot
    // inspect the pinned layout and must not publish the waiting pawn.
    for bytes in drain(&client.socket) {
        client.receive(Some(server.lab()), &bytes);
    }
    client.send(&[]);
    server.app.world_mut().resource_mut::<PeerLab>().poll();
    for bytes in drain(&client.socket) {
        client.receive(Some(server.lab()), &bytes);
    }
    assert!(!client.seen.saw_pawn_bunch);
    assert!(!server.lab().peers.contains_key(&address));
    assert_eq!(server.sessions().pawn_opens_sent, 0);
    assert_eq!(
        server.sessions().checkpoint_returns_blocked,
        Some(blocked_returns)
    );
    assert_eq!(server.sessions().profile_players_failed, 1);
    assert_eq!(server.lab().claimed_actor_uids(), claimed);

    // Only the registry bridge owns the pending reservation.
    server.step();
    assert!(server.registry().active_epochs().is_empty());
    assert_eq!(server.registry().snapshot(), expected);
    network::teardown(server.app.world_mut());
}

#[test]
fn current_release_releases_a_blocked_pending_opening_without_a_tick() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.checkpoint_pawn_before_identity = false;
    config.network.checkpoint_location_correction = false;
    config.network.checkpoint_saved_locations = false;
    add_fixed_bench(&mut config);
    let mut server = Server::start_config(config, Some(37), SnapshotMode::InMemory);
    let client = reserve_gated_pawn(&mut server, &inputs, true);
    let address = client.address;
    let pending = &server.lab().peers[&address];
    let epoch = pending.checkpoint_epoch.unwrap();
    assert!(pending.checkpoint_enqueued_revision.is_none());
    assert!(!server.registry().is_activated(epoch));

    // A server-side edit moves the checkpoint onto the bench before retry.
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let saved = server.stored(key).unwrap();
    let mut checkpoint = saved.checkpoint;
    checkpoint.location_cm[1] = -1940.;
    let edited = server
        .app
        .world_mut()
        .resource_mut::<PlayerRegistry>()
        .edit(key, saved.revision, checkpoint)
        .unwrap();
    let tick = server.app.world().resource::<SimulationClock>().tick;
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
    server.step();
    assert_eq!(server.app.world().resource::<SimulationClock>().tick, tick);
    assert_eq!(server.sessions().checkpoint_returns_blocked, Some(1));
    assert!(!server.lab().peers.contains_key(&address));
    assert_eq!(server.stored(key), Some(edited));
    assert!(server.registry().active_epochs().is_empty());
    network::teardown(server.app.world_mut());
}

/// The current release restores a committed native checkpoint after a
/// hosted restart using the ordinary shutdown path.
#[test]
fn current_release_checkpoint_restores_after_restart_and_rejoin() {
    check_current_release_checkpoint_return(ReturnBench::Absent);
}

#[test]
fn current_release_checks_the_raised_checkpoint_before_reserving_a_returning_player() {
    check_current_release_checkpoint_return(ReturnBench::TouchesTarget);
}

#[test]
fn current_release_checks_the_saved_point_below_the_raised_target() {
    check_current_release_checkpoint_return(ReturnBench::AtSavedPoint);
}

#[test]
fn current_release_checks_the_drop_between_clear_checkpoint_endpoints() {
    check_current_release_checkpoint_return(ReturnBench::BetweenEndpoints);
}

#[test]
fn current_release_checks_saved_walks_from_the_default_opening() {
    check_current_release_checkpoint_return(ReturnBench::FromDefault);
}

#[test]
fn current_release_checks_the_reported_landing_within_correction_tolerance() {
    check_current_release_checkpoint_return(ReturnBench::AboveTarget);
}

#[test]
fn current_release_checks_the_fall_in_the_same_packet_as_a_correction_reply() {
    check_current_release_checkpoint_return(ReturnBench::BesideDrop);
}

#[derive(Clone, Copy)]
enum ReturnBench {
    Absent,
    AtSavedPoint,
    BetweenEndpoints,
    FromDefault,
    TouchesTarget,
    AboveTarget,
    BesideDrop,
}

fn check_current_release_checkpoint_return(bench: ReturnBench) {
    // The correction starts 50 cm above the walk. The bench extends
    // 8 cm below its centre. With no spawn list the walk starts at zero.
    let from_default = matches!(bench, ReturnBench::FromDefault);
    let opening = if from_default { [0.; 3] } else { SPAWN };
    let bench_z = match bench {
        ReturnBench::Absent => None,
        ReturnBench::FromDefault => Some(25),
        ReturnBench::AtSavedPoint => Some(300),
        ReturnBench::BetweenEndpoints | ReturnBench::BesideDrop => Some(325),
        ReturnBench::TouchesTarget => Some(358),
        ReturnBench::AboveTarget => Some(359),
    };
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    assert_eq!(inputs.network_version, 1_206_370_309, "REL-3.1.2");
    assert!(inputs.leave.is_some());
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let limit = Duration::from_secs(5);

    let start = |restore_location| {
        let mut config = Server::resolve_config(&inputs.config);
        config.network.checkpoint_location_correction = restore_location;
        config.network.checkpoint_saved_locations = restore_location;
        if from_default {
            config.network.spawn.points.clear();
        }
        if let Some(z) = bench_z {
            add_fixed_bench(&mut config);
            config.network.shared_objects[0].position_cm = match bench {
                ReturnBench::FromDefault => [750, 0, z],
                ReturnBench::BesideDrop => [1770, -2000, z],
                _ => [1750, -2000, z],
            };
        }
        Server::start_config(config, None, SnapshotMode::Durable)
    };
    let mut server = start(true);
    assert!(!server.reopened);
    assert_eq!(server.sessions().hosted_welcome_map_matches, Some(0));
    let data_dir = server.config.data_dir.clone();
    let fresh = server.initial_vitals.unwrap();
    let mut client = enter(&mut server, &inputs, limit);
    client.seen.assert_hosted_map();
    assert_eq!(server.sessions().hosted_welcome_map_matches, Some(1));
    let blocked_drop = matches!(
        bench,
        ReturnBench::BetweenEndpoints | ReturnBench::TouchesTarget | ReturnBench::FromDefault
    );
    assert_eq!(client.seen.pawn_location.unwrap().decode(), opening);
    let mut location = opening;
    let mut timestamp = 10.0;
    for step in 1..=15 {
        location[0] += WALK_STEP_CM;
        timestamp += MOVE_SECONDS;
        client.exchange(
            &mut server,
            &[authored_move(
                timestamp,
                location,
                Some(MOVEMENT_MODE_WALKING),
            )],
        );
        if blocked_drop && step == 14 {
            // Save a usable point before walking under the bench.
            client.until(&mut server, limit, "walk before the bench", |seen, _| {
                seen.acks().last() == Some(&timestamp)
            });
            server
                .app
                .world_mut()
                .resource_scope(|world, mut lab: bevy::prelude::Mut<PeerLab>| {
                    lab.flush_saved_locations(world)
                });
            assert_eq!(
                server.stored(key).unwrap().checkpoint.location_cm,
                location.map(f64::from)
            );
        }
    }
    client.until(
        &mut server,
        limit,
        "accepted move and consumption",
        |seen, server| {
            let current = server.stored(key).unwrap().checkpoint.vitals;
            seen.acks().last() == Some(&timestamp)
                && current.food < fresh.food
                && current.water < fresh.water
        },
    );

    let mut last_clear = location;
    if matches!(bench, ReturnBench::AtSavedPoint) {
        last_clear[0] -= WALK_STEP_CM;
        let moves = &server.lab().peers[&client.address].pawn_moves;
        assert_eq!(moves.location.unwrap().0, last_clear.map(f64::from));
        assert_eq!(moves.counts.positions_accepted, 14);
        assert_eq!(moves.counts.positions_rejected, 1);
    } else if blocked_drop {
        // The last walk is valid, but reopening there would cross the bench.
        let moves = &server.lab().peers[&client.address].pawn_moves;
        assert_eq!(moves.location.unwrap().0, location.map(f64::from));
        assert_eq!(moves.counts.positions_accepted, 15);
        assert_eq!(moves.counts.positions_rejected, 0);
        last_clear[0] -= WALK_STEP_CM;
    }
    let before_shutdown = server.stored(key).unwrap();
    let stopped = server.shutdown();
    drop(client);
    assert_eq!(stopped.save_failures, 0);
    assert!(stopped.commits > 0);
    assert_eq!(stopped.record["sessions"]["closed_by_shutdown"], 1);
    assert_eq!(stopped.record["sessions"]["welcomes_sent"], 1);
    assert_eq!(stopped.record["sessions"]["hosted_welcome_map_matches"], 1);
    assert_eq!(stopped.record["sessions"]["io_errors"], 0);
    assert!(!stopped.record.to_string().contains(HOSTED_MAP_URL));
    assert_eq!(
        stopped.players.written_under().unwrap().build_id,
        27_490_109
    );
    assert_eq!(stopped.players.len(), 1);
    let saved = stopped.players.projection(key).unwrap();
    assert_eq!(saved.player_id, before_shutdown.player_id);
    assert_eq!(saved.checkpoint.vitals, before_shutdown.checkpoint.vitals);
    assert_eq!(saved.checkpoint.location_cm, last_clear.map(f64::from));
    assert!(saved.revision > 1);
    if blocked_drop {
        assert_eq!(saved, before_shutdown);
        assert!(
            stopped.record["sessions"]["checkpoint_saved_locations"]["refused"]
                .as_u64()
                .unwrap()
                > 0
        );
    }

    let mut server = start(true);
    assert!(server.reopened);
    assert_eq!(server.registry().snapshot(), stopped.players);
    assert_eq!(server.stored(key), Some(saved));
    assert_eq!(server.sessions().hosted_welcome_map_matches, Some(0));
    assert_eq!(
        server.sessions().checkpoint_returns_blocked,
        bench_z.map(|_| 0)
    );
    let request_correction = |server: &mut Server, client: &mut StockClient, point: [f32; 3]| {
        let target = [point[0], point[1], point[2] + CLEARANCE_CM];
        client.exchange(
            server,
            &[authored_move(50.0, opening, Some(MOVEMENT_MODE_WALKING))],
        );
        client.until(server, limit, "return location correction", |seen, _| {
            !seen.responses.is_empty()
        });
        let [MoveResponse::Correction(correction)] = client.seen.responses.as_slice() else {
            panic!("the first move must receive a single correction");
        };
        assert_eq!(correction.timestamp, 50.0);
        assert_eq!(correction.location, target);
        target
    };
    if blocked_drop || matches!(bench, ReturnBench::AtSavedPoint) {
        // Seed an obstructed historical checkpoint only after proving that
        // an ordinary shutdown and restart retained the usable position.
        if blocked_drop {
            // A pending relocation holds the frozen release. Answer it
            // after receiving the character record, before unfreezing.
            let mut returning = StockClient::connect(&mut server, &inputs, ACCOUNT, true);
            returning.until(
                &mut server,
                limit,
                "returning character record",
                |seen, _| seen.own_record_packet.is_some(),
            );
            assert_entry_order(&returning.seen);
            assert_eq!(server.sessions().checkpoint_relocation.unwrap().pending, 1);
            assert_eq!(server.sessions().checkpoint_returns_blocked, Some(0));
            request_correction(&mut server, &mut returning, last_clear);
            returning.exchange(
                &mut server,
                &[authored_move(50.1, last_clear, Some(MOVEMENT_MODE_FALLING))],
            );
            returning.until(
                &mut server,
                limit,
                "landing at the retained position",
                |seen, server| {
                    seen.released && server.sessions().checkpoint_relocation.unwrap().applied == 1
                },
            );
            assert!(returning.seen.position("record") < returning.seen.position("frozen release"));
            assert_eq!(
                server.lab().peers[&returning.address]
                    .pawn_moves
                    .location
                    .unwrap()
                    .0,
                last_clear.map(f64::from)
            );
            let accepted = server.shutdown();
            drop(returning);
            assert_eq!(accepted.save_failures, 0);
            server = start(true);
            assert!(server.reopened);
            assert_eq!(server.registry().snapshot(), accepted.players);
        }
        let retained = server.stored(key).unwrap();
        assert_eq!(
            retained.checkpoint.location_cm,
            saved.checkpoint.location_cm
        );
        let mut checkpoint = retained.checkpoint;
        checkpoint.location_cm = location.map(f64::from);
        let saved = server
            .app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .edit(key, retained.revision, checkpoint)
            .unwrap();
        let seeded = server.shutdown();
        assert_eq!(seeded.save_failures, 0);
        server = start(true);
        assert!(server.reopened);
        assert_eq!(server.registry().snapshot(), seeded.players);
        assert_eq!(server.stored(key), Some(saved));
        let before_return = server.registry().snapshot();
        let epoch = server.lab().next_checkpoint_epoch;
        let mut returning = StockClient::connect(&mut server, &inputs, ACCOUNT, true);
        let address = returning.address;
        returning.until(&mut server, limit, "the return decision", |seen, server| {
            seen.own_record_packet.is_some() || !server.lab().peers.contains_key(&address)
        });
        let sessions = server.sessions();
        assert_eq!(sessions.profile_players_failed, 1);
        assert!(!server.lab().peers.contains_key(&address));
        assert_eq!(server.lab().next_checkpoint_epoch, epoch);
        assert!(server.registry().active_epochs().is_empty());
        assert_eq!(sessions.checkpoint_relocation.unwrap().started, 0);
        assert!(returning.seen.own_record_packet.is_none());
        assert!(returning.seen.responses.is_empty());
        assert_eq!(server.registry().snapshot(), before_return);
        let after = server.shutdown();
        assert_eq!(after.save_failures, 0);
        assert_eq!(after.players, before_return);
        assert_eq!(after.record["sessions"]["checkpoint_returns_blocked"], 1);
        drop(returning);

        // A recovery restart keeps the bench and stored position intact.
        // The player can enter and walk from the original opening.
        let mut recovery = start(false);
        assert!(recovery.reopened);
        assert_eq!(recovery.stored(key), Some(saved));
        let mut player = enter(&mut recovery, &inputs, Duration::from_secs(10));
        assert_eq!(player.seen.pawn_location.unwrap().decode(), opening);
        assert_eq!(recovery.sessions().checkpoint_locations_unapplied, Some(1));
        assert_eq!(recovery.sessions().checkpoint_returns_blocked, Some(0));
        let mut step = opening;
        step[0] += WALK_STEP_CM;
        player.exchange(
            &mut recovery,
            &[authored_move(20.0, step, Some(MOVEMENT_MODE_WALKING))],
        );
        player.until(&mut recovery, limit, "recovery walk ACK", |seen, _| {
            seen.acks().last() == Some(&20.0)
        });
        assert!(
            recovery
                .lab()
                .occupied_spans()
                .eq([VerticalSpan::point(step.map(f64::from))])
        );
        let recovered = recovery.shutdown();
        assert_eq!(recovered.save_failures, 0);
        assert_eq!(
            recovered
                .players
                .projection(key)
                .unwrap()
                .checkpoint
                .location_cm,
            saved.checkpoint.location_cm
        );
        return;
    }
    let mut client = enter(&mut server, &inputs, Duration::from_secs(10));
    client.seen.assert_hosted_map();
    assert_eq!(server.sessions().hosted_welcome_map_matches, Some(1));
    assert_eq!(server.registry().snapshot().len(), 1);
    assert_eq!(server.stored(key).unwrap().player_id, saved.player_id);
    assert!(server.sessions().controller_leave.is_none());
    assert_eq!(server.sessions().checkpoint_relocation.unwrap().pending, 1);
    let update = client
        .seen
        .pawn_updates_before_record()
        .first()
        .expect("checkpoint vitals must precede the returning record");
    assert_eq!(
        vitals_update(
            server.lab(),
            update,
            client.seen.pawn_character_state.unwrap()
        ),
        with_alive(saved.checkpoint.vitals)
    );

    let target = request_correction(&mut server, &mut client, location);

    let held = server.sessions().checkpoint_relocation.unwrap().moves_held;
    let above = matches!(bench, ReturnBench::AboveTarget);
    let refused = if above {
        // Within tolerance, but exactly on the lower face of the bench.
        authored_move(
            50.1,
            [target[0], target[1], target[2] + 1.],
            Some(MOVEMENT_MODE_FALLING),
        )
    } else {
        authored_move(
            50.1,
            [SPAWN[0] + 20.0, SPAWN[1], SPAWN[2]],
            Some(MOVEMENT_MODE_WALKING),
        )
    };
    client.exchange(&mut server, &[refused]);
    assert_eq!(
        server.stored(key).unwrap().checkpoint.location_cm,
        saved.checkpoint.location_cm
    );
    assert_eq!(
        server.sessions().checkpoint_relocation.unwrap().moves_held,
        held + 1
    );
    assert!(client.seen.acks().is_empty());

    if above {
        // A clear reply beyond the bench is still within tolerance.
        // Check the segment from the sent correction to this reply.
        let beyond = [target[0], target[1], target[2] + 20.];
        client.exchange(
            &mut server,
            &[authored_move(50.15, beyond, Some(MOVEMENT_MODE_FALLING))],
        );
        let relocation = server.sessions().checkpoint_relocation.unwrap();
        assert_eq!((relocation.pending, relocation.landings_blocked), (1, 2));
        assert_eq!(relocation.moves_held, held + 2);
        assert!(client.seen.acks().is_empty());
    }

    let mut landing = target;
    let beside = matches!(bench, ReturnBench::BesideDrop);
    if above {
        // Same distance from the target as the blocked report, on the clear side.
        landing[2] -= 1.;
    } else if beside {
        landing[0] += 20.;
    }
    let mut reports = vec![authored_move(50.2, landing, Some(MOVEMENT_MODE_FALLING))];
    if beside {
        // A valid reply above the bench followed by a fall through it.
        // Both endpoints clear. Only the second report is an ordinary move.
        reports.push(authored_move(
            50.25,
            [landing[0], landing[1], location[2]],
            Some(MOVEMENT_MODE_FALLING),
        ));
    }
    client.exchange(&mut server, &reports);
    if beside {
        client.until(&mut server, limit, "fall receipt", |seen, _| {
            seen.acks().last() == Some(&50.25)
        });
        let moves = &server.lab().peers[&client.address].pawn_moves;
        assert_eq!(moves.counts.positions_rejected, 1);
        assert_eq!(moves.remaining_slack_cm, None);
    }
    let relocation = server.sessions().checkpoint_relocation.unwrap();
    assert_eq!((relocation.applied, relocation.pending), (1, 0));
    assert_eq!(relocation.landings_blocked, if above { 2 } else { 0 });
    assert!(
        server
            .lab()
            .occupied_spans()
            .eq([VerticalSpan::point(landing.map(f64::from))])
    );
    let mut later = landing;
    if !beside {
        later = [target[0] + 100.0, target[1], target[2]];
        client.exchange(
            &mut server,
            &[authored_move(50.3, later, Some(MOVEMENT_MODE_FALLING))],
        );
        client.until(
            &mut server,
            limit,
            "post-correction move acknowledgement",
            |seen, _| seen.acks().last() == Some(&50.3),
        );
    }
    let relocation = server.sessions().checkpoint_relocation.unwrap();
    assert_eq!(
        (relocation.started, relocation.applied, relocation.failed),
        (1, 1, 0)
    );
    assert_eq!(relocation.corrections_sent, 1);

    let stopped = server.shutdown();
    assert_eq!(stopped.save_failures, 0);
    assert!(stopped.commits > 0);
    let replaced = stopped.players.projection(key).unwrap();
    assert_eq!(replaced.player_id, saved.player_id);
    assert!(replaced.revision > saved.revision);
    assert_eq!(replaced.checkpoint.location_cm, later.map(f64::from));
    let store = SnapshotStore::open_existing(&data_dir).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert!(!loaded.recovered_previous);
    let mut players = loaded.snapshot.native_players.unwrap();
    let release = stopped.players.written_under().unwrap();
    assert_eq!(players.written_under(), Some(release));
    players.open(stopped.players.context(), release).unwrap();
    assert_eq!(players.len(), 1);
    assert_eq!(players.projection(key), Some(replaced));
}

fn expected_bag(water: i32) -> (Vec<BTreeMap<u32, RepValue>>, i32) {
    let mut slots = bag_literal(water);
    if water == 0 {
        slots[0] = slot_properties(&InventorySlot::empty(1, 0));
    }
    (slots, water * WATER_ITEM_WEIGHT + RATION_ITEM_WEIGHT)
}

fn consume_water(server: &mut Server, key: PlayerKey, epoch: u64, player_id: u64, amount: u32) {
    let held = revisions(&server.app, player_id);
    let consume = PlayerInventoryRequestV1 {
        player_id,
        expected_player_revision: held.expected_player_revision,
        expected_bag_revision: held.expected_bag_revision,
        action: PlayerInventoryActionV1::Consume {
            source: endpoint(&server.app, player_id, "bag", 0),
            amount,
        },
    };
    assert_eq!(
        apply_player_inventory_action(server.app.world_mut(), key, epoch, &consume).unwrap(),
        InventoryActionOutcomeV1::Applied
    );
}

#[test]
fn current_release_detached_controller_recovers_the_walk_and_both_sides_of_a_transfer() {
    use crate::{
        native_player_inventory::PlayerInventoryTransferRequestV1,
        native_player_runtime::apply_player_inventory_transfer,
    };

    let inputs = Inputs::new(true);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.remote_player_pawns = true;
    config.network.player_inventory_transfers = true;
    config.network.player_consumption = None;
    config.autosave_seconds = 3600;
    let start = || Server::start_config(config.clone(), None, SnapshotMode::Durable);
    let mut server = start();
    let accounts = [ACCOUNT, ACCOUNT + 1];
    let [sender, recipient] = accounts.map(|account| PlayerKey::new(account, SLOT).unwrap());
    let [mut first, mut second] = join_both(&mut server, &inputs, accounts, [0, 1]);
    let [a, b] = [first.address, second.address]
        .map(|address| server.lab().peers[&address].checkpoint_epoch.unwrap());
    let [source, target] = [sender, recipient].map(|key| server.stored(key).unwrap().player_id);
    consume_water(&mut server, recipient, b, target, 3);
    let request = PlayerInventoryTransferRequestV1 {
        source: endpoint(&server.app, source, "bag", 0),
        destination: slot_endpoint(&server.app, target, "bag", 0),
        amount: 1,
        source_cas: revisions(&server.app, source),
        destination_cas: revisions(&server.app, target),
    };
    apply_player_inventory_transfer(server.app.world_mut(), sender, a, recipient, b, &request)
        .unwrap();
    let bags = server.registry().inventory_snapshot();
    let at = [SPAWN[0] + WALK_STEP_CM, SPAWN[1], SPAWN[2]];
    first.exchange(
        &mut server,
        &[authored_move(10., at, Some(MOVEMENT_MODE_WALKING))],
    );

    // The next loop receives the close before it polls the writer's result.
    let blocked = server.config.data_dir.join("manifest.json");
    std::fs::create_dir(&blocked).unwrap();
    first.queue_leave(LeaveProspectSessionType::Quit);
    first.exchange(&mut server, &[]);
    let frozen = server.stored(sender).unwrap();
    assert_eq!(frozen.checkpoint.location_cm, at.map(f64::from));
    assert_eq!(server.save_submissions, 1);
    first.queue_close();
    first.exchange(&mut server, &[]);
    assert_eq!(server.registry().active_epochs(), [b]);
    let limit = Duration::from_secs(5);
    second.until(&mut server, limit, "the failed leave save", |_, server| {
        server.save_failures == 1
    });
    assert_eq!(server.registry().leave_counts().failed, 1);
    assert!(first.seen.completions.is_empty());
    std::fs::remove_dir(blocked).unwrap();

    // Make the periodic save due for just one step, inside the prompt retry delay.
    server.config.autosave_seconds = 0;
    second.exchange(&mut server, &[]);
    server.config.autosave_seconds = config.autosave_seconds;
    assert_eq!(server.save_submissions, 2);
    second.until(
        &mut server,
        limit,
        "the next periodic commit",
        |_, server| server.commits == 1,
    );
    second.exchange(&mut server, &[]);
    assert_eq!(server.registry().leave_counts().detached_settled, 1);
    let returned = rejoin_at(&mut server, &inputs, at, limit);
    let peer = &server.lab().peers[&returned.address];
    assert_eq!(peer.checkpoint_projection, Some(frozen));
    assert_eq!(
        projected_bag(
            server.lab(),
            peer.connection_id.unwrap(),
            returned.seen.pawn_updates_before_record()
        ),
        expected_bag(2)
    );
    assert_eq!(server.registry().inventory_snapshot(), bags);
    // Reopen the recovery generation itself without a shutdown save.
    let receipt = server.registry().leave_counts().last_durable.unwrap();
    drop(server);
    wait_for_store_unlock(&config.data_dir);
    let loaded = SnapshotStore::open_existing(&config.data_dir)
        .unwrap()
        .load_current()
        .unwrap();
    assert_eq!(loaded.selected_generation, receipt.generation);
    assert_eq!(loaded.snapshot.player_inventory, bags);
    // Startup resolves the stored growth row by name against the current catalog.
    let server = start();
    assert!(server.reopened);
    assert_eq!(server.stored(sender), Some(frozen));
    assert_eq!(server.registry().inventory_snapshot(), bags);
    server.shutdown();
}

/// Two accounts share a character slot. A server-side transfer changes
/// both bags while the players see each other. Each should see its own
/// contents again before its record on a reverse-order rejoin.
#[test]
fn current_release_restores_both_sides_of_a_live_bag_transfer() {
    use crate::{
        native_inventory::ItemTotalV1, native_player_inventory::PlayerInventoryTransferRequestV1,
        native_player_runtime::apply_player_inventory_transfer,
    };

    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(true, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.remote_player_pawns = true;
    config.network.player_inventory_transfers = true;
    config.network.authored_controller_leave = true;
    let data_dir = config.data_dir.clone();
    let accounts = [ACCOUNT, ACCOUNT + 1];
    let keys = accounts.map(|account| PlayerKey::new(account, SLOT).unwrap());
    let projection = |server: &Server, player: &StockClient, updates: &[Payload]| {
        let peer = &server.lab().peers[&player.address];
        projected_bag(server.lab(), peer.connection_id.unwrap(), updates)
    };

    let mut previous = None;
    let mut initial_ids = None;
    let mut expected = [expected_bag(3), expected_bag(3)];
    for order in [[0, 1], [1, 0]] {
        let returning = previous.is_some();
        let mut server = Server::start_config(config.clone(), None, SnapshotMode::Durable);
        assert_eq!(server.reopened, returning);
        if returning {
            assert_eq!(server.registry().inventory_snapshot(), previous);
        }
        let mut players = join_both(&mut server, &inputs, accounts, order);
        let ids = keys.map(|key| server.stored(key).unwrap().player_id);
        assert_eq!(ids, *initial_ids.get_or_insert(ids));
        for (i, player) in players.iter().enumerate() {
            let peer = &server.lab().peers[&player.address];
            assert_eq!(peer.checkpoint_projection.unwrap().player_id, ids[i]);
            let initial = player.seen.pawn_updates_before_record();
            assert_eq!(projection(&server, player, initial), expected[i]);
            let other = pawn_open_of(player, &players[1 - i]);
            let body =
                read_actor_bunch_body(&mut other.payload.reader(), true, &player.codec.actor)
                    .unwrap();
            assert_no_private_subobjects(&body.blocks);
        }
        let epochs = players.each_ref().map(|player| {
            server.lab().peers[&player.address]
                .checkpoint_epoch
                .unwrap()
        });

        // Empty the recipient's water slot. First send one unit, then on
        // rejoin consume it and send the remaining stack into the same slot.
        consume_water(
            &mut server,
            keys[1],
            epochs[1],
            ids[1],
            if returning { 1 } else { 3 },
        );
        let transfer = |server: &mut Server| {
            let request = PlayerInventoryTransferRequestV1 {
                source: endpoint(&server.app, ids[0], "bag", 0),
                destination: slot_endpoint(&server.app, ids[1], "bag", 0),
                amount: if returning { 2 } else { 1 },
                source_cas: revisions(&server.app, ids[0]),
                destination_cas: revisions(&server.app, ids[1]),
            };
            apply_player_inventory_transfer(
                server.app.world_mut(),
                keys[0],
                epochs[0],
                keys[1],
                epochs[1],
                &request,
            )
        };
        if !returning {
            let before = server.registry().inventory_snapshot();
            players[0].queue_leave(LeaveProspectSessionType::Quit);
            players[0].exchange(&mut server, &[]);
            assert!(server.registry().is_leaving(epochs[0]));
            assert_eq!(
                transfer(&mut server).unwrap_err().to_string(),
                "player inventory authority refused"
            );
            assert_eq!(server.registry().inventory_snapshot(), before);
            players[0].queue_leave_request(ControllerLeaveRequest::Cancel);
            players[0].exchange(&mut server, &[]);
            assert!(server.registry().is_activated(epochs[0]));
            assert_eq!(server.registry().inventory_snapshot(), before);
        }
        transfer(&mut server).unwrap();
        let inventory = server.registry().inventory_snapshot().unwrap();
        let section = inventory.as_v2().unwrap();
        let [sender, recipient] = ids.map(|id| section.bag(id).unwrap());
        let water = |count| ItemTotalV1 {
            item: "water".into(),
            count,
        };
        assert_eq!(sender.sent, [water(if returning { 3 } else { 1 })]);
        assert_eq!(recipient.received, sender.sent);
        assert_eq!(recipient.consumed, [water(if returning { 4 } else { 3 })]);
        assert!(
            sender.received.is_empty() && sender.consumed.is_empty() && recipient.sent.is_empty()
        );

        expected = if returning {
            [expected_bag(0), expected_bag(2)]
        } else {
            [expected_bag(2), expected_bag(1)]
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !players.iter().enumerate().all(|(i, player)| {
            projection(&server, player, &player.seen.pawn_updates) == expected[i]
        }) {
            assert!(Instant::now() < deadline, "waiting for both changed bags");
            for player in &mut players {
                player.exchange(&mut server, &[]);
            }
        }
        assert_eq!(server.shutdown().save_failures, 0);
        let store = SnapshotStore::open_existing(&data_dir).unwrap();
        let saved = store.load_current().unwrap().snapshot;
        previous = Some(inventory);
        assert_eq!(saved.player_inventory, previous);
    }
}

const CART_ARCHETYPE: &str = "Default__WorkshopCart_C";
const BENCH_ARCHETYPE: &str = "Default__WorkshopBench_C";

/// Identify each object from this client's received exports. An update must
/// arrive on the channel opened for that object, independently on each peer.
fn sees_shared_object(
    player: &StockClient,
    archetype: &str,
    location: [f32; 3],
    opening: bool,
) -> bool {
    use crate::experimental::{
        rep_layout::{MovementLevel, RotationLevel, actor_rep_layout},
        session_open::resting_movement,
    };
    let codec = &player.codec;
    let others = &player.seen.others;
    let Some(open) = others.iter().find(|bunch| {
        if !bunch.open {
            return false;
        }
        let spawn = read_spawn(&mut bunch.payload.reader(), &codec.actor).unwrap();
        spawn.dynamic.is_some_and(|spawn| {
            player
                .tracker
                .package_map()
                .resolve_path(spawn.archetype.guid)
                == Some(archetype)
        })
    }) else {
        return false;
    };
    let bunch = if opening {
        open
    } else {
        let Some(update) = others
            .iter()
            .rev()
            .find(|bunch| bunch.channel_index == open.channel_index && !bunch.reliable)
        else {
            return false;
        };
        assert!(!update.open && !update.close);
        update
    };
    let body = read_actor_bunch_body(&mut bunch.payload.reader(), opening, &codec.actor).unwrap();
    if opening {
        let spawn = body.spawn.unwrap().dynamic.unwrap();
        assert_eq!(
            spawn.location,
            Some(quantize_spawn_vector(location).unwrap())
        );
    }
    let [block] = body.blocks.as_slice() else {
        panic!("one shared actor block");
    };
    assert_eq!(block.target, BlockTarget::Actor);
    let layout = actor_rep_layout(
        MovementLevel::Whole,
        MovementLevel::Whole,
        RotationLevel::Bytes,
    );
    let values = parse_rep_properties(&block.payload, &layout, codec).unwrap();
    let movement = values
        .entries
        .iter()
        .find(|entry| entry.handle == 6)
        .unwrap();
    assert_eq!(
        movement.value,
        RepValue::Movement(resting_movement(location).unwrap())
    );
    true
}

fn add_fixed_bench(config: &mut ServerConfig) {
    config
        .network
        .shared_objects
        .push(crate::config::SharedObjectConfig {
            door: None,
            id: 44,
            position_cm: [1000, -1940, 300],
            archetype: BENCH_ARCHETYPE.into(),
            package: "/Authored/WorkshopBench".into(),
            checksum: 44,
            movable: false,
        });
    config
        .network
        .shared_object_bounds
        .push(crate::config::SharedObjectBounds {
            id: 44,
            half_extents_cm: [8, 12, 8],
        });
}

#[test]
fn current_release_checks_the_cart_against_encoded_opening_tenths() {
    use crate::network::shared_objects::{ObjectMotion, check_bounds};
    use crate::simulation::{DomainId, Position};

    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.spawn.points[0].x = -0.3;
    config.network.spawn.points[0].y = 262_143.91;
    let mut server = Server::start_config(config, None, SnapshotMode::InMemory);
    let client = enter(&mut server, &inputs, Duration::from_secs(5));
    let packed = client.seen.pawn_location.unwrap();
    let SpawnVector::Quantized { bits, components } = packed else {
        panic!("expected quantized opening");
    };
    let bias = 1_i64 << (bits + 1);
    assert_eq!(
        components.map(|c| i64::from(c) - bias),
        [-3, 2_621_439, 3000]
    );
    assert_eq!(f64::from(packed.decode()[1]), 262_143.906_25);

    // At t = 0.1 the cart's upper left corner meets (-0.3, 262143.9).
    // Both the raw and decoded f32 openings lie just above the path.
    let sweep = |y| {
        check_bounds(
            &[crate::config::SharedObjectBounds {
                id: 42,
                half_extents_cm: [1; 3],
            }],
            &[Position([7., y, 300.])],
            &[],
            None,
            Some(ObjectMotion {
                id: DomainId(42),
                start: Position([0., 262_142., 300.]),
                player_cm: [30., 262_143., 300.],
                occupants: &mut server.lab().occupied_spans(),
            }),
        )
    };
    assert!(sweep(262_151.).is_err());
    sweep(262_150.).unwrap();
    network::teardown(server.app.world_mut());
}

#[test]
fn current_release_checks_the_first_walk_from_each_opening_position() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let limit = Duration::from_secs(5);
    // Each of the three opening positions can touch a box on the way
    // to just one of the two endpoints. Check all six combinations.
    for (opening, packed_x, bench, end) in [
        // The encoded tenths cross the corner. Both f32 starts clear.
        (
            Some([-0.3, 262_143.91]),
            -0.3,
            [8, 262_132, 300],
            [31., 262_154., 300.],
        ),
        // Only the encoded tenths to reported hundredths touch (0, 32).
        (Some([-3.03125, 31.7]), -3., [8, 20, 300], [2., 32.2, 300.]),
        // Encoded tenths to simulation endpoint only.
        (
            Some([-40.03125, 999.7]),
            -40.,
            [8, 988, 300],
            [21.33, 1000.16, 300.],
        ),
        // Decoded opening to reported endpoint only.
        (
            Some([-50.03125, 1999.1]),
            -50.,
            [8, 1988, 300],
            [51.11, 2000.92, 300.],
        ),
        // Only the decoded opening to the f32 endpoint cuts this corner.
        (
            Some([989.875, 1995.6]),
            989.9,
            [1008, 1988, 300],
            [1014.53, 2006.33, 300.],
        ),
        // Exact hundredths touch (0, 32). Unwidened f64 and f32 miss.
        (Some([-3., 29.]), -3., [8, 20, 300], [0.02, 32.02, 300.]),
        // Raw opening to simulation endpoint only.
        (
            Some([1008.0625, -2000.]),
            10_081.0_f32 * 0.1,
            [1000, -1940, 300],
            [1007.97, -1893.43, 300.],
        ),
        // Raw opening to reported endpoint only.
        (
            Some([-0.375, -2.8125]),
            -0.4,
            [8, -12, 300],
            [0.04, 0.30, 300.],
        ),
        (None, 0., [0, 60, 0], [0., 100., 0.]),
    ] {
        let inputs = Inputs::with_release(false, None, &release, &[]);
        let mut config = Server::resolve_config(&inputs.config);
        add_fixed_bench(&mut config);
        config.network.shared_objects[0].position_cm = bench;
        if let Some([x, y]) = opening {
            config.network.spawn.points[0].x = x;
            config.network.spawn.points[0].y = y;
        } else {
            config.network.spawn.points.clear();
        }
        let mut server = Server::start_config(config, None, SnapshotMode::InMemory);
        let mut client = enter(&mut server, &inputs, limit);
        let [x, y, z] = client.seen.pawn_location.unwrap().decode();
        assert_eq!(x, packed_x);
        client.exchange(
            &mut server,
            &[authored_move(10., end, Some(MOVEMENT_MODE_WALKING))],
        );
        client.until(
            &mut server,
            limit,
            "blocked first walk receipt",
            |seen, _| seen.acks().last() == Some(&10.),
        );
        let moves = &server.lab().peers[&client.address].pawn_moves;
        assert_eq!(moves.placement.is_some(), opening.is_some());
        assert_eq!(
            moves.counts.positions_rejected, 1,
            "first step {opening:?} to {end:?}"
        );
        assert_eq!(moves.counts.positions_accepted, 0);
        assert!(moves.location.is_none());
        assert!(moves.yaw.is_none());
        assert!(moves.remaining_slack_cm.is_none());
        let away = (x - bench[0] as f32).signum();
        let step = [x.floor() + away * 30., y.floor(), z];
        client.exchange(
            &mut server,
            &[authored_move(11., step, Some(MOVEMENT_MODE_WALKING))],
        );
        client.until(&mut server, limit, "clear first walk receipt", |seen, _| {
            seen.acks().last() == Some(&11.)
        });
        let moves = &server.lab().peers[&client.address].pawn_moves;
        assert_eq!(moves.location.unwrap().0, step.map(f64::from));
        assert_eq!(moves.counts.positions_accepted, 1);
        network::teardown(server.app.world_mut());
    }
}

#[test]
fn current_release_requires_placement_and_an_active_player_to_move_objects() {
    use crate::{
        native_player_runtime::{MovableObject, SharedObjectMove, move_shared_object},
        simulation::{DomainId, Position},
    };

    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    for (placed, authoritative) in [(false, true), (true, false), (true, true)] {
        let inputs = Inputs::with_release(false, None, &release, &[]);
        let mut config = Server::resolve_config(&inputs.config);
        config.network.authoritative_movement = authoritative;
        // A declared bench must not take over the host's own movable ID 42.
        add_fixed_bench(&mut config);
        if !placed {
            config.network.spawn.points.clear();
            config.network.shared_objects[0].movable = true;
        }
        let mut server = Server::start_config(config, None, SnapshotMode::InMemory);
        let limit = Duration::from_secs(5);
        let mut client = enter(&mut server, &inputs, limit);
        client.exchange(
            &mut server,
            &[authored_move(10., SPAWN, Some(MOVEMENT_MODE_WALKING))],
        );
        client.until(&mut server, limit, "first move", |seen, _| {
            seen.acks().last() == Some(&10.)
        });
        let peer = &server.lab().peers[&client.address];
        assert_eq!(peer.pawn_moves.placement.is_some(), placed);
        assert_eq!(peer.pawn_moves.location.unwrap().0, SPAWN.map(f64::from));
        assert!(peer.pawn_moves.saves_location);
        let epoch = peer.checkpoint_epoch.unwrap();
        let player = server.registry().projection(epoch).unwrap();
        let [x, y, z] = SPAWN;
        let request = SharedObjectMove {
            player_id: player.player_id,
            object: DomainId(42),
            expected: Position(SPAWN),
            destination: Position([x + 1., y, z]),
        };
        if !placed {
            // A default opening grants no reach. Exercise the return policy
            // directly as a legacy obstruction is removed in two steps.
            block_default_opening(&mut server);
            let world = server.app.world_mut();
            let bench =
                network::shared_objects::resolve(world, &server.config.network).unwrap()[0].0;
            let mut step = |x| {
                let motion = SharedObjectMove {
                    object: DomainId(44),
                    expected: *world.get::<Position>(bench).unwrap(),
                    destination: Position([x, 0., 0.]),
                    ..request
                };
                let clear = world
                    .resource::<PeerLab>()
                    .preserves_player_returns(world, &motion);
                if clear {
                    world.entity_mut(bench).insert(motion.destination);
                }
                clear
            };
            assert!(step(8.)); // Still touching the opening.
            assert!(step(9.));
            assert!(!step(8.));
        }
        let world = server.app.world_mut();
        world.spawn((request.object, request.expected, MovableObject));
        let refused = |world: &mut bevy::prelude::World, request: &SharedObjectMove| {
            let before = capture(world).unwrap();
            assert!(move_shared_object(world, key, epoch, request).is_err());
            assert_eq!(capture(world).unwrap(), before);
        };
        if !placed || !authoritative {
            refused(world, &request);
            continue;
        }
        let mut dead = player.checkpoint;
        dead.vitals.health = 0;
        let dead = world
            .resource_mut::<PlayerRegistry>()
            .edit(key, player.revision, dead)
            .unwrap();
        refused(world, &request);
        let alive = world
            .resource_mut::<PlayerRegistry>()
            .edit(key, dead.revision, player.checkpoint)
            .unwrap();
        move_shared_object(world, key, epoch, &request).unwrap();
        world
            .resource_mut::<PlayerRegistry>()
            .request_leave(key, epoch, alive.revision, Instant::now(), limit)
            .unwrap();
        let back = SharedObjectMove {
            expected: request.destination,
            destination: request.expected,
            ..request
        };
        refused(world, &back);
    }
}

fn prepare_object_session(
    config: &ServerConfig,
) -> (network::PreparedSession, Option<network::PreparedPlayers>) {
    config.validate().unwrap();
    let (session, players) = network::prepare_run_in_data_dir(
        &config.network,
        network::peer_lab_config(&config.network),
        config.tick_hz,
        &config.data_dir,
    )
    .unwrap();
    let mut session = session.unwrap();
    session.prepare_runtime(config.autosave_seconds).unwrap();
    (session, players)
}

fn prepare_object_host(config: &ServerConfig) -> (network::PreparedSession, App) {
    let (mut host, players) = prepare_object_session(config);
    let snapshot = network::fresh_configured_snapshot(players.as_ref(), &config.network).unwrap();
    let mut app = build_app(config, &snapshot).unwrap();
    network::install_player_registry(app.world_mut(), players.as_ref(), &config.network).unwrap();
    host.prepare_app(&mut app).unwrap();
    (host, app)
}

#[test]
fn plain_bind_rejects_swapped_shared_objects_and_pinned_labs() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    add_fixed_bench(&mut config);
    let mut unbounded = config.clone();
    unbounded.network.shared_object_bounds.clear();
    let plain = crate::config::NetworkConfig {
        enabled: true,
        port: 0,
        ..Default::default()
    };
    let outcomes = [(&unbounded, false), (&config, true)].map(|(source, lab_only)| {
        let mut host = network::prepare_session(&plain, network::peer_lab_config(&plain))
            .unwrap()
            .unwrap();
        let (mut donor, _) = prepare_object_session(source);
        if lab_only {
            std::mem::swap(&mut host.session_mut().lab, &mut donor.session_mut().lab);
        } else {
            std::mem::swap(host.session_mut(), donor.session_mut());
        }
        host.bind().err().map(|error| error.to_string())
    });
    assert_eq!(
        outcomes,
        [
            Some("shared objects or bounds changed after preparation".into()),
            Some("pinned lab requires shared object bounds".into()),
        ]
    );
}

#[test]
fn shared_object_session_and_app_pin_the_same_player_body() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    add_fixed_bench(&mut config);
    let body = crate::config::PlayerBody {
        half_width_cm: 34,
        below_actor_cm: 90,
        above_actor_cm: 90,
        step_height_cm: None,
    };
    config.network.player_body = Some(body);
    for replacement in [
        None,
        Some(crate::config::PlayerBody {
            above_actor_cm: 91,
            ..body
        }),
    ] {
        let (mut host, mut app) = prepare_object_host(&config);
        let mut changed = config.clone();
        changed.network.player_body = replacement;
        let (mut donor, _) = prepare_object_session(&changed);
        assert_eq!(
            donor.prepare_app(&mut app).unwrap_err().to_string(),
            "network.player_body differs from capture configuration"
        );
        std::mem::swap(host.session_mut(), donor.session_mut());
        let error = host
            .bind_hosted::<()>(|| anyhow::bail!("backend callback reached"))
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "network.player_body changed after preparation"
        );
    }
}

#[test]
fn shared_object_bind_checks_return_settings_after_a_swap() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    add_fixed_bench(&mut config);
    config.network.checkpoint_location_correction = false;
    config.network.authoritative_movement = true;
    let cases = [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ];
    let outcomes = cases.map(|(early, correction, refused)| {
        let (mut host, _app) = prepare_object_host(&config);
        let mut changed = config.clone();
        changed.network.checkpoint_pawn_before_identity = early;
        changed.network.checkpoint_location_correction = correction;
        changed.network.refused_walk_correction = refused;
        let (mut donor, _) = prepare_object_session(&changed);
        std::mem::swap(host.session_mut(), donor.session_mut());
        host.bind_hosted::<()>(|| anyhow::bail!("backend callback reached"))
            .err()
            .unwrap()
            .to_string()
    });
    assert_eq!(
        outcomes,
        [
            "network.checkpoint_pawn_before_identity changed after preparation",
            "network.checkpoint_location_correction changed after preparation",
            "network.refused_walk_correction changed after preparation",
        ]
    );

    // At the origin a returning early pawn needs no correction. A different
    // default forces a drop through the bench. Fresh players in either mode
    // also depend on the default when there are no configured points.
    config.network.spawn.points.clear();
    config.network.shared_objects[0].position_cm = [0, 0, 25];
    let defaults = [true, false].map(|early| {
        config.network.checkpoint_pawn_before_identity = early;
        config.network.checkpoint_location_correction = early;
        let (mut host, mut app) = prepare_object_host(&config);
        network::shared_objects::install_for_test(&mut app, &config.network);
        let (mut donor, _) = prepare_object_session(&config);
        let lab = &mut donor.session_mut().lab;
        let returns = |lab: &PeerLab| {
            lab.clears_checkpoint_return(lab.move_policy(Some(app.world())), [0.; 3])
        };
        assert!(returns(lab));
        lab.player_controller_open.as_mut().unwrap().spawn_location = [100., 0., 0.];
        assert_eq!(returns(lab), !early);
        std::mem::swap(&mut host.session_mut().lab, lab);
        host.bind_hosted::<()>(|| anyhow::bail!("backend callback reached"))
            .err()
            .unwrap()
            .to_string()
    });
    assert_eq!(
        defaults,
        ["default spawn location changed after preparation"; 2]
    );
}

#[test]
fn shared_object_bind_and_install_reject_a_pinned_lab_on_an_unbounded_host() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut bounded = Server::resolve_config(&inputs.config);
    add_fixed_bench(&mut bounded);
    let mut config = bounded.clone();
    config.network.shared_object_bounds.clear();
    let swapped = || {
        let (mut host, app) = prepare_object_host(&config);
        let (mut donor, _) = prepare_object_session(&bounded);
        std::mem::swap(&mut host.session_mut().lab, &mut donor.session_mut().lab);
        (host, app)
    };
    let (host, _app) = swapped();
    let hosted = host
        .bind_hosted::<()>(|| anyhow::bail!("backend callback reached"))
        .err()
        .unwrap();
    let (host, _app) = swapped();
    let (client, _backend) = AuthClient::test_bridge(8);
    let address = SocketAddrV4::new(config.network.bind, config.network.port);
    let authenticated = host
        .bind_authenticated(address, client)
        .err()
        .map(|error| error.to_string());

    // Swapping after binding must still fail before publishing the lab.
    let (host, mut app) = prepare_object_host(&config);
    let (mut bound, _backend) = host.bind_hosted(|| Ok(AuthClient::test_bridge(8))).unwrap();
    let (donor, _donor_app) = prepare_object_host(&bounded);
    drop(bound.lab);
    let (donor, _backend) = donor
        .bind_hosted(|| Ok(AuthClient::test_bridge(8)))
        .unwrap();
    bound.lab = donor.lab;
    let installed = network::install_configured(&mut app, bound, &config.network)
        .err()
        .map(|error| error.to_string());
    assert!(!app.world().contains_resource::<PeerLab>());
    let expected = "pinned lab requires shared object bounds";
    assert_eq!(
        (hosted.to_string(), authenticated, installed),
        (
            expected.into(),
            Some(expected.into()),
            Some(expected.into())
        )
    );
}

#[test]
fn bare_install_rejects_a_pinned_lab_in_an_unbounded_world() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    add_fixed_bench(&mut config);
    let (donor, _app) = prepare_object_host(&config);
    let (donor, _backend) = donor
        .bind_hosted(|| Ok(AuthClient::test_bridge(8)))
        .unwrap();
    let mut app = App::new();
    assert_eq!(
        network::install(&mut app, donor.lab)
            .unwrap_err()
            .to_string(),
        "shared object bounds require install_configured with the same bounds"
    );
    assert!(!app.world().contains_resource::<PeerLab>());
}

#[test]
fn shared_object_bounds_bind_session_and_app_before_installation() {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    add_fixed_bench(&mut config);
    let prepare = prepare_object_session;
    let (mut original, players) = prepare(&config);
    let initial = network::fresh_configured_snapshot(players.as_ref(), &config.network).unwrap();
    let mut app = build_app(&config, &initial).unwrap();
    network::install_player_registry(app.world_mut(), players.as_ref(), &config.network).unwrap();

    // Dropping the configured point would let later cart moves cover it.
    let mut unprotected = config.clone();
    unprotected.network.spawn.points.clear();
    assert!(build_app(&unprotected, &initial).is_err());
    let (mut unprotected_session, _) = prepare(&unprotected);
    assert!(unprotected_session.prepare_app(&mut app).is_err());

    let mut unbounded = config.clone();
    unbounded.network.shared_object_bounds.clear();
    // A whole-session swap can introduce bounds into an unbounded host.
    for (source, expected) in [
        (&unbounded, "backend callback reached"),
        (
            &config,
            "shared objects or bounds changed after preparation",
        ),
    ] {
        let (mut host, _app) = prepare_object_host(&unbounded);
        let (mut donor, _) = prepare(source);
        std::mem::swap(host.session_mut(), donor.session_mut());
        let error = host
            .bind_hosted::<()>(|| anyhow::bail!("backend callback reached"))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), expected);
    }

    // A host can replace just the lab, leaving both declarations intact.
    let (mut replacement, _) = prepare(&unbounded);
    let mut blocked = config.network.spawn.clone();
    blocked.points[0].y = -1940.; // Centre of the bench.
    let lab = &mut replacement.session_mut().lab;
    lab.enable_spawn_points(&blocked).unwrap();
    std::mem::swap(&mut original.session_mut().lab, lab);
    let mismatch = original.prepare_app(&mut app);
    std::mem::swap(&mut original.session_mut().lab, lab);
    assert_eq!(
        mismatch.unwrap_err().to_string(),
        "spawn points differ from shared object clearance configuration"
    );

    // Matching spawn points alone do not establish checkpoint handling.
    let mut legacy = entry_close_config(&inputs);
    legacy.network.player_persistence = None;
    legacy.network.checkpoint_pawn_before_identity = false;
    let (mut legacy, _) = prepare(&legacy);
    let lab = &mut legacy.session_mut().lab;
    lab.enable_spawn_points(&config.network.spawn).unwrap();
    std::mem::swap(&mut original.session_mut().lab, lab);
    let mismatch = original.prepare_app(&mut app);
    std::mem::swap(&mut original.session_mut().lab, lab);
    assert_eq!(
        mismatch.unwrap_err().to_string(),
        "shared object bounds require player checkpoints"
    );
    // Refusal must not pin the rejected lab to the bounded session.
    lab.enable_spawn_points(&blocked).unwrap();
    lab.enable_spawn_points(&config.network.spawn).unwrap();

    let mut changed = config.clone();
    changed.network.shared_object_bounds[0].half_extents_cm[2] += 1;
    let (mut other, _) = prepare(&changed);
    assert_eq!(
        other.prepare_app(&mut app).unwrap_err().to_string(),
        "shared objects or bounds differ from capture configuration"
    );

    // Keep the app and config matched, changing only the prepared session.
    std::mem::swap(original.session_mut(), other.session_mut());
    assert_eq!(
        original.prepare_app(&mut app).unwrap_err().to_string(),
        "shared objects or bounds changed after preparation"
    );
    std::mem::swap(original.session_mut(), other.session_mut());
    // A replacement with checkpoints can use the original points.
    let lab = &mut replacement.session_mut().lab;
    lab.enable_spawn_points(&config.network.spawn).unwrap();
    std::mem::swap(&mut original.session_mut().lab, lab);
    original.prepare_app(&mut app).unwrap();
    let lab = &mut original.session_mut().lab;
    assert!(lab.enable_spawn_points(&blocked).is_err());
    lab.enable_spawn_points(&config.network.spawn).unwrap();

    // A swap after preparation must fail before starting the backend.
    std::mem::swap(lab, &mut legacy.session_mut().lab);
    let error = original
        .bind_hosted::<()>(|| panic!("started backend without player checkpoints"))
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "shared object bounds require player checkpoints"
    );

    // Even a checkpoint lab can change the spawn list after preparation.
    let (mut late, _) = prepare(&config);
    late.prepare_app(&mut app).unwrap();
    unbounded.network.spawn = blocked;
    let (mut donor, _) = prepare(&unbounded);
    std::mem::swap(&mut late.session_mut().lab, &mut donor.session_mut().lab);
    let error = late
        .bind_hosted::<()>(|| anyhow::bail!("backend started with changed spawn points"))
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "spawn points differ from shared object clearance configuration"
    );

    // A whole-session swap can keep the points but change the bounds.
    for (source, expected) in [
        (&config, "backend callback reached"),
        (
            &changed,
            "shared objects or bounds changed after preparation",
        ),
    ] {
        let (mut late, _) = prepare(&config);
        late.prepare_app(&mut app).unwrap();
        let (mut donor, _) = prepare(source);
        // Configured points take precedence over the controller default.
        let lab = &mut donor.session_mut().lab;
        lab.player_controller_open.as_mut().unwrap().spawn_location = [100., 0., 0.];
        std::mem::swap(late.session_mut(), donor.session_mut());
        let error = late
            .bind_hosted::<()>(|| anyhow::bail!("backend callback reached"))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), expected);
    }

    // A bare lab cannot establish the configured object's world binding.
    let bare = PeerLab::bind(0, network::peer_lab_config(&config.network)).unwrap();
    assert_eq!(
        network::install(&mut app, bare).unwrap_err().to_string(),
        "shared object bounds require install_configured with the same bounds"
    );
    assert!(!app.world().contains_resource::<PeerLab>());
}

/// A fixed bench must not gain movement permission across a restart.
fn check_shared_object_permission_pin(
    config: &ServerConfig,
    saved: &crate::simulation::WorldSnapshot,
) {
    use crate::native_players::StoreRefusal;

    let mut changed = config.network.clone();
    changed.shared_objects[1].movable = true;
    let (_, changed_players) = network::prepare_run_in_data_dir(
        &changed,
        network::peer_lab_config(&changed),
        config.tick_hz,
        &config.data_dir,
    )
    .unwrap();
    let refusal = network::validate_player_snapshot(saved, changed_players.as_ref()).unwrap_err();
    assert!(refusal.to_string().contains("network.shared_objects"));
    assert_eq!(
        refusal.downcast_ref::<StoreRefusal>(),
        Some(&StoreRefusal::Inputs(vec!["network.authored_world"]))
    );
}

fn body_bench(step_height_cm: Option<u32>) -> (Inputs, ServerConfig) {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.player_consumption = None;
    config.network.authoritative_movement = true;
    config.network.checkpoint_pawn_before_identity = false;
    config.network.checkpoint_location_correction = false;
    config.network.player_body = Some(crate::config::PlayerBody {
        half_width_cm: 34,
        below_actor_cm: 90,
        above_actor_cm: 90,
        step_height_cm,
    });
    add_fixed_bench(&mut config);
    (inputs, config)
}

fn join_body_bench(server: &mut Server, inputs: &Inputs) -> StockClient {
    let mut client = reserve_gated_pawn(server, inputs, false);
    client.until(server, Duration::from_secs(5), "pawn release", |seen, _| {
        seen.released
    });
    client
}

mod refused_walk {
    use super::*;

    // The square body excludes X = 958..1042 and Y = -1986..-1894.
    const ANCHOR: [f32; 3] = [1005., -1990., 300.];
    const INSIDE: [f32; 3] = [1005., -1985., 300.];
    const FAR_FLOOR: [f32; 3] = [1005., -1880., 300.];
    const CORNER: [f32; 3] = [1045., -1990., 300.];
    const BESIDE: [f32; 3] = [1045., -1940., 300.];

    struct Walk {
        server: Server,
        client: StockClient,
        start: Instant,
    }

    impl Walk {
        fn open(enabled: bool) -> Self {
            Self::open_with(enabled, |_| {})
        }

        fn open_with(enabled: bool, configure: impl FnOnce(&mut PeerLab)) -> Self {
            let (inputs, mut config) = body_bench(None);
            config.network.refused_walk_correction = enabled;
            let mut server = Server::start_config(config, None, SnapshotMode::InMemory);
            configure(&mut server.app.world_mut().resource_mut::<PeerLab>());
            let client = join_body_bench(&mut server, &inputs);
            Self {
                server,
                client,
                start: Instant::now(),
            }
        }

        fn start() -> Self {
            let mut walk = Self::open(true);
            walk.send(0, ANCHOR);
            assert_eq!(walk.read(), [MoveResponse::Ack(0.)]);
            assert_eq!(
                walk.moves().location,
                Some((ANCHOR.map(f64::from), walk.start))
            );
            walk
        }

        fn moves(&self) -> &PawnMoves {
            &self.server.lab().peers[&self.client.address].pawn_moves
        }

        fn reach(&self) -> Option<[f64; 3]> {
            let lab = self.server.lab();
            let epoch = lab.peers[&self.client.address].checkpoint_epoch.unwrap();
            lab.interaction_location(PlayerKey::new(ACCOUNT, SLOT).unwrap(), epoch)
        }

        // Separate receiving from delivery so the next move can be in flight.
        fn send(&mut self, ms: u64, point: [f32; 3]) {
            self.client
                .send(&[authored_move(ms as f32 / 1000., point, None)]);
            self.receive(ms);
        }

        fn receive(&mut self, ms: u64) {
            self.poll(ms, true);
        }

        fn poll(&mut self, ms: u64, receive: bool) {
            self.pass(ms, usize::from(receive));
        }

        fn drain_backlog(&mut self) {
            self.server
                .app
                .world_mut()
                .resource_mut::<PeerLab>()
                .receive_gap = None;
        }

        // A busy socket with no WouldBlock, even on a turn with no moves for us.
        fn pass(&mut self, ms: u64, packets: usize) {
            assert!(packets <= PACKETS_PER_UPDATE);
            let mut now = self.start + Duration::from_millis(ms);
            self.server.app.world_mut().resource_scope(
                |world, mut lab: bevy::prelude::Mut<PeerLab>| {
                    let lab = &mut *lab;
                    lab.observe_receive(now);
                    for i in 0..packets {
                        let (len, from) = lab.socket.recv_from(&mut lab.buffer).unwrap();
                        if i > 0 {
                            now += Duration::from_micros(1);
                            lab.observe_receive(now);
                        }
                        assert_eq!(from, SocketAddr::V4(self.client.address));
                        lab.data_with_policy(
                            self.client.address,
                            len,
                            now,
                            lab.move_policy(Some(world)),
                        );
                    }
                    lab.retry_pawn_move_responses(now, lab.move_policy(Some(world)));
                },
            );
        }

        fn read(&mut self) -> Vec<MoveResponse> {
            for bytes in drain(&self.client.socket) {
                self.client.receive(Some(self.server.lab()), &bytes);
            }
            std::mem::take(&mut self.client.seen.responses)
        }

        fn recover(&mut self, ms: u64) {
            // Walk on from the correction without ever reporting the exact target.
            for (offset, point) in [(100, CORNER), (200, BESIDE)] {
                self.send(ms + offset, point);
                assert_eq!(
                    self.read(),
                    [MoveResponse::Ack((ms + offset) as f32 / 1000.)]
                );
                assert_eq!(self.moves().location.unwrap().0, point.map(f64::from));
            }
        }
    }

    fn correction(timestamp: f32) -> MoveResponse {
        expected(timestamp, ANCHOR, None)
    }

    #[test]
    fn touching_a_corner_needs_no_correction_and_reopens_there() {
        // A 34 cm arc around the lower right corner at the origin.
        // Round outward to wire hundredths so each reported pose clears.
        let contact = [30., -16., 0.];
        for enabled in [false, true] {
            let (inputs, mut config) = body_bench(Some(65));
            config.network.shared_objects[0].position_cm = [-8, 12, 0];
            let spawn = &mut config.network.spawn.points[0];
            (spawn.x, spawn.y, spawn.z) = (0., -50., 0.);
            config.network.refused_walk_correction = enabled;
            let mut server = Server::start_config(config.clone(), None, SnapshotMode::Durable);
            let client = join_body_bench(&mut server, &inputs);
            let mut walk = Walk {
                server,
                client,
                start: Instant::now(),
            };
            let mut ms = 0;
            for (hz, speed) in [(60, 500.), (20, 500.), (10, 500.), (60, 60.)] {
                let start = ms;
                for tick in 0.. {
                    let angle = tick as f64 * speed / hz as f64 / 34.;
                    let last = angle >= std::f64::consts::FRAC_PI_2;
                    let at = if last {
                        [34., 0., 0.]
                    } else {
                        [
                            (3400. * angle.sin()).ceil() / 100.,
                            -(3400. * angle.cos()).ceil() / 100.,
                            0.,
                        ]
                    };
                    ms = start + 1000 * (tick + 1) / hz;
                    walk.send(ms, at.map(|v| v as f32));
                    walk.read();
                    assert_eq!(walk.reach(), Some(at), "{hz} Hz, {speed} cm/s, {tick}");
                    if last {
                        break;
                    }
                }
            }
            assert_eq!(walk.moves().counts.corrections_sent, 0);
            assert_eq!(walk.moves().counts.positions_rejected, 0);

            // The allowance never applies at rest. Recover on the next contact.
            walk.send(ms + 100, [30., -15.99, 0.]);
            assert_eq!(walk.moves().counts.positions_rejected, 1);
            assert_eq!(walk.reach(), Some([34., 0., 0.]));
            walk.send(ms + 200, contact);
            assert_eq!(walk.reach(), Some(contact.map(f64::from)));
            assert_eq!(walk.server.shutdown().save_failures, 0);
            let mut server = Server::start_config(config, None, SnapshotMode::Durable);
            assert!(server.reopened);
            let client = join_body_bench(&mut server, &inputs);
            assert_eq!(client.seen.pawn_location.unwrap().decode(), contact);
            assert_eq!(server.shutdown().save_failures, 0);
        }
    }

    fn expected(timestamp: f32, location: [f32; 3], mode: Option<u8>) -> MoveResponse {
        MoveResponse::Correction(MoveCorrection {
            timestamp,
            location,
            velocity: [0.; 3],
            rotation: None,
            base: None,
            bone: None,
            mode,
            base_relative: false,
            root_motion: None,
        })
    }

    #[test]
    fn clear_detour_gets_only_acks_and_a_late_packet_keeps_a_due_correction() {
        let mut walk = Walk::start();
        let late = walk.client.send(&[authored_move(0.1, CORNER, None)]);
        walk.receive(100);
        assert_eq!(walk.read(), [MoveResponse::Ack(0.1)]);
        walk.send(200, BESIDE);
        assert_eq!(walk.read(), [MoveResponse::Ack(0.2)]);
        assert_eq!(walk.moves().location.unwrap().0, BESIDE.map(f64::from));
        walk.send(250, INSIDE);
        assert!(walk.read().is_empty());
        walk.client.socket.send(&late).unwrap();
        walk.receive(300);
        assert_eq!(walk.moves().location.unwrap().0, BESIDE.map(f64::from));
        assert_eq!(walk.read(), [expected(0.25, BESIDE, None)]);
    }

    // All turns coincide with reports so even the longest leg clears the bench.
    fn route(kind: &str, i: u64, n: u64, speed: u64, hz: u64) -> ([f32; 3], Option<u8>) {
        let step = speed as f32 / hz as f32;
        let x = step * i as f32;
        let mut mode = None;
        let p = match kind {
            "corner" => {
                let turn = (610 * hz).div_ceil(speed) as f32 * step;
                let offset = x - turn;
                [1055. + offset.min(0.), -2000. + offset.max(0.), 300.]
            }
            "loop" => {
                let side = (n / 4) as f32 * step;
                let half = side / 2.;
                let dx = x.min(side) - (x - 2. * side).clamp(0., side) - (x - 4. * side).max(0.);
                let dy = (x - side).clamp(0., side) - (x - 3. * side).clamp(0., side);
                [1000. - half + dx, -1940. - half + dy, 300.]
            }
            "jump" => {
                let t = (0.9 - (n - i) as f32 / hz as f32).max(0.);
                mode = (t > 0.).then_some(MOVEMENT_MODE_FALLING);
                [1005. + x, -1990., 300. + 480. * t * (1. - t)]
            }
            _ => [1005. + x, -1990., 300.],
        };
        (p, mode)
    }

    #[test]
    fn buffered_routes_follow_every_leg() {
        for pass in [1, 32, 4] {
            let mut walk = Walk::open_with(true, |lab| {
                if pass == 1 {
                    // Only synthetic single-packet stress rows need larger limits.
                    lab.config.packet.max_bunches_per_packet = 600;
                    lab.config.packet.packet.limits.max_packet_bytes = 32_768;
                    lab.buffer.resize(32_769, 0);
                }
            });
            for ms in [1500, 3000, 10000] {
                for speed in [500, 900] {
                    for hz in [60, 20, 10] {
                        let mut check =
                            |kind| check_backlog(&mut walk, ms, speed, hz, kind, (pass, 1, 1));
                        check("straight");
                        if pass != 1 && hz != 20 && ms <= 3000 {
                            for kind in ["corner", "loop", "jump"] {
                                check(kind);
                            }
                        }
                    }
                }
            }
            if pass == 1 {
                // Short walk that fits the ordinary margin.
                check_backlog(&mut walk, 600, 500, 60, "straight", (1, 1, 1));
            }
            if pass != 4 {
                check_backlog(&mut walk, 600, 900, 60, "straight", (pass, 1, 1));
            }
            if pass == 32 {
                for speed in [500, 900] {
                    check_backlog(&mut walk, 10000, speed, 60, "straight", (32, 34, 34));
                }
                // Pause again after the first 32 datagrams, then resume draining.
                for (hz, pause) in [(60, 150), (20, 101)] {
                    check_backlog(&mut walk, 3000, 900, hz, "straight", (32, pause, 1));
                }
            }
        }
        let mut walk = Walk::open(false);
        for kind in ["straight", "corner", "loop", "jump"] {
            check_backlog(&mut walk, 3000, 900, 60, kind, (32, 1, 1));
        }
    }

    fn check_backlog(
        walk: &mut Walk,
        ms: u64,
        speed: u64,
        hz: u64,
        kind: &str,
        (pass, first_gap, tick): (usize, u64, u64),
    ) {
        let n = ms * hz / 1000;
        let point = |i| route(kind, i, n, speed, hz);
        // Every endpoint can return via this corner without crossing the box.
        walk.send(2000, CORNER);
        walk.read();
        walk.start += Duration::from_secs(3);
        walk.send(0, point(0).0);
        assert_eq!(walk.read(), [MoveResponse::Ack(0.)]);
        walk.drain_backlog();
        let before = walk.moves().counts.positions_accepted;
        let reports: Vec<_> = (1..=n)
            .map(|i| {
                let (p, mode) = point(i);
                authored_move(i as f32 / hz as f32, p, mode)
            })
            .collect();
        // Reports per datagram: all in one, a whole backlog that fits one
        // pass, or one each so that a pass ends after `pass` reports.
        let packet = match (pass, first_gap) {
            (1, _) => reports.len(),
            (32, 1) => reports.len().div_ceil(32),
            _ => 1,
        };
        let mut replies = Vec::new();
        let mut at = ms;
        for (i, batch) in reports.chunks(packet * pass).enumerate() {
            if i > 0 {
                at += if i == 1 { first_gap } else { tick };
                // Measure the interruption from the last datagram of the first batch.
                if i == 1 && first_gap != tick {
                    walk.start += Duration::from_micros((pass - 1) as u64);
                }
            }
            for part in batch.chunks(packet) {
                walk.client.send(part);
            }
            walk.pass(at, batch.len().div_ceil(packet));
            replies.extend(walk.read());
        }
        let counts = walk.moves().counts;
        let case = format!("{kind} {ms} ms {speed} cm/s {hz} Hz {pass}/{first_gap}/{tick}");
        assert_eq!(counts.positions_accepted - before, n, "{case}");
        assert_eq!(counts.positions_rejected, 0, "{case}");
        assert_eq!(counts.corrections_sent, 0, "{case}");
        let end = point(n).0.map(|v| f64::from((v * 100.).round()) / 100.);
        assert_eq!(walk.reach(), Some(end));
        // Flush any rate-limited ACK without sending another move.
        walk.poll(at + 101, false);
        replies.extend(walk.read());
        let last = MoveResponse::Ack(n as f32 / hz as f32);
        assert_eq!(replies.last(), Some(&last));
        assert!(replies.iter().all(|r| matches!(r, MoveResponse::Ack(_))));
        walk.start += Duration::from_millis(at + 101);
    }

    #[test]
    fn a_stall_still_checks_every_leg_against_the_bench_speed_and_world() {
        let near = [ANCHOR[0], ANCHOR[1] - 800., ANCHOR[2]];
        let edge = [1_048_500., ANCHOR[1], ANCHOR[2]];
        for (start, end) in [
            (near, INSIDE),
            (near, FAR_FLOOR),
            (near, [near[0] + 7201., near[1], near[2]]),
            (edge, [edge[0] + 100., edge[1], edge[2]]),
        ] {
            let mut walk = Walk::start();
            if start == edge {
                walk.start += Duration::from_secs(210);
                walk.send(0, [edge[0] - 800., edge[1], edge[2]]);
                walk.read();
                walk.drain_backlog();
            }
            walk.client.send(&[
                authored_move(1., start, None),
                authored_move(1.5, end, None),
            ]);
            walk.receive(1500);
            assert_eq!(walk.reach(), Some(start.map(f64::from)));
            assert_eq!(walk.moves().remaining_slack_cm, Some(7200.));
            assert_eq!(walk.moves().counts.positions_rejected, 1);
            assert_eq!(walk.read(), [expected(1.5, start, None)]);
        }
    }

    fn east(x: f32) -> [f32; 3] {
        [ANCHOR[0] + x, ANCHOR[1], ANCHOR[2]]
    }

    #[test]
    fn only_a_poll_gap_can_fund_a_detour_and_every_leg_spends_it() {
        for (gap, age, accepted) in [(100, 0, 3), (3000, 0, 4), (3000, 1000, 3)] {
            let mut walk = Walk::start();
            for step in 1..=100 {
                walk.poll(step * 100, false);
            }
            let at = 10000 + gap;
            walk.send(at, ANCHOR);
            assert_eq!(walk.read(), [MoveResponse::Ack(at as f32 / 1000.)]);
            assert_eq!(walk.moves().remaining_slack_cm, Some((5 * gap) as f64));
            for step in 1..=age / 100 {
                walk.poll(at + step * 100, false);
            }
            let burst = [7500., 0., 501.].map(|x| authored_move(15., east(x), None));
            walk.client.send(&burst);
            walk.receive(at + age);
            walk.poll(at + age + 100, false);
            assert_eq!(walk.read(), [correction(15.)]);
            assert_eq!(walk.moves().counts.positions_accepted, accepted);
            let left = if accepted == 4 { 0. } else { 500. };
            assert_eq!(walk.moves().remaining_slack_cm, Some(left));
            assert_eq!(walk.reach(), Some(ANCHOR.map(f64::from)));
        }
    }

    #[test]
    fn only_a_continuous_backlog_keeps_credit_across_a_missed_pause() {
        for age in [0, 900, 1000] {
            let mut walk = Walk::start();
            walk.send(3000, ANCHOR);
            walk.read();
            assert_eq!(walk.moves().remaining_slack_cm, Some(15000.));
            if age == 0 {
                walk.drain_backlog();
            }
            for step in 1..=age / 100 {
                walk.poll(3000 + step * 100, false);
            }
            // This pawn misses a 400 ms pause and returns after a further 200 ms.
            walk.poll(3400 + age, false);
            let at = 3600 + age;
            let limit = (500 + 5 * (600 + age)) as f32;
            walk.send(at, east(limit + 1.));
            if age == 900 {
                assert_eq!(walk.reach(), Some(east(limit + 1.).map(f64::from)));
                assert_eq!(walk.moves().remaining_slack_cm, Some(14499.));
            } else {
                assert_eq!(walk.reach(), Some(ANCHOR.map(f64::from)));
                walk.send(at, east(limit));
                assert_eq!(walk.reach(), Some(east(limit).map(f64::from)));
                assert_eq!(walk.moves().remaining_slack_cm, Some(0.));
            }
        }
    }

    #[test]
    fn steady_and_alternating_speed_violations_exhaust_the_same_budget() {
        for alternating in [false, true] {
            let mut walk = Walk::start();
            let mut first = None;
            for step in 0..=20 {
                let ms = 1000 + step * 100;
                let timestamp = ms as f32 / 1000.;
                let report = |x| authored_move(timestamp, east(x), None);
                let mut burst = Vec::new();
                if step == 0 {
                    burst.push(report(1000.)); // Spend the stall over two legs.
                }
                let limit = 5500 + 500 * step;
                if alternating {
                    burst.extend([report(limit as f32), report(limit as f32 + 501.)]);
                } else {
                    burst.push(report((5500 + 600 * step) as f32));
                }
                walk.client.send(&burst);
                walk.receive(ms);
                let x = walk.reach().unwrap()[0] - f64::from(ANCHOR[0]);
                assert!(x <= limit as f64);
                if alternating {
                    assert_eq!(x, limit as f64);
                }
                for reply in walk.read() {
                    if let MoveResponse::Correction(value) = reply {
                        assert_eq!(value.location.map(f64::from), walk.reach().unwrap());
                        first.get_or_insert(step);
                    }
                }
            }
            assert_eq!(first, Some(u64::from(!alternating)));
        }
    }

    #[test]
    fn client_silence_preserves_positions_and_replies() {
        let reports: Vec<_> = (1..=30)
            .map(|i| authored_move(i as f32 / 20., east(25. * i as f32), None))
            .collect();
        let accepted = east(525.);
        let correction = expected(1.5, accepted, None);
        for (enabled, reply) in [(false, MoveResponse::Ack(1.5)), (true, correction)] {
            let mut walk = Walk::open(enabled);
            walk.send(0, ANCHOR);
            assert_eq!(walk.read(), [MoveResponse::Ack(0.)]);
            for step in 1..15 {
                walk.poll(step * 100, false);
            }
            walk.client.send(&reports);
            walk.receive(1500);
            assert_eq!(walk.moves().counts.positions_rejected, 9);
            assert_eq!(walk.reach(), Some(accepted.map(f64::from)));
            assert_eq!(walk.read(), [reply]);
            walk.send(1600, east(750.));
            assert_eq!(walk.read(), [MoveResponse::Ack(1.6)]);
            assert_eq!(walk.reach(), Some(east(750.).map(f64::from)));
        }
    }

    #[test]
    fn walking_into_the_bench_then_onto_the_far_floor_corrects_once() {
        let mut walk = Walk::start();
        let state = |m: &PawnMoves| (m.location, m.remaining_slack_cm, m.yaw, m.saves_location);
        let before = state(walk.moves());
        let reach = walk.reach();
        assert_eq!(reach, Some(ANCHOR.map(f64::from)));
        walk.client
            .send(&[authored_move_with_yaw(0.1, INSIDE, None, 123)]);
        walk.receive(100);
        assert_eq!(state(walk.moves()), before);
        walk.send(140, FAR_FLOOR);
        assert_eq!(
            walk.moves().location,
            Some((ANCHOR.map(f64::from), walk.start))
        );
        assert_eq!(state(walk.moves()), before);
        assert_eq!(walk.moves().counts.positions_accepted, 1);
        assert_eq!(walk.moves().counts.corrections_sent, 1);
        assert_eq!(walk.moves().counts.corrections_withheld, 1);
        assert_eq!(walk.reach(), reach);
        walk.server.app.world_mut().resource_scope(
            |world, mut lab: bevy::prelude::Mut<PeerLab>| lab.flush_saved_locations(world),
        );
        let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
        let saved = walk.server.stored(key).unwrap().checkpoint.location_cm;
        assert_eq!(saved, ANCHOR.map(f64::from));
        let response = walk.read();
        walk.recover(150);
        assert_eq!(response, [correction(0.1)]);
    }

    #[test]
    fn lost_detour_report_requires_recovery_before_walking_on() {
        let mut walk = Walk::start();
        let lost = walk.client.send(&[authored_move(0.1, CORNER, None)]);
        let mut bytes = [0; 2048];
        let (len, _) = walk.server.lab().socket.recv_from(&mut bytes).unwrap();
        assert_eq!(&bytes[..len], lost);
        walk.send(200, BESIDE);
        assert_eq!(walk.moves().counts.positions_rejected, 1);
        assert_eq!(walk.moves().location.unwrap().0, ANCHOR.map(f64::from));
        let response = walk.read();
        walk.recover(300);
        assert_eq!(response, [correction(0.2)]);
    }

    #[test]
    fn skipped_moves_are_acknowledged_unless_a_walk_correction_is_due() {
        use super::super::super::move_acks::packed;

        // The helper packs timestamp 3.0. Only a pending correction keeps
        // the earlier refused timestamp. A sent or withheld one is finished.
        let ack = MoveResponse::Ack(3.);
        for (refusals, at, expected) in [
            (&[][..], 100, ack.clone()),
            (&[50], 100, correction(0.05)),
            (&[100], 200, ack.clone()),
            (&[100, 150], 200, ack),
        ] {
            // A move on a base, and both packed forms of no movement.
            let skipped = [
                (Some(0x7fff_fff1), Some(1)),
                (None, Some(0)),
                (None, Some(8)),
            ];
            let replies = skipped.map(|(base, mode)| {
                let mut walk = Walk::start();
                for &ms in refusals {
                    walk.send(ms, INSIDE);
                    if ms == 100 {
                        assert_eq!(walk.read(), [correction(0.1)]);
                    } else {
                        assert!(walk.read().is_empty());
                    }
                }
                walk.client.send(&[packed(CORNER, base, mode)]);
                walk.receive(at);
                assert_eq!(walk.moves().counts.positions_skipped, 1);
                assert_eq!(walk.moves().location.unwrap().0, ANCHOR.map(f64::from));
                walk.read()
            });
            assert_eq!(
                replies,
                [(); 3].map(|()| vec![expected.clone()]),
                "{refusals:?}"
            );
        }

        // A new positional report still replaces the earlier refusal.
        for (next, reply) in [
            (CORNER, MoveResponse::Ack(0.08)),
            (FAR_FLOOR, correction(0.07)),
        ] {
            let mut walk = Walk::start();
            walk.send(50, INSIDE);
            assert!(walk.read().is_empty());
            walk.client.send(&[
                authored_move(0.07, next, None),
                authored_move(0.08, INSIDE, Some(0)),
                authored_move(f32::NAN, INSIDE, None),
            ]);
            walk.receive(90);
            assert!(walk.read().is_empty());
            walk.poll(100, false);
            assert_eq!(walk.read(), [reply]);
            assert_eq!(walk.moves().counts.positions_skipped, 1);
            assert_eq!(walk.moves().counts.malformed, 1);
        }
    }

    #[test]
    fn in_flight_moves_obey_the_same_speed_and_slack_limits() {
        let mut walk = Walk::start();
        walk.send(100, INSIDE);
        // 750 cm after 120 ms consumes 150 cm of the 500 cm margin.
        walk.send(120, [1755., -1990., 300.]);
        assert_eq!(walk.read(), [correction(0.1)]);
        assert_eq!(walk.moves().remaining_slack_cm, Some(350.));
        let before = walk.moves().location;
        walk.send(140, [2206., -1990., 300.]);
        assert_eq!(walk.moves().location, before);
        assert_eq!(walk.moves().remaining_slack_cm, Some(350.));
        walk.poll(650, false);
        assert!(walk.read().is_empty());
        walk.send(660, INSIDE);
        assert_eq!(walk.read(), [expected(0.66, [1755., -1990., 300.], None)]);
    }

    #[test]
    fn target_is_the_checked_opening_or_the_last_accepted_pose_and_mode() {
        let mut walk = Walk::open(true);
        walk.send(0, INSIDE);
        assert_eq!(walk.read(), [expected(0., SPAWN, None)]);
        assert!(walk.moves().location.is_none());
        for mode in [MOVEMENT_MODE_FALLING, MOVEMENT_MODE_WALKING, 9, 7] {
            let mut walk = Walk::open(true);
            let mut at = ANCHOR;
            at[2] += 50.;
            walk.client.send(&[authored_move(0., at, Some(mode))]);
            walk.receive(0);
            assert_eq!(walk.read(), [MoveResponse::Ack(0.)]);
            walk.send(100, INSIDE);
            if mode == 7 {
                assert!(walk.read().is_empty());
                assert_eq!(walk.moves().counts.corrections_withheld, 1);
                assert_eq!(walk.server.lab().stats.pawn_move_ack_errors, 0);
            } else {
                assert_eq!(
                    walk.read(),
                    [expected(0.1, at, (mode != 1).then_some(mode))]
                );
            }
        }
    }

    #[test]
    fn excessive_speed_and_outside_world_correct_to_the_same_safe_point() {
        let replies = [10_000., 2_000_000.].map(|x| {
            let mut walk = Walk::start();
            walk.send(100, [x, ANCHOR[1], ANCHOR[2]]);
            assert_eq!(walk.moves().counts.positions_rejected, 1);
            assert_eq!(walk.moves().location.unwrap().0, ANCHOR.map(f64::from));
            walk.read()
        });
        assert_eq!(replies, [vec![correction(0.1)], vec![correction(0.1)]]);
    }

    #[test]
    fn lost_correction_retries_on_a_fresh_report_at_the_rate_limit() {
        let mut walk = Walk::start();
        walk.send(100, INSIDE);
        let lost = drain(&walk.client.socket);
        let dropped = lost
            .iter()
            .flat_map(|bytes| {
                let packet = read_packet(bytes, &walk.client.read).unwrap();
                move_responses(walk.server.lab(), &packet.bunches)
            })
            .collect::<Vec<_>>();
        walk.send(599, FAR_FLOOR);
        let early = walk.read();
        walk.send(600, FAR_FLOOR);
        let retry = walk.read();
        assert_eq!(walk.moves().location.unwrap().0, ANCHOR.map(f64::from));
        walk.recover(600);
        assert_eq!(
            (dropped, early, retry),
            (vec![correction(0.1)], vec![], vec![correction(0.6)])
        );
    }

    #[test]
    fn delayed_reply_rechecks_the_layout_and_the_live_player() {
        use crate::simulation::{DomainId, Position};
        for reason in [
            "retry",
            "new walk",
            "moved box",
            "dead",
            "leaving",
            "unidentified",
            "no anchor",
            "outside",
        ] {
            // Keep the entire sent ring small enough for the loopback socket.
            let mut walk = Walk::open_with(true, |lab| lab.config.packet.sent_capacity = 16);
            walk.send(0, ANCHOR);
            assert_eq!(walk.read(), [MoveResponse::Ack(0.)]);
            walk.send(40, INSIDE);
            assert!(walk.read().is_empty());
            let address = walk.client.address;
            fill_ring(
                &mut walk.server.app.world_mut().resource_mut::<PeerLab>(),
                address,
            );
            walk.poll(100, false);
            assert!(walk.moves().deferred && walk.moves().unacked);
            assert_eq!(walk.server.sessions().pawn_move_ack_sends_deferred, 1);
            if reason == "new walk" {
                walk.send(110, CORNER);
                assert!(walk.moves().deferred);
            }
            // Read the fillers only now, so the newer move could not ACK them.
            assert!(walk.read().is_empty());
            let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
            let saved = walk.server.stored(key).unwrap();
            let epoch = walk.server.lab().peers[&address].checkpoint_epoch.unwrap();
            let world = walk.server.app.world_mut();
            match reason {
                "retry" | "new walk" => {}
                "moved box" => {
                    // Inject a layout change independently of the object move API,
                    // which protects occupied points.
                    let mut objects = world.query::<(&DomainId, &mut Position)>();
                    let (_, mut bench) = objects
                        .iter_mut(world)
                        .find(|(id, _)| **id == DomainId(44))
                        .unwrap();
                    bench.0 = ANCHOR;
                }
                "dead" => {
                    let mut dead = saved.checkpoint;
                    dead.vitals.health = 0;
                    world
                        .resource_mut::<PlayerRegistry>()
                        .edit(key, saved.revision, dead)
                        .unwrap();
                }
                "leaving" => {
                    world
                        .resource_mut::<PlayerRegistry>()
                        .request_leave(
                            key,
                            epoch,
                            saved.revision,
                            Instant::now(),
                            Duration::from_secs(2),
                        )
                        .unwrap();
                }
                _ => {
                    let mut lab = world.resource_mut::<PeerLab>();
                    let entry = lab.peers.get_mut(&address).unwrap();
                    match reason {
                        "unidentified" => entry.auth_identity = None,
                        "no anchor" => {
                            entry.placement = None;
                            entry.pawn_moves.location = None;
                        }
                        _ => entry.pawn_moves.location = Some(([2_000_000.; 3], walk.start)),
                    }
                }
            }
            walk.client.send(&[]);
            let inactive = matches!(reason, "dead" | "leaving");
            walk.receive(if inactive { 1620 } else { 120 });
            assert!(!walk.moves().deferred && !walk.moves().unacked);
            let replies = walk.read();
            match reason {
                "retry" => assert_eq!(replies, [correction(0.04)]),
                "new walk" => assert_eq!(replies, [MoveResponse::Ack(0.11)]),
                _ => assert!(replies.is_empty(), "{reason}"),
            }
            let counts = walk.server.sessions();
            assert_eq!(
                counts.pawn_move_corrections_sent,
                Some(u64::from(reason == "retry")),
                "{reason}"
            );
            assert_eq!(
                counts.pawn_move_corrections_withheld,
                Some(u64::from(replies.is_empty())),
                "{reason}"
            );
            if inactive {
                walk.send(3120, INSIDE);
                assert!(walk.read().is_empty());
                assert_eq!(walk.moves().counts.corrections_withheld, 2);
            }
        }
    }

    #[test]
    fn disabled_keeps_the_good_move_block_even_for_refusals() {
        let mut walk = Walk::open(false);
        walk.send(0, INSIDE);
        let lab = walk.server.lab();
        let plan = &lab.pawn_open.as_ref().unwrap().0;
        let expected = compose_pawn_move_ack(plan, 0., ByteOrder::Little).unwrap();
        let packets = drain(&walk.client.socket);
        assert_eq!(packets.len(), 1);
        let packet = read_packet(&packets[0], &walk.client.read).unwrap();
        assert_eq!(packet.bunches.len(), 1);
        assert_eq!(packet.bunches[0].payload, expected);
        assert_eq!(walk.moves().counts.positions_rejected, 1);
        let counts = serde_json::to_value(walk.server.sessions()).unwrap();
        assert!(counts.get("pawn_move_corrections_sent").is_none());
        assert!(counts.get("pawn_move_corrections_withheld").is_none());
    }

    // Authored prediction model. Push into the bench for 400 ms, then keep
    // walking sideways. Replay every input after the echoed timestamp.
    #[test]
    fn replay_while_moving_agrees_after_the_turn() {
        for (hz, delay) in [(60u64, 50u64), (60, 150), (10, 50), (10, 150)] {
            let mut walk = Walk::start();
            let mut position = ANCHOR;
            let mut inputs = Vec::new();
            let mut pending = std::collections::VecDeque::new();
            let mut corrections = 0;
            let step = 300. / hz as f32;
            let round_trip = 2 * delay * hz / 1000;
            for frame in 0..2 * hz {
                let ms = 100 + 1000 * frame / hz;
                let axis = usize::from(ms < 500);
                position[axis] += step;
                let timestamp = ms as f32 / 1000.;
                inputs.push((timestamp, axis));
                walk.client
                    .send(&[authored_move(timestamp, position, None)]);
                // Advance the server clock by the one-way delay. Deliver its
                // datagrams to the predictor after the full round trip.
                walk.receive(ms + delay);
                assert_eq!(walk.moves().location.unwrap().0[1], f64::from(ANCHOR[1]));
                pending.push_back(drain(&walk.client.socket));
                if frame < round_trip {
                    continue;
                }
                for bytes in pending.pop_front().unwrap() {
                    walk.client.receive(Some(walk.server.lab()), &bytes);
                }
                for response in std::mem::take(&mut walk.client.seen.responses) {
                    if let MoveResponse::Correction(value) = response {
                        corrections += 1;
                        let at = inputs
                            .iter()
                            .position(|(t, _)| *t == value.timestamp)
                            .unwrap();
                        assert_eq!(inputs.len() - at - 1, round_trip as usize);
                        position = value.location;
                        for &(_, axis) in &inputs[at + 1..] {
                            position[axis] += step;
                        }
                    }
                }
            }
            assert_eq!(walk.moves().location.unwrap().0, position.map(f64::from));
            assert!(position[0] > CORNER[0]);
            assert_eq!(corrections, walk.moves().counts.corrections_sent);
            assert_eq!(corrections, 2);
            println!(
                "{hz} Hz, {delay} ms each way, {corrections} corrections, agreed at {position:?} cm"
            );
        }
    }
}

#[test]
fn current_release_restores_a_lowered_pose_and_tracks_falls_off_a_tall_box() {
    let (inputs, mut config) = body_bench(Some(65));
    config.network.shared_objects[0].position_cm = [0, 0, 60];
    config.network.shared_object_bounds[0].half_extents_cm = [40, 25, 60];
    let spawn = &mut config.network.spawn.points[0];
    (spawn.x, spawn.y, spawn.z) = (30., 0., 212.);
    let mut server = Server::start_config(config.clone(), None, SnapshotMode::Durable);
    let mut client = join_body_bench(&mut server, &inputs);
    let edge = [56., 0., 208.];
    client.exchange(
        &mut server,
        &[authored_move(1., edge, Some(MOVEMENT_MODE_WALKING))],
    );
    client.until(
        &mut server,
        Duration::from_secs(5),
        "lowered pose",
        |seen, _| seen.acks().last() == Some(&1.),
    );
    let stopped = server.shutdown();
    assert_eq!(stopped.save_failures, 0);
    let saved = stopped
        .players
        .projection(PlayerKey::new(ACCOUNT, SLOT).unwrap())
        .unwrap();
    assert_eq!(saved.checkpoint.location_cm, edge.map(f64::from));
    let mut server = Server::start_config(config, None, SnapshotMode::Durable);
    assert!(server.reopened);
    let client = join_body_bench(&mut server, &inputs);
    assert_eq!(client.seen.pawn_location.unwrap().decode(), edge);

    // Replay packed moves with explicit arrivals, independent of the server tick.
    server
        .app
        .world_mut()
        .resource_scope(|world, mut lab: bevy::prelude::Mut<PeerLab>| {
            let policy = lab.move_policy(Some(world));
            let entry = lab.peers.get_mut(&client.address).unwrap();
            let mut stats = PeerLabStats::default();
            let codec = move_response_codec(client.engine, ByteOrder::Little);
            // Start at several offsets so that one report can span the edge.
            for (hz, offset) in [60., 20., 10.]
                .into_iter()
                .flat_map(|hz| (0..10).map(move |i| (hz, f64::from(i))))
            {
                for (corner, jump) in [(false, false), (true, false), (false, true)] {
                    // Walk 500 cm/s with 2.15 cm of floor clearance. Lower along
                    // the 34 cm arc before falling, or land on it from a jump.
                    let point = |over: f64, z| {
                        if corner {
                            let d = over * std::f64::consts::FRAC_1_SQRT_2;
                            [40. + d, 25. + d, z]
                        } else {
                            [40. + over, 0., z]
                        }
                    };
                    // The foot centre rests 34 cm from the edge. On the flat top
                    // the actor is at 120 + 90 + 2.15 = 212.15.
                    let arc =
                        |over: f64| 212.15 - 34. + (34_f64.powi(2) - over.max(0.).powi(2)).sqrt();
                    // Support ends where the contact is steeper than 47 degrees.
                    const LAST_SUPPORT: f64 = 24.87;
                    // Jumps land 0 to 18 cm past the edge.
                    let landing = 2. * offset;
                    let (first, mut z) = if jump {
                        (landing - 500. / hz, arc(landing) + 400. / hz)
                    } else {
                        (-10. - offset * 50. / hz, 212.15)
                    };
                    let start = Instant::now();
                    entry.pawn_moves = PawnMoves {
                        location: Some((point(first, z).map(|v| (v * 100.).round() / 100.), start)),
                        ..Default::default()
                    };
                    let fall_starts = (LAST_SUPPORT - first) / 500.;
                    for tick in 1..=60 {
                        let t = f64::from(tick) / hz;
                        let on_floor = z == 92.15;
                        let over = first + 500. * t;
                        let mut mode = MOVEMENT_MODE_WALKING;
                        if jump && tick == 1 {
                            z = arc(landing);
                            mode = MOVEMENT_MODE_FALLING;
                        } else if over < LAST_SUPPORT {
                            z = arc(over);
                        } else if !on_floor {
                            z = (arc(LAST_SUPPORT) - 490. * (t - fall_starts).powi(2)).max(92.15);
                            mode = MOVEMENT_MODE_FALLING;
                        }
                        let p = point(over, z).map(|v| v as f32);
                        let field = authored_move(t as f32, p, Some(mode));
                        let bunch = unreliable_bunch(
                            PAWN_CHANNEL_INDEX,
                            move_bunch_payload(field, client.engine),
                        );
                        let now = start + Duration::from_secs_f64(t);
                        receive_pawn_moves(entry, &mut stats, &bunch, &codec, now, policy, None);
                        let packed = p.map(|v| f64::from((v * 100.).round()) / 100.);
                        assert_eq!(
                            entry.pawn_moves.location,
                            Some((packed, now)),
                            "{hz} Hz offset={offset} corner={corner} jump={jump} tick={tick}"
                        );
                        if on_floor {
                            break;
                        }
                    }
                    assert_eq!(entry.pawn_moves.location.unwrap().0[2], 92.15);
                }
            }
        });
    assert_eq!(server.shutdown().save_failures, 0);
}

#[test]
fn current_release_restores_a_walk_beside_a_bench_and_protects_the_live_body() {
    use crate::{
        native_player_runtime::{SharedObjectMove, move_shared_object},
        simulation::{DomainId, Position},
    };
    let (inputs, mut config) = body_bench(None);
    config.network.shared_objects[0].movable = true;
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let limit = Duration::from_secs(5);
    let step = |server: &mut Server, client: &mut StockClient, time, point| {
        client.exchange(
            server,
            &[authored_move(time, point, Some(MOVEMENT_MODE_WALKING))],
        );
        client.until(server, limit, "walk receipt", |seen, _| {
            seen.acks().last() == Some(&time)
        });
    };
    let mut server = Server::start_config(config.clone(), None, SnapshotMode::Durable);
    assert!(!server.reopened);
    let mut client = join_body_bench(&mut server, &inputs);
    // The bench ends at X=1008. Walk past it with one centimetre to
    // spare, then try to put the left side of the body one cm inside.
    let beside = [1043., -1940., 300.];
    step(&mut server, &mut client, 10., [1043., -2000., 300.]);
    step(&mut server, &mut client, 11., beside);
    step(&mut server, &mut client, 12., [1041., -1940., 300.]);
    let moves = &server.lab().peers[&client.address].pawn_moves;
    assert_eq!(
        (
            moves.counts.positions_accepted,
            moves.counts.positions_rejected
        ),
        (2, 1)
    );
    assert_eq!(moves.location.unwrap().0, beside.map(f64::from));
    let stopped = server.shutdown();
    assert_eq!(stopped.save_failures, 0);
    assert_eq!(
        stopped.players.written_under().unwrap().build_id,
        27_490_109
    );
    let saved = stopped.players.projection(key).unwrap();
    assert_eq!(saved.checkpoint.location_cm, beside.map(f64::from));

    let mut server = Server::start_config(config, None, SnapshotMode::Durable);
    assert!(server.reopened);
    assert_eq!(server.registry().snapshot(), stopped.players);
    let mut client = join_body_bench(&mut server, &inputs);
    assert_eq!(client.seen.pawn_location.unwrap().decode(), beside);
    step(&mut server, &mut client, 10., [1043., -1890., 300.]);
    let epoch = server.lab().peers[&client.address]
        .checkpoint_epoch
        .unwrap();
    // The centre clears both moves. First block the live body only,
    // then the saved return only.
    let mut request = SharedObjectMove {
        player_id: saved.player_id,
        object: DomainId(44),
        expected: Position([1000., -1940., 300.]),
        destination: Position([1002., -1890., 300.]),
    };
    let world = server.app.world_mut();
    let before = capture(world).unwrap();
    assert_eq!(
        move_shared_object(world, key, epoch, &request)
            .unwrap_err()
            .to_string(),
        "network.shared_object_bounds[0] blocks a live player position"
    );
    assert_eq!(capture(world).unwrap(), before);
    request.destination = Position([1002., -1940., 300.]);
    assert_eq!(
        move_shared_object(world, key, epoch, &request)
            .unwrap_err()
            .to_string(),
        "network.shared_object_bounds[0] blocks a player return"
    );
    assert_eq!(capture(world).unwrap(), before);
    request.destination = Position([1000., -1890., 300.]);
    move_shared_object(world, key, epoch, &request).unwrap();

    // A host can place a bench directly against a live body. The layout
    // still captures, and the normal move API must let it be pulled clear.
    let (_, mut bench) = world
        .query::<(&DomainId, &mut Position)>()
        .iter_mut(world)
        .find(|(id, _)| **id == request.object)
        .unwrap();
    request.expected = Position([1002., -1890., 300.]);
    *bench = request.expected;
    let overlap = capture(world).unwrap();
    request.destination = Position([1001., -1890., 300.]);
    assert_eq!(
        move_shared_object(world, key, epoch, &request)
            .unwrap_err()
            .to_string(),
        "network.shared_object_bounds[0] blocks a live player position"
    );
    assert_eq!(capture(world).unwrap(), overlap);
    request.destination = Position([1000., -1890., 300.]);
    move_shared_object(world, key, epoch, &request).unwrap();
    assert_eq!(server.shutdown().save_failures, 0);
}

#[test]
fn current_release_protects_the_return_path_of_a_rounded_opening() {
    check_saved_return_path(false);
}

#[test]
fn current_release_protects_the_return_path_of_a_future_correction() {
    check_saved_return_path(true);
}

fn check_saved_return_path(early: bool) {
    use crate::{
        native_player_runtime::{SharedObjectMove, move_shared_object},
        simulation::{DomainId, Position},
    };
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.authoritative_movement = true;
    config.network.checkpoint_pawn_before_identity = early;
    config.network.checkpoint_location_correction = early;
    add_fixed_bench(&mut config);
    config.network.shared_objects[0].movable = true;
    let start = if early {
        [1000, -1940, 325]
    } else {
        [1058, -1940, 300]
    };
    config.network.shared_objects[0].position_cm = start;
    // Two more benches wait out of the way and never touch the first.
    for (id, position_cm) in [(45, [1050, -1940, 344]), (46, [1058, -1880, 300])] {
        let mut object = config.network.shared_objects[0].clone();
        object.id = id;
        object.position_cm = position_cm;
        config.network.shared_objects.push(object);
        let mut shape = config.network.shared_object_bounds[0];
        shape.id = id;
        config.network.shared_object_bounds.push(shape);
    }
    let mut server = Server::start_config(config, None, SnapshotMode::InMemory);
    let limit = Duration::from_secs(5);
    let mut client = if early {
        enter(&mut server, &inputs, limit)
    } else {
        let mut client = reserve_gated_pawn(&mut server, &inputs, false);
        client.until(&mut server, limit, "pawn release", |seen, _| seen.released);
        client
    };
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let epoch = server.lab().peers[&client.address]
        .checkpoint_epoch
        .unwrap();
    let [x, y, z] = SPAWN;
    let saved_x = if early { x + 50. } else { x + 49.96 };
    client.exchange(
        &mut server,
        &[authored_move(
            10.,
            [saved_x, y, z],
            Some(MOVEMENT_MODE_WALKING),
        )],
    );
    client.until(&mut server, limit, "walk", |seen, _| {
        seen.acks().last() == Some(&10.)
    });
    let point = server.lab().interaction_location(key, epoch).unwrap();
    assert_eq!(point[0] as f32, saved_x);
    server
        .app
        .world_mut()
        .resource_scope(|world, mut lab: bevy::prelude::Mut<PeerLab>| {
            lab.flush_saved_locations(world)
        });
    let saved = server.stored(key).unwrap();
    assert_eq!(saved.checkpoint.location_cm, point);
    // The bench never touches the live point. Only the rounded opening
    // on its X face or the middle of a future drop would be obstructed.
    let request = SharedObjectMove {
        player_id: saved.player_id,
        object: DomainId(44),
        expected: Position(start.map(|v| v as f32)),
        destination: Position([x + 58., y, start[2] as f32]),
    };
    let world = server.app.world_mut();
    let before = capture(world).unwrap();
    assert_eq!(
        move_shared_object(world, key, epoch, &request)
            .unwrap_err()
            .to_string(),
        "network.shared_object_bounds[0] blocks a player return"
    );
    assert_eq!(capture(world).unwrap(), before);
    let mut clear = request;
    if early {
        // Cross the unused drop, but leave the destination clear.
        clear.destination = Position([x + 100., y - 60., start[2] as f32]);
    } else {
        clear.destination.0[0] += 1.;
    }
    move_shared_object(world, key, epoch, &clear).unwrap();
    let bench = network::shared_objects::resolve(world, &server.config.network).unwrap()[0].0;
    if early {
        // Simulate an older layout obstructing the saved drop. A first
        // move leaves just the face in the drop, a second clears it.
        let legacy = Position([x + 50., y, z + 25.]);
        world.entity_mut(bench).insert(legacy);
        // Another box must not join it there. Clearing the first would no
        // longer restore the return.
        let stacked = SharedObjectMove {
            object: DomainId(45),
            expected: Position([x + 50., y + 60., z + 44.]),
            destination: Position([x + 50., y, z + 44.]),
            ..request
        };
        let refused = |world: &bevy::prelude::World, request| {
            !world
                .resource::<PeerLab>()
                .preserves_player_returns(world, request)
        };
        assert!(refused(world, &stacked));
        // Without correction either route suffices. A box over the opening
        // still must not let another join the one in the drop.
        world
            .resource_mut::<PeerLab>()
            .checkpoint_location_correction = false;
        assert!(!refused(world, &stacked));
        let third = network::shared_objects::resolve(world, &server.config.network).unwrap()[2].0;
        let waiting = *world.get::<Position>(third).unwrap();
        let last_route = SharedObjectMove {
            object: DomainId(46),
            expected: waiting,
            destination: Position([x + 58., y, z]),
            ..request
        };
        assert!(refused(world, &last_route));
        world.entity_mut(third).insert(last_route.destination);
        assert!(refused(world, &stacked));
        world.entity_mut(third).insert(waiting);
        world
            .resource_mut::<PeerLab>()
            .checkpoint_location_correction = true;
        let mut recover = SharedObjectMove {
            expected: legacy,
            ..request
        };
        move_shared_object(world, key, epoch, &recover).unwrap();
        recover.expected = recover.destination;
        recover.destination.0[0] += 1.;
        move_shared_object(world, key, epoch, &recover).unwrap();
        std::mem::swap(&mut recover.expected, &mut recover.destination);
        assert_eq!(
            move_shared_object(world, key, epoch, &recover)
                .unwrap_err()
                .to_string(),
            "network.shared_object_bounds[0] blocks a player return"
        );
    } else {
        // A missing binding cannot establish an existing obstruction.
        world
            .entity_mut(bench)
            .remove::<crate::replication::NetActor>();
        let before = capture(world).unwrap();
        std::mem::swap(&mut clear.expected, &mut clear.destination);
        assert_eq!(
            move_shared_object(world, key, epoch, &clear)
                .unwrap_err()
                .to_string(),
            "shared object move requires a live layout"
        );
        assert_eq!(capture(world).unwrap(), before);
    }
    network::teardown(world);
}

#[test]
fn current_release_protects_the_early_pawn_before_checkpoint_reservation() {
    use crate::{
        native_player_runtime::{SharedObjectMove, move_shared_object},
        simulation::{DomainId, EntityRecord, Position},
    };
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(false, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.authoritative_movement = true;
    add_fixed_bench(&mut config);
    config.network.shared_objects[0].movable = true;
    let data_dir = config.data_dir.clone();
    let mut server = Server::start_config(config, None, SnapshotMode::Durable);
    let limit = Duration::from_secs(5);
    let [x, y, z] = SPAWN;
    let mut mover = enter(&mut server, &inputs, limit);
    mover.exchange(
        &mut server,
        &[authored_move(
            10.,
            [x + 40., y, z],
            Some(MOVEMENT_MODE_WALKING),
        )],
    );
    mover.until(&mut server, limit, "mover in reach", |seen, _| {
        seen.acks().last() == Some(&10.)
    });
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let epoch = server.lab().peers[&mover.address].checkpoint_epoch.unwrap();
    let mut early = StockClient::connect(&mut server, &inputs, ACCOUNT + 1, false);
    early.until(&mut server, limit, "second pawn before Begin", |seen, _| {
        seen.restart.is_some()
    });
    let mut request = SharedObjectMove {
        player_id: server.stored(key).unwrap().player_id,
        object: DomainId(44),
        expected: Position([x, y + 60., z]),
        destination: Position([x, y - 60., z]),
    };
    // Both endpoints clear. First cross the opening, then the new point
    // after a walk. Neither player has to stand at the destination.
    for offset in [0., -80.] {
        if offset != 0. {
            early.exchange(
                &mut server,
                &[authored_move(
                    11.,
                    [x - 40., y, z],
                    Some(MOVEMENT_MODE_WALKING),
                )],
            );
            assert_eq!(
                server.lab().peers[&early.address]
                    .pawn_moves
                    .counts
                    .positions_accepted,
                1
            );
        }
        assert!(
            server.lab().peers[&early.address]
                .checkpoint_epoch
                .is_none()
        );
        request.destination.0[0] = x + offset;
        let world = server.app.world_mut();
        let before = capture(world).unwrap();
        assert_eq!(
            move_shared_object(world, key, epoch, &request)
                .unwrap_err()
                .to_string(),
            "network.shared_object_bounds[0] blocks a live player position"
        );
        assert_eq!(capture(world).unwrap(), before);
    }
    // Walking released the opening, without reserving the second checkpoint.
    request.destination.0[0] = x;
    move_shared_object(server.app.world_mut(), key, epoch, &request).unwrap();
    // Cross the early pawn again from the other side. The last clear
    // object position and only the identified mover must reach disk.
    request.expected = request.destination;
    request.destination = Position([x - 80., y + 60., z]);
    assert_eq!(
        move_shared_object(server.app.world_mut(), key, epoch, &request)
            .unwrap_err()
            .to_string(),
        "network.shared_object_bounds[0] blocks a live player position"
    );
    let stopped = server.shutdown();
    assert_eq!(stopped.save_failures, 0);
    let store = SnapshotStore::open_existing(&data_dir).unwrap();
    let saved = store.load_current().unwrap().snapshot;
    assert_eq!(
        saved.entities,
        [EntityRecord {
            door: None,
            id: request.object,
            position: request.expected
        }]
    );
    let mut players = saved.native_players.unwrap();
    players
        .open(
            stopped.players.context(),
            stopped.players.written_under().unwrap(),
        )
        .unwrap();
    assert_eq!(players, stopped.players);
    assert_eq!(players.len(), 1);
    assert_eq!(
        players.projection(key).unwrap().checkpoint.location_cm,
        [x + 40., y, z].map(f64::from)
    );
}

/// The two players take turns moving one cart. Only walking is client input.
/// The server issues the interaction after the acting player's move is accepted.
#[test]
fn current_release_restores_a_shared_object_after_reverse_rejoin() {
    use crate::{
        config::{SharedObjectBounds, SharedObjectConfig},
        native_player_runtime::{MovableObject, SharedObjectMove, move_shared_object},
        simulation::{DomainId, EntityRecord, Position, SNAPSHOT_SCHEMA_PLAYER_TRANSFERS},
    };

    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let inputs = Inputs::with_release(true, None, &release, &[]);
    let mut config = Server::resolve_config(&inputs.config);
    config.network.remote_player_pawns = true;
    config.network.player_inventory_transfers = true;
    config.network.authoritative_movement = true;
    // The cart's Y face clears the raw opening by 1/32 cm, but touches
    // the packed opening during a horizontal sweep across the spawn.
    config.network.spawn.points[0].y += 8.03125;
    // The first player will walk after rejoining without a correction.
    // Its live movement must not authorize interactions in that state.
    config.network.checkpoint_location_correction = false;
    let accounts = [ACCOUNT, ACCOUNT + 1];
    let keys = accounts.map(|account| PlayerKey::new(account, SLOT).unwrap());
    let object = DomainId(42);
    let bench = DomainId(44);
    let [x, y, z] = SPAWN;
    let bench_position = Position([x, y + 60., z]);
    let places = [
        Position([x + 60., y, z]),
        Position([x, y + 150., z]),
        Position([x + 200., y + 40., z]),
    ];
    config.network.shared_objects = vec![SharedObjectConfig {
        door: None,
        id: object.0,
        position_cm: [1060, -2000, 300],
        archetype: CART_ARCHETYPE.into(),
        package: "/Authored/WorkshopCart".into(),
        checksum: 42,
        movable: true,
    }];
    config.network.shared_object_bounds = vec![SharedObjectBounds {
        id: object.0,
        half_extents_cm: [12, 8, 7],
    }];
    add_fixed_bench(&mut config);
    config.validate().unwrap();
    let mut prior = None;
    let mut water = [3, 3];
    for order in [[0, 1], [1, 0]] {
        let actor = order[0];
        let expected = places[actor];
        let destination = places[actor + 1];
        let mut server = Server::start_config(config.clone(), None, SnapshotMode::Durable);
        assert_eq!(server.reopened, prior.is_some());
        if let Some((players, bags)) = prior.take() {
            assert_eq!(server.registry().snapshot(), players);
            assert_eq!(server.registry().inventory_snapshot(), Some(bags));
        }

        let mut players = join_both(&mut server, &inputs, accounts, order);
        let ids = keys.map(|key| server.stored(key).unwrap().player_id);
        assert_ne!(ids[0], ids[1]);
        let other_saved = server
            .stored(keys[1 - actor])
            .unwrap()
            .checkpoint
            .location_cm;
        for (i, player) in players.iter().enumerate() {
            assert!(sees_shared_object(player, CART_ARCHETYPE, expected.0, true));
            assert!(sees_shared_object(
                player,
                BENCH_ARCHETYPE,
                bench_position.0,
                true
            ));
            let peer = &server.lab().peers[&player.address];
            assert_eq!(peer.checkpoint_projection.unwrap().player_id, ids[i]);
            let updates = player.seen.pawn_updates_before_record();
            assert_eq!(
                projected_bag(server.lab(), peer.connection_id.unwrap(), updates),
                expected_bag(water[i])
            );
        }
        let epochs = players.each_ref().map(|player| {
            server.lab().peers[&player.address]
                .checkpoint_epoch
                .unwrap()
        });
        // All three reports arrive together. Turn back on a clear route
        // to spend enough slack to refuse the next 400 cm.
        let turn = [[x + 200., y - 80., z], [x - 200., y + 40., z]][actor];
        let mut walk = [[x + 40., y - 10., z], [x, y + 40., z]][actor];
        let mut beyond = walk;
        beyond[0] += 400.;
        let through = [[x + 80., y + 10., z], [x, y + 80., z]][actor];
        let timestamp = 10.0;
        players[actor].exchange(
            &mut server,
            &[
                authored_move(8., turn, Some(MOVEMENT_MODE_WALKING)),
                authored_move(9., walk, Some(MOVEMENT_MODE_WALKING)),
                authored_move(timestamp, beyond, Some(MOVEMENT_MODE_WALKING)),
            ],
        );
        let other_position = [x + 100., y + 40., z];
        if server.reopened {
            players[0].exchange(
                &mut server,
                &[authored_move(
                    timestamp,
                    other_position,
                    Some(MOVEMENT_MODE_WALKING),
                )],
            );
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while players[actor].seen.acks().last() != Some(&timestamp)
            || (server.reopened && players[0].seen.acks().last() != Some(&timestamp))
        {
            assert!(Instant::now() < deadline, "waiting for the walk ACK");
            for player in &mut players {
                player.exchange(&mut server, &[]);
            }
        }
        if server.reopened {
            let moves = &server.lab().peers[&players[0].address].pawn_moves;
            assert_eq!(moves.location.unwrap().0, other_position.map(f64::from));
            assert!(!moves.saves_location);
        }
        let epoch = epochs[actor];
        let moves = &server.lab().peers[&players[actor].address].pawn_moves;
        assert_eq!(moves.location.unwrap().0, walk.map(f64::from));
        assert_eq!(
            (
                moves.counts.positions_accepted,
                moves.counts.positions_rejected
            ),
            (2, 1)
        );
        let accepted = (moves.location, moves.remaining_slack_cm, moves.yaw);
        assert_eq!(moves.yaw, Some(90.));
        // A short step with clear endpoints crosses the cart or bench.
        // The receipt must not change the last accepted move or its budget.
        players[actor].exchange(
            &mut server,
            &[authored_move_with_yaw(
                10.5,
                through,
                Some(MOVEMENT_MODE_WALKING),
                0x8000,
            )],
        );
        players[actor].until(
            &mut server,
            Duration::from_secs(5),
            "crossing receipt",
            |seen, _| seen.acks().last() == Some(&10.5),
        );
        let moves = &server.lab().peers[&players[actor].address].pawn_moves;
        assert_eq!(
            (moves.location, moves.remaining_slack_cm, moves.yaw),
            accepted
        );
        let counts = &moves.counts;
        assert_eq!(
            (counts.positions_accepted, counts.positions_rejected),
            (2, 2)
        );
        let request = SharedObjectMove {
            player_id: ids[actor],
            object,
            expected,
            destination,
        };
        let world = server.app.world_mut();
        let mut live = world.query::<(&crate::simulation::PlayerEpoch, &Position)>();
        assert_eq!(
            live.iter(world)
                .find(|(player, _)| player.0 == epoch)
                .unwrap()
                .1
                .0,
            walk
        );
        let before = capture(world).unwrap();
        let key = keys[actor];
        // Both destinations are within reach. The second clears the bench
        // at both ends but passes through its centre from this generation's
        // cart position. Neither move may change the next capture.
        let across = [Position([x - 60., y + 120., z]), Position([x, y - 20., z])][actor];
        for destination in [bench_position, across] {
            let blocked = SharedObjectMove {
                destination,
                ..request
            };
            let error = move_shared_object(world, key, epoch, &blocked).unwrap_err();
            assert_eq!(
                error.to_string(),
                "network.shared_object_bounds[0] contacts network.shared_object_bounds[1]"
            );
            assert_eq!(capture(world).unwrap(), before);
        }
        // The bench also replicated and is in reach, but only the cart is movable.
        let move_bench = SharedObjectMove {
            object: bench,
            expected: bench_position,
            ..request
        };
        assert_eq!(
            move_shared_object(world, key, epoch, &move_bench)
                .unwrap_err()
                .to_string(),
            "shared object is missing or not movable"
        );
        assert_eq!(capture(world).unwrap(), before);
        assert!(move_shared_object(world, keys[1 - actor], epoch, &request).is_err());
        assert_eq!(capture(world).unwrap(), before);
        let wrong_player = SharedObjectMove {
            player_id: ids[1 - actor],
            ..request
        };
        assert!(move_shared_object(world, key, epoch, &wrong_player).is_err());
        assert_eq!(capture(world).unwrap(), before);
        // The other player has either never moved or walked after an
        // unapplied restore. The cart and destination are within reach
        // from spawn or the later walk, but neither position permits a move.
        let other = 1 - actor;
        let unlocated = SharedObjectMove {
            destination: Position(SPAWN),
            ..wrong_player
        };
        assert_eq!(
            move_shared_object(world, keys[other], epochs[other], &unlocated)
                .unwrap_err()
                .to_string(),
            "shared object move requires a live player location"
        );
        assert_eq!(capture(world).unwrap(), before);
        if !server.reopened {
            // The second player has not moved. Both ends of the sweep
            // clear the configured spawn and the mover stays clear.
            let across_opening = SharedObjectMove {
                destination: Position([x - 60., y, z]),
                ..request
            };
            assert_eq!(
                move_shared_object(world, key, epoch, &across_opening)
                    .unwrap_err()
                    .to_string(),
                "network.shared_object_bounds[0] blocks a live player position"
            );
            assert_eq!(capture(world).unwrap(), before);
            // The cart clears the bench, but its edge would cover the
            // configured opening point for a joining player.
            let on_spawn = SharedObjectMove {
                destination: Position([x + 12., y, z]),
                ..request
            };
            assert_eq!(
                move_shared_object(world, key, epoch, &on_spawn)
                    .unwrap_err()
                    .to_string(),
                "network.shared_object_bounds[0] blocks network.spawn.points[0]"
            );
            assert_eq!(capture(world).unwrap(), before);
            let far = Position([x + 500., y, z]);
            for invalid in [
                far,
                Position([x + 0.5, y, z]),
                Position([x, y, f32::NAN]),
                expected,
            ] {
                let refused = SharedObjectMove {
                    destination: invalid,
                    ..request
                };
                assert!(move_shared_object(world, key, epoch, &refused).is_err());
                assert_eq!(capture(world).unwrap(), before);
            }
            let distant = DomainId(43);
            let entity = world
                .iter_entities()
                .find(|entity| entity.get::<DomainId>() == Some(&object))
                .unwrap()
                .id();
            let incomplete = world.spawn(distant).id();
            assert!(move_shared_object(world, key, epoch, &request).is_err());
            assert_eq!(world.get::<Position>(entity), Some(&expected));
            // Completing this object restores capture, but an in-range
            // destination cannot pull an object from outside reach.
            world.entity_mut(incomplete).insert((MovableObject, far));
            let pull = SharedObjectMove {
                object: distant,
                expected: far,
                ..request
            };
            let complete = capture(world).unwrap();
            assert!(move_shared_object(world, key, epoch, &pull).is_err());
            assert_eq!(capture(world).unwrap(), complete);
            world.despawn(incomplete);
            assert_eq!(capture(world).unwrap(), before);
        } else {
            let blocked_reach = |world: &mut bevy::prelude::World, destination| {
                let before = capture(world).unwrap();
                let blocked = SharedObjectMove {
                    destination,
                    ..request
                };
                let error = move_shared_object(world, key, epoch, &blocked).unwrap_err();
                assert_eq!(
                    error.to_string(),
                    "network.shared_object_bounds[1] blocks shared object reach"
                );
                assert_eq!(capture(world).unwrap(), before);
            };
            // The cart's path is clear and the destination is exactly 200 cm
            // away, but the bench lies between the player and the saved cart.
            blocked_reach(world, destination);

            walk[0] += WALK_STEP_CM;
            let sidestep = authored_move(11., walk, Some(MOVEMENT_MODE_WALKING));
            let player = &mut players[actor];
            player.exchange(&mut server, &[sidestep]);
            player.until(
                &mut server,
                Duration::from_secs(10),
                "the sidestep ACK",
                |seen, _| seen.acks().last() == Some(&11.),
            );
            let moves = &server.lab().peers[&player.address].pawn_moves;
            assert_eq!(moves.location.unwrap().0, walk.map(f64::from));
            let counts = &moves.counts;
            assert_eq!(
                (counts.positions_accepted, counts.positions_rejected),
                (3, 2)
            );
            // The sidestep clears the pickup. Only the player's reach to
            // this alternate destination passes through the bench.
            blocked_reach(server.app.world_mut(), Position([x - 70., y + 88., z]));

            // The first player walked elsewhere without applying the saved
            // position. Touching it with the corner would block both routes.
            assert_eq!(other_saved, [x + 40., y - 10., z].map(f64::from));
            let world = server.app.world_mut();
            let before = capture(world).unwrap();
            let mut over_save = SharedObjectMove {
                destination: Position([x + 52., y - 18., z]),
                ..request
            };
            assert_eq!(
                move_shared_object(world, key, epoch, &over_save)
                    .unwrap_err()
                    .to_string(),
                "network.shared_object_bounds[0] blocks a player return"
            );
            assert_eq!(capture(world).unwrap(), before);
            // With correction disabled, leaving the rounded opening clear
            // suffices even if the cart ends in the drop.
            over_save.destination.0[2] += 25.;
            move_shared_object(world, key, epoch, &over_save).unwrap();
            std::mem::swap(&mut over_save.expected, &mut over_save.destination);
            move_shared_object(world, key, epoch, &over_save).unwrap();
            assert_eq!(capture(world).unwrap(), before);
        }
        // The mover touches the cart's near face. After restart the other
        // player also occupies a distinct point despite the unsaved walk.
        // From (0, 150) to (150, -15) relative to spawn, the cart
        // crosses the other player at (100, 40) with both endpoints clear.
        let other_contacts = server
            .reopened
            .then_some([Position(other_position), Position([x + 150., y - 15., z])]);
        let world = server.app.world_mut();
        let on_mover = Position([walk[0] + 12., walk[1], z]);
        for destination in other_contacts.into_iter().flatten().chain([on_mover]) {
            let before = capture(world).unwrap();
            let blocked = SharedObjectMove {
                destination,
                ..request
            };
            assert_eq!(
                move_shared_object(world, key, epoch, &blocked)
                    .unwrap_err()
                    .to_string(),
                "network.shared_object_bounds[0] blocks a live player position"
            );
            assert_eq!(capture(world).unwrap(), before);
        }
        // The requested route clears the bench and both players.
        move_shared_object(world, key, epoch, &request).unwrap();
        let moved = capture(world).unwrap();
        let stale = SharedObjectMove {
            destination: Position(SPAWN),
            ..request
        };
        assert_eq!(
            move_shared_object(world, key, epoch, &stale)
                .unwrap_err()
                .to_string(),
            "shared object position changed"
        );
        assert_eq!(capture(world).unwrap(), moved);

        // Distinguish the owners' bags in the same generation as the cart.
        let amount = [1, 2][actor];
        consume_water(&mut server, key, epoch, ids[actor], amount);
        water[actor] -= amount as i32;
        let bags = server.registry().inventory_snapshot().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !players.iter().enumerate().all(|(i, player)| {
            let connection = server.lab().peers[&player.address].connection_id.unwrap();
            sees_shared_object(player, CART_ARCHETYPE, destination.0, false)
                && projected_bag(server.lab(), connection, &player.seen.pawn_updates)
                    == expected_bag(water[i])
        }) {
            assert!(
                Instant::now() < deadline,
                "waiting for the cart and both bags"
            );
            for player in &mut players {
                player.exchange(&mut server, &[]);
            }
        }
        let stopped = server.shutdown();
        assert_eq!(stopped.save_failures, 0);
        assert_eq!(stopped.players.len(), 2);
        assert_eq!(
            stopped
                .players
                .projection(keys[1 - actor])
                .unwrap()
                .checkpoint
                .location_cm,
            other_saved
        );
        assert_eq!(
            stopped
                .players
                .projection(key)
                .unwrap()
                .checkpoint
                .location_cm,
            walk.map(f64::from)
        );
        let store = SnapshotStore::open_existing(&config.data_dir).unwrap();
        let saved = store.load_current().unwrap().snapshot;
        assert_eq!(saved.schema_version, SNAPSHOT_SCHEMA_PLAYER_TRANSFERS);
        assert_eq!(
            saved.entities,
            [
                EntityRecord {
                    door: None,
                    id: object,
                    position: destination,
                },
                EntityRecord {
                    door: None,
                    id: bench,
                    position: bench_position,
                },
            ]
        );
        if actor == 0 {
            check_shared_object_permission_pin(&config, &saved);
        }
        let mut stored = saved.native_players.unwrap();
        stored
            .open(
                stopped.players.context(),
                stopped.players.written_under().unwrap(),
            )
            .unwrap();
        assert_eq!(stored, stopped.players);
        let inventory = saved.player_inventory.unwrap();
        assert_eq!(inventory, bags);
        prior = Some((stored, inventory));
    }
}

#[test]
fn current_release_acknowledged_bag_change_survives_shutdown_and_rejoin() {
    check_current_release_bag_rejoin(false);
}

/// Reopen the same store using installed row identities after removing the pak.
#[test]
fn current_release_acknowledged_bag_change_survives_catalog_only_rejoin() {
    check_current_release_bag_rejoin(true);
}

fn check_current_release_bag_rejoin(catalog_only: bool) {
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    // Include the row identities that make ordinary preparation try to build
    // legacy inventory, modifier and stat restore tables.
    let restore_tables = [
        ("Inventory/D_InventoryID.json", "Backpack"),
        ("Items/D_Decayable.json", "AuthoredDecayable"),
        ("Items/D_Equippable.json", "AuthoredEquippable"),
        ("Items/D_Armour.json", "AuthoredArmour"),
        ("Items/D_ArmourSets.json", "AuthoredArmourSet"),
        ("Items/D_ArmourSetBonus.json", "AuthoredArmourBonus"),
        ("Items/D_Alterations.json", "AuthoredAlteration"),
        ("Modifiers/D_ModifierStates.json", "Overburdened"),
    ]
    .map(|(path, name)| (path, crate::pak_writer::table_json(&[name])));
    let extra_tables = if catalog_only {
        &restore_tables[..]
    } else {
        &[]
    };
    let inputs = Inputs::with_release(true, None, &release, extra_tables);
    let pin = ReleaseProfile::load(&release).unwrap().pin;
    assert_eq!(pin.build_id, 27_490_109, "REL-3.1.2");
    assert_eq!(inputs.network_version, 1_206_370_309, "REL-3.1.2");
    assert!(inputs.leave.is_some());
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();
    let limit = Duration::from_secs(5);
    let expected_bag = (bag_literal(2), 2 * WATER_ITEM_WEIGHT + RATION_ITEM_WEIGHT);

    let mut config = Server::resolve_config(&inputs.config);
    assert!(!config.network.installed_row_catalog);
    assert!(config.network.data_pak.as_ref().unwrap().is_file());
    if catalog_only {
        use serde_json::json;
        // The pawn opens an authored base inventory before the projected bag.
        // The recipe only supplies values needed by the native checkpoint.
        let gameplay = config.network.authored_gameplay.as_ref().unwrap();
        let mut recipe: serde_json::Value =
            serde_json::from_slice(&std::fs::read(gameplay).unwrap()).unwrap();
        recipe["tables"]
            .as_object_mut()
            .unwrap()
            .remove(network::MODIFIER_STATES_TABLE)
            .expect("generated profile includes the surveyed modifier table");
        recipe["tables"]["D_Inventory"][0]["Inventories"] = json!([{"RowName": "Bag"}]);
        recipe["tables"]["D_InventoryInfo"] = json!([{
            "Name": "Bag",
            "InventoryID": {"Value": "Backpack"},
            "StartingSlots": 1,
            "SlotTemplate": {"RowName": "Any"}
        }]);
        std::fs::write(gameplay, serde_json::to_vec(&recipe).unwrap()).unwrap();

        let mut tables = network::data_tables(&config.network).unwrap().unwrap();
        let error = network::pawn_tables(Some(&mut tables)).err().unwrap();
        assert!(
            format!("{error:#}").contains("missing authored gameplay table D_Decayable"),
            "{error:#}"
        );
    }
    let mut server = Server::start(&inputs.config);
    assert!(!server.reopened);
    let mut client = enter(&mut server, &inputs, limit);
    let address = client.address;
    let connection = server.lab().peers[&address].connection_id.unwrap();
    assert_eq!(
        projected_bag(
            server.lab(),
            connection,
            client.seen.pawn_updates_before_record(),
        ),
        (bag_literal(3), 3 * WATER_ITEM_WEIGHT + RATION_ITEM_WEIGHT)
    );
    client.until(&mut server, limit, "water depletion", |_, server| {
        let vitals = server.stored(key).unwrap().checkpoint.vitals;
        vitals.water < vitals.max_water
    });
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));
    let pawn_settled = |server: &Server| {
        server.lab().peers[&address]
            .peer
            .actor_channel_settled(PAWN_CHANNEL_INDEX)
    };
    client.until(&mut server, limit, "the initial pawn ACKs", |_, server| {
        pawn_settled(server)
    });

    let before = server.stored(key).unwrap();
    let player_id = before.player_id;
    let epoch = server.lab().peers[&address].checkpoint_epoch.unwrap();
    let before_bag = server.registry().inventory_bag(player_id).unwrap();
    let water_stack_id = before_bag.inventories[0].slots[0].as_ref().unwrap().id;
    let request = PlayerInventoryRequestV1 {
        player_id,
        expected_player_revision: before.revision,
        expected_bag_revision: before_bag.revision,
        action: PlayerInventoryActionV1::Use {
            source: endpoint(&server.app, player_id, "bag", 0),
        },
    };
    let updates_before = client.seen.pawn_updates.len();
    let counts_before = server.sessions().player_bag_projection.unwrap();
    assert_eq!(
        apply_player_inventory_action(server.app.world_mut(), key, epoch, &request).unwrap(),
        InventoryActionOutcomeV1::Applied
    );
    let edited = server.stored(key).unwrap();
    assert_eq!(edited.player_id, player_id);
    assert_eq!(edited.revision, before.revision + 1);
    assert_eq!(
        edited.checkpoint.vitals.water,
        (before.checkpoint.vitals.water + WATER_PER_USE).min(before.checkpoint.vitals.max_water)
    );
    let edited_inventory = server.registry().inventory_snapshot().unwrap();
    let bag = edited_inventory.bag(player_id).unwrap();
    assert_eq!(bag.revision, request.expected_bag_revision + 1);
    let stack = bag.inventories[0].slots[0].as_ref().unwrap();
    assert_eq!(
        (stack.id, stack.item.as_str(), stack.count),
        (water_stack_id, "water", 2)
    );
    assert_eq!(
        bag.consumed
            .iter()
            .find(|row| row.item == "water")
            .map(|row| row.count),
        Some(1)
    );
    // Let the scheduled checkpoint bridge publish the change for one tick.
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
    client.exchange(&mut server, &[]);
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(0));

    client.until(&mut server, limit, "the live bag page", |seen, _| {
        seen.pawn_updates.len() > updates_before
    });
    assert_eq!(client.seen.pawn_updates.len(), updates_before + 1);
    assert_eq!(
        projected_bag(server.lab(), connection, &client.seen.pawn_updates),
        expected_bag
    );
    let counts = server.sessions().player_bag_projection.unwrap();
    assert_eq!(counts.updates_queued, counts_before.updates_queued + 1);
    assert_eq!(counts.slots_queued, counts_before.slots_queued + 1);
    assert_eq!(counts.projection_errors + counts.sessions_closed, 0);

    // Nothing else on the settled pawn was pending when the Use was applied.
    // Verify that this peer's next packet positively ACKs the observed page.
    assert!(!pawn_settled(&server));
    let page = client.seen.last_pawn_update_packet.unwrap();
    let mut notify = server.lab().peers[&address]
        .peer
        .sequencer()
        .notify()
        .clone();
    let bytes = client.exchange(&mut server, &[]);
    let ack = read_packet(&bytes, &client.write).unwrap();
    let mut delivery = None;
    notify
        .update(&ack.header, |sequence, delivered| {
            if sequence == page {
                delivery = Some(delivered);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(delivery, Some(true));
    client.until(&mut server, limit, "the live bag ACK", |_, server| {
        pawn_settled(server)
    });
    assert_eq!(server.lab().peers[&address].checkpoint_epoch, Some(epoch));

    let before_shutdown = server.stored(key).unwrap();
    let stopped = server.shutdown();
    drop(client);
    assert_eq!(stopped.save_failures, 0);
    assert_eq!(stopped.record["sessions"]["closed_by_shutdown"], 1);
    assert_eq!(stopped.players.written_under(), Some(&pin));
    assert_eq!(stopped.players.projection(key), Some(before_shutdown));

    let mut server = if catalog_only {
        let official = config.data_dir.join(network::OFFICIAL_DIR);
        std::fs::create_dir(&official).unwrap();
        let staged_pak = config.network.data_pak.take().unwrap();
        let bytes = std::fs::read(&staged_pak).unwrap();
        network::publish_official_row_catalog(
            &official,
            &staged_pak,
            crate::pak_writer::official_install_record(&bytes, &pin),
        )
        .unwrap();
        let installed_pak = official.join(network::OFFICIAL_DATA_PAK);
        std::fs::remove_file(&installed_pak).unwrap();
        assert!(!staged_pak.exists());
        assert!(!installed_pak.exists());
        assert!(official.join(network::OFFICIAL_ROW_CATALOG).is_file());

        config.network.installed_row_catalog = true;
        Server::start_config(config, None, SnapshotMode::Durable)
    } else {
        Server::start(&inputs.config)
    };
    assert!(server.reopened);
    if catalog_only {
        let (_, _, content) = server.lab().pawn_open.as_ref().unwrap();
        let [base, projected] = content.inventories.as_slice() else {
            panic!("expected the base inventory followed by the projected bag");
        };
        assert_eq!((base.info_row, projected.info_row), (2, 0));
        assert_eq!(base.slots.items, [InventorySlot::empty(1, 0)]);
    }
    assert_eq!(server.stored(key), Some(before_shutdown));
    assert_eq!(
        server.registry().inventory_snapshot(),
        Some(edited_inventory.clone())
    );
    let client = enter(&mut server, &inputs, limit);
    let peer = &server.lab().peers[&client.address];
    assert!(peer.own_record_acked);
    assert_eq!(peer.checkpoint_projection.unwrap().player_id, player_id);
    assert_eq!(
        projected_bag(
            server.lab(),
            peer.connection_id.unwrap(),
            client.seen.pawn_updates_before_record(),
        ),
        expected_bag
    );
    assert_eq!(
        server.registry().inventory_snapshot(),
        Some(edited_inventory)
    );
    assert!(server.sessions().controller_leave.is_none());
    let stopped = server.shutdown();
    assert_eq!(stopped.save_failures, 0);
    assert_eq!(stopped.players.written_under(), Some(&pin));
}

/// Scenario 1: entry in stock order, a walk with acknowledgements, a normal
/// leave, `run`'s shutdown, a second start on the same store, and a rejoin
/// whose first move is corrected to the saved location with the depleted
/// vitals of the first session.
#[test]
fn rehearsal_entry_leave_restart_and_rejoin_at_the_saved_location() {
    check_leave_restart(Inputs::new(false), false);
}

#[test]
fn current_release_cancel_resume_leave_restart_and_rejoin() {
    check_leave_restart(Inputs::new(false), true);
}

fn check_leave_restart(inputs: Inputs, cancel: bool) {
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();

    // ---- first process
    let mut server = Server::start(&inputs.config);
    assert!(!server.reopened);
    let fresh = server.initial_vitals.unwrap();
    let mut client = enter(&mut server, &inputs, Duration::from_secs(5));
    client.seen.assert_hosted_map();
    assert_eq!(
        client.seen.pawn_location,
        Some(quantize_spawn_vector(SPAWN).unwrap()),
        "the pawn opens at the spawn point"
    );
    assert!(client.seen.between("record", "frozen release") < Duration::from_secs(3));
    let mut at = SPAWN;
    let mut timestamp = 10.0;
    for step in 1..=WALK_MOVES {
        at = [
            SPAWN[0] + WALK_STEP_CM * f32::from(step),
            SPAWN[1],
            SPAWN[2],
        ];
        if cancel && step == WALK_MOVES / 2 {
            let epoch = server.lab().peers[&client.address]
                .checkpoint_epoch
                .unwrap();
            let before = server.stored(key).unwrap().checkpoint.vitals;
            client.queue_leave(LeaveProspectSessionType::Quit);
            client.exchange(&mut server, &[]);
            assert_eq!(
                server.registry().leave_status(key, epoch).unwrap().phase,
                LeavePhase::Pending
            );
            client.queue_leave_request(ControllerLeaveRequest::Cancel);
            client.exchange(&mut server, &[]);
            assert!(client.seen.completions.is_empty());
            assert!(server.registry().is_activated(epoch));
            client.until(
                &mut server,
                Duration::from_secs(3),
                "food to decrease after cancel",
                |_, server| server.stored(key).unwrap().checkpoint.vitals.food < before.food,
            );
        }
        timestamp += MOVE_SECONDS;
        client.exchange(
            &mut server,
            &[authored_move(timestamp, at, Some(MOVEMENT_MODE_WALKING))],
        );
    }
    assert_eq!(at[0] - SPAWN[0], 3_000.0, "30 m walked");
    let last = timestamp;
    client.until(
        &mut server,
        Duration::from_secs(3),
        "the last move's ack",
        |seen, _| seen.acks().last() == Some(&last),
    );
    assert!(client.seen.acks().len() >= 5, "{:?}", client.seen.acks());
    assert!(
        client
            .seen
            .responses
            .iter()
            .all(|response| matches!(response, MoveResponse::Ack(_))),
        "a new player is never corrected"
    );
    // Consumption debited the live player.
    let depleted = server.stored(key).unwrap().checkpoint.vitals;
    assert!(depleted.food < fresh.food, "{depleted:?} vs {fresh:?}");
    leave(&mut client, &mut server);
    let left = server.stored(key).unwrap().checkpoint;
    assert_eq!(left.location_cm, at.map(f64::from), "saved at the leave");
    assert!(left.vitals.food < fresh.food && left.vitals.water < fresh.water);
    assert!(client.seen.refused.is_none() && !client.seen.closed_by_server);
    let status = server.status();
    let sessions = server.sessions();
    assert_eq!(sessions.initialisation_slots_recorded, 1);
    assert_eq!(sessions.players_finalised, 1);
    assert_eq!(sessions.frozen_movement_releases_sent, 1);
    assert_eq!(sessions.checkpoint_locations_unapplied, Some(0));
    let saved = sessions.checkpoint_saved_locations.unwrap();
    let attempts = 1 + u64::from(cancel);
    assert_eq!((saved.saved_at_leave, saved.refused), (attempts, 0));
    assert_eq!(sessions.checkpoint_relocation.unwrap().started, 0);
    let transport = sessions.controller_leave.unwrap();
    assert_eq!(
        (
            transport.intents_accepted,
            transport.completions_admitted,
            transport.completion_prefix_acked
        ),
        (attempts, 1, 1)
    );
    assert_eq!(transport.cancel_suppressions, u64::from(cancel));
    let begin = controller_field(&status, SERVER_BEGIN_PLAYER_INITIALISATION_FIELD_INDEX);
    assert_eq!(begin["disposition"], "Recognized");
    assert_eq!(begin["count"], 1);
    assert!(movement_row(&status)["count"].as_u64().unwrap() >= u64::from(WALK_MOVES));
    assert_eq!(status["player_leave"]["cutoffs_accepted"], attempts);
    assert_eq!(status["player_leave"]["durable"], 1);
    assert_eq!(status["save_failures"], 0);
    if cancel {
        // Reopen the leave generation itself. A final save could hide a stale cutoff.
        let data_dir = server.config.data_dir.clone();
        let receipt = server.registry().leave_counts().last_durable.unwrap();
        drop(client);
        drop(server);
        wait_for_store_unlock(&data_dir);
        let loaded = SnapshotStore::open_existing(&data_dir)
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        assert_eq!(loaded.selected_generation, receipt.generation);
        assert_eq!(loaded.snapshot.tick, receipt.tick);
    } else {
        let stopped = server.shutdown();
        drop(client);
        assert_eq!(stopped.save_failures, 0);
        assert!(stopped.commits >= 2, "the leave's save and the final save");
        let record = &stopped.record;
        assert_eq!(
            record["sessions"]["closed_by_shutdown"], 0,
            "no session left"
        );
        assert_eq!(record["player_leave"]["detached_settled"], 1);
        assert_eq!(record["player_leave"]["pending"], 0);
        assert_eq!(record["player_leave"]["failed"], 0);
        assert_eq!(
            movement_row(record)["count"],
            movement_row(&status)["count"],
            "pawn_receive survives teardown"
        );
        assert_eq!(
            stopped.players.projection(key).unwrap().checkpoint,
            left,
            "the final save keeps the leave's checkpoint"
        );
    }
    // ---- second process, reading everything from the data directory
    let mut server = Server::start(&inputs.config);
    assert!(server.reopened);
    let stored = server.stored(key).unwrap();
    assert_eq!(stored.checkpoint, left);
    let mut client = enter(&mut server, &inputs, Duration::from_secs(10));
    client.seen.assert_hosted_map();
    assert_eq!(
        client.seen.pawn_location,
        Some(quantize_spawn_vector(SPAWN).unwrap()),
        "the early pawn opens at the spawn point"
    );
    // This client moves only once released, so the pending relocation holds
    // the release for its whole bound and the correction follows it.
    let held = client.seen.between("record", "frozen release");
    assert!(
        held >= RELOCATION_RELEASE_HOLD - Duration::from_millis(250),
        "{held:?}"
    );
    assert_eq!(server.sessions().checkpoint_relocation.unwrap().pending, 1);
    // Stored vitals reach the pawn before its record: the first session's.
    let first_update = client.seen.position("pawn update");
    assert!(first_update < client.seen.position("record"));
    let values = vitals_update(
        server.lab(),
        &client.seen.pawn_updates[0],
        client.seen.pawn_character_state.unwrap(),
    );
    assert_eq!(values, with_alive(left.vitals));
    assert_ne!(left.vitals, fresh);
    assert!(client.seen.responses.is_empty(), "no move yet");
    // The first move, from where the pawn opened, is answered by a correction.
    let first = 50.0;
    client.exchange(
        &mut server,
        &[authored_move(first, SPAWN, Some(MOVEMENT_MODE_WALKING))],
    );
    client.until(
        &mut server,
        Duration::from_secs(3),
        "a move response",
        |seen, _| !seen.responses.is_empty(),
    );
    let target = [at[0], at[1], at[2] + CLEARANCE_CM];
    assert_eq!(
        client.seen.responses,
        [MoveResponse::Correction(MoveCorrection {
            timestamp: first,
            location: target,
            velocity: [0.0; 3],
            rotation: None,
            base: None,
            bone: None,
            mode: Some(MOVEMENT_MODE_FALLING),
            base_relative: false,
            root_motion: None,
        })]
    );
    // The client reports a position near the target: applied, then acks.
    let mut timestamp = first;
    for drop_cm in [10.0, 30.0, 50.0] {
        timestamp += MOVE_SECONDS;
        client.exchange(
            &mut server,
            &[authored_move(
                timestamp,
                [target[0], target[1], target[2] - drop_cm],
                Some(MOVEMENT_MODE_FALLING),
            )],
        );
    }
    let newest = timestamp;
    client.until(
        &mut server,
        Duration::from_secs(3),
        "acks after the correction",
        |seen, _| seen.acks().last() == Some(&newest),
    );
    let relocation = server.sessions().checkpoint_relocation.unwrap();
    assert_eq!(
        (relocation.started, relocation.applied, relocation.failed),
        (1, 1, 0)
    );
    assert_eq!(relocation.corrections_sent, 1);
    assert_eq!((relocation.pending, relocation.releases_held), (0, 0));
    // Walking on, the lab's periodic pass (every LOCATION_SAVE_INTERVAL since
    // bind) saves the latest accepted location in the real schedule, before
    // any leave: one the client reported after the correction applied.
    let mut reported: Vec<[f32; 3]> = [10.0, 30.0, 50.0]
        .map(|drop_cm| [target[0], target[1], target[2] - drop_cm])
        .to_vec();
    let mut position = reported[2];
    let deadline = Instant::now() + LOCATION_SAVE_INTERVAL + Duration::from_secs(1);
    while server.sessions().checkpoint_saved_locations.unwrap().saved == 0 {
        assert!(Instant::now() < deadline, "no periodic location save");
        position[0] += 20.0;
        timestamp += MOVE_SECONDS;
        reported.push(position);
        client.exchange(
            &mut server,
            &[authored_move(
                timestamp,
                position,
                Some(MOVEMENT_MODE_WALKING),
            )],
        );
    }
    let periodic = server.stored(key).unwrap().checkpoint;
    assert!(
        reported
            .iter()
            .any(|location| location.map(f64::from) == periodic.location_cm),
        "{periodic:?}"
    );
    assert_eq!(periodic.vitals.max_food, left.vitals.max_food);
    let saved = server.sessions().checkpoint_saved_locations.unwrap();
    assert_eq!(
        (
            saved.saved,
            saved.saved_at_leave,
            saved.refused,
            saved.withheld
        ),
        (1, 0, 0, 0)
    );
    // A few more accepted moves: the teardown flush has a newer one to save.
    for _ in 0..3 {
        position[0] += 20.0;
        timestamp += MOVE_SECONDS;
        client.exchange(
            &mut server,
            &[authored_move(
                timestamp,
                position,
                Some(MOVEMENT_MODE_WALKING),
            )],
        );
    }
    let newest = timestamp;
    client.until(
        &mut server,
        Duration::from_secs(3),
        "the last move's ack",
        |seen, _| seen.acks().last() == Some(&newest),
    );
    let sessions = server.sessions();
    assert_eq!(sessions.checkpoint_locations_unapplied, Some(0));
    assert_eq!(sessions.frozen_movement_releases_sent, 1);
    assert_eq!(sessions.players_finalised, 1);
    // The run loop's periodic autosave ran beside the location saves.
    assert!(server.commits >= 2, "{} commits", server.commits);
    let status = server.status();
    assert_eq!(status["save_failures"], 0);
    movement_row(&status);
    // Shutdown with the player still connected: teardown tells the client
    // and saves its latest location before the final save.
    let stopped = server.shutdown();
    after_shutdown(&mut client);
    assert!(client.seen.closed_by_server, "{:?}", client.seen.log);
    assert!(
        client.seen.refused.is_some(),
        "a host-closed Failure precedes the close"
    );
    drop(client);
    assert_eq!(stopped.save_failures, 0);
    assert_eq!(stopped.record["sessions"]["closed_by_shutdown"], 1);
    assert_eq!(
        stopped.record["sessions"]["checkpoint_saved_locations"]["saved"],
        2
    );
    let last = stopped.players.projection(key).unwrap().checkpoint;
    assert_eq!(last.location_cm, position.map(f64::from));
    // A third start reopens the store once more.
    let server = Server::start(&inputs.config);
    assert!(server.reopened);
    assert_eq!(server.stored(key).unwrap().checkpoint, last);
    server.shutdown();
}

/// Scenario 2: the starter bag reaches the client as slot deltas before its
/// record, decodes to the authored rows and counts, and arrives again after
/// a leave and a restart on the same store.
#[test]
fn rehearsal_bag_projection_survives_leave_and_restart() {
    let inputs = Inputs::new(true);
    let mut server = Server::start(&inputs.config);
    let expected = (bag_literal(3), 3 * WATER_ITEM_WEIGHT + RATION_ITEM_WEIGHT);
    for process in 0..2 {
        let mut client = enter(&mut server, &inputs, Duration::from_secs(5));
        let connection = server.lab().peers[&client.address].connection_id.unwrap();
        let seen = &client.seen;
        assert_eq!(
            projected_bag(server.lab(), connection, seen.pawn_updates_before_record()),
            expected,
            "process {process}: the bag precedes the record"
        );
        assert_eq!(
            projected_bag(server.lab(), connection, &seen.pawn_updates),
            expected,
            "process {process}: nothing changes it later"
        );
        let projection = server.sessions().player_bag_projection.unwrap();
        assert!(projection.updates_queued >= 1, "{projection:?}");
        leave(&mut client, &mut server);
        let stopped = server.shutdown();
        drop(client);
        assert_eq!(stopped.save_failures, 0);
        assert_eq!(stopped.record["player_leave"]["detached_settled"], 1);
        server = Server::start(&inputs.config);
        assert!(server.reopened);
    }
    server.shutdown();
}

#[test]
fn rehearsal_existing_bag_and_location_commit_in_the_same_leave_generation() {
    let inputs = Inputs::new(true);
    let mut config = Server::resolve_config(&inputs.config);
    // Keep this rehearsal's leave save independent of the periodic writer.
    config.autosave_seconds = 60;
    let start = || Server::start_config(config.clone(), None, SnapshotMode::Durable);
    let key = PlayerKey::new(ACCOUNT, SLOT).unwrap();

    // Seed a preexisting schema-15 store through native issuance and save.
    let (_, players) = network::prepare_run_with_tick_hz(
        &config.network,
        network::peer_lab_config(&config.network),
        config.tick_hz,
    )
    .unwrap();
    let players = players.unwrap();
    let mut vitals = players.initial_vitals;
    vitals.water -= 50;
    let seed = network::fresh_player_snapshot(Some(&players));
    let mut app = build_app(&config, &seed).unwrap();
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .reserve(
            key,
            1,
            PlayerCheckpoint {
                vitals,
                location_cm: SPAWN.map(f64::from),
            },
        )
        .unwrap();
    let player_id = activate_player(app.world_mut(), 1).unwrap().player_id;
    let seed = capture(app.world_mut()).unwrap();
    let initial_write = SnapshotStore::open(&config.data_dir)
        .unwrap()
        .save_new(&seed)
        .unwrap();
    drop(app);

    let mut server = start();
    assert!(server.reopened);
    assert_eq!(
        server.registry().inventory_snapshot(),
        seed.player_inventory
    );
    server
        .app
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(1));
    let mut client = enter(&mut server, &inputs, Duration::from_secs(5));
    let epoch = server.lab().peers[&client.address]
        .checkpoint_epoch
        .unwrap();
    let location = [SPAWN[0] + WALK_STEP_CM, SPAWN[1], SPAWN[2]];
    let timestamp = 10.0;
    client.exchange(
        &mut server,
        &[authored_move(
            timestamp,
            location,
            Some(MOVEMENT_MODE_WALKING),
        )],
    );
    client.until(
        &mut server,
        Duration::from_secs(3),
        "the move ACK before leave",
        |seen, _| seen.acks().last() == Some(&timestamp),
    );
    // Advance to the last tick before a scheduled food debit.
    let tick_hz = u64::from(config.tick_hz);
    let food_rate =
        u64::try_from(config.network.player_consumption.as_ref().unwrap().food).unwrap();
    assert!(
        food_rate > 0 && tick_hz.is_multiple_of(food_rate),
        "the rehearsal requires an integral number of ticks per food debit",
    );
    let ticks_per_debit = tick_hz / food_rate;
    let tick = |server: &Server| server.app.world().resource::<SimulationClock>().tick;
    client.until(
        &mut server,
        Duration::from_secs(3),
        "a food debit tick",
        |_, server| (tick(server) + 1).is_multiple_of(ticks_per_debit),
    );
    let before_tick = tick(&server);
    let before = server.stored(key).unwrap();
    assert_eq!(before.player_id, player_id);
    assert_eq!(before.checkpoint.location_cm, SPAWN.map(f64::from));
    assert!(before.checkpoint.vitals.food > 0);
    let mut request = PlayerInventoryRequestV1 {
        player_id,
        expected_player_revision: before.revision,
        expected_bag_revision: server.registry().inventory_bag(player_id).unwrap().revision,
        action: PlayerInventoryActionV1::Use {
            source: endpoint(&server.app, player_id, "bag", 0),
        },
    };
    assert_eq!(
        apply_player_inventory_action(server.app.world_mut(), key, epoch, &request).unwrap(),
        InventoryActionOutcomeV1::Applied
    );
    let edited_inventory = server.registry().inventory_snapshot().unwrap();
    let bag = edited_inventory.bag(player_id).unwrap();
    assert_eq!(bag.revision, request.expected_bag_revision + 1);
    assert_eq!(bag.inventories[0].slots[0].as_ref().unwrap().count, 2);
    assert_eq!(
        bag.consumed
            .iter()
            .find(|row| row.item == "water")
            .unwrap()
            .count,
        1
    );

    // No projection or fixed tick between the live Use and the leave poll.
    client.queue_leave(LeaveProspectSessionType::ReturnToTitlescreen);
    client.exchange(&mut server, &[]);
    assert_eq!(tick(&server), before_tick + 1);
    assert!(client.seen.completions.is_empty());
    let cutoff = server.registry().leave_status(key, epoch).unwrap();
    assert_eq!(cutoff.phase, LeavePhase::Pending);
    let mut expected = before;
    expected.revision += 2; // One for Use, one for the location.
    expected.checkpoint.vitals.water += WATER_PER_USE;
    expected.checkpoint.location_cm = location.map(f64::from);
    assert_eq!(cutoff.revision, expected.revision);
    assert_eq!(server.stored(key), Some(expected));
    assert_eq!(
        server
            .sessions()
            .checkpoint_saved_locations
            .unwrap()
            .saved_at_leave,
        1
    );
    request.expected_player_revision = expected.revision;
    request.expected_bag_revision = bag.revision;
    let refused =
        apply_player_inventory_action(server.app.world_mut(), key, epoch, &request).unwrap_err();
    assert_eq!(refused.to_string(), "player inventory authority refused");

    let later = [location[0] + WALK_STEP_CM, location[1], location[2]];
    client.exchange(
        &mut server,
        &[authored_move(
            timestamp + MOVE_SECONDS,
            later,
            Some(MOVEMENT_MODE_WALKING),
        )],
    );
    finish_leave(&mut client, &mut server);
    let counts = server.registry().leave_counts();
    assert_eq!(
        (
            counts.cutoffs_accepted,
            counts.durable,
            counts.detached_settled
        ),
        (1, 1, 1)
    );
    assert_eq!(server.stored(key), Some(expected));
    assert_eq!(server.save_failures, 0);
    assert_eq!(server.save_submissions, 1);
    let receipt = counts.last_durable.unwrap();
    assert_eq!(receipt.generation, initial_write.generation + 1);
    assert_eq!(receipt.tick, before_tick + 1);

    // Reopen the leave writer's generation without a final shutdown save.
    drop(client);
    drop(server);
    wait_for_store_unlock(&config.data_dir);
    let mut loaded = SnapshotStore::open_existing(&config.data_dir)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert!(!loaded.recovered_previous);
    assert_eq!(loaded.selected_generation, receipt.generation);
    assert_eq!(loaded.snapshot.tick, receipt.tick);
    network::open_player_snapshot(&mut loaded.snapshot, Some(&players)).unwrap();
    assert_eq!(
        loaded.snapshot.native_players.unwrap().projection(key),
        Some(expected)
    );
    assert_eq!(loaded.snapshot.player_inventory, Some(edited_inventory));

    let mut server = start();
    assert!(server.reopened);
    assert_eq!(server.stored(key), Some(expected));
    let mut client = StockClient::connect(&mut server, &inputs, ACCOUNT, true);
    client.until(
        &mut server,
        Duration::from_secs(5),
        "the returning own record",
        |seen, _| seen.own_record_packet.is_some(),
    );
    let connection = server.lab().peers[&client.address].connection_id.unwrap();
    assert_eq!(
        projected_bag(
            server.lab(),
            connection,
            client.seen.pawn_updates_before_record()
        ),
        (bag_literal(2), 2 * WATER_ITEM_WEIGHT + RATION_ITEM_WEIGHT)
    );
    assert_eq!(server.sessions().checkpoint_relocation.unwrap().pending, 1);
    server.shutdown();
}

/// Scenario 3: a client that never sends Begin. It gets the early pawn and
/// ClientRestart, then goes silent; the idle bound removes it with no
/// reservation or saved location; shutdown is clean and the store reopens.
#[test]
fn rehearsal_a_client_without_begin_times_out_with_nothing_stored() {
    let inputs = Inputs::new(false);
    let mut server = Server::start(&inputs.config);
    let mut client = StockClient::connect(&mut server, &inputs, ACCOUNT, false);
    client.until(
        &mut server,
        Duration::from_secs(5),
        "ClientRestart",
        |seen, _| seen.restart.is_some(),
    );
    assert_eq!(client.seen.restart, client.seen.pawn);
    assert!(!client.seen.begin_sent);
    let address = client.address;
    assert!(server.lab().peers[&address].checkpoint_epoch.is_none());
    // Silence: nothing more is sent, not even an ACK.
    let silent = Instant::now();
    wait_lab(
        &mut server,
        SESSION_TIMEOUT + Duration::from_secs(2),
        "the idle removal",
        |lab| !lab.peers.contains_key(&address),
    );
    assert!(silent.elapsed() >= SESSION_TIMEOUT - Duration::from_millis(100));
    let sessions = server.sessions();
    assert_eq!(
        sessions.closed_by_timeout + sessions.closed_by_delivery_stall,
        1
    );
    assert_eq!(sessions.initialisation_slots_recorded, 0);
    assert_eq!(sessions.players_finalised, 0);
    assert_eq!(sessions.checkpoint_locations_unapplied, Some(0));
    assert_eq!(
        sessions.checkpoint_saved_locations.unwrap(),
        crate::experimental::peer_lab::SavedLocationCounts::default()
    );
    assert_eq!(server.lab().next_checkpoint_epoch, 1);
    assert!(server.registry().active_epochs().is_empty());
    assert!(server.registry().snapshot().is_empty());
    let status = server.status();
    assert!(
        status["controller_receive"]["fields"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["index"] != SERVER_BEGIN_PLAYER_INITIALISATION_FIELD_INDEX),
        "no Begin received"
    );
    let stopped = server.shutdown();
    drop(client);
    assert_eq!(stopped.save_failures, 0);
    assert!(stopped.players.is_empty());
    assert_eq!(stopped.record["sessions"]["closed_by_shutdown"], 0);
    let server = Server::start(&inputs.config);
    assert!(server.reopened);
    assert!(server.registry().snapshot().is_empty());
    server.shutdown();
}

/// Scenario 3 with a client that keeps its connection alive: it ACKs every
/// server packet, as a client parked on a loading screen may (F-1199 saw a
/// stalled stock client stay connected until its run's own bound), but never
/// sends Begin. The idle timeout needs a silent client, the delivery bound a
/// lack of ACK progress, and the friends-query deadline starts only after
/// Begin, so only `network.begin_timeout_seconds` bounds this wait for
/// identity (without it the session holds its slot, early pawn and spawn
/// point: [`rehearsal_without_a_begin_timeout_a_keepalive_client_stays_joined`]).
/// It is closed and removed past the limit; nothing is reserved or stored,
/// and shutdown and reopening are clean.
#[test]
fn rehearsal_a_keepalive_client_without_begin_is_timed_out() {
    let inputs = Inputs::with_begin_timeout(false, Some(BEGIN_TIMEOUT));
    let mut server = Server::start(&inputs.config);
    assert_eq!(server.lab().begin_timeout(), Some(BEGIN_TIMEOUT));
    let mut client = keepalive_client(&mut server, &inputs);
    let address = client.address;
    let start = Instant::now();
    while server.lab().peers.contains_key(&address)
        && start.elapsed() < BEGIN_TIMEOUT + SESSION_TIMEOUT
    {
        client.exchange(&mut server, &[]);
    }
    assert!(
        !server.lab().peers.contains_key(&address),
        "still joined after {:?} of ACKs without Begin: {}",
        start.elapsed(),
        serde_json::json!(server.sessions())
    );
    // Measured from Join, which the client sent on Welcome.
    assert!(client.seen.at[client.seen.position("welcome")].elapsed() >= BEGIN_TIMEOUT);
    // The client is told: one more exchange reads the close if it is still
    // in flight.
    client.exchange(&mut server, &[]);
    assert!(client.seen.closed_by_server, "a control close");
    assert!(client.seen.refused.is_none());
    assert!(!client.seen.begin_sent);
    let sessions = server.sessions();
    assert_eq!(sessions.closed_awaiting_begin, Some(1));
    assert_eq!(
        (
            sessions.closed_by_timeout,
            sessions.closed_by_delivery_stall,
            sessions.closed_by_friends_query_timeout,
            sessions.closed_failed,
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(sessions.joined, 0);
    assert_eq!(sessions.initialisation_slots_recorded, 0);
    assert_eq!(server.lab().next_checkpoint_epoch, 1, "nothing reserved");
    assert!(server.registry().active_epochs().is_empty());
    assert!(server.registry().snapshot().is_empty(), "nothing stored");
    let stopped = server.shutdown();
    drop(client);
    assert_eq!(stopped.save_failures, 0);
    assert!(stopped.players.is_empty());
    assert_eq!(stopped.record["sessions"]["closed_by_shutdown"], 0);
    assert_eq!(stopped.record["sessions"]["closed_awaiting_begin"], 1);
    let server = Server::start(&inputs.config);
    assert!(server.reopened);
    assert!(server.registry().snapshot().is_empty());
    server.shutdown();
}

/// The default: with `network.begin_timeout_seconds` absent, the same
/// keepalive client is still joined after the same interval, holding its
/// slot and early pawn, and the session counts carry no
/// `closed_awaiting_begin`. The option is what removes it.
#[test]
fn rehearsal_without_a_begin_timeout_a_keepalive_client_stays_joined() {
    let inputs = Inputs::new(false);
    let mut server = Server::start(&inputs.config);
    assert_eq!(server.lab().begin_timeout(), None);
    let mut client = keepalive_client(&mut server, &inputs);
    let address = client.address;
    let start = Instant::now();
    while start.elapsed() < BEGIN_TIMEOUT + SESSION_TIMEOUT {
        client.exchange(&mut server, &[]);
    }
    let entry = &server.lab().peers[&address];
    assert_eq!(entry.admission.state, ClientLoginState::Joined);
    assert!(entry.peer.has_actor_channel(PAWN_CHANNEL_INDEX));
    assert!(!client.seen.closed_by_server);
    let sessions = server.sessions();
    assert_eq!(sessions.joined, 1);
    assert_eq!(sessions.closed_awaiting_begin, None);
    assert!(
        !serde_json::to_string(&sessions)
            .unwrap()
            .contains("closed_awaiting_begin")
    );
    assert_eq!(server.lab().next_checkpoint_epoch, 1, "nothing reserved");
    assert!(server.registry().snapshot().is_empty(), "nothing stored");
    let stopped = server.shutdown();
    drop(client);
    assert_eq!(stopped.save_failures, 0);
    assert_eq!(stopped.record["sessions"]["closed_by_shutdown"], 1);
    assert!(
        stopped.record["sessions"]
            .get("closed_awaiting_begin")
            .is_none()
    );
}

/// A client that enters as far as ClientRestart (the early pawn's) and never
/// sends Begin.
fn keepalive_client(server: &mut Server, inputs: &Inputs) -> StockClient {
    let mut client = StockClient::connect(server, inputs, ACCOUNT, false);
    client.until(
        server,
        Duration::from_secs(5),
        "ClientRestart",
        |seen, _| seen.restart.is_some(),
    );
    assert_eq!(client.seen.restart, client.seen.pawn);
    client
}

#[path = "door_rehearsal.rs"]
mod door_rehearsal;
