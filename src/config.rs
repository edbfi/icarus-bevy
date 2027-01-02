use std::{
    fs::OpenOptions,
    io::Read,
    net::Ipv4Addr,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};

use crate::experimental::admission::JoinPassword;

pub(crate) const MAX_CONFIG_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub data_dir: PathBuf,
    pub tick_hz: u32,
    pub max_catch_up_ticks: u32,
    pub autosave_seconds: u64,
    pub shutdown_timeout_seconds: u64,
    pub status_interval_seconds: u64,
    /// Experimental session layer; last so TOML writes it as a `[network]` table.
    pub network: NetworkConfig,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("work/runtime"),
            tick_hz: 30,
            max_catch_up_ticks: 4,
            autosave_seconds: 60,
            shutdown_timeout_seconds: 10,
            status_interval_seconds: 10,
            network: NetworkConfig::default(),
        }
    }
}

/// Largest accepted `network.max_players`.
pub const MAX_NETWORK_PLAYERS: u32 = 64;
/// Largest accepted `network.session_timeout_seconds`.
pub const MAX_SESSION_TIMEOUT_SECONDS: u64 = 600;
/// Smallest nonzero `network.begin_timeout_seconds`.
pub const MIN_BEGIN_TIMEOUT_SECONDS: u64 = 5;
/// Largest accepted `network.begin_timeout_seconds` (one hour).
pub const MAX_BEGIN_TIMEOUT_SECONDS: u64 = 3_600;
/// Largest accepted `network.server_frozen_movement_release_delay_ms` (10 minutes).
pub const MAX_FROZEN_MOVEMENT_RELEASE_DELAY_MS: u64 = 600_000;

/// One independently authored foundation object in a checkpoint world.
/// Its domain ID, position and any door state persist. The player context pins the
/// declaration, including permission to move it through a server action.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SharedObjectConfig {
    pub id: u64,
    pub position_cm: [i32; 3],
    #[serde(default)]
    pub archetype: String,
    #[serde(default)]
    pub package: String,
    #[serde(default)]
    pub checksum: u32,
    #[serde(default)]
    pub movable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<DoorConfig>,
}

/// Operator-selected row names. A door always starts closed and stationary.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DoorConfig {
    pub item: String,
    pub interactable: String,
    pub interaction: String,
    /// Quarter turns about world Z. Bounds stay in world coordinates.
    #[serde(default)]
    pub yaw_degrees: u16,
}

/// An authored, axis-aligned box centred on the shared object's live position.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SharedObjectBounds {
    pub id: u64,
    pub half_extents_cm: [u32; 3],
}

/// Independently authored standing clearance around the actor position.
/// Use positive whole centimetres. A lowered actor still needs standing clearance.
/// No game dimensions are assumed. Omission retains point clearance.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlayerBody {
    pub half_width_cm: u32,
    pub below_actor_cm: u32,
    pub above_actor_cm: u32,
    /// Use a capsule with radius half_width_cm and allow a walking step
    /// of at most this height. The radius must fit above and below the actor.
    /// Omit to keep the original square body and store binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_height_cm: Option<u32>,
}

