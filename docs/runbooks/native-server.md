# Native server

[Constraints](../architecture.md), [milestones and next tasks](../linux-dedicated-server-plan.md#next-tasks).

## Run

Toolchain F-879; anonymous identities: app 2089300 (F-828, F-831).
The server takes protocol row identities from the installed catalog or an
explicit `network.data_pak`. Gameplay values come from
`network.authored_gameplay` (F-993). With networking enabled, the server
automatically selects an existing installation under its data directory
when `network.data_pak` is unset. Startup then requires
`network.authored_gameplay` and `network.release_profile`. In lab sessions
with neither a row source nor authored gameplay, the server omits the
fresh-player stat fields. In the join probe this left the stock client
with zero stats and zero walk speed (F-1157).
Install the identities for the pinned server build with

```bash
target/release/icarus-server install-official-data --data-dir /var/lib/icarus-native
```

Run that command from the repository root, because the default
`config/release.toml` path is relative to the current working directory. Use
`--release-profile PATH` when the canonical profile is stored elsewhere. The
installer reads the profile and refuses to create or replace the official data
file unless the anonymous public-branch response has the pinned app and build.
A failed pin check leaves the destination untouched.

After an official update, qualify and pin `config/release.toml` to the fetched
build before rerunning. Set `network.release_profile` to that profile when
using the installed catalog. Under `official/`, the installer writes
`row-identities.json`, the verified `Icarus/Content/Data/data.pak` and
`install.json`. The catalog records table presence and row names in source
order. Startup checks the release, source identity, catalog size and SHA-256
against the receipt. It can start with the source pak unavailable. On the
3.0.39 profile, the authored loopback client received the same fresh-pawn
payload and acknowledged its own player record with either source (F-1337,
F-1338).

A refresh that replaces an existing installation uses filesystem hard links
to preserve the previous artifacts until the replacement receipt commits.
If the installer cannot create the required links, the refresh fails before
replacing the public artifacts. After an interruption, startup verifies the
artifacts selected by the receipt, which may be the preserved copies, and
refuses to start if verification fails. Once the new receipt commits, it
selects the replacement even if cleanup was interrupted. Rerun the installer
to finish an interrupted refresh or repair a digest mismatch for the same
release.

Existing installations with a pak and the earlier receipt format can still
use the verified pak (F-1334). An explicit `network.data_pak` selects a pak.
If it points to the installer’s compatibility pak, startup checks the installed
receipt and uses the version it identifies, including after an interrupted
refresh. For a relative path from inside the conventional install layout,
the server needs search permission from the working directory up to and
including the receipt directory to determine whether the installer manages
the pak. An inaccessible directory stops the lookup. If the receipt exists,
startup also needs read permission on its directory to lock it and on the
receipt to verify it. The installer reserves `install.json` in that layout;
an unrelated file of that name fails receipt validation.

For player persistence or authenticated hosting, select a source by setting
either `network.installed_row_catalog = true` or `network.data_pak`. The
`network_listening` event reports the catalog path in `row_identity_catalog`
when startup uses projected rows, including when a refresh preserves the
selected version under a temporary name. For pak-backed startup it reports
the path in `data_pak` and the source in `data_pak_source` (`configured` or
`installed`).
Fetch: `icarus-fetch --app 2089300 --file PATH --out DIR`; list: `--list`.

```bash
python3 tools/cargo_guard.py build --release --locked
python3 tools/cargo_guard.py --hold-target -- target/release/icarus-server check-config --config config/server.example.toml
target/release/icarus-server run --config config/server.example.toml
```

Smoke: `run --data-dir work/smoke-world --max-ticks 10`; retain
[guard](cargo-builds.md) `--hold-target` lease.

`--compressed` requires `--max-ticks`: unpaced simulation/autosave/status time;
waits for autosaves ([workload](synthetic-workload.md)).

Provisional 30 Hz, ≤4 catch-up ticks/update; opt-in `[network]`.
Stderr JSON reports foundation timings; `gameplay_ready: false`.

CLI → TOML → defaults; paths use CWD. Unknowns/invalid limits reject.
Config: regular, ≤64 KiB, symlinks allowed; FIFO/oversize rejects before state
opens (F-671). `check-config` creates no state.


## Network sessions (experimental)

Loopback without hosting. Hosting requires fresh storage and reachable UDP
ports. A hosted `run` reserves the configured game port before Steam logon.
If another process owns that port, startup reports a listener bind failure.
See the [example configuration](../../config/server.example.toml).
Plain `check-config` prints the resolved configuration. With the installed
binary on `PATH`, run the offline check from the server's working directory
so relative inputs resolve as they will at launch.

```bash
icarus-server check-config --config server.toml --preflight-entry
```

For a repository build whose server working directory is the checkout root,
run the binary under the Cargo guard there.

```bash
python3 tools/cargo_guard.py --hold-target -- target/release/icarus-server \
  check-config --config server.toml --preflight-entry
```

The check prepares the configured network inputs, player entry plans and
hosting advert when enabled. Inspect `release_build_id` and `catalog_source`
in the JSON result. `spawn_points` counts configured points in the prepared
session without exposing coordinates. Zero means no configured points.
`server_frozen_movement_release_delay_ms` reports the prepared delay after
the player's record acknowledgement. `pawn_move_acks` says whether the
server has move acknowledgements enabled. The protected entry
procedure checks for zero delay and disabled move acknowledgements before
writing its launch manifest (N-095, F-1508). The CLI accepts any valid
delay and either move acknowledgement setting.
On refusal, `stage` identifies where the check failed.
If `stage` is `inputs`, check whether the map URL reuses a class package
path. Enabled plans must agree on the checksum and `no_load` flag for
each shared static path, including outer packages. This check also covers
connected-player records and deferred managers, even without an authored
replication declaration (N-052, F-1412).
For hosted entry, check that `prospect_row` matches a name in
`D_ProspectList` exactly. Every name in the list must be nonempty and
unique. This also applies to a configured `data_pak` when the authored
gameplay recipe omits the table (N-055, F-1415).
The server can run with networking or frozen movement release disabled.
The player entry check requires both and reports `entry_plan` if either is off.
A malformed value attached to the preflight flag reports `arguments` and
omits the supplied bytes (F-1360).
This command exits before opening the world store, binding sockets or
contacting Steam. At launch the server inspects existing save generations
and prepares world-dependent replication and clock state. Stock-client
entry requires a separate connected run (U-038).

`seconds`: 1–86400; bounded auth requests/queues; no compressed/preserved worlds.
Exit/deadline attempts teardown/final save.
[Connected-run gates](../gates.md#before-any-original-server-or-client-run) apply,
including the limits on public passwordless listings and temporary exposure.
Obtain the owner's word before each public passwordless launch unless the
verified live grant covers that launch.

Presence/listing/empty saves: F-1171/F-1004/F-1170. CM IDs omitted from logs/Debug/A2S.
[Stall limits](controller-receive.md): F-1181/F-1184; populated saves unqualified (U-038).
CM deadlines: F-1180.

Run-only `--private-leave-proof`: schema 14; descriptor/case/manager `INVOCATION_ID`;
one protected player; rates 0/0/1; fresh food 1..100/valid max; owned 0700 CWD/0600
files. Pure `prepare`; `observe`: Ready/owner menu report (atomic `record-menu`).
Check cutoff/raw-row identity/readback, sealed-current pawn composition/admission.
Exit/release/`seal-exit` precede restart. Sink failure terminal; old receipts stand.
ACK transport-only; no terrain/OnRep/full-save/client proof.

The verifier reads retained and sealed schema 14 generations with the
store's coordinate decoder. Position comparisons include the sign of
zero. An older verifier could report a mismatch for a committed fractional
position (N-094, F-1504). Preserve the original evidence files and their
checksums when investigating a mismatch.

`native_join_probe`: [diagnostics](network-readiness.md),
[stats](network-readiness.md#fresh-player-stats),
[passwords](network-readiness.md#join-password); observed entry F-1148.
Visibility actors remain [gated](../gates.md): `run` refuses the switch.
The probe's `--level-visibility-actors true` needs a 3.0.34/3.0.35
`--release-profile` from `tests/fixtures/releases/`. The 3.1.2 profile lacks
level-actor identities.
Possession (`controller_possession_properties`, F-1088), connected records
(`connected_player_records`, F-1077) and the player's record-ACK-gated pawn
unfreeze (`server_frozen_movement_release`, F-1099/F-1100) default on.
Missing opens/metadata: `run` omits, probe refuses. Release delay:
`server_frozen_movement_release_delay_ms`,
0–600000, default 0; the unreliable release resends on NAK. Probe
`native_join_frozen_movement`: schedule/send/ACK/abandonment times.
Optional `pawn_move_acks` defaults off (F-1127/F-1128; no observed walking
benefit, F-1150), requires the pawn. Probe flags mirror these names with
hyphens. `[network.spawn]` uses operator points; omission keeps the origin
([placement](network-readiness.md#spawn-placement), F-1139/F-1140).
Optional `authoritative_movement` defaults off and requires `pawn_move_acks`.
Accepted locations become live Bevy entities keyed by the checkpoint epoch and
are removed when that session leaves. They are session state, excluded from
native snapshot capture, and unqualified with a stock client.
Optional `refused_walk_correction` defaults off and requires `pawn_move_acks`
and `authoritative_movement`. When the server refuses a position, it sends the
player back to the last accepted one instead of acknowledging the move (F-1737).
It leaves at least 500 ms between corrections to one player. The original
server allows one about every 100 ms (F-1735), but in a replay model that pulled
a walking player back more often and cost them distance (F-1737, M-2718). Each later refused
report can earn another correction, so a lost one needs no retry. A player who
stops reporting stays uncorrected. An object can still move onto the corrected
spot while the correction is on its way. A walking player can still be
pulled back when reports are lost, when a client or the network holds them
back and delivers them together, or when the server needs more than a second
to read the backlog after its latest pause
([movement limits](network-readiness.md#readiness-counts)). Players who are dead, leaving or not
yet identified get none. The setting does not change the player store. No stock
client has tried it.
Optional `remote_player_pawns` defaults off and requires `pawn_move_acks`. Each
finalised player's PlayerState and pawn open on the other finalised players'
connections, follow accepted locations at most every 50 ms and close when they
leave (F-1557). With `connected_player_records` the player list then names
everyone. Changed vitals follow the owner's own update, at most every 250 ms.
Not sent to others: inventories, stats, the user profile, velocity, movement
mode and moves made on a movement base. Unqualified with a stock client.
Optional `pause_when_empty` defaults off and requires `enabled`: while no
session is joined no simulation tick completes, a join resumes in the same
update, and `run` refuses `--max-ticks` (so `--compressed`) with it; stop such a
run with a signal. `status` and `stopped` records carry `world_occupancy`
(F-1286). The policy is modelled on other builds' empty clocks (F-1271, F-895),
not on 3.0.37, and wall-time values keep advancing.

Optional independent `run` bootstrap: `[network.authored_world]` with
`seed = 1`, `seed_initialised = true`, `flod_tile_count = 0`; omission keeps defaults.

All fields/release/controller/GameState/FLOD plans required; counts 0..=65535
must fit both byte-order budgets before binding. Bootstrap supplies no terrain.
`network_listening.authored_world`: configured inputs. Preserved prospects:
reject after load, before binding/polling; stored state unchanged.
Networking off: no actor bootstrap; player context is still validated.

`network.checkpoint_pawn_before_identity` (default false; needs player
persistence; F-1201): the pawn opens after the controller, before Begin, so
`restart-pawn` can precede it. Stored vitals follow as a pawn update; saved
locations stay unapplied (`checkpoint_locations_unapplied`) unless the
[restore option](authored-survival.md#saved-locations) (F-1206, F-1207) is on.
`--private-leave-proof` refuses it.

`network.controller_startup`: ordered `flush-level-streaming`/`restart-pawn`;
CLI replaces TOML; `[]` disables. Needs release/controller plans and settled
pawn/GUID for restart. Opens precede actions; `network_listening` lists them.
Readiness:
`controller_startup_actions_{pending,queued,settled,awaiting_ack}`,
`controller_startup_sequences_{settled,failed}`. Pending: unqueued; queued:
admitted; awaiting ACK: queued minus settled.
All actions must settle without failure under the
[reliable-empty rule](network-readiness.md#readiness-counts).

`[network]` defaults off (F-875):

| Key | Default/example; constraint |
| --- | --- |
| `enabled` | `true` to enable |
| `bind` | `"127.0.0.1"`; IPv4; nonloopback requires `[network.hosting]` |
| `port` | `17777`; `0`: ephemeral lab only; CLI `--network-port` |
| `max_players` | `8`; admission occupancy, 1..=64 |
| `session_timeout_seconds` | `30`; idle/delivery/friends query, 1..=600 s |
| `release_profile` | `"config/release.toml"`; complete qualified [profile](../architecture.md#release-tracking) |
| `data_pak` | `"/path/to/data.pak"`; protocol row identities |
| `installed_row_catalog` | `true` selects the installer-generated catalog under the server data directory. Omit `data_pak` when using this setting. |
| `authored_gameplay` | `"/path/to/gameplay.json"`; required with either identity source |
| `join_password` | unset; never printed ([rules](network-readiness.md#join-password)) |


Pure plans precede state; wrong Hello → Upgrade. Poll ≤32 datagrams before
ticks. Signals close/drain/save. `network_listening`: address/`version_check`;
`status` and `stopped` include counts and the [last client control close](network-readiness.md#readiness-counts). Prospect/mode F-804; data F-993. No ACK/NAK progress
despite traffic causes `closed_by_delivery_stall`/`peers_delivery_stalled`, unlike idle
(F-1013). A leave whose confirmation does not arrive in time counts as
`controller_leave.delivery_expired` instead. Unanswered query: `closed_by_friends_query_timeout` despite ACKs
(F-1115, N-019). Controller/possession/pawn ACKs precede records; abandonment
closes via `closed_by_possession_abandoned` (F-1116). GUIDs never reuse (F-1083).


`authored_gameplay` is a regular JSON file up to 8 MiB. Schema 1 pins full catalog
counts/names/order; schema 2 takes sparse named rows in any order, normalized to
installed order with independent defaults (F-1179). Missing tables,
unknown/duplicate/invalid names and ambiguous catalogs fail. Omitted rows/fields
use parser defaults. Lab defaults apply when startup selects neither a row
source nor authored gameplay. Expansion
caps: 262144 rows/8 MiB UTF-8 names, separate from the 8 MiB recipe. Schema 14
binds exact recipe bytes; conversion refuses by input name, without reset or
client qualification ([binding](../architecture.md#persistence)).

UID (F-948): handle 46; ≤262,144 claims/reservations/remaps each.
Unreadable saved ID fails startup; failed claim skips open, counts
`pawn_open_errors`; removal frees UID. Three profile-slot/PlayerState failures
close the session (original: kick). ACK/NAK retries opens/profiles/one pending
control reply per peer. Queueing admits; Begin awaits PlayerState; pawn retries
retain UID (F-1011).
Without player checkpoints, restore: F-973/F-975; limits: F-964/F-1056. Vital bounds use authoritative
maxima regardless of replication (F-1055). If the pawn lacks a populated
saved inventory or an item row fails to resolve, the returning update
withholds the entire inventory delta and counts one inventory gap.
With restore tables, an unmatched empty inventory adds no gap. Without
them, any saved inventory triggers a gap. Gaps withhold derived stats
and dependent vitals. Independent fields still restore.
Unmatched players enter History
(F-967). Unanswered clients cannot complete (F-959).
When actor UIDs are enabled, a preserved world must pass strict staging
and read every retained controller and character before the server listens.
If either list fails, startup reports `saved player readback failed` and
leaves the save unchanged. Either list may be empty. Controllers still
determine History admission independently of character restoration.

`PeerLab` member APIs require caller `enable_member_refresh`:
`complete_prospect_member_spawn`: add status-2, unsettled/not-playing members
(F-1014); `edit_prospect_member`: retain ID spelling; `remove_prospect_member`: remove
matches. ASCII-fold IDs, exact slots (original rule unknown).
False: duplicate add, missing removal, missing/ambiguous/unchanged edit.
Atomic checks/ACK/loss retries preserve other members/time. Join refreshes
playing flags; no automatic spawn/departure/save/advert update.

Publication/setters: F-995, F-998, F-1000.
`refresh_restored_modifier_times` validates UID/raw/wire batches;
`refresh_pawn_temperature` merges fields (`None` unchanged, zero explicit).
`set_restored_modifier_time`/`set_pawn_internal_temperature` retain order/caller
effects; temperature needs known value/stat reads.

`configure_pawn_temperature_tick`: four temperatures, reference/cache flags,
interval/elapsed time/fractional remainder. `configure_restored_modifier_tick`:
restored UID, owner role, interval enabled, elapsed time/interval.
`tick_pawn_temperature`/`tick_restored_modifier`: elapsed time/caller effects,
final values/timing retained from current state.
Polling/retries: no callback replay or inferred climate/expiry/destruction/persistence.
Disconnect drops timing; reconfigure on reconnect. Counts: `PeerLabStats`/`SessionCounts`.

Schema-4/7/11: `[network].authored_replication` or
`run --authored-replication replication.json`; networking off: ignored; on:
release session plan required. `src/native_replication.rs`: strict regular JSON
≤1 MiB, 1–1,024 bindings,
catalog/map, signed-axis/unit frame, archetype paths/checksums/`no_load`,
parameters/schedule. `frame.orientation` selects
`right_handed_zyx_degrees_v1`; omitted/`identity_only` requires `[0,0,0,1]`.
Scale `[1,1,1]`, velocity zero; rotation: REF-012, Current answer.
Proxies never persist (F-938).

Format 1: schema 4; format 2: pinned schema-7/11 `lifecycle_id`.
Spawn activates dormant slots with pending flags. Format 2 defaults to
`"owner_replacement": "retire_bridge"`: retire on owner replacement.
`"after_close_ack"`: unrelated actors stay; each peer ACKs old reliable close
before latest incarnation/fresh GUID opens. Blocked replacements coalesce.
Keep desired/open/awaiting-ACK identities; never recycle GUIDs; exhaustion refuses opens.

Each tick validates all source/proxy bindings, even peerless. Corruption
retires bridge/stops admission without native edits. `activated`: live bindings
exposed since installation. Timers stay native; no modifier containers sent.
Unqualified: reconfiguration/original replacement/saved pose (U-025)/import/
physics/gameplay/clients. Costs: schema 4 only (F-952); lifecycle unmeasured.
Probes:

```bash
python3 tools/cargo_guard.py test --locked --test network
target/release/icarus-server run --config server.toml --data-dir work/net-smoke --max-ticks 600
cargo run --locked --example session_churn -- --server 127.0.0.1:17777 \
  --cycles 200 --concurrency 1 --release-profile config/release.toml
# F-833. Default: one session.
cargo run --locked --release --example session_hold -- --server 127.0.0.1:17777 \
  --release-profile config/release.toml --seconds 3600 --sessions 8
```

Timing starts at Join send. The 259,320 s cap includes 120 s for admission.
`--progress-interval-seconds 60` emits JSON progress on stderr. Multi-peer stdout
reports `shared_held_ms` (last admission to first end, rounded down), null on
missing admission, failure or control close. Gaps leave continuity unproven.
Write errors stop probes. Setup/close errors report kinds.

Freeze inputs and scope. Use a bounded, terminal-independent owned unit.
Verify namespaces, affinity and cgroups (M-1042/M-1043). Retain child and
service exits for duration claims.

## Replication scheduling (experimental)

`replication::ReplicationPlugin`: `FixedUpdate`, between gameplay/tick finish.
`ReplicationFrame`: UE defaults, not ICARUS. `SpatialMode::Grid`: default off.
No sending/bandwidth/dormancy/ownership/destruction model.

```bash
cargo run --release --locked --example replication_bench -- --viewers 1,4,8
# --source <envelope>: planned-actor positions; prints aggregates only
cargo run --release --locked --example authored_host_bench # F-938 vs no bridge
# --peers N (0..=8) joins authored loopback peers; each opens at most 250 actors
```

## Persistence and recovery

State: ignored `work/runtime/`, single-writer lock, 60 s bounded-worker autosave
of authored records/clock; no ICARUS gameplay. Domain-ID entities need positions (F-482).
If a position is missing during normal autosave and the other captured state is valid,
the server reports `save_failed`, keeps the last published generation and continues
the simulation. With `player_consumption` on, a tick that changes a player's
food, water or health while the position is missing still stops the server
(F-1755). Each refused attempt, including a retry, increments the
`save_failures` status counter. A refused prompt save leaves the periodic deadline in place.
A refused final capture makes shutdown fail (F-1410, N-049).
If the incomplete entity has a zero or duplicate domain ID, capture fails
and the diagnostic names both the ID fault and the missing position (N-050).
Schema 1: records/clock, 64 MiB; schema 3: plus write-once, digest-verified
`preserved-<sha256>.bin` sidecar; schema 2 loads (F-567).
Schemas 4–12: [authored worlds](authored-worlds.md) (F-919, F-922, F-923, F-927,
F-931, F-1029); preservation grants no import acceptance
([contract](../architecture.md#persistence)).

Checksum/sync before atomic manifest publication; retain two generations.
Corrupt current file recovers previous. Invalid/missing manifests,
noncanonical digests, unsupported schemas and I/O errors fail closed
(F-869, F-870, F-771). Back up before manual recovery. SIGINT/SIGTERM:
freeze simulation, drain/save by deadline; failure exits nonzero.
No hard exit-time guarantee (F-869); only local Linux storage qualified,
not network filesystems/physical power loss (U-035).

The `status` record reports the last acknowledged snapshot's `durable_tick`
and the number of simulation ticks since that snapshot (`unsaved_ticks`).
The loaded tick is the starting baseline, or tick zero for a fresh world.
Divide `unsaved_ticks` by the configured tick rate for seconds of simulation
progress. After more than 60 seconds of unsaved progress, the server emits a
`recovery_point_overrun` event even between status reports. This boundary
measurement covers compressed runs only (F-1327). The status field of
the same name stays true until a save brings the gap back within the limit.
A later crossing emits another event. Pausing the simulation or editing at
the same tick adds no ticks to the gap. By default, periodic saves are
submitted every 60 seconds. With the default cadence, an overrun event may
occur while the snapshot is captured and committed. Set `autosave_seconds`
below 60 to leave time for that work. The submission interval and
`seconds_since_save` use elapsed wall time in a paced run and elapsed
simulation time with `--compressed`. `seconds_since_save` starts counting
when the server observes a successful save receipt.

## Supplied saves

Read-only unless stated. Nonblocking regular files (symlinks allowed, F-671).

- `inspect-save --source PATH` checks the envelope (REF-008).
  `--inner-tags` frames roots (REF-011).
  `--recorders` counts entries. `--compare-recorders PATH` matches bytes.
- `--stage-check [--expect-prospect-name NAME]`: stage/migrate full
  `FProspectSaveState`, `ProspectInfo`, base recorder fields (F-738).
- `--typed-check`: stage, losslessly type/re-encode recorder values;
  gap counts by reason/class pseudonym (F-766).
- `--preserve-check`: temporary schema-3 save/reload; sizes/timings/memory (F-567, F-873).
- `preserve-save --source … --data-dir …`: fresh tick-0 world, preserved
  prospect only. An existing world is refused. Publication also refuses a
  source path that relies on a managed store entry, including through a
  symbolic link. A new destination can include missing directories. If a
  missing path component is followed by `..`, or the path contains a
  dangling symbolic link, choose a direct path to the intended directory
  before retrying.
- `import-save --source … --destination … --dry-run`: print import plan;
  without `--dry-run` refuse writes (F-898). If the rejected plan includes
  `issues`, the fatal JSON on stderr includes the same fields and omitted
  count. Both outputs omit `issues` when the report is empty (N-028, F-1341).
  Blocking fields take priority in the 4,096-detail list. Dropped recorder
  notices follow in source order. `issues.omitted` counts all excess details,
  including notices. `recorders.dropped_by_validate` gives the full drop count
  in the dry run (N-058, F-1418).
  To plan from a preserved store without the source file, replace
  `--source …` with `--snapshot-dir DIR` and keep `--dry-run` and
  `--destination …`. Stop the server first. Planning takes the existing
  store lock and requires the current schema 3 generation. It never opens
  the previous generation for recovery. The report replaces `envelope`
  with `snapshot`, giving the generation, schema version and tick.
  The same catalog options apply. The command writes nothing to either
  directory and omits paths and saved values from failure messages.

  To check native placement for all retained character and container
  inventories, add `--inventory-replay FILE` to that snapshot dry run.
  Supply a regular JSON file up to 4 MiB. Both replay formats require
  these fields.

  | Field | Value |
  | --- | --- |
  | `format` | `1` for inventories alone or `2` to include assigned players |
  | `player_recipe` | An authored player inventory recipe, format 1 or 2 |
  | `native_world` | An authored native world catalog. Its identity must agree with `--native-world-catalog` if supplied. |
  | `container_contracts` | Format 1 inventory contracts compiled against that world |
  | `character_types`, `container_types` | Each supplies the six array element type names as strings named `inventories`, `slots`, `dynamic_data`, `additional_stats`, `alterations` and `living_item_slots` |
  | `character_inventories` | Up to 8 pairs of saved numeric ID and native inventory key, e.g. `[[2,"bag"]]` |
  | `container_inventories` | Up to 256 objects with `name`, `expected_row`, `slots`, `native_class` and `inventory` |
  | `character_items`, `container_items` | Each array holds up to 1,024 objects with `name`, `expected_row`, `item` and `quantity` (`singleton` or `itemable_stack`) |

  Replay format 2 also requires a private `players` object. Omit it
  entirely in format 1. Keep the replay file at mode 0600 in a private
  directory. It contains account identifiers and locations. Use only
  assignments and baselines you have independently established.

  | Field in `players` | Value |
  | --- | --- |
  | `source_sha256` | The 64 lowercase hex digits of the SHA-256 of the current snapshot's encoded preserved sidecar. Hash the whole sidecar, including its framing. |
  | `recorder_indices` | Original zero-based recorder indices for every retained character in source order. Leave gaps for other and dropped recorders. |
  | `baselines` | A fresh native `PlayerSnapshot` in its private JSON representation, with `context`, release provenance in `written_under`, `high_water` equal to the character count and one entry per character in `records`. |
  | `use_saved_locations_cm` | Optional boolean. Omit it or set it to `false` to keep baseline positions. |

  Use IDs 1 through the character count and revision 1. ID 1 selects
  the first recorder in the list, even if its account sorts last. Give
  each record a distinct `account` and `slot` pair with the saved slot.
  Supply `location_cm`, `vitals` and `growth_row` using the native player
  serializer. The limits are 4,096 records and 64 per account. The caller
  remains responsible for the context, placement and account authority.
  Replay applies saved vital levels to these baselines and checks each
  player against the corresponding bag (F-1497, F-1499). A mismatch
  refuses the batch. The receipt adds only the `assigned_players` count.

  Set `use_saved_locations_cm` to `true` only after verifying that the
  saved and native maps share the same XYZ axes, centimetres and origin.
  Both positions must also refer to the same point on the character.
  For example, a foot position and a capsule centre differ in height.
  Supply valid baselines as usual. Replay replaces each position with
  the saved vector without rounding, transforming or adding a spawn
  offset. Each retained character must have exactly one position at
  array index zero. A missing, repeated or malformed vector, a nonfinite
  component or a magnitude above 1,048,576 cm on any axis refuses the
  entire batch. Facing direction, terrain and clearance are outside the
  scope of this position check (F-1507). Preview again
  after editing the replay file. Even an explicit `false` changes the
  file digest compared with omitting the field.

  For offline player preparation without inventory replay, use
  `PreparedPlayerRecords::prepare_player_checkpoints_with_placement` with
  `CharacterPlacement::SavedLocationCm` under the same conditions.
  `prepare_player_checkpoints` keeps the supplied baseline positions.
  Both paths leave the original assignments unchanged.

  If a format 2 preview fails while applying saved positions or vitals,
  read `issues.issues` in the fatal JSON on stderr. Each
  `invalid_character_projection` entry identifies the original recorder
  index and one of `character.location`, `character.is_alive`,
  `character.health`, `character.oxygen`, `character.water` or
  `character.food`. The report lists up to 4,096 failures and counts
  the rest in `issues.omitted`. The report does not copy saved values.
  Keep it private because a field name can reveal a condition such as death.
  Location checks apply only when requested. A saved death requires a
  separate transition. Health must remain positive and all four levels
  must fit their baseline bounds. Missing levels and `-1` keep the
  baseline. If inherited zero health is the only problem, the preview
  refuses the batch without naming a saved field (N-096, F-1509).

  Player details require readable records and a complete assignment
  matching the source digest, recorder order and slots.

  In either replay format, if container placement fails, check
  `issues.issues` for `unsupported_container_item` entries with the field
  `container.item.quantity`. Each identifies the original manager recorder
  index and represents one item. By default a counted stack needs one
  positive count within its stack limit. A singleton must omit the count.
  The preview withholds these details if any container layout or item
  lacks a binding. It lists at most 4,096 failures and counts the rest
  in `issues.omitted`. It omits item names, slots and quantities.
  The report covers quantity problems throughout the batch. Other
  placement errors can remain after you resolve them (F-1523).

  A request with `--expect-inventory-sha256` returns only a generic
  failure. To diagnose it, preview the same inputs without that option
  and keep the original receipt for verification. Checkpoint commands
  also keep errors generic.

  By default, replay refuses unresolved item associations. For offline
  inspection, set `preserve_unresolved_character_associations` to `true`
  for character items or `preserve_unresolved_container_associations`
  to `true` for container contents. Enable both if both have unresolved
  associations. Each affected item must have exactly one pair
  of consecutive dynamic entries with literal indices `0` then `1` and both
  values present. Replay retains the signed values in the preserved source
  without interpreting them. Even two zeroes have no established meaning
  (F-1479, F-1520).

  Each enabled option adds its count of affected items to the receipt as
  `unresolved_character_associations` or `unresolved_container_associations`,
  respectively. A nonzero count blocks **all** moves in
  that checkpoint, including moves inside containers. You can still
  publish the initial placement and inspect it (F-1498, F-1521).

  By default, an explicit zero quantity on a container item blocks replay.
  For private inspection, set `preserve_container_zero_quantities` to
  `true`. This applies only to a bound `itemable_stack` row with one
  explicit count at literal index 7. The saved slot must still be unique,
  in bounds and eligible for the item. An association on the same item
  also requires the container association option.

  The original item keeps its slot and zero value (F-1525). Replay marks
  it as `preserved_zero` in the private checkpoint and assigns it no
  stack ID or units. It still counts toward the 65,536 stack limit.
  The receipt counts these items separately in
  `preserved_container_zero_quantities`. A nonzero count blocks all moves,
  `open_inventory_players` and `with_assigned_inventories`.

  To inspect the original inventories, pass the directory, retained digest
  and a callback to `import_plan::with_saved_inventories`. After verifying
  the whole checkpoint, it passes the receipt and a read-only view to the
  callback. This works with or without player assignments. `characters()`
  yields each retained recorder index and its saved inventories in array
  order, including empty inventories. `links` has one entry per character
  item in that order. `managers` holds the original container contents.
  The slots and item metadata describe the save before any moves or splits.
  For containers alone, use `import_plan::with_saved_containers`. Keep
  these records private. Neither reader grants ownership.

  To keep unresolved character item ownership fields for offline
  inspection, set `preserve_unresolved_character_item_owners` to `true`.
  Each affected item must have a nonempty `ItemGuid` string in well-formed
  UTF-16 without embedded NULs and an explicit `ItemOwnerLookupId`
  other than −1.
  An omitted lookup cannot stand in for zero. Replay preserves the two
  fields without interpreting them or granting ownership. The receipt
  reports only the number of affected items as
  `unresolved_character_item_owners`. A nonzero count blocks all moves.
  Items with both kinds of unresolved data require both options and count
  once in each total. Container contents still require an empty GUID
  and an owner lookup of −1.

  Replay first reads the player records, including retained controller
  assignments. A mistyped assignment prevents replay even with empty
  inventories. Omit `--inventory-replay` to see the ordinary plan.
  The container checks require ordered `D_ItemsStatic` and `D_InventoryInfo`
  tables even with no containers. Authored and installed copies must agree
  in order and exact spelling. Each declared capacity must match the native
  layout, including for rows absent from the save. Character stacks get
  IDs first. Containers follow in recorder and saved array order, including
  unlinked containers. Both sides share the 65,536 inventory and 65,536
  stack limits and the 64 MiB native inventory graph budget.

  Success adds `inventory_replay` with counts, the next stack ID and
  `sha256`. Pass the 64 lowercase hex digits back with
  `--expect-inventory-sha256 HEX` to require the same receipt.
  The digest covers the preserved payload, exact replay file
  bytes (including whitespace), effective ordered inventory tables, compiled
  identities, links, slots and totals. Tick and generation stay separate.
  A mismatch or unsupported retained inventory fails the command before
  it prints a report. A successful replay leaves whole-save blockers in
  place. It grants no ownership and writes no inventories.

  To keep this projection for offline inspection, retain the receipt digest
  separately and run the following commands with the same catalog options
  as the dry run. The second command needs only the new directory and digest.

  ```bash
  icarus-server checkpoint-inventories --snapshot-dir world --catalog import.toml \
    --inventory-replay replay.json --expect-inventory-sha256 "$digest" \
    --destination offline
  icarus-server inspect-inventory-checkpoint --checkpoint offline \
    --expect-inventory-sha256 "$digest"
  ```

  Choose a new directory outside the source store under an existing parent.
  The parent, store and any mounts within the store must share one
  filesystem. The writer refuses other filesystems because a
  writable overlay can expose the store through a different path.
  Keep the mounts and directories stable during the command. The writer
  uses Linux procfs to check the source and parent, including bind mounts.
  It stops if it cannot establish that the destination is outside the store.
  The writer stages a private directory beside the destination, syncs its
  files and renames it without replacing an existing entry. An interruption
  before the rename can leave a private `.inventory-checkpoint-*` directory
  containing player data. Treat it as unpublished. Preserve it for review
  and never infer ownership or permission to delete from the name alone.
  A failed final parent sync can leave the destination visible without a
  success receipt.
  Preserve that directory and inspect it against the retained digest.
  Inspection alone cannot confirm durability. After repairing the storage
  fault, use a fresh destination for a new acknowledged copy.
  Keep the directory at mode 0700 and its files at 0600, owned by the
  inspecting user, without hard links. Leave `server.lock` empty. Inspection
  checks the directory and lock file before taking the lock (N-089, F-1492).
  Use a creation mask that preserves owner access, such as `umask 077`.
  The writer checks the staging directory before writing private data
  and checks each file before publishing. A mask of `0477` previously
  left the inventory stream in an unreadable directory (N-091, F-1496).
  Runtime errors omit private details. On refusal, check the permissions,
  destination, mount layout and retained digest privately before retrying.
  The directory contains the preserved prospect, replay file and a
  native projection of at most 16 MiB including ordered
  item and inventory rows. Inspection checks the digest and repeats placement
  from those inputs. Both commands print the inventory receipt on success.
  In an authored test the checkpoint reopened without the original store
  even after a simulated final sync failure (F-1491). The directory cannot
  serve as a playable world. It grants no ownership or whole-save import
  approval.

  To move a whole stack inside one offline inventory, first preview the
  move. Take the recorder index and stack ID from the same private
  `snapshot-inventories.jsonl` projection. In a character frame, the
  first field is the recorder index and the second lists its inventories.
  In a container frame, the first field is the manager recorder index
  and the ninth holds the inventory. Use the stack's positive `id` and
  current zero-based position in `slots`. Recorder indices are zero-based
  source positions, including any gaps left by dropped records.
  Keep the projection and all receipts private.

  ```bash
  move=(icarus-server move-inventory-stack --checkpoint offline
    --expect-inventory-sha256 "$digest" --recorder-index "$recorder"
    --stack-id "$stack" --from-slot "$from" --to-slot "$to")
  result=$("${move[@]}" --dry-run | jq -er .sha256)
  ```

  Stop if the preview fails. Retain `result` separately before publishing
  so you can inspect the new checkpoint after a parent sync error.
  Use a fresh sibling directory for each edit and keep it outside all
  source stores. The command checks the current checkpoint and its
  destination. It cannot locate earlier stores.

  ```bash
  "${move[@]}" --expect-result-sha256 "$result" --destination moved &&
    icarus-server inspect-inventory-checkpoint --checkpoint moved \
      --expect-inventory-sha256 "$result"
  ```

  The destination slot must be different, empty and eligible for the item.
  Moving a linked stack keeps its container reference. Moving a stack in
  that container leaves the character's inventory alone.

  To move a character stack to another inventory on the same assigned
  player, add both `--player-id "$player"` and `--to-inventory-id "$inventory"`
  to the `move` array before preview. Use the fresh numeric player ID
  assigned in recorder order and the destination's saved inventory ID
  from `character_inventories`. Both inventories must occur in that
  character's save. With an installed catalog, the destination ID must be
  below the number of `D_InventoryID` rows (F-1505). An empty inventory
  supplied only by the recipe cannot receive a stack. The same slot
  number can be used in different inventories.

  To transfer the stack to a different assigned player, add all three
  flags to the `move` array before preview. For example, with the
  sender's recorder index and the current source slot already selected,
  use the following arguments.

  ```bash
  move+=(--player-id "$sender" --to-player-id "$recipient" --to-inventory-id "$inventory")
  ```

  Use the recipient's saved inventory ID. It must meet the same catalog
  and slot rules. Two players can use the same inventory ID and slot
  number. After a transfer, use the recipient's recorder index for
  the next move of that stack. Within its new inventory, omit all three
  flags. To change inventories or players again, use the current holder's
  ID for `--player-id`. The stack keeps its ID, count, original metadata
  and any link to a container. The linked container stays in place
  (F-1510). These offline edits grant no account authority.

  To move part of a stack, add `--split-count N` to the move before
  preview. Choose a positive number smaller than the current count.
  This works within an assigned character's inventory, between that
  character's saved inventories or in a transfer to another assigned
  player. The original stack keeps its ID and the remaining units.
  The moved units get the parent's `next_stack_id`, after all original
  character and container IDs. The limit is 65,536 stacks in total.

  Only plain character stacks can split. The saved item must have a
  literal count property (index 7), optionally an explicit no-link
  (index 13 with value `-1`), and no other dynamic data, additional stats
  or alterations. A linked stack can only move whole. Splitting a stack
  again keeps the same original saved item for every part.

  With assigned players, the projection contains a `["players", snapshot]`
  frame after the next stack ID and before any moves. The Rust function
  `import_plan::open_inventory_players` checks the entire checkpoint
  against the retained digest before returning the reconstructed snapshot.
  It refuses inventory-only checkpoints. The snapshot alone does not
  report unresolved associations or item owners. Use the receipt for
  those counts. This does not start a session.

  To read the players and their bags together, call
  `import_plan::with_assigned_inventories` with the directory, retained
  digest and a callback. Only a verified checkpoint with assignments
  reaches the callback. Use `view.bags().bag(key, owner)` for the final
  slots and initial totals. Call `view.balances(key, owner)` to check
  each recipe item's initial, sent, received and current quantities.
  The current count comes from the player's final slots. A returned
  stack counts once in each direction. Moves within one character
  and the contents of linked containers do not count as transfers.
  Pass a character stack ID from the final slots to
  `view.linked_container(id)` for the container's final slots. Use
  `view.containers()` to include unlinked containers. For either kind of
  stack, `view.saved_item(id)` returns the original item. Use the final
  slots for current locations and counts. Stack IDs are local to this replay.
  For a character stack, `view.character_origin(id)` returns the original
  stack ID and its saved recorder index, inventory and slot array ordinals,
  and container link. The ordinals describe saved array order even when
  the inventory ID or slot number differs. All split parts share the same
  origin across transfers. Container contents have no character origin.
  Keep the view private and check the receipt for unresolved associations
  and item owners.

  For an offline schema-16 rehearsal, compile the replay input's
  `player_recipe` and pass it to `view.prepare_transfer_bags(&recipe)`.
  Pair the result only with `view.players()` from the same callback.
  The source may contain only retained character records.
  Each character must start with the recipe's
  item totals, even if the saved slots differ. The only optional item
  fields allowed are a literal stack count and an explicit indication
  that no container is linked. The original checkpoint retains that
  indication. The adapter copies the final slots, stack IDs and transfer
  totals. It reserves the recipe's starter IDs without issuing items,
  even when the saved quantities occupy fewer stacks (F-1588, N-114).
  Staging counts the saved totals once per character and the shared
  baseline once for the whole batch (F-1589, N-115).
  Keep the verified checkpoint for the rest of the saved fields. Preparing
  bags grants no account authority and publishes no world (CP-039).

  When characters start with different quantities, use
  `view.prepare_assigned_bags(&recipe)` for an in-memory check. The same
  restrictions on records and item fields apply. Pair these bags only
  with `view.players()` from the same replay. Owner IDs are local to
  that batch. Iterate over `bags()` to read each final bag alongside
  its saved starting counts. An omitted item started at zero, even if
  the starter recipe grants it. The call checks that each owner's
  starting count plus receipts equals the final count plus transfers
  out. The result cannot be saved as schema 16 (F-1599).
  The replay, projected bags and temporary validation data share a
  64 MiB allowance. A batch that fits in memory can still exceed the
  separate runtime and reload allowance for schema 16 (F-1601, N-123).

  To stage both players and bags for an offline restart, call
  `import_plan::prepare_inventory_player_snapshot(root, expected, config)`
  with the checkpoint directory, its separately retained digest and the
  target `ServerConfig`. Disable networking and configure player
  persistence, the matching inventory recipe and inventory transfers.
  For different starting quantities, set
  `network.player_inventory_assignments = true` before building the
  checkpoint baselines. This selects schema 17. Leaving the option
  off selects schema 16 and requires the shared recipe totals.
  Build the baselines with the target player context, including its
  prospect, map, gameplay, spawn and shared object declarations.
  The function reads the same inputs as offline startup, checks the
  assignments and bags together and resolves saved growth rows by name.
  If a context field differs, reconcile the checkpoint baselines with
  the named startup input. If `network.player_persistence` differs,
  check the inventory switches, consumption and depletion damage as well
  as that table. With survival rules enabled, also check `tick_hz`
  (F-1608, N-128, F-1610, N-131). If the starting totals differ at a
  recorder, check whether you prepared the baselines for a fresh schema
  17 store with `network.player_inventory_assignments` enabled.
  Keep the data directory in place. A missing
  growth row or one beyond index 255 stops staging before the recipe
  comparison (F-1595, N-119). Once rows resolve,
  the function compares vital limits, biome and growth with the configured
  player recipe. A recipe mismatch identifies the lowest affected player
  ID and the field (F-1593, N-117).
  The result is a preflighted snapshot with the configured
  shared objects at their starting positions. Staging writes no store.
  For a rehearsal, use a disposable `config.data_dir` with the required
  startup inputs and no saved world. With `path` set to that directory,
  publish the result with `SnapshotStore::open(path)?.save_new(&snapshot)?`.
  Start the offline server with the same `data_dir` and retain the original
  checkpoint. Two offline starts preserved the cart and both players
  across a bag edit in the authored fixture (F-1592).
  In schema 17 the two characters kept their own starting counts across
  a split, consumption and a return transfer. Neither received an item
  present only in the starter recipe (F-1606). This rehearsal covers
  plain character bags. Staging refuses linked containers and extra
  item state. It grants no account authority.

  To check restored controller targets alongside the final bags, call
  `view.controller_links(snapshot, catalog, roles, payload_sha256, lifecycle_id)`
  inside the callback. Supply the restored schema-7 world and the same
  independent pins and mapping as for `prepare_assigned_controller_links`.
  The lookup uses the checkpoint's verified assignments. The two stores
  must preserve the same encoded section. The restored world must match
  the inventory contract's native catalog and map. Use the player's key and ID
  to look up their targets even if they received someone else's stack.
  A lookup failure returns no links. Propagate it before using the combined
  result. Neither store is changed and the lookup grants no account rights.

  The checkpoint format is independent of the replay file format.
  Checkpoint format 1 holds the initial placement. Format 2 adds an ordered final
  frame of up to 256 moves within the same 16 MiB limit. Its receipt
  binds both the moves and the resulting placements. Inspection rebuilds
  initial placement and applies every move again without the parent
  directory. Use the new digest and directory as input for the next move.
  At the limit the checkpoint remains readable and further moves fail
  (F-1495).
  Stacks cannot be merged, consumed or transferred into, out of or
  between containers. Container contents cannot be split.

  In the dry run, `content.roles` reports `unmapped_references` for every
  unresolved occurrence in each role, including repeats. `unmapped_distinct`
  counts each spelling once per role if any of its occurrences is unresolved.
  The counts cover the full plan even when the field-level report is capped.
  `--catalog FILE`: regular TOML
  ≤4 MiB, `format = 1`, `[references]` lists: `actor_class`,
  `actor_path`, `data_row`, `asset_path`, `world_tile`, `class_variable`,
  `unclassified`. References map only in listed roles. Instance names
  need no list.
  `--installed-data-dir DIR` uses the row identities published by
  `install-official-data --data-dir DIR`. Both commands accept
  `--release-profile PATH`, defaulting to `config/release.toml` relative to the
  current directory. Use the same profile for both. Import verifies the
  receipt and projection and can run with only those files under `DIR/official`.
  Replace the old `import-save --data-pak PATH` argument with
  `--installed-data-dir DIR` or an independently authored `--catalog FILE`.
  The installer records each surveyed table under `tables` in
  `DIR/official/row-identities.json`. A null entry means the table was absent.
  Supply generic rows outside that survey in `[references] data_row`.
  Generic `data_row` lookup folds ASCII case for installed names.
  After migration, `ProspectDTKey` uses `D_ProspectList` or an authored
  `data_row` entry. `FactionMissionDTKey` and custom-setting rows use
  generic `data_row` lookup. Format-1 `ProspectMapName` uses
  `unclassified`. Scoped recorder fields use their own ordered tables,
  `D_Quests` for quest names, `D_FactionMissions` for faction mission names,
  `D_InventoryInfo` for C016 container inventory names and `D_ModifierStates`
  for C026 saved modifiers. `D_ItemsStatic` covers C026 cosmetic armour
  overrides and saved food, plus inventory slots in C026 characters and
  C016 containers. Include an authored
  `[row_tables]` list when a scoped table is absent from the install. When
  both sources declare a table, the lists must agree in order under its
  lookup rule. Quests, character items and modifiers fold ASCII case.
  Faction missions, inventory names and container items match case exactly.
  A disagreement blocks references that use the affected lookup rule.
  Each retained, typed C019 actor needs a `QuestName` and each C018
  manager needs a `FactionMissionName`, both of type `NameProperty`.
  An omission blocks import without adding a reference. An explicit empty
  name fails lookup. A literal `None` requires a matching row. Check
  `row.quests` and `row.faction_missions` at the original recorder indices.
  C019 also needs an `ActorClassName`. A missing, empty or literal `None`
  class blocks under `quest.actor_class`. The catalog checks class and row
  names independently. Their pairing and class support remain unverified.
  Each retained, typed C019 quest actor needs a positive `IcarusActorGUID`
  of type `IntProperty`, unique among those actors. The
  `invalid_quest_actor_guids` blocker counts affected recorders, including
  every actor sharing an ID. Look for `quest.actor_guid` at the original
  recorder indices. The planner checks retained recorders only.
  `invalid_quest_actor_states` counts each affected C019 actor once.
  The native reader must be able to decode its variables and relevant
  actor and character lists (`quest.variables`, `quest.relevant_actors`,
  `quest.relevant_characters`). This checks field types only. Native
  stitching also requires absent or empty base modifier, inventory and
  variable arrays (`quest.base_extras`). A recorded transform may translate
  the actor but must have identity rotation and unit scale within the
  native tolerance (`quest.transform`). Malformed or nonfinite transforms
  retain the general `actor.transform` diagnostic.
  For each retained C019 actor, the planner reads `SubQuestRecords` and
  requires positive child IDs. With complete, unique quest actor IDs,
  each link must name another saved quest and match its class exactly,
  even when the link class is empty. A child can be claimed only once.
  The planner checks unambiguous parent links for cycles.
  `invalid_quest_links` counts each offending parent once, including all
  parents claiming the same child and all actors in a cycle. Issues use
  `quest.subquests` at the parent's original recorder index.
  `invalid_quest_managers` counts every C018 manager when more than one
  remains (`quest.manager`), or one for a single manager with unreadable
  state (`quest.manager_state`) or an invalid link (`quest.initial_actor`).
  A mistyped faction mission takes precedence and reports only its row
  diagnostic for that check. With saved quests and all quest IDs resolved,
  a positive initial ID must name a saved quest. Native stitching compares
  any nonempty class exactly.
  A missing or nonpositive ID means no link. With no saved quests, the
  planner accepts a stale link. Native stitching clears it in the mapped
  manager even without `D_Quests`. The decoded save keeps the original ID
  (N-077, F-1451). Other quest links and full restoration remain unverified.
  Each saved container needs one index-zero `InventoryInfo` of type
  `NameProperty`, even when it holds no items. An unoccupied position
  has no saved element. A missing name blocks import without adding a
  reference. The first exact match must be at row 0 through 255.
  An explicit empty name fails lookup, and a literal `None` needs a row
  with that name. Look for `row.inventory_info` at the manager's original
  recorder index.
  The planner also uses the native reader to check container tick flags
  and saved items independently. An unreadable flag or item blocks import
  under `unexpected_container_field_types`. Look for `container.wants_tick`
  and `container.items`, each reported at most once per manager. Omitted
  tick flags and slot lists keep their defaults. Position and row counts
  remain available.
  Each direct slot in a character's `SavedInventories` or a container's
  `InventorySaveData` must supply one index-zero `ItemStaticData` field
  of type `NameProperty`. An absent or empty `Slots` list has no items.
  A slot without a name blocks import without adding a reference. Character
  restore can skip such an item and container restore can fail to load it.
  The first matching item row may be at index 0 through 65,535.
  An explicit empty name fails lookup and
  a literal `None` needs a matching row. Look for `row.slot_item` at the
  original recorder index. Malformed inventory or slot headers block
  import. The report still counts readable references and unknown links.
  Within each saved C016 container, item locations must be distinct and
  in the native range 0 through 1,023. An omitted location means slot zero.
  Look for `container.item_locations` once per affected manager under
  `invalid_container_item_locations`. Character inventories can queue items
  for automatic placement, so this check applies only to containers.
  Native C016 mapping skips the whole manager if it cannot represent
  one item. The planner reports `container.item_state` once per affected
  manager under `unsupported_container_items`. Each item needs
  `ItemOwnerLookupId` set to −1 (omission reads as zero), an empty or
  absent GUID and no alterations or living slots. Dynamic property indices
  must be 0 through 15. Stat indices must be −1 and stat names must fit
  native archive text. When `bInventoryWantsTick` is true the item row
  name must also be valid UTF-16, stats must be empty and property 13
  cannot point to another inventory (a nonnegative value).
  After the summary, look for one `container.item.*` entry per distinct
  problem across the manager's readable items. The suffixes are `guid`,
  `owner`, `alterations`, `living_slots`, `dynamic_index` and `stat_index`.
  A known true tick flag also enables `ticked_row_name`,
  `ticked_stats` and `ticked_inventory`. A single indexed stat on a
  ticked item triggers both `stat_index` and `ticked_stats`.
  Row identities alone cannot establish a particular inventory's capacity.
  Actual placement, item effects and full restoration remain open.
  Cosmetic armour overrides require `ArrayProperty<NameProperty>`. The
  planner checks each entry for a first matching item row at index 0 through
  65,534. An empty array contributes zero references. An empty name is
  unresolved. A literal `None` resolves if the item table has that row.
  The diagnostic field is `row.cosmetic_armour_overrides`.
  Each saved stomach entry can supply one food name as an index-zero
  `NameProperty`. The same item lookup and row limits apply. An omitted
  food name adds no reference. A malformed list or food field blocks the
  plan. Look for `row.stomach_food` at the character's original recorder
  index. Each entry can also supply one index-zero modifier name as a
  `NameProperty`. Stomach modifier names use generic `data_row` lookup. Invalid
  modifier fields block the plan under `row.stomach_modifier`. Other fields
  in an entry block it under `row.stomach_entry`. The report still counts
  readable generic references in rejected entries.
  In the character's separate `Modifiers` list, each entry can supply one
  index-zero `RowName` as a `NameProperty`. The first matching modifier row
  must fit a 16-bit unsigned index. An omitted name adds no reference.
  An explicit empty name fails lookup and a literal `None` needs a matching
  row. Look for `row.modifier_state` at the original character index.
  This checks row identity only. Modifier effects remain unverified.
  For retained C025 controllers, recorded dropship spawn, dropship and
  gravestone assignments must be signed 32-bit integers (F-1465).
  A wrong type counts under `unexpected_controller_field_types` with
  a `controller.*` issue at the original recorder index. Malformed scalar
  framing keeps its existing uninterpreted-value blocker. These fields
  may be absent. Only the [native placement check](#verify-native-owner-placements)
  also checks whether nonzero assignments identify a unique saved actor.
  For C026 characters the planner also checks the types of saved position,
  rotation, survival levels, health, respawn count, actor ID and the alive
  and loadout flags. Position requires a vector and rotation requires a
  rotator even though the two have the same size. Look for
  `unexpected_character_field_types` and `character.*` issues at the original
  recorder index. Each retained, typed C026 character needs a positive
  `IcarusActorGUID` for native returning pawn restore. A missing or
  nonpositive ID blocks under `invalid_character_actor_guids` with
  `character.actor_guid` at that index. A wrong type keeps its existing
  field type diagnostic. Other omitted fields keep their defaults.
  The planner also reads the character's saved inventories and modifiers
  independently. An unreadable collection blocks import with one
  `character.inventories` or `character.modifiers` issue, even if several
  entries fail. The save-local container link counts remain available.
  For a Rust caller, `DecodedImportCandidate::prepare_character_container_links`
  returns one entry per retained C026 item, keyed by the original recorder
  index and the two array ordinals. Preparation fails if any retained C026
  cannot be typed losslessly or its `SavedInventories` or `Slots` array is
  unreadable, even when no item links to a container. An omitted selector
  and a single explicit `(13, -1)` need no manager. For any nonnegative link,
  `manager()` supplies the single retained C016 list. Its entries need an
  `InventoryInfo` name field, readable state and unambiguous headers.
  Use `container_ordinal` to index the saved
  entries. The saved `InventoryIndex` counts gaps and can differ from that
  ordinal (F-651, F-1066). A missing or malformed selector value, ambiguous
  manager, invalid position, gap or second claim on one position refuses
  the whole result. Like the item reader, preparation treats an omitted
  dynamic property index as zero. The dry run still counts that item as
  unknown. A present selector 13 always requires an explicit value.
  These links describe saved positions only. They do not establish native
  item eligibility, ownership, capacity or live inventory attachment.
  `DecodedImportCandidate::prepare_container_inventories` checks all
  retained C016 managers, including those with no character links. Supply
  both ordered tables (even for an empty batch), the array types and a
  `ContainerCapacity` for each inventory row used, including empty
  containers. The two outer element types are `SavedInventoryContainerData`
  and `InventorySlotSaveData`. Supply the four metadata array types too.
  Each capacity names an exact `D_InventoryInfo` row, its expected byte
  index and 0 to 1,024 starting slots. Each item needs an exact
  `D_ItemsStatic` match and a unique location within that capacity.
  A missing location reads as zero. Ambiguous fields, incomplete item
  metadata, unsupported item state or a failed check reject the entire
  result. The result borrows the candidate and catalog. Each manager
  retains its own recorder index, list length and occupied positions in
  saved order. Each entry keeps the optional nested
  `InventoryID` separate from its sparse position, the tick flag and its
  items in saved order. This read-only step leaves quantities, weight,
  ownership and live attachment unresolved.

  Call `PreparedContainerInventories::prepare_stacks` with compiled native
  inventory contracts to place those items into native V1 slots. Bind each
  exact inventory name and expected row to a class and inventory key.
  Bind each exact item name and expected row to a native item key and
  `SavedQuantity`. Both mappings must be one-to-one. The class selects a
  layout only. Every occupied position needs a binding, even when empty.
  Its capacity must equal the layout's initial slot count, at most 256.
  Larger containers remain readable through the preceding step.

  Singleton items must have no stack property. Counted items need exactly
  one positive property 7 within the native stack limit. Direct calls to
  `prepare_stacks` reject properties 0 and 1 even though offline replay
  can preserve the pair. Unknown properties and nested links fail.
  A single explicit pair `(13, -1)` is allowed. Other supported properties
  stay on the saved item in their original order and do not affect the count.
  A failed check or ineligible slot refuses the
  entire batch without overflow. Stack IDs start at one in saved order
  across managers and belong only to this batch. Use `saved_item(id)` for
  the original entry and `containers()` for exact slots and separate totals.
  Each container keeps a total for every contract item, including zeroes.
  The 64 MiB inventory budget covers those totals, slots, keys, bindings
  and the item lookup. A large item list can exhaust the budget even when
  the containers are empty.
  This creates no live owners, computes no weight and publishes no state.

  For each C026 inventory containing items, `InventoryID` must be a possible
  row index in `D_InventoryID`. An omitted ID defaults to zero. The upper
  limit is 65,535 unless the installed table has fewer rows. An installed
  empty table permits no IDs. The planner counts each affected character
  once under `invalid_character_inventory_ids` and reports
  `character.inventory_id` at its original recorder index. An in-range ID
  still needs a matching inventory on the pawn. This check leaves that
  match unverified.
  A living slot, an indexed stat or an unsupported dynamic property on a
  decoded character item prevents the entire returning inventory update.
  Character restore reads the low byte of each dynamic property index and
  accepts 0 through 13. Each stat needs index −1. An omitted index reads
  as zero. Saved owners, GUIDs and alterations are allowed. The planner
  reports `character.item_state` once per affected C026 recorder under
  `unsupported_character_items`. The details `character.item.living_slots`,
  `character.item.dynamic_index` and `character.item.stat_index` each
  appear at most once per recorder. For both characters and containers,
  summaries and details share the 4,096-issue limit. Check `omitted` for
  entries beyond that limit. Use the blocker counts for the total number
  of affected recorders. Item defaults and placement still depend on the
  pawn and its tables.
  A recorded actor transform requires one zero-indexed translation, rotation,
  and scale in any order. The dry run reports malformed shapes as
  `actor.transform` without projecting a pose. An absent transform stays
  optional (F-1335, native authored fixtures).
  Ordered rows and save-local link counts: REF-009, Candidate.

Format 2 world scope (F-916):

`format = 2` structure: `[references]`, `[[world.classes]]` (`name`,
`variables`), `[[world.maps]]` (`name`, `tiles`), `[[world.maps.actors]]`
(`path`, `class`).

Format 2 ([example](../../tests/import_plan.rs)) requires `[world]`; `[references]`: only `data_row`/`asset_path`/
`unclassified`. Scope actor paths/tiles to root map, variables to classes:
exact case, ≤1,024 UTF-16 units/ref, ≤4 MiB file. Duplicate definitions/undeclared
placement classes reject before planning. Installed identities resolve only
data rows (F-916).
A positive plan requires catalog coverage and resolved effective prospect enums.
Publication stays closed.

#### Verify native owner placements

Supply `--native-world-catalog FILE` with `--catalog FILE` to check explicit
owner targets against the same independently authored catalog used by
[`create-native-world`](authored-worlds.md#spatial-worlds-and-inert-source-fixtures).
Add the `native` entries to the existing format-2 map and actor declarations.

```bash
icarus-server import-save --source prospect.json --destination native-store \
  --catalog import.toml --native-world-catalog authored.toml --dry-run
```

```toml
format = 2
[[world.classes]]
name = "SourceActorClass"

[[world.maps]]
name = "SourceMap"
native = { catalog_id = "<canonical native catalog SHA-256>", map = "workshop" }

[[world.maps.actors]]
path = "/Game/Example/Actor"
class = "SourceActorClass"
native = { object_name = "SourceObject", icarus_guid = 123, class = "marker", placement = "marker_a" }
```

The pin is `CompiledNativeCatalog::identity()`, the lowercase SHA-256 of the
compiled canonical definition. To see the digest before setting the pin, run
the dry run with 64 zeroes for `catalog_id`. The report shows the supplied
catalog's digest with a mismatch blocker and no links. The source map, exact
top-level `ActorClassName` (`NameProperty`), `ActorPathName` (`StrProperty`),
`ObjectFName` (`NameProperty`) and positive `IcarusActorGUID` (`IntProperty`)
must agree. The native binding checks the saved instance name explicitly (F-897).
Source names compare the UTF-16 units of their TOML strings.
Identities containing unpaired surrogates stay unresolved. Every retained
actor recorder needs a binding in the selected source map. Effective find-only
and find-or-respawn policies can target an
authored placement. Respawn-only, manual, skip-default and stitching decisions
remain blocked in this placement resolver. Dropped records are skipped and
repeated exact owner observations can point to the same placement. Each map
allows up to 16,384 owner bindings within the catalog's file limit. Competing
source paths or GUIDs and shared target placements block all involved links.
Retained direct state recorders can dispute a shared owner identifier. Only
actor recorders receive placement links.
Exact class and path coverage still appears under `content.roles` and cannot
clear any owner-target blocker. Omitting the native catalog blocks a map that
declares native targets. In a mixed catalog, a declared map without native
targets keeps its existing plan with either invocation. An undeclared source
map produces a missing-map blocker when native verification is requested.

`native_owner_targets.links` gives the original zero-based `recorder_index`,
effective policy and verified `target.domain_id`. The catalog digest and
zero-based `native_map_index` identify the scope of the IDs. The map index uses
the compiled catalog's exact key order. The report omits names, paths and
poses. A verified link identifies a fixed placement and leaves owner
incarnation, subclass restore, and publication unresolved.

With a verified native map and catalog, each nonzero controller assignment
must identify exactly one retained actor (F-1532, F-1618). A direct recorder can
dispute an ID but cannot supply the target. An unreadable retained recorder
or malformed actor ID prevents proving uniqueness for any assignment.
If a direct recorder's malformed ID blocks lookup, the report also marks
`owner.guid` at that recorder's original index (F-1619, N-134).
The `unresolved_controller_targets` blocker counts affected fields. Look for
`unresolved_controller_target` at the controller's original recorder index
under `controller.dropship_spawn`, `controller.dropship` or
`controller.gravestone`. These issues share the 4,096-detail limit.
Actor placement errors remain separate. The plan does not assign roles.

Rust callers can use `prepare_controller_links` with that catalog and an
explicit list of native class keys and roles. Each class can appear once.
The function requires a passing plan and complete player readback on the
same decoded candidate. It keeps all retained controllers in source order.
Omission stays distinct from a recorded zero, which skips lookup under
the historical C025 rule (F-648, F-650). A nonzero assignment needs a
positive ID on exactly one retained recorder, a verified placement and
the declared role for its class. Two controllers can reference the same
ship. If two retained recorders claim the ship's ID, the source index
is ambiguous even when both describe the same placement. A direct
recorder also counts as a claim. Any failure rejects the batch (F-1468).

Each resolved assignment carries the original target recorder index and
the placement's domain ID within the returned catalog digest and map
index. The caller supplies the roles. The numeric matches on the historical
3.0.39 saves (F-1465) cannot establish them. This step neither resolves
live actors nor changes import, startup or publication policy. In
particular, a retained C026 actor requiring stitching still blocks the
placement plan.

With a verified native map and catalog, each missing or invalid typed owner
field gets an `invalid_native_owner_identity` issue at the original recorder
index. The labels are `base.actor_class`, `base.actor_path`,
`owner.object_name`, `owner.guid`, `base.owner_policy` and `owner.skip_default`.
The last two apply only to explicit overrides. A recorder that cannot be
typed losslessly keeps the general `owner.native_target` label. Up to six
identity issues per actor share the 4,096-detail limit. Check `issues.omitted`
for excess details and `native_owner_targets.unresolved_recorders` for the
number of affected actors, counted once per recorder (N-056, F-1416).

Once the identity and placement binding checks pass, the planner reports
each unsupported effective decision as `unsupported_native_owner_policy`.
`base.owner_policy` flags respawn-only or manual resolution,
`owner.skip_default` flags skipped default resolution, and
`owner.requires_stitching` flags a stitching requirement derived from the
recorder class during staging. The policy and skip flag can come from
recorder defaults. Multiple issues still count as one unresolved recorder
and share the same detail limit.

#### Prepare inert C001 placements

For an independently authored source, add a `prepare` table inside the
selected format-2 map's `native` binding. Keep the existing actor declarations.
Use the same `import-save --dry-run` invocation.

```toml
[world.maps.native.prepare]
adapter = "c001_inert_placement_v1"
expected_payload_sha256 = "<lowercase SHA-256 of the decompressed prospect payload>"
coordinates = "right_handed_z_up_meters_quat_xyzw_world_space"
```

This table can follow a `[world.maps.native]` table with the existing
`catalog_id` and `map` keys. If you use an inline `native = { ... }` table,
put `prepare = { ... }` inside it. The coordinate convention is an authored
assertion about the pinned payload. The adapter requires one retained,
supported C001 recorder per native placement and applies the saved transforms
in memory after validating the owners and poses. Repeated owner observations
can pass target verification and still fail preparation.

`c001_inert_preparation.status` reports `blocked_by_plan`, `rejected`, or
`prepared`. A prepared report includes only aggregate inspection counts
and byte lengths. Rejections include a semantic category in `blockers` and
the redacted field and original recorder ordinal in `issues`. Read the
owner links separately for the IDs and original ordinals.

When the inert adapter cannot handle a retained recorder's class, both the
dry run and the write refusal include `issues.unsupported_c001_inert_recorders`.
This counts every such recorder, including repeats, even under `blocked_by_plan`.
The issue list reports original ordinals up to its shared 4,096-entry limit.
`issues.omitted` counts all details beyond that limit. Dropped records do
not contribute to the unsupported count (N-053, F-1413). Omitting `prepare`
keeps the existing coverage-only report. Whole-save requirements remain open
and `import-save` refuses publication (F-1409).

`DecodedImportCandidate::decode`: plan/preserve, ≤256 MiB charged bytes/
1,048,576 typed elements; release typing scratch. Exhaustion rejects all,
including dropped records; RSS unbounded (F-920).
`inspect-save --candidate-check --source prospect.json`: counts/retained charges,
`required_decode_limits`/`remaining_headroom`; no names/values/import authority.
Headroom cannot guarantee another recorder's preflight. Meanings/original round trips
unvalidated; [workload](synthetic-workload.md).

`PreservedSection::verified_payload` reconstructs the inner bytes during
verification. It checks the encoding and payload digests, length and
structural summary before returning any bytes. Loading a section alone
keeps only the encoding and its metadata. Use `decode()` for the full tree.

`DecodedImportCandidate::from_preserved` takes the snapshot’s shared
`PreservedSection` and calls `verified_payload()`. It then
repeats staging and typing, and keeps the original sidecar encoding.
Use `plan_decoded_import` with the rebuilt candidate and the intended catalog.
`from_preserved_with_limits` charges the entire section even when shared.
Its size can differ from the opaque encoding used by `decode`.
The Rust accessor `envelope()` and `ImportPlan.envelope` now return optional
inspection data. Plans from files keep the existing JSON. Plans from
snapshots omit `envelope` because compressed lengths and the original
checksum result are unavailable. Reopening grants no publication authority.

`inspect-save --player-check --source prospect.json` reads the retained
controllers (C025) and characters (C026) together. It verifies the preserved
payload in memory without typing unrelated recorders. It reports only counts
and readiness flags. Failure in either list returns no player data and the
command writes no files. `controllers` and `characters` count retained
records, including repeats. `dropped_controllers` and `dropped_characters`
count C025 and C026 records excluded by staging, including all such
records in a version-zero save. Preparation keeps their original indices
separately. Their bytes stay in the preserved section and they never
enter the roster.

`roster.identities` counts distinct pairs of saved player ID and signed
slot. As in native restore, the slot must match exactly. Only ASCII
letters in the UTF-16 ID ignore case (historical comparison in F-663,
player lookup carried from 3.0.32 in F-949).
`controller_only` and `character_only` count identities missing the other
record type. `multiple_controllers` and `multiple_characters` count
identities with repeats, including those with only one record type.
`PreparedPlayerRecords::roster` groups borrowed records by first appearance
and keeps all original indices. No record takes precedence. The counts
establish neither account ownership nor permission to restore a player.

`DecodedImportCandidate::prepare_players` keeps each list in saved order
with its original recorder indices and a reference to the preserved section.
`PreparedPlayerRecords::from_preserved` repeats the same bounded read after
reopen. `controller_assignments()` keeps each retained controller’s saved
dropship spawn, dropship and gravestone IDs at its original recorder index.
Missing fields stay absent. Explicit zero and other signed 32-bit values
stay intact. A mistyped assignment prevents preparation of both lists,
including in `--player-check`. The command prints no IDs. This read does
not resolve actors or change the identity lookup used at startup.
Unknown fields stay in the section. Preparation uses additional
memory outside the candidate decode allowance. It leaves individual
controllers and characters unpaired. Gameplay mappings and import
readiness remain unverified.
Existing startup and native player checkpoint behavior are unchanged.

`prepare_saved_controller_links(&candidate)` follows the three saved
assignments without a catalog. It returns controllers in source order
with their original recorder indices. Each target is omitted, explicitly
unassigned (zero), or a borrowed actor recorder. Its `source_index()` and
`decision()` let the caller inspect the original ordinal and staging rules
even when the actor cannot use a fixed placement. Keep these records private.
This lookup grants no role, ownership or native placement.

Controller link lookup and target restoration require complete player readback and
lossless typing of every retained recorder. A malformed actor GUID on
any retained recorder rejects the whole batch. Each nonzero assignment
must match a positive GUID on exactly one retained recorder, which must
be an actor recorder. A direct state recorder can dispute a match but
cannot serve as a target. Dropped records do not participate.

For authored fixtures, `prepare_controller_target_restore` stages the
first schema-7 batch from the preserved prospect. Supply the same pins,
catalog and roles as for the lookup below. Confirm that the saved poses
are already in the native coordinate frame with `AuthoredCoordinatesV1`.
Use a version-2 root with a prospect ID, map and neutral metadata apart
from the optional lobby name and member list. The active prospect's
member list determines which controllers survive staging (F-652,
historical). It remains in the preserved source. The actor-only adapters
still reject a populated list. Restoration rejects extended headers on
retained controller wrappers, identities, versions and assignments (F-1573).

Each assigned target must be a respawn-only C001 spatial actor with an
absent slot, a declared spawn component and a class without variables.
The batch uses the saved poses and spawns a shared target once. It fails
if there are no assignments or any target fails validation. After a
successful restore, use the lookup below to recover the handles.

The result is an in-memory candidate. It preserves the source and leaves
unassigned actors untouched. It does not import the rest of the world,
publish a save or establish gameplay ownership.

Use `prepare_restored_controller_links` to look up respawn-only targets
after a [schema-7 restore](authored-worlds.md#owner-lifecycle). Supply the
snapshot, the format-2 owner catalog with its compiled native world, the
class roles, the expected preserved payload SHA-256 and the expected
lifecycle ID. Keep both pins independently of the snapshot being checked.
The map must bind the same catalog and lifecycle map without an inert
preparation contract. The lookup decodes the snapshot’s preserved prospect.
It rejects targets that skip default resolution or require stitching.

Each assigned actor needs an undisputed source identity and placement, a
unique matching slot name and the declared role. The latest completed batch
must have spawned or replaced that actor under the respawn-only policy.
A previous binding alone cannot satisfy the lookup. The result gives the
actor’s source ordinal and current domain ID and incarnation. Use those
handles only with the checked snapshot. A failure withholds all links.
This checks identity within one snapshot. It cannot establish how the
restore commands were produced, validate the rest of the import or grant
gameplay ownership. It changes no world or publication state.

To find a specific player's restored targets offline, call
`prepare_assigned_controller_links` with the same inputs and a fresh
`PreparedPlayerCheckpoints` batch. The encoded section digest must match
even after reopening. Each saved player ID and slot must have exactly
one retained controller and one retained character. The lookup folds
ASCII case only (F-663, unscoped, and F-949 from 3.0.32). It refuses
empty rosters, empty or malformed IDs, and missing or ambiguous pairs
(F-1575, F-1578).

Pass both the assigned `PlayerKey` and the fresh player ID to `get`.
The links belong to that snapshot and checkpoint batch only. The caller
must verify the account assignments and the world context separately.
This lookup grants no control of a target and saves no player state.

`PreparedPlayerRecords::prepare_character_vitals` takes a native player
context and one baseline checkpoint per retained character in source
order. It checks each original recorder index, baseline and growth row.
It copies recorded health, oxygen, water and food exactly. Omission
and −1 keep the baseline value (historical rules in F-648 and F-1063,
the latter from 3.0.32). The result borrows the saved record so callers
can distinguish these cases. Placement, stamina, maxima and row indices
come from the baseline. Radiation stays in the borrowed saved record
because the native checkpoint has no radiation field.

An explicit death, nonpositive resulting health or a value outside the
checkpoint bounds refuses the whole batch. This step neither derives
maxima from equipment and modifiers nor verifies them against gameplay.
It creates no account links and writes no checkpoints.

`CompiledPlayerInventoryRecipe::prepare_character_inventory` converts
one retained C026 record selected by its original recorder index. Supply
one-to-one inventory ID and item row bindings to native recipe keys.
Every saved inventory, including an empty one, needs a binding. Row
spellings must match exactly. A singleton requires no dynamic properties.
A counted row requires exactly one positive `ItemableStack` value
(property 7 after byte narrowing, as in F-1459). The native stack limit
still applies. Items with a GUID, owner lookup ID other than −1, stats,
alterations or living slots refuse the entire conversion.
Inventory, slot and dynamic property fields must be unique, use index
zero and have the expected array headers. Supply the six exact element
type names in `CharacterInventoryTypes` for `SavedInventories`, `Slots`,
`DynamicData`, `AdditionalStats`, `Alterations` and `LivingItemSlots`.
The converter checks every present header, including empty arrays.
There is no built-in release layout. Unknown fields inside these structures
prevent conversion. General player readback and preservation remain available.

Items must fit their saved slots without moving or entering overflow.
Native stack IDs follow saved item order within this character. The result
keeps the saved record and preserved source available alongside the native
slots and totals. No starter items are added. These totals describe the
selected character only. They do not replace the shared starter baseline
in player snapshots. The operation writes nothing and assigns no account.

Use `prepare_character_inventories` on the same recipe to prepare every
retained character together. Repeated identities stay separate. Each
character keeps its original recorder index, slots and per-item totals.
Stack IDs start at one and advance in saved order across the batch. Empty
bags use no IDs. The batch borrows its verified source and bindings and
exposes the recipe identity and the next unused stack ID.

Any invalid character or breach of the native player, inventory instance,
stack or allocation limits rejects the whole batch. The 64 MiB inventory
budget includes the copied contract, prepared bags and totals, and the
current character's translated items during routing. Reopening a preserved
store and supplying the same recipe and bindings reproduces the initial
bags. The store does not retain those inputs or subsequent inventory edits.

Use `prepare_character_stacks` to keep additional item data with each
initial stack. Read the native inventories and totals through `bags()`.
Pass a stack ID from those bags to `saved_item(id)` on the same result.
It returns the original item, including the ordered signed property pairs,
named stats and alterations. The lookup borrows these values and charges
its own storage to the same 64 MiB budget. Preparation checks each stack's
ID, slot, item and quantity before returning the batch.

This path accepts repeated non-quantity properties in saved order. Counted
rows need exactly one positive stack property with index low byte 7
(F-1459). Singleton rows must have none. Unknown properties, inventory
associations and container links reject the batch. A single literal
`(13, -1)` denotes no container link. Stats require index `-1`. Stat and
alteration names must be nonempty, valid UTF-16 without embedded NULs.
All entry fields must be explicit and unique. Owner links, GUIDs and
populated living slots remain unsupported. The two plain inventory methods
still refuse additional item state. Preparing stacks does not apply item
effects or persist changes.

Use `prepare_catalog_character_stacks(players, bindings, catalog, expected_indices)`
to bind character items by ordered `D_ItemsStatic` rows. Supply one expected
index per `bindings.items` entry in declaration order. The first ASCII
case-insensitive match for each declared spelling must have that index.
The same lookup resolves each saved spelling (F-1481). Two spellings may
share a row, but two declarations cannot bind the same row or native key.
Even an empty batch requires a consistent ordered item table. Flat
reference lists cannot supply row positions. Declare the table or
attach installed rows with `with_installed_row_catalog`.

Populated inventory IDs must fit the installed `D_InventoryID` table when
present. Missing rows, conflicting tables, invalid UTF-16 and stale indices
reject the batch. All other `prepare_character_stacks` rules still apply,
including the refusal of linked containers. Use `row_index(id)` for the
catalog position and `stacks().saved_item(id)` for the original spelling.
Replay requires the same catalog, indices, recipe and bindings.

Use `prepare_linked_character_stacks(players, links, bindings)` when
character items refer to saved containers. Prepare the player records
and `prepare_character_container_links()` result from the same preserved
section. A separate copy with identical bytes cannot substitute for that
section. Both sets of array header checks apply. Every item must match
its original recorder, inventory and slot ordinals and its exact selector.
Properties with low-byte indices 0 or 1 still refuse the entire batch.

Use a stack ID from `stacks().bags()` on this result. `container_link(id)`
distinguishes an omitted selector, explicit no-link and a saved reference.
`saved_container(id)` borrows the corresponding C016 entry by saved array
ordinal. Its contents stay outside the native bag totals. The inventory
budget charges the extra reference. The caller retains the prepared links
and their manager. This operation grants no ownership and creates no live
container.

Use `prepare_catalog_linked_character_stacks` to check both sides of each
saved link against one catalog. Supply the player records, character links,
prepared container inventories, character bindings and expected character
row indices. All three preparations must borrow the same preserved section.
The container preparation supplies the catalog. Character items use the
first ASCII case-insensitive match. Container items require an exact match.

Use `characters().row_index(id)` for the character item, `container_link(id)`
for its selector and `container(id)` for the checked target. A link requires
one retained manager and must match its original recorder index, saved array
ordinal and sparse position. A mismatch rejects the whole batch. Container
items stay outside the character totals and receive no character stack IDs.
This operation creates no live attachments and grants no ownership.
