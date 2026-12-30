# Network readiness diagnostics

[Setup](native-server.md#network-sessions-experimental). F-1045: no client
execution, spawn, geometry or world-readiness proof.
Seeded lossy-join campaign (F-1169), about 10 minutes:
`ICARUS_LOSSY_JOIN_SEEDS=500 python3 tools/cargo_guard.py test --locked --lib lossy_join::extended -- --ignored --nocapture`;
a failing seed prints its `reproduce_one` command. A full sent ring answers
each client packet with its newest datagram again (`ack_ring_probes_sent`,
N-021); the ACK history clamps at eight words (N-020).

## Probe output

`native_join_probe` writes progress JSON to stderr every 5 s
(`--progress-interval-seconds`, 1–60) and final `*_before_shutdown` and
`sessions_after_shutdown` counts to stdout (including failures/closes).
See [controller receive diagnostics](controller-receive.md) for production
`controller_receive` snapshots, probe rows, parser limits and domain counters.

### Private selected RPC82 capture

`--private-rpc82-output work/<case>/selected-rpc82.jsonl` opts in; omission
installs no sink/summary fields. Before sockets/TLS/Steam, Linux `openat2`
requires an existing parent under checkout `work/`, refuses symlinks/traversal
and creates exclusively, mode 0600; unsupported kernels fail closed.
RPC82 remains `Ignored`, without a decoder or partial dispatch.

Persist only controller-channel actor field 82 after reliable ordering/duplicate
suppression and whole-bunch validation: malformed tails publish no prefix.
Length is not a filter (including 612 bits); retain the first payload within
ceilings: 16 observations, 8 KiB/field, 256 KiB encoded JSON/hex/newlines charged
exactly during staging. Transient reassembly: 128 KiB/assembly, 16 assemblies,
256 KiB aggregate (F-1042).
Packets/unrelated values are never persisted; exports/must-map/open/close/paused
bunches are unsupported.

RPC82 JSONL retains masked-tail hex, ordinals/channel/time, engine/order,
reassembly metadata and bunch/field/payload spans; no datagram/fragment offsets
or presence assertion. Keep executable/release hashes and files private.

Counts include assemblies/drops/malformed/write errors. `incomplete` stays 1
before final sync or after loss, unfinished assembly/error. Partial final rows
are incomplete; write failures fail after shutdown.

### Private controller subobject headers

`--private-controller-headers-output work/<case>/headers.jsonl` selects the
same private sink/bounds, excluding the RPC82 option. Actor-only blocks consume
no budget. JSONL retains GUID plus configured-component relation, header spans
(including packed payload length), flags and payload length; no payloads, names
or field indices. Client-to-server class/stable fields are null: absent on wire.
Raw packet sequence identifies the receive releasing the reliable queue, not
original arrival. First/final raw reliable sequences and release elapsed time
retain that distinction for reassembly; offsets are complete-bunch-relative.
Public `private_controller_headers_capture` contains counts only; retained
payload bits stay zero (F-1042). Keep files private and bind executable/release.

### Private pawn-channel bunches

`--private-pawn-bunches-output work/<case>/pawn-bunches.jsonl` opts in; it
combines with either selection above, under the same path rules and mode 0600.
`run` has no such flag or key. The tap reads each client bunch on the player's
own open pawn channel as the session releases it (reliable: in channel order,
once, part by part; unreliable: on arrival), before any lab handling, and
changes nothing sent or done. It keeps no decoder: the pawn's RPC field
indices, such as the frozen-movement report's (F-1100), are not bound.

JSONL `format` 2 (fields and rules: `src/experimental/selected_rpc_capture/pawn_bunches.rs`)
keeps receive times (lab ms, Unix ms), connection ordinal, channel, packet
sequence, reliable sequence (raw and in order), every header flag, exact
`payload_bits` and masked wire-order `payload_hex`: bit-exact for offline
decoding.

Per connection: the first 512 bunches while the first pool has room; every
reliable bunch; and per unreliable shape (flags, length, first 32 bits; up to
256 shapes) its first 4 bunches, then one per max(10 s, 2 s x tracked shapes).
After two connections fill the first pool, a reconnect's early unreliable
bunches fall back to the shape rules (`first_pool_full`; not a loss). Shapes past 256 are
counted (`untracked_shape_bunches`) and share one 10 s interval. Per file,
disjoint pools (rows / MiB): reliable 2,048 / 4, first 1,024 / 2, new shape
2,048 / 4, interval 3,072 / 6 (8,192 rows, 16 MiB); 8 KiB payload per row.
Frequent traffic thus cannot crowd out a reliable report or a new shape. At 83
bunches/s, interval rows last 8.5 h for one shape, 2.8 h for three alternating
and 1.7 h for 200 (small rows; larger ones exhaust bytes sooner); reliable and
new-shape rows remain kept after that (unit-tested).
Counts (`private_pawn_bunches_capture` on progress, `native_join_frozen_movement`
and final lines): `seen`, `kept_*`, `sampled_out` and `first_pool_full` (by
design), `lost_reliable`, `lost_new_shape`, `lost_interval`, `oversize`,
`incomplete`. Alarm on `lost_to_cap > 0` (their sum), live; sampling and
reconnects never raise it or `incomplete`. `connection_seen` and `shape_seen` show gaps.

### Offline reference pawn positions

Use the field export and [`capture_rows_to_jsonl.py`](connected-scenarios.md#intake)
for the exact IPv4 peer pair as seen at the capture point. Preserve both
directions from the initial stateless request through the end of the connection
observation. The importer keeps relative milliseconds since the first selected
frame and omits the endpoints and absolute epoch. Record the two importer
endpoints, the first selected `frame.time_epoch` rounded down to Unix
milliseconds, and SHA-256 of the completed datagram JSONL in the case. The
stitched `unix_ms` can be 1 ms earlier than flooring the packet epoch just once.
Include that rounding in the clock tolerance. Verify
capture completeness and that the pair belongs to one connection epoch.

Independently identify the survival pawn's S2C actor opening and the controller
possession that binds it to the observed player. Confirm the channel stays
possessed through the observation cutoff. Record the evidence in the private
case and create `pawn-position-scope.json` under that case with these fields:

| Field | Value |
| --- | --- |
| `client`, `server` | Exact IPv4 and port strings used by the importer |
| `capture_epoch_unix_ms` | First selected frame's Unix milliseconds |
| `datagrams_sha256` | 64 hex digits for the exact datagram JSONL bytes |
| `server_build` | Build ID matching the explicit release profile |
| `pawn_channel`, `pawn_actor_guid` | Verified survival pawn channel index and dynamic actor NetGUID from its S2C spawn |
| `open_datagram`, `possession_datagram` | One-based datagram ordinals in the importer output for the S2C open and independently identified possession |
| `last_possessed_datagram` | Inclusive ordinal of a framed data packet through which observation and ownership are bound |
| `ownership_evidence` | Private case's receipt reference for this pawn and possession interval |

Use the explicit case-qualified release profile, engine version, and negotiated
byte order. Keep the scope, input, and new report inside the private case under
the primary checkout's `work/`. For a build from a linked worktree, use the
absolute case path in `CASE`.

```bash
umask 077
python3 tools/cargo_guard.py build --locked --example capture_decode
python3 tools/cargo_guard.py --hold-target -- timeout 60s target/debug/examples/capture_decode \
  "$CASE/datagrams.jsonl" "$CASE/pawn-positions.jsonl" \
  --pawn-position-scope "$CASE/pawn-position-scope.json" \
  --release-profile "$PROFILE" --engine-net-version 17 --byte-order "$BYTE_ORDER"
```

The decoder requires one unretransmitted stateless request, challenge, echo and ACK.
It checks the existing no-magic framing and contiguous packet sequences from
the cookie-derived seeds in both directions through the cutoff. It verifies
the dynamic spawn and its export and fragment framing. New server reliable
bunches on the selected channel must be consecutive across channel lifetimes.
The decoder ignores identical retransmissions within the reliable sequence
window and rejects conflicting or unobserved copies. It checks the S2C possession packet anchor,
and refuses a different opening or a channel close during observation. The
entire JSONL is bounded and hashed. Packets beyond the cutoff are outside the
transport checks. The peer selection, clock, class and field mapping, and
possession semantics are operator evidence. Use a successful invocation and
confirm the capture itself was complete.

A refusal can leave an empty private report. Use a fresh output name for a retry.

The mode-0600 detail rows give `datagram`, `elapsed_ms`, `unix_ms`,
`move_timestamp`, and `position_cm` as `[X, Y, Z]` with Z up. Only the new move
from one strictly framed actor field 39 in a whole unreliable pawn bunch
qualifies (F-1105, F-1127). Its timestamp must be finite and nonnegative. It
must report unbased walking, with no bone and either implicit or explicit
walking mode. The report gives client-reported positions. Confirm a consistent
set of samples against the owner's time-marked standing report, clock tolerance,
landmark and prospect before treating the location as a placement candidate.
A stock capture has yet to qualify this path for the pinned reference release.

### Offline selected RPC82 replay

Checkout root; existing parents, new report. Copy the complete frozen profile
of the capture's release (`tests/fixtures/releases/3.0.34.toml` or
`3.0.35.toml`) to `work/<case>/release.toml`; pin-only files are refused. The
tracked profile lacks the required replay qualification.

```bash
python3 tools/cargo_guard.py build --locked --example capture_decode
python3 tools/cargo_guard.py --hold-target -- timeout 60s target/debug/examples/capture_decode selected-visibility work/<case>/selected-rpc82.jsonl work/<case>/replay.json --release-profile work/<case>/release.toml --archive normal-little-endian-package-map-custom --layout normal-single-custom-struct
```

Caller asserts archive/layout; null-map:
`normal-little-endian-null-map-custom`. Input/report stay under `work/`;
openat2 refuses symlinks/traversal; report exclusive/0600.
No fallback/dispatch. Use a new report path per attempt; failures retain empty/partial reports.
Stdout/report: counts; stderr: fixed codes. Exit 0: nonempty, all conditionally
decoded; 2: empty/rejected; 1: failure (including help requests).
Completeness/provenance/compatibility remain unverified; bind sync/final summary/
hashes in the case.

`sessions.friends_list_queries_queued` counts reliable field118 admissions,
including requeries when another player begins (F-1051).
`friends_list_queries_acknowledged` counts one positive packet ACK per query's
reliable bunch. Both measure transport. `friends_lists_received` and
`players_finalised` count separately.
`friends_list_rejections.*`: refused field126 payloads by fixed reason
(`truncated`, `array_count_over_limit`, `entry_limit_exceeded`,
`string_length_over_limit`, `string_missing_terminator`,
`string_invalid_encoding`, `trailing_bits`, `unclassified`); each also counts in
`actor_bunches_malformed`, drops its bunch and sends no requery.
`friends_lists_ignored_{unregistered,already_ready}`: parsed responses ignored,
also counted in `initialisation_calls_ignored`.
`connected_player_*` (sessions/stats, F-1077): `records_created` at Begin;
`record_creations_sent` per record and connection, `_acked` once its bunch is
ACKed (packet delivery, not client application); `record_updates_sent` 0 in
Mode A; `array_updates_sent` includes removals; `record_sends_deferred`
(pressure); `records_removed`; `record_errors`: undrainable refusals.

## Readiness counts

Receipts latch positive ACKs on open/nonclosing channels until removal.
Closed unsettled channels await even after reuse.

`initial_open_outcomes`: configured, committed (queued), settled, awaiting_ack,
failed, skipped, pending, deferred per controller/pawn/GameState/PlayerState/
managers/quests. `sequences_succeeded`: no failures; else `sequences_failed`.
Settlement needs reliable-empty channels. Settled opens do not prove client startup:
F-1181 kept `players_awaiting_begin=1`, slots/profile calls 0 despite settled
opens and possession.

`initialisation_blockers`: incomplete players' `requests_pending_queue` and,
after admission, `awaiting_loadout_response`/`awaiting_bestiary_response`.
Blockers may overlap; `players_*` phases partition.

`initialisation_transport`: `requests_{queued,settled,awaiting_ack}` for the
controller request batch and `completions_{queued,settled,awaiting_ack}` for
PlayerState character-ID publication. Queued means transport admission;
settlement needs every reliable sequence in the batch ACKed. Later same-channel
traffic does not delay it. Queued = settled + awaiting ACK, independent of responses/application/finalisation.

`friends_query` (live peers, latest admitted query each): `pending_admission`
held back from transport; `queued` = `settled` + `awaiting_ack`, where settled
is the ACK above and a newer admission replaces an unsettled receipt;
`awaiting_response`: settled, no newer query pending, no accepted field126
since.
`controller_possession` (F-1088): `pending_send`; `queued` = `settled` +
`awaiting_ack`. Counters `controller_possession_updates_{sent,acked}`,
`_sends_deferred`, `_errors` (abandoned).
`frozen_movement_release` (F-1099): `awaiting_delay`, `pending_send` (due or
NAKed; waits for unACKed reliable pawn bunches or pressure), `awaiting_ack`,
`settled`. Counters `frozen_movement_releases_{scheduled,sent,acked}`,
`frozen_movement_release_{resends,sends_deferred,errors}`,
`pawn_bunches_received_{reliable,unreliable}` (headers only). Probe
`frozen_movement` per session: `record_acked_ms`, `release_{due,sent,acked}_ms`,
`release_failed`, `pawn_inbound`, `pawn_moves`, `last_move_ack_ms`,
`spawn` ([spawn placement](#spawn-placement)).

`sessions.last_client_control_close` survives peer removal in status and
shutdown until the next `closed_by_client` close. It gives wire
`reason` and entry `phase`. `own_record_ack` is omitted when player records
are disabled, else `unacknowledged`, `in_close_packet` or `earlier`.
`checkpoint_pawn_update_pending` is true if a reliable part of an admitted
live checkpoint vitals or owner bag update awaits ACK after the close
datagram's ACKs/NAKs, before replies or removal, regardless of movement release.

Release `state` is `unscheduled`, `awaiting_delay`, `due`, `pending_send`,
`awaiting_ack`, `acked` or `failed`. `pawn` is `unavailable`,
`reliable_pending` or `settled`. Flags are `relocation_held`, `deferred`
and `sent` (transport admission). `service_pass_reached` is absent until
the first own-record ACK and false if the close shares that receive drain,
even across datagrams. A pass during the delay counts. The snapshot cannot
explain the close.

`pawn_move_acks` (F-1127, F-1128): `sessions_moving`, `awaiting_ack`,
`deferred`, `positions_held`. Counters `pawn_moves_{received,malformed}`,
`pawn_move_acks_sent`, `pawn_move_ack_{sends_deferred,errors}`,
`pawn_move_positions_{accepted,rejected,skipped}`. With `refused_walk_correction`,
`pawn_move_corrections_sent` counts corrections handed to the socket, and
`pawn_move_corrections_withheld` counts refusals that got none because the last
correction was under 500 ms ago, the target or player did not qualify, or the
correction could not be built (F-1737). Corrections also count in
`pawn_move_ack_sends_deferred` and `pawn_move_ack_errors`. One that cannot be
built counts as withheld and as an error. A socket failure counts as sent and in
`io_errors`. A refusal that a newer report replaces
before the reply goes out counts in neither.
`unreliable_actor_bunches` (probe
opt-in): client unreliable bunches since bind, all connections: per channel kind `bunches`,
`last_payload_bits`; `controller_fields` (16 max) `index`/`count`; no payloads.
`authoritative_movement` (default off) applies accepted locations to live
Bevy entities keyed by checkpoint epoch. The entities are session state and
are excluded from snapshot capture. Enabling any of `authoritative_movement`,
`checkpoint_saved_locations` or `remote_player_pawns` gives each pawn one
500 cm allowance for arrival jitter across reports (F-1594, N-118).
With all three off, acknowledgement-only checks allow the full margin
on each report.
Accepted travel spends the shared allowance, including changes in direction.
Server time adds 5,000 cm/s to the distance available since the last
accepted position. At most 500 cm of unused distance carries forward,
except after a stall of the server itself.
The server checks its clock at every attempt to read from the socket. When
more than 100 ms pass between two attempts, each player who already has a
position can spread the distance they earned in that pause over the reports
that arrive together afterwards. A player placed or returned while the
backlog is being read starts with 500 cm. Every step of the way is charged and must clear boxes and the
world limits, so the total stays within the same speed limit. The extra
ends when the backlog is read, or one second after the latest pause. If the
server pauses again while it is still reading the backlog, each player keeps
what they have not used, but never more than the longest single pause
allows (F-1742, N-172). On a server that reads less than ten times a second,
this can apply to ordinary traffic too, within the same speed limit.
Silence from a client earns nothing extra, and neither does a delay in the
network while the server keeps polling. Only if the server keeps pausing
before it has read the backlog can unused distance build up again, to what
the longest of those pauses allows. If reports then arrive together,
movement beyond the remaining allowance can still be refused. By default
the server may acknowledge those timestamps while its position lags until a
later report passes the distance check. With `refused_walk_correction` the
player is pulled back instead. The same can happen when reports are lost or
a backlog takes longer than a second to read after the latest pause.
A configured or saved position limits the first report's distance.
Default placement omits this distance check. World limits and any
declared box bounds still apply. A blocked path increments
`pawn_move_positions_rejected` and leaves the previous move and
its remaining allowance intact (F-1651, N-142). By default an ACK
confirms receipt even when the server refuses a position (N-116, F-1591).
If a report on a detour goes missing, the straight line from the last
accepted position to the next report can cross a box. Waiting restores
distance allowance but cannot clear that line. The player must report
a reachable point on a clear path. By default the server sends no
correction for this refusal. With `refused_walk_correction` it sends the
player back to the last accepted position instead of an ACK (N-164).
Until it accepts another move, saves and reach still use the previous
position.
The movement bridge and these limits both remain unverified with a
stock client.
`remote_players` (with `remote_player_pawns`): `player_states_opened`,
`pawns_opened`, `vitals_sent`, `movements_{sent,lost}` (lost: newest updates only),
`channels_closed`, `errors`. None shows
that a client drew another player.
`network.begin_timeout_seconds` (F-1209) closes joined sessions awaiting
Begin, frees slots and counts `closed_awaiting_begin`. Unset or 0 disables it.
Use 5–3600 s with `release_profile`. Choose generously given unknown client
timing and spectator behavior. `--private-leave-proof` refuses it.
F-1208 rehearses entry/leave/restart/rejoin on loopback with stubbed Steam.
`checkpoint_saved_locations` (F-1206) counts `saved`, `saved_at_leave`, and
`refused`/`withheld` per save pass (periodic, orderly close, leave cut-off or
teardown). An incomplete inventory capture can count a refusal on each pass
before the final position is saved (F-1414). With object bounds, `refused`
also counts positions that would block the player's return (F-1719).
`checkpoint_relocation` (F-1207): `started`,
`corrections_{sent,deferred}`, `correction_errors`, `applied`, `failed`,
`moves_held`, `landings_blocked` and gauges `pending`, `releases_held`.
`landings_blocked` counts held reports within tolerance whose path
from the correction target failed clearance. With shared object bounds
and checkpoints, `checkpoint_returns_blocked` counts refused returns
at a saved or early opening or anywhere along the vertical drop from
the raised target to the saved point. A blocked opening at reservation
counts in `profile_players_failed` even for new players (F-1652, N-143).
If a box blocks the early controller or pawn before character selection,
only `profile_players_failed` of these two counters increases. The
server has not yet matched the character to a stored checkpoint
(F-1656, N-147). A direct transport poll has no live layout. If it
refuses a returning player's pending pawn on retry, both counters
increase even when the saved point is clear (F-1658, N-148).
See [recovery](authored-survival.md#recovering-a-blocked-return).
These counters cannot establish what the client applied.
`level_visibility` (probe-enabled, gated): `levels_visible`,
`levels_with_actors`, `opens_{pending,awaiting_ack,settled,refused_waiting}`,
`channels_held`, `channel_budget_remaining` (cap 128, 64 kept free). Counters
`level_visibility_reports_{added,duplicate,hidden,over_bound,malformed,refused_name,absent}`
(a malformed report is skipped, never its bunch) and
`level_actor_opens_{sent,acked,deferred,refused,requeued,withdrawn}`,
`level_actor_open_errors`, `level_hides_actors_kept`; `refused` counts once per
cause. ACK is packet delivery, not client application.
`connected_player_records`: `registered`, `finalised`, `pending_send`
(connections with an unadmitted change); `creations_queued` =
`creations_settled` + `records_awaiting_ack`.

## Spawn placement

F-1139, F-1140. Set `[network.spawn] points = [{ x = 0.0, y = 0.0, z = 0.0, yaw =
0.0 }]` (cm, Unreal axes, Z up), or use probe `--spawn-location x,y,z` for one
player. Optional yaw in degrees (`--spawn-yaw` in the probe) appears only in
reports. Joins cycle through points. With none, the default is the origin
(on terrain in F-1149's two connected runs). A saved position can take
precedence for the pawn. Declared boxes can block reservation. In early
pawn mode they can also stop the controller or pawn before selection.
Before bind, placement
requires a release profile, up to 64 points, coordinates within ±1,048,576 cm
and yaw within ±360°.

Use only positions known to the operator or from a player's save. The server
ships no maps and reads no packaged terrain, collision or tables (F-828).
With no ground check, a pawn below the client's terrain falls forever and one
outside all landscape tiles may stay on the loading screen (U-079). The client
never resets its own pawn.

`network_listening.spawn_points`; counters `pawn_spawns_{saved,configured,default}`
and `pawn_spawn_saved_refused`; probe ready and summary `spawn`
(`location`, `yaw`, `yaw_sent`, `source`) and `spawns_before_shutdown`
per session. A configured placement starts that session's move store (F-1128).

## Fresh-player stats

F-1157, F-1168. Without tables a pawn opens with no stats and a stock client
cannot walk. `fresh_player_gameplay` writes a deterministic minimal schema-2
profile: required catalog row identities, values from flags (lab numbers,
not ICARUS balance). Unrelated row inserts/removals/reorders leave its bytes unchanged:

```bash
python3 tools/cargo_guard.py build --locked --example fresh_player_gameplay
python3 tools/cargo_guard.py --hold-target -- target/debug/examples/fresh_player_gameplay \
  --installed-data-dir server-data --release-profile config/release.toml \
  --output fresh-gameplay.json
```

Pass the server data directory that contains `official/install.json` and the
release profile configured for that server. If you omit `--release-profile`,
the generator reads `config/release.toml` relative to the working directory.
The generator verifies the
installed row catalog against the receipt and uses its row names and order.
The source pak can be absent (F-1355). To generate from an explicit pak, use
`--data-pak PATH/data.pak` in place of the installed-directory and release
options. Set `network.authored_gameplay` to the generated profile.

Speeds in cm/s: `--walk-speed` 600, `--sprint-speed` 900, `--crouch-speed`
300, `--swim-speed` 300, `--swim-sprint-speed` 450. Vitals: `--max-health`,
`--max-stamina`, `--max-oxygen`, `--max-water`, `--max-food` (100 each);
`--weight-capacity` 1,000,000. Each is 1–10,000,000, the weight capacity at
most 2,147,483 (the restore's Overburdened check multiplies it by 1,000,
F-986). Only the five speeds replicate; the maxima fill the character state
but are never sent as stats 0 and 3 (F-1166). An existing `--output` is never
replaced; a written profile the loader refuses is removed. Stdout:
`table_rows`, `fresh_pawn_stats` and `movement_stat_ids`, which must read 58,
61, 65, 69 and 73 (F-1153); never a packaged value. `--skeleton TABLE`
(repeatable) writes a schema-1 names-only template. With
`--installed-data-dir`, each requested table must have been surveyed for the
installed row catalog.

Probe `--data-pak PATH --authored-gameplay PATH`, both or neither, as
`[network] data_pak`/`authored_gameplay`. Before sockets, TLS or Steam the
preflight loads both, needs the release's pawn profile and composes the pawn
open with every restore table the bind reads, so a profile lacking one (such
as `D_ModifierStates` while the pak holds it and `D_ItemsStatic`) fails
naming the table, quoting nothing of the file. Ready and summary
`data_tables`: `loaded`, `fresh_pawn_stats`; no path or value. Counter
`pawn_open_stats_sent`.

## Steam CM deadlines

F-1180 gives completed frames 100 ms to decode after socket polling.
One frame's decode can overrun the read window. FIFO holds. Malformed or
over-budget frames and logoff stay fatal. F-1181 completed one retry without
a CM fatal. Broader race handling remains unverified.

## Join password

[Password configuration and privacy](join-password.md) covers hosted/probe
listings, input limits, redaction and the F-1181 client observations.