/// EXPERIMENTAL opt-in UDP session layer (`[network]`), built from the
/// loopback peer lab. It demonstrates no ICARUS compatibility and runs no
/// gameplay; disabled by default.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    /// Authored fresh-world checkpoints. The delayed pawn exchange is
    /// unqualified with stock clients; absence retains the ordinary path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_persistence: Option<PlayerPersistenceConfig>,
    /// Experimental foundation objects ordered by increasing domain ID.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_objects: Vec<SharedObjectConfig>,
    /// Optional object collision. When enabled, cover every shared ID in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_object_bounds: Vec<SharedObjectBounds>,
    /// Optional player clearance against declared shared object bounds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_body: Option<PlayerBody>,
    /// Independently authored inventory recipe for fresh stores (schemas 15–17).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_inventory: Option<PathBuf>,
    #[serde(skip_serializing_if = "is_false")]
    pub player_inventory_transfers: bool,
    /// Schema 17 retains a starting balance for each assigned character.
    #[serde(skip_serializing_if = "is_false")]
    pub player_inventory_assignments: bool,
    /// EXPERIMENTAL, default absent; requires `player_persistence` and
    /// `player_inventory`. An independently authored JSON binding of every
    /// recipe inventory and item key to data.pak row identities (no values).
    /// Each player's own bag is then replicated to that player's pawn as
    /// inventory slot deltas. Session-only: excluded from every player input
    /// and recipe digest, so stores reopen unchanged. Unqualified with a stock
    /// client; client inventory actions are not handled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_inventory_projection: Option<PathBuf>,
    /// EXPERIMENTAL: explicitly dispatch the selected ordinary controller leave
    /// protocol against authored checkpoints. Codec qualification alone never
    /// enables this policy. Default false; stock-client completion is unqualified.
    pub authored_controller_leave: bool,
    /// Independent integer vital units per simulated second; requires checkpoints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_consumption: Option<crate::native_player_runtime::ConsumptionConfig>,
    /// Opt-in authored health loss while needs are empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_depletion_damage: Option<crate::native_player_runtime::DepletionDamageConfig>,
    /// Explicit bounded Steam hosting; absent retains the loopback lab.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hosting: Option<crate::native_hosting::HostingConfig>,
    /// Explicit independently authored seed and FLOD bootstrap, requiring a release profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authored_world: Option<crate::authored_world_bootstrap::AuthoredWorldBootstrap>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub controller_startup: Vec<crate::experimental::peer_lab::ControllerStartupAction>,
    /// EXPERIMENTAL, default false; requires `player_persistence`. Open the
    /// pawn right after the controller, as without checkpoints, before the
    /// client's Begin and character profile identify its checkpoint; then
    /// publish the checkpoint's vitals to that pawn. A returning player's
    /// stored location is left unapplied and counted. Session ordering only:
    /// excluded from every player input digest, so stores reopen unchanged.
    /// Refused by `run --private-leave-proof`. Unqualified with a stock client.
    #[serde(default, skip_serializing_if = "is_false")]
    pub checkpoint_pawn_before_identity: bool,
    /// EXPERIMENTAL, default false; requires `player_persistence` and
    /// `pawn_move_acks`. Save each player's last accepted move location (the
    /// session location F-1128 bounds) as their checkpoint's location, through
    /// the ordinary checkpoint edit rules: before an authored leave's cut-off,
    /// every 10 s and when the network owner stops; never while a relocation
    /// is pending. No schema, input or digest changes, so stores reopen
    /// unchanged with it off. Refused by `run --private-leave-proof`.
    /// Unqualified with a stock client.
    #[serde(default, skip_serializing_if = "is_false")]
    pub checkpoint_saved_locations: bool,
    /// EXPERIMENTAL, default false; requires `checkpoint_pawn_before_identity`
    /// and `pawn_move_acks`. A returning player whose stored location differs
    /// from where the early pawn opened is moved there by a movement
    /// correction (stored location raised 50 cm, zero velocity, Falling) in
    /// answer to a client move, resent at a bounded rate until a move near it
    /// arrives, and otherwise given up and counted. Session behaviour only.
    /// Refused by `run --private-leave-proof`. Unqualified with a stock client.
    #[serde(default, skip_serializing_if = "is_false")]
    pub checkpoint_location_correction: bool,
    /// Native policy, default false; requires `enabled`. While no session is
    /// joined (`sessions.joined == 0`, including before the first join) the
    /// world clock is paused: no simulation tick completes, so nothing phased
    /// by the durable tick advances (the authored clock, consumption, modifier
    /// ticks, replication extraction). A join unpauses in the same update;
    /// the last close pauses within one update. Fixed-step time keeps
    /// flowing, so resuming causes no catch-up burst. Wall-time values (the
    /// GameState world time, a preserved world's `TimeOfDay`, level time),
    /// autosave and session timeouts keep running. `run` refuses
    /// `--max-ticks` (and so `--compressed`) with it, since an empty server
    /// never reaches a tick target. Modelled on observations of other builds,
    /// carried from their scope and not established for the pinned release:
    /// build 26613688 (F-1271, legacy scope) and an unscoped run whose evidence
    /// label names 3.0.31 (F-895) gained about 14 s per 120 s empty, and there a
    /// joined player lifted the pause. This pause advances 0, not 14.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pause_when_empty: bool,
    pub enabled: bool,
    /// IPv4 address to bind; nonloopback requires authenticated hosting.
    pub bind: Ipv4Addr,
    /// UDP port; zero selects an ephemeral port. The default matches the game
    /// port the offline reference probe targets; no compatibility is implied.
    pub port: u16,
    /// Admission occupancy limit; the official documented player limit is 8.
    pub max_players: u32,
    /// The operator's join password, as the official server's `JoinPassword`:
    /// absent or empty admits without one; otherwise a Login whose URL
    /// `password` option differs (ASCII case ignored) is refused with
    /// `Invalid Password` before the capacity checks. At most 64 UTF-16
    /// units, no control characters, no `?` (it delimits login options).
    /// Never printed: `check-config` omits it and records show only whether
    /// one is set.
    #[serde(skip_serializing, deserialize_with = "join_password")]
    pub join_password: JoinPassword,
    /// Native timeout for no accepted incoming packet, outstanding sent packets
    /// with no ACK/NAK progress, or an unanswered friends query (N-019).
    /// Removal is local; reconnect may be needed.
    pub session_timeout_seconds: u64,
    /// Native policy, default `0` (no limit, omitted when serialized): the
    /// longest a joined session may go without its Begin
    /// (`ServerBeginPlayerInitialisation`, controller field 124) recording a
    /// character slot, measured from Join; otherwise
    /// [`MIN_BEGIN_TIMEOUT_SECONDS`]`..=`[`MAX_BEGIN_TIMEOUT_SECONDS`]. A
    /// session past it is sent a control close and removed: its player slot,
    /// channels, identifiers and early pawn are released; nothing is stored,
    /// since no reservation precedes Begin. The other bounds need a silent
    /// client, stalled ACKs or a sent friends query, so without this a client
    /// that keeps ACKing but never sends Begin holds its slot indefinitely.
    /// No recorded run measures how long a stock client takes to send Begin,
    /// so any value is a guess. `run --private-leave-proof` refuses it.
    #[serde(skip_serializing_if = "is_zero")]
    pub begin_timeout_seconds: u64,
    /// Optional release TOML (such as `config/release.toml`; relative paths use
    /// the working directory). When set, it is loaded and validated before the
    /// socket binds, and a Hello whose network version differs from its
    /// checksum is answered with Upgrade. Unset accepts any Hello version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_profile: Option<PathBuf>,
    /// Optional `Icarus/Content/Data/data.pak` of the free official dedicated
    /// server (fetched at install time, F-828). When set, it is opened before
    /// the socket binds, and its data tables give replicated row handles
    /// their indices (saved session flags; F-830).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_pak: Option<PathBuf>,
    /// Use the verified row identities installed under the server data
    /// directory. Hosting and player persistence require an explicit choice
    /// between this setting and `data_pak`.
    #[serde(skip_serializing_if = "is_false")]
    pub installed_row_catalog: bool,
    /// Independently authored gameplay JSON, required with protocol row
    /// identities. Never an export of packaged gameplay values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authored_gameplay: Option<PathBuf>,
    /// Independently authored, strict JSON declaration for schema-4/7/11 native
    /// spatial replication. Relative paths use the working directory. Ignored
    /// when networking is disabled; absence retains ordinary session behavior.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authored_replication: Option<PathBuf>,
    /// EXPERIMENTAL: replicate each finalised player's
    /// `UReplicatedConnectedPlayer` record under the GameState's
    /// `ConnectedPlayers` (Mode A). Default on; records still need a release
    /// profile naming the record class and the pawn, GameState and PlayerState
    /// opens, and are otherwise left off. `false` makes a comparison run.
    pub connected_player_records: bool,
    /// EXPERIMENTAL: after each player's pawn open, send one reliable
    /// PlayerController property update with handle 17 `Pawn` and handle 20
    /// `IcarusPlayerCharacter` referencing that pawn: the controller pawn the
    /// connected-player record's finalisation check compares (F-1074). Default
    /// on, as the original sends them; unqualified with a stock client.
    /// Needs a release profile with the controller and pawn opens and is
    /// otherwise left off. `false` makes a comparison run.
    pub controller_possession_properties: bool,
    /// EXPERIMENTAL: release each player's pawn from frozen movement. The
    /// pawn still opens with `bServerFrozenMovement` true, as the original
    /// does (F-797, F-1099); once a positive ACK settles the bunch that
    /// created the player's own connected-player record (its finalisation,
    /// F-1077), and [`Self::server_frozen_movement_release_delay_ms`] later,
    /// one unreliable pawn property update sets it false, as the original
    /// does (F-1099), sent again if NAKed. Default on; unqualified with a
    /// stock client. Needs the pawn open and connected-player records and is
    /// otherwise left off. `false` makes a comparison run.
    pub server_frozen_movement_release: bool,
    /// Milliseconds between the record's ACK and the release, so a client
    /// change can be attributed to it; `0..=`[`MAX_FROZEN_MOVEMENT_RELEASE_DELAY_MS`].
    pub server_frozen_movement_release_delay_ms: u64,
    /// EXPERIMENTAL: decode each player's packed moves (pawn field 39) and,
    /// at most every 100 ms and only after a new move, acknowledge the newest
    /// by arrival with one unreliable good-move response (field 30), as the
    /// original does; keep its location as session state within authored
    /// bounds (F-1127, F-1128). Default off: the next connected
    /// run sends only the pawn unfreeze (`docs/gates.md`); unqualified with a
    /// stock client. Needs the pawn open and is otherwise left off.
    pub pawn_move_acks: bool,
    /// EXPERIMENTAL, default false; requires `pawn_move_acks`. Accepted pawn
    /// locations are applied to server-owned Bevy entities keyed by the live
    /// checkpoint epoch. The entities are session state and are never written
    /// into the native world snapshot. Unqualified with a stock client.
    #[serde(default, skip_serializing_if = "is_false")]
    pub authoritative_movement: bool,
    /// EXPERIMENTAL, default false. Requires `pawn_move_acks` and
    /// `authoritative_movement`. Answer refused positions with the last
    /// accepted location and movement mode, or the opening before the first
    /// accepted move. Zero velocity, no rotation (F-1737). Session only,
    /// unqualified with a stock client.
    #[serde(default, skip_serializing_if = "is_false")]
    pub refused_walk_correction: bool,
    /// EXPERIMENTAL, default false; requires `pawn_move_acks`. Each joined
    /// player's PlayerState and pawn are opened on every other joined player's
    /// connection, follow the owner's accepted locations and close when the
    /// owner leaves (F-1557). Other players' inventories are never sent.
    /// Unqualified with a stock client.
    #[serde(default, skip_serializing_if = "is_false")]
    pub remote_player_pawns: bool,
    /// RESERVED, must stay `false`: level visibility actors (dispatching a
    /// client's field-82 level visibility reports, F-1052, and opening each
    /// newly visible level's actors) are a visibility effect that
    /// `docs/gates.md` ("Before enabling visibility dispatch or effects")
    /// still blocks, so the server binary can never turn them on: `true`
    /// fails validation with [`LEVEL_VISIBILITY_ACTORS_GATED`]. The key is
    /// kept so that it is recognised and refused rather than silently
    /// ignored. Only the bounded join probe enables the feature
    /// (`--level-visibility-actors true`), through the lab API, to qualify
    /// the gate's remaining clauses in a connected run.
    pub level_visibility_actors: bool,
    /// `[network.spawn]`: operator spawn points (centimetres, optional yaw
    /// in degrees), at most 64, each component within ±1,048,576 cm, handed
    /// out round-robin by join to the pawn and controller opens (F-1139).
    /// Empty (the default) keeps the plan's location, the origin. Positions
    /// come from the operator's own knowledge of the map; the server ships
    /// no map data. Needs the release's controller open. Last, so TOML
    /// writes it after the `[network]` values.
    #[serde(skip_serializing_if = "crate::spawn_placement::SpawnConfig::is_empty")]
    pub spawn: crate::spawn_placement::SpawnConfig,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            player_persistence: None,
            shared_objects: Vec::new(),
            shared_object_bounds: Vec::new(),
            player_body: None,
            player_inventory: None,
            player_inventory_transfers: false,
            player_inventory_assignments: false,
            player_inventory_projection: None,
            authored_controller_leave: false,
            player_consumption: None,
            player_depletion_damage: None,
            hosting: None,
            authored_world: None,
            enabled: false,
            controller_startup: Vec::new(),
            checkpoint_pawn_before_identity: false,
            checkpoint_saved_locations: false,
            checkpoint_location_correction: false,
            pause_when_empty: false,
            bind: Ipv4Addr::LOCALHOST,
            port: 17_777,
            max_players: 8,
            join_password: JoinPassword::NONE,
            session_timeout_seconds: 30,
            begin_timeout_seconds: 0,
            release_profile: None,
            data_pak: None,
            installed_row_catalog: false,
            authored_gameplay: None,
            authored_replication: None,
            connected_player_records: true,
            controller_possession_properties: true,
            server_frozen_movement_release: true,
            server_frozen_movement_release_delay_ms: 0,
            pawn_move_acks: false,
            authoritative_movement: false,
            refused_walk_correction: false,
            remote_player_pawns: false,
            level_visibility_actors: false,
            spawn: crate::spawn_placement::SpawnConfig::default(),
        }
    }
}

/// Explicit context for the authored player-store experiment. Kept
/// independently of hosting so an offline reopen validates the same inputs.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlayerPersistenceConfig {
    pub prospect_id: String,
    pub map_url: String,
    pub prospect_row: String,
    pub difficulty: u8,
}

/// `network.join_password`, refused without quoting it. Read as any TOML
/// value first: serde's own type error for a non-string (a numeric password,
/// say) would quote the value.
fn join_password<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<JoinPassword, D::Error> {
    let toml::Value::String(text) = toml::Value::deserialize(deserializer)? else {
        return Err(serde::de::Error::custom(
            "network.join_password must be a string",
        ));
    };
    JoinPassword::new(&text)
        .map_err(|rules| serde::de::Error::custom(format_args!("network.join_password {rules}")))
}

/// A TOML error as its message and position. The default rendering quotes
/// the offending source line, which may be the join password's.
fn parse_error(text: &str, error: &toml::de::Error) -> anyhow::Error {
    let position = error
        .span()
        .and_then(|span| text.get(..span.start))
        .map(|before| {
            let line = before.matches('\n').count() + 1;
            let column = before.len() - before.rfind('\n').map_or(0, |at| at + 1) + 1;
            format!(" at line {line}, column {column}")
        })
        .unwrap_or_default();
    anyhow::anyhow!("{}{position}", error.message().trim_end())
}

/// Why `[network] level_visibility_actors = true` is refused.
pub const LEVEL_VISIBILITY_ACTORS_GATED: &str = "network.level_visibility_actors is reserved and must be false: opening a level's actors after a level visibility report is gated (docs/gates.md, \"Before enabling visibility dispatch or effects\"); the server cannot enable it, only the bounded join probe can (--level-visibility-actors true)";

impl NetworkConfig {
    pub fn validate(&self) -> Result<()> {
        crate::network::shared_objects::validate(self)?;
        ensure!(
            !self.installed_row_catalog || self.data_pak.is_none(),
            "network.installed_row_catalog conflicts with network.data_pak"
        );
        ensure!(
            !self.installed_row_catalog
                || (self.release_profile.is_some() && self.authored_gameplay.is_some()),
            "network.installed_row_catalog requires a release profile and authored gameplay"
        );
        ensure!(
            !self.authored_controller_leave || self.player_persistence.is_some(),
            "network.authored_controller_leave requires player persistence"
        );
        ensure!(
            !self.checkpoint_pawn_before_identity || self.player_persistence.is_some(),
            "network.checkpoint_pawn_before_identity requires player persistence"
        );
        ensure!(
            !self.checkpoint_saved_locations
                || (self.player_persistence.is_some() && self.pawn_move_acks),
            "network.checkpoint_saved_locations requires player persistence and network.pawn_move_acks"
        );
        ensure!(
            !self.checkpoint_location_correction
                || (self.checkpoint_pawn_before_identity && self.pawn_move_acks),
            "network.checkpoint_location_correction requires network.checkpoint_pawn_before_identity and network.pawn_move_acks"
        );
        ensure!(
            !self.pause_when_empty || self.enabled,
            "network.pause_when_empty requires network.enabled"
        );
        ensure!(
            !self.refused_walk_correction || (self.pawn_move_acks && self.authoritative_movement),
            "network.refused_walk_correction requires network.pawn_move_acks and network.authoritative_movement"
        );
        ensure!(
            !self.authoritative_movement || self.pawn_move_acks,
            "network.authoritative_movement requires network.pawn_move_acks"
        );
        ensure!(
            !self.remote_player_pawns || self.pawn_move_acks,
            "network.remote_player_pawns requires network.pawn_move_acks"
        );
        if let Some(damage) = self.player_depletion_damage {
            damage.validate()?;
            ensure!(
                self.player_consumption.is_some() && self.player_persistence.is_some(),
                "player depletion damage requires player consumption and persistence"
            );
        }
        if let Some(consumption) = self.player_consumption {
            consumption.validate()?;
            ensure!(
                self.player_persistence.is_some(),
                "player consumption requires player persistence"
            );
        }
        ensure!(
            self.player_inventory.is_none() || self.player_persistence.is_some(),
            "player inventory requires player persistence"
        );
        ensure!(
            !self.player_inventory_transfers
                || (self.player_inventory.is_some() && self.player_persistence.is_some()),
            "network.player_inventory_transfers requires inventory and player persistence"
        );
        ensure!(
            !self.player_inventory_assignments || self.player_inventory_transfers,
            "network.player_inventory_assignments requires network.player_inventory_transfers"
        );
        ensure!(
            self.player_inventory_projection.is_none()
                || (self.player_inventory.is_some() && self.player_persistence.is_some()),
            "network.player_inventory_projection requires player persistence and network.player_inventory"
        );
        if let Some(players) = &self.player_persistence {
            ensure!(
                self.release_profile.is_some()
                    && self.authored_gameplay.is_some()
                    && (self.data_pak.is_some() || self.installed_row_catalog)
                    && self.authored_world.is_some(),
                "player persistence requires release, authored world, gameplay and protocol catalog"
            );
            ensure!(
                self.authored_replication.is_none(),
                "player persistence does not support native world composition"
            );
            ensure!(
                !players.prospect_id.is_empty()
                    && players.prospect_id.len() <= 63
                    && !players.prospect_row.is_empty()
                    && players.prospect_row.len() <= 63
                    && players.difficulty <= 4,
                "invalid player persistence context"
            );
            crate::experimental::session_open::map_level_chain(&players.map_url)?;
            if self.enabled {
                let hosting = self
                    .hosting
                    .as_ref()
                    .context("player persistence networking requires authenticated hosting")?;
                ensure!(
                    hosting.prospect_id == players.prospect_id
                        && hosting.map_url == players.map_url
                        && hosting.prospect_row == players.prospect_row
                        && hosting.difficulty == players.difficulty,
                    "player persistence context disagrees with hosting"
                );
            }
        }
        if let Some(hosting) = &self.hosting {
            hosting.validate(self)?;
        }
        ensure!(!self.level_visibility_actors, LEVEL_VISIBILITY_ACTORS_GATED);
        if let Some(world) = &self.authored_world {
            world.validate()?;
            ensure!(
                world.clock.is_none() || self.player_persistence.is_some(),
                "authored clock requires player persistence schema 14"
            );
            ensure!(
                self.release_profile.is_some(),
                "network.authored_world requires a release profile"
            );
        }
        ensure!(
            self.controller_startup.len() <= 32,
            "network.controller_startup exceeds 32 actions"
        );
        ensure!(
            self.bind.is_loopback() || self.hosting.is_some(),
            "network.bind must be an IPv4 loopback address unless network.hosting is configured"
        );
        ensure!(
            (1..=MAX_NETWORK_PLAYERS).contains(&self.max_players),
            "network.max_players must be 1..={MAX_NETWORK_PLAYERS}"
        );
        ensure!(
            (1..=MAX_SESSION_TIMEOUT_SECONDS).contains(&self.session_timeout_seconds),
            "network.session_timeout_seconds must be 1..={MAX_SESSION_TIMEOUT_SECONDS}"
        );
        ensure!(
            self.begin_timeout_seconds == 0
                || (MIN_BEGIN_TIMEOUT_SECONDS..=MAX_BEGIN_TIMEOUT_SECONDS)
                    .contains(&self.begin_timeout_seconds),
            "network.begin_timeout_seconds must be 0 (no limit) or \
             {MIN_BEGIN_TIMEOUT_SECONDS}..={MAX_BEGIN_TIMEOUT_SECONDS}"
        );
        // Begin answers a controller open, which exists only with a release
        // profile; without one the limit would close every joined session.
        ensure!(
            self.begin_timeout_seconds == 0 || self.release_profile.is_some(),
            "network.begin_timeout_seconds requires network.release_profile"
        );
        ensure!(
            self.server_frozen_movement_release_delay_ms <= MAX_FROZEN_MOVEMENT_RELEASE_DELAY_MS,
            "network.server_frozen_movement_release_delay_ms must be 0..={MAX_FROZEN_MOVEMENT_RELEASE_DELAY_MS}"
        );
        ensure!(
            self.release_profile
                .as_ref()
                .is_none_or(|path| !path.as_os_str().is_empty()),
            "network.release_profile is empty"
        );
        ensure!(
            self.data_pak
                .as_ref()
                .is_none_or(|path| !path.as_os_str().is_empty()),
            "network.data_pak is empty"
        );
        ensure!(
            self.authored_gameplay
                .as_ref()
                .is_none_or(|path| !path.as_os_str().is_empty()),
            "network.authored_gameplay is empty"
        );
        ensure!(
            self.authored_replication
                .as_ref()
                .is_none_or(|path| !path.as_os_str().is_empty()),
            "network.authored_replication is empty"
        );
        self.spawn.validate()?;
        ensure!(
            self.spawn.is_empty() || self.release_profile.is_some(),
            "network.spawn requires a release profile"
        );
        Ok(())
    }

    pub fn session_timeout(&self) -> Duration {
        Duration::from_secs(self.session_timeout_seconds)
    }

    /// `network.begin_timeout_seconds` as a limit; `None` when `0`.
    pub fn begin_timeout(&self) -> Option<Duration> {
        (self.begin_timeout_seconds != 0).then(|| Duration::from_secs(self.begin_timeout_seconds))
    }

    pub fn server_frozen_movement_release_delay(&self) -> Duration {
        Duration::from_millis(self.server_frozen_movement_release_delay_ms)
    }
}

#[derive(Args, Debug, Default)]
pub struct ConfigOptions {
    /// Replace TOML startup actions in flag order; clear them with [] in TOML.
    #[arg(long, value_enum)]
    pub controller_startup: Option<Vec<crate::experimental::peer_lab::ControllerStartupAction>>,
    /// Read up to 64 KiB of native TOML. Relative data paths use the working directory.
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Experimental simulation rate, pending reference-server measurements.
    #[arg(long)]
    pub tick_hz: Option<u32>,
    #[arg(long)]
    pub autosave_seconds: Option<u64>,
    /// UDP port of the experimental `[network]` session layer (0: ephemeral);
    /// does not enable it.
    #[arg(long)]
    pub network_port: Option<u16>,
    /// Authored schema-4/7/11 replication declaration (strict JSON). Ignored when
    /// networking is disabled; otherwise requires a release session plan.
    #[arg(long)]
    pub authored_replication: Option<PathBuf>,
}

impl ConfigOptions {
    pub fn resolve(&self) -> Result<ServerConfig> {
        let mut config = match &self.config {
            Some(path) => {
                let text = read_configuration(path)
                    .with_context(|| format!("read configuration {}", path.display()))?;
                toml::from_str::<ServerConfig>(&text)
                    .map_err(|error| parse_error(&text, &error))
                    .context("parse native configuration")?
            }
            None => ServerConfig::default(),
        };
        if let Some(path) = &self.data_dir {
            config.data_dir.clone_from(path);
        }
        if let Some(hz) = self.tick_hz {
            config.tick_hz = hz;
        }
        if let Some(seconds) = self.autosave_seconds {
            config.autosave_seconds = seconds;
        }
        if let Some(port) = self.network_port {
            config.network.port = port;
        }
        if let Some(path) = &self.authored_replication {
            config.network.authored_replication = Some(path.clone());
        }
        if let Some(actions) = &self.controller_startup {
            config.network.controller_startup.clone_from(actions);
        }
        config.validate()?;
        Ok(config)
    }
}

/// Read a bounded (64 KiB) regular-file text input such as a configuration
/// or release profile.
pub(crate) fn read_configuration(path: &Path) -> Result<String> {
    // Follow normal config symlinks, but check the opened handle so a FIFO
    // cannot block startup or replace a regular file between path checks.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(crate::nonblocking_flag())
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "configuration input must be a regular file"
    );
    ensure!(
        metadata.len() <= MAX_CONFIG_BYTES,
        "configuration exceeds 64 KiB limit"
    );
    let mut text = String::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_string(&mut text)?;
    // The metadata bound alone does not cover growth after the handle check.
    ensure!(
        text.len() as u64 <= MAX_CONFIG_BYTES,
        "configuration exceeds 64 KiB limit"
    );
    Ok(text)
}

impl ServerConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.data_dir.as_os_str().is_empty(), "data_dir is empty");
        ensure!((1..=240).contains(&self.tick_hz), "tick_hz must be 1..=240");
        ensure!(
            (1..=16).contains(&self.max_catch_up_ticks),
            "max_catch_up_ticks must be 1..=16"
        );
        ensure!(
            (1..=3600).contains(&self.autosave_seconds),
            "autosave_seconds must be 1..=3600"
        );
        ensure!(
            (1..=300).contains(&self.shutdown_timeout_seconds),
            "shutdown_timeout_seconds must be 1..=300"
        );
        ensure!(
            (1..=3600).contains(&self.status_interval_seconds),
            "status_interval_seconds must be 1..=3600"
        );
        if let Some(clock) = self
            .network
            .authored_world
            .as_ref()
            .and_then(|world| world.clock.as_ref())
        {
            ensure!(
                clock.tick_hz == self.tick_hz,
                "authored clock tick_hz differs from server tick_hz"
            );
        }
        self.network.validate()
    }

    pub fn tick_interval(&self) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(self.tick_hz))
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub(crate) fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[cfg(test)]
mod installed_row_catalog_config_tests {
    use super::*;

    #[test]
    fn installed_row_catalog_rejects_an_explicit_pak() {
        let config = NetworkConfig {
            release_profile: Some("authored-release.toml".into()),
            authored_gameplay: Some("authored.json".into()),
            data_pak: Some("authored.pak".into()),
            installed_row_catalog: true,
            ..Default::default()
        };
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            "network.installed_row_catalog conflicts with network.data_pak"
        );
    }

    #[test]
    fn installed_row_catalog_requires_both_release_and_authored_gameplay() {
        for (release, gameplay) in [(true, false), (false, true), (false, false)] {
            let config = NetworkConfig {
                release_profile: release.then(|| "authored-release.toml".into()),
                authored_gameplay: gameplay.then(|| "authored.json".into()),
                installed_row_catalog: true,
                ..Default::default()
            };
            assert_eq!(
                config.validate().unwrap_err().to_string(),
                "network.installed_row_catalog requires a release profile and authored gameplay"
            );
        }
    }
}

#[cfg(test)]
mod authored_clock_config_tests {
    use super::*;
    use crate::authored_world_bootstrap::{AuthoredClockConfig, AuthoredWorldBootstrap};
    fn offline() -> ServerConfig {
        ServerConfig {
            network: NetworkConfig {
                release_profile: Some("authored-release.toml".into()),
                data_pak: Some("authored.pak".into()),
                authored_gameplay: Some("authored.json".into()),
                player_persistence: Some(PlayerPersistenceConfig {
                    prospect_id: "authored".into(),
                    map_url: "/Authored/Map".into(),
                    prospect_row: "AuthoredRow".into(),
                    difficulty: 2,
                }),
                authored_world: Some(AuthoredWorldBootstrap {
                    seed: 42,
                    seed_initialised: true,
                    flod_tile_count: 0,
                    clock: Some(AuthoredClockConfig {
                        initial_minute: 480,
                        seconds_per_day: 3600,
                        tick_hz: 30,
                    }),
                }),
                ..NetworkConfig::default()
            },
            ..ServerConfig::default()
        }
    }
    #[test]
    fn offline_clock_requires_player_context_and_matching_actual_tick_rate() {
        let mut config = offline();
        assert!(config.validate().is_ok());
        config.tick_hz = 60;
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("tick_hz")
        );
        config.tick_hz = 30;
        config.network.player_persistence = None;
        assert!(
            config
                .network
                .validate()
                .unwrap_err()
                .to_string()
                .contains("requires player persistence")
        );
    }
    #[test]
    fn invalid_authored_clock_is_rejected_even_without_networking() {
        let mut config = offline();
        assert!(!config.network.enabled);
        config
            .network
            .authored_world
            .as_mut()
            .unwrap()
            .clock
            .as_mut()
            .unwrap()
            .seconds_per_day = 0;
        assert!(config.validate().is_err());
    }
    #[test]
    fn omitted_clock_keeps_ordinary_tick_rate_configuration_valid() {
        let mut config = offline();
        config.network.authored_world.as_mut().unwrap().clock = None;
        config.tick_hz = 60;
        assert!(config.validate().is_ok());
        config.network.player_persistence = None;
        assert!(config.validate().is_ok());
    }
}

#[cfg(test)]
mod checkpoint_early_pawn_config_tests {
    use super::*;

    fn persistent() -> NetworkConfig {
        NetworkConfig {
            release_profile: Some("authored-release.toml".into()),
            data_pak: Some("authored.pak".into()),
            authored_gameplay: Some("authored.json".into()),
            player_persistence: Some(PlayerPersistenceConfig {
                prospect_id: "authored".into(),
                map_url: "/Authored/Map".into(),
                prospect_row: "AuthoredRow".into(),
                difficulty: 2,
            }),
            authored_world: Some(crate::authored_world_bootstrap::AuthoredWorldBootstrap {
                seed: 42,
                seed_initialised: true,
                flod_tile_count: 0,
                clock: None,
            }),
            ..NetworkConfig::default()
        }
    }

    #[test]
    fn default_off_omitted_when_false_and_requires_persistence() {
        let parsed: ServerConfig = toml::from_str("").unwrap();
        assert!(!parsed.network.checkpoint_pawn_before_identity);
        let parsed: ServerConfig =
            toml::from_str("[network]\ncheckpoint_pawn_before_identity = true\n").unwrap();
        assert!(parsed.network.checkpoint_pawn_before_identity);
        // Off, both serialized forms are exactly those of a config without the key.
        let mut network = persistent();
        let toml_before = toml::to_string(&network).unwrap();
        let json_before = serde_json::to_vec(&network).unwrap();
        assert!(!toml_before.contains("checkpoint_pawn_before_identity"));
        network.checkpoint_pawn_before_identity = false;
        assert_eq!(toml::to_string(&network).unwrap(), toml_before);
        assert_eq!(serde_json::to_vec(&network).unwrap(), json_before);
        assert!(network.validate().is_ok());
        network.checkpoint_pawn_before_identity = true;
        assert!(network.validate().is_ok());
        let written = toml::to_string(&network).unwrap();
        assert!(written.contains("checkpoint_pawn_before_identity = true"));
        assert_eq!(toml::from_str::<NetworkConfig>(&written).unwrap(), network);
        network.player_persistence = None;
        assert_eq!(
            network.validate().unwrap_err().to_string(),
            "network.checkpoint_pawn_before_identity requires player persistence"
        );
        let mut plain = NetworkConfig::default();
        assert!(plain.validate().is_ok());
        plain.checkpoint_pawn_before_identity = true;
        assert!(plain.validate().is_err());
    }
}

#[cfg(test)]
mod begin_timeout_config_tests {
    use super::*;

    #[test]
    fn default_absent_omitted_and_bounded() {
        let parsed: ServerConfig = toml::from_str("").unwrap();
        assert_eq!(parsed.network.begin_timeout_seconds, 0);
        assert_eq!(parsed.network.begin_timeout(), None);
        // Absent or 0, both serialized forms are exactly the default's.
        let mut network = NetworkConfig::default();
        let toml_before = toml::to_string(&network).unwrap();
        let json_before = serde_json::to_vec(&network).unwrap();
        assert!(!toml_before.contains("begin_timeout_seconds"));
        let parsed: ServerConfig =
            toml::from_str("[network]\nbegin_timeout_seconds = 0\n").unwrap();
        assert_eq!(parsed.network, network);
        assert_eq!(toml::to_string(&parsed.network).unwrap(), toml_before);
        assert_eq!(serde_json::to_vec(&parsed.network).unwrap(), json_before);
        // Without a release profile no controller opens, so no Begin can come.
        network.begin_timeout_seconds = 60;
        assert_eq!(
            network.validate().unwrap_err().to_string(),
            "network.begin_timeout_seconds requires network.release_profile"
        );
        network.release_profile = Some("authored-release.toml".into());
        for seconds in [0, MIN_BEGIN_TIMEOUT_SECONDS, 60, MAX_BEGIN_TIMEOUT_SECONDS] {
            network.begin_timeout_seconds = seconds;
            assert!(network.validate().is_ok(), "{seconds}");
            assert_eq!(
                network.begin_timeout(),
                (seconds != 0).then(|| Duration::from_secs(seconds))
            );
        }
        let written = toml::to_string(&network).unwrap();
        assert!(written.contains("begin_timeout_seconds = 3600"));
        assert_eq!(toml::from_str::<NetworkConfig>(&written).unwrap(), network);
        for seconds in [
            1,
            MIN_BEGIN_TIMEOUT_SECONDS - 1,
            MAX_BEGIN_TIMEOUT_SECONDS + 1,
            u64::MAX,
        ] {
            network.begin_timeout_seconds = seconds;
            assert_eq!(
                network.validate().unwrap_err().to_string(),
                "network.begin_timeout_seconds must be 0 (no limit) or 5..=3600",
                "{seconds}"
            );
        }
        for invalid in [
            "[network]\nbegin_timeout_seconds = -1\n",
            "[network]\nbegin_timeout_seconds = \"5\"\n",
            "[network]\nbegin_timeout_seconds = 5.0\n",
        ] {
            assert!(
                toml::from_str::<ServerConfig>(invalid).is_err(),
                "{invalid}"
            );
        }
        // Independent of the session timeout and of player persistence.
        let parsed: ServerConfig = toml::from_str(
            "[network]\nrelease_profile = \"authored-release.toml\"\n\
             session_timeout_seconds = 600\nbegin_timeout_seconds = 5\n",
        )
        .unwrap();
        assert!(parsed.validate().is_ok());
        assert_eq!(parsed.network.begin_timeout(), Some(Duration::from_secs(5)));
    }
}

#[cfg(test)]
mod player_inventory_projection_config_tests {
    use super::*;

    fn persistent() -> NetworkConfig {
        NetworkConfig {
            release_profile: Some("authored-release.toml".into()),
            data_pak: Some("authored.pak".into()),
            authored_gameplay: Some("authored.json".into()),
            player_persistence: Some(PlayerPersistenceConfig {
                prospect_id: "authored".into(),
                map_url: "/Authored/Map".into(),
                prospect_row: "AuthoredRow".into(),
                difficulty: 2,
            }),
            authored_world: Some(crate::authored_world_bootstrap::AuthoredWorldBootstrap {
                seed: 42,
                seed_initialised: true,
                flod_tile_count: 0,
                clock: None,
            }),
            ..NetworkConfig::default()
        }
    }

    #[test]
    fn default_absent_omitted_and_requires_persistence_and_inventory() {
        let parsed: ServerConfig = toml::from_str("").unwrap();
        assert_eq!(parsed.network.player_inventory_projection, None);
        let parsed: ServerConfig =
            toml::from_str("[network]\nplayer_inventory_projection = \"authored-binding.json\"\n")
                .unwrap();
        assert_eq!(
            parsed.network.player_inventory_projection,
            Some(PathBuf::from("authored-binding.json"))
        );
        // Absent, both serialized forms are exactly those of a config without the key.
        let mut network = persistent();
        network.player_inventory = Some("authored-recipe.json".into());
        let toml_before = toml::to_string(&network).unwrap();
        let json_before = serde_json::to_vec(&network).unwrap();
        assert!(!toml_before.contains("player_inventory_projection"));
        assert!(network.validate().is_ok());
        network.player_inventory_projection = Some("authored-binding.json".into());
        assert!(network.validate().is_ok());
        let written = toml::to_string(&network).unwrap();
        assert!(written.contains("player_inventory_projection = \"authored-binding.json\""));
        assert_eq!(toml::from_str::<NetworkConfig>(&written).unwrap(), network);
        network.player_inventory_projection = None;
        assert_eq!(toml::to_string(&network).unwrap(), toml_before);
        assert_eq!(serde_json::to_vec(&network).unwrap(), json_before);
        let refusal = "network.player_inventory_projection requires player persistence and network.player_inventory";
        // Without the bag recipe it projects.
        let mut without_recipe = persistent();
        without_recipe.player_inventory_projection = Some("authored-binding.json".into());
        assert_eq!(without_recipe.validate().unwrap_err().to_string(), refusal);
        // Without persistence or the recipe.
        let mut plain = NetworkConfig {
            player_inventory_projection: Some("authored-binding.json".into()),
            ..NetworkConfig::default()
        };
        assert_eq!(plain.validate().unwrap_err().to_string(), refusal);
        // With the recipe but no persistence, the inventory check refuses first.
        plain.player_inventory = Some("authored-recipe.json".into());
        assert_eq!(
            plain.validate().unwrap_err().to_string(),
            "player inventory requires player persistence"
        );
    }
}

#[cfg(test)]
mod checkpoint_location_config_tests {
    use super::*;

    fn persistent() -> NetworkConfig {
        NetworkConfig {
            release_profile: Some("authored-release.toml".into()),
            data_pak: Some("authored.pak".into()),
            authored_gameplay: Some("authored.json".into()),
            player_persistence: Some(PlayerPersistenceConfig {
                prospect_id: "authored".into(),
                map_url: "/Authored/Map".into(),
                prospect_row: "AuthoredRow".into(),
                difficulty: 2,
            }),
            authored_world: Some(crate::authored_world_bootstrap::AuthoredWorldBootstrap {
                seed: 42,
                seed_initialised: true,
                flod_tile_count: 0,
                clock: None,
            }),
            ..NetworkConfig::default()
        }
    }

    const SAVED: &str =
        "network.checkpoint_saved_locations requires player persistence and network.pawn_move_acks";
    const CORRECTION: &str = "network.checkpoint_location_correction requires network.checkpoint_pawn_before_identity and network.pawn_move_acks";

    #[test]
    fn both_default_off_are_omitted_when_false_and_parse_when_set() {
        let parsed: ServerConfig = toml::from_str("").unwrap();
        assert!(!parsed.network.checkpoint_saved_locations);
        assert!(!parsed.network.checkpoint_location_correction);
        let parsed: ServerConfig = toml::from_str(
            "[network]\ncheckpoint_saved_locations = true\ncheckpoint_location_correction = true\n",
        )
        .unwrap();
        assert!(parsed.network.checkpoint_saved_locations);
        assert!(parsed.network.checkpoint_location_correction);
        // Off, both serialized forms are exactly those without the keys.
        let mut network = persistent();
        network.pawn_move_acks = true;
        network.checkpoint_pawn_before_identity = true;
        let toml_before = toml::to_string(&network).unwrap();
        let json_before = serde_json::to_vec(&network).unwrap();
        for key in [
            "checkpoint_saved_locations",
            "checkpoint_location_correction",
        ] {
            assert!(!toml_before.contains(key));
            assert!(!String::from_utf8_lossy(&json_before).contains(key));
        }
        network.checkpoint_saved_locations = false;
        network.checkpoint_location_correction = false;
        assert_eq!(toml::to_string(&network).unwrap(), toml_before);
        assert_eq!(serde_json::to_vec(&network).unwrap(), json_before);
        network.checkpoint_saved_locations = true;
        network.checkpoint_location_correction = true;
        assert!(network.validate().is_ok());
        let written = toml::to_string(&network).unwrap();
        assert!(written.contains("checkpoint_saved_locations = true"));
        assert!(written.contains("checkpoint_location_correction = true"));
        assert_eq!(toml::from_str::<NetworkConfig>(&written).unwrap(), network);
    }

    #[test]
    fn each_refuses_without_its_prerequisites() {
        // Saved locations: persistence and move reading.
        let mut network = persistent();
        network.checkpoint_saved_locations = true;
        assert_eq!(network.validate().unwrap_err().to_string(), SAVED);
        network.pawn_move_acks = true;
        assert!(network.validate().is_ok());
        let plain = NetworkConfig {
            checkpoint_saved_locations: true,
            pawn_move_acks: true,
            ..NetworkConfig::default()
        };
        assert_eq!(plain.validate().unwrap_err().to_string(), SAVED);
        // Correction: the early pawn and move reading, independently of saving.
        let mut network = persistent();
        network.checkpoint_location_correction = true;
        network.pawn_move_acks = true;
        assert_eq!(network.validate().unwrap_err().to_string(), CORRECTION);
        network.checkpoint_pawn_before_identity = true;
        assert!(network.validate().is_ok());
        network.pawn_move_acks = false;
        assert_eq!(network.validate().unwrap_err().to_string(), CORRECTION);
        let plain = NetworkConfig {
            checkpoint_location_correction: true,
            checkpoint_pawn_before_identity: true,
            pawn_move_acks: true,
            ..NetworkConfig::default()
        };
        // Without persistence the early pawn's own refusal comes first.
        assert_eq!(
            plain.validate().unwrap_err().to_string(),
            "network.checkpoint_pawn_before_identity requires player persistence"
        );
        assert!(NetworkConfig::default().validate().is_ok());
    }
}

#[cfg(test)]
mod authoritative_movement_config_tests {
    use super::*;

    #[test]
    fn refused_walk_correction_requires_both_movement_options() {
        let mut network = NetworkConfig::default();
        assert!(!network.refused_walk_correction);
        assert!(
            !toml::to_string(&network)
                .unwrap()
                .contains("refused_walk_correction")
        );
        network.refused_walk_correction = true;
        for (acks, movement) in [(false, false), (true, false), (false, true)] {
            network.pawn_move_acks = acks;
            network.authoritative_movement = movement;
            assert_eq!(
                network.validate().unwrap_err().to_string(),
                "network.refused_walk_correction requires network.pawn_move_acks and network.authoritative_movement"
            );
        }
        network.pawn_move_acks = true;
        network.validate().unwrap();
        let written = toml::to_string(&network).unwrap();
        assert_eq!(toml::from_str::<NetworkConfig>(&written).unwrap(), network);
    }

    #[test]
    fn authoritative_movement_is_default_off_and_requires_move_decoding() {
        let parsed: ServerConfig = toml::from_str("").unwrap();
        assert!(!parsed.network.authoritative_movement);

        let mut network = NetworkConfig {
            authoritative_movement: true,
            ..NetworkConfig::default()
        };
        assert_eq!(
            network.validate().unwrap_err().to_string(),
            "network.authoritative_movement requires network.pawn_move_acks"
        );
        network.pawn_move_acks = true;
        assert!(network.validate().is_ok());
        let written = toml::to_string(&network).unwrap();
        assert!(written.contains("authoritative_movement = true"));
        assert_eq!(toml::from_str::<NetworkConfig>(&written).unwrap(), network);
    }

    #[test]
    fn remote_player_pawns_are_default_off_and_require_move_decoding() {
        let mut network = NetworkConfig::default();
        assert!(!network.remote_player_pawns);
        assert!(
            !toml::to_string(&network)
                .unwrap()
                .contains("remote_player_pawns")
        );
        network.remote_player_pawns = true;
        assert_eq!(
            network.validate().unwrap_err().to_string(),
            "network.remote_player_pawns requires network.pawn_move_acks"
        );
        network.pawn_move_acks = true;
        assert!(network.validate().is_ok());
    }
}
