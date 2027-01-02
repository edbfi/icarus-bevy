# Connected scenarios

Check [current authority](../gates.md#research-authorization) for each session.
See F-1175 for standing scope. The user plays. Empty servers pause.
Synthetic: time only (F-895).

For the independent server, see the [protected native entry trial](protected-native-entry.md).

## B: server here

1. Install: a kept build, selected by its manifest record with
   `--reference-input M-<digits>`. On 2027-01-02 use M-2787 for the pin
   (27496413), M-2559 for 27490109 or M-2416 for 27435261.
   Session and `scope.md` bind it and the
   launcher verifies the whole tree as the
   [offline intake](original-server-launcher.md#kept-build-intake) does, then
   rechecks it in the container. Complete installs are kept only for the pin
   and the two builds below it (F-1297); older ones, repository-root
   `icarus-server-<buildid>` included, are to be reduced and cannot be
   launched. A legacy repository-root `icarus-server-<buildid>` binding (no
   `--reference-input`, executable hash only) still works until then.
   New release: fetch into a new case's `work/<case>/official`
   (`steamcmd +@sSteamCmdForcePlatformType windows +force_install_dir $PWD/work/<case>/official +login anonymous +app_update 2089300 validate +quit`),
   write its complete manifest from the repository root
   (`mkdir -p work/<case>/intake`, then `find work/<case>/official -type f -print0 | sort -z | xargs -0 sha256sum > work/<case>/intake/official-fixity.sha256`),
   record it (`memory evidence add`), then `tools/release_watch.py pin`.
   Client/server: Steam current public build.
   After the pin move merges, `tools/install_retention.py status` and the
   [retention steps](../../.agents/rules/storage.md#server-installs).
2. `tools/run_reference_connected.py`: case `network_profile.mode: connected`;
   session scope `reference-connected`, install/executable/hash, `save_input`
   and `save_input_sha256` for a case-local `<prospect>.json` or an explicitly
   authorized [fresh prospect](#fresh-prospect), `scenario_id`, `shutdown_if_not_joined_seconds`,
   `shutdown_if_empty_seconds`, `max_players`, observation 60–2700 s,
   timeout +120 s, `max_runs` ≤4, session window.
3. Launcher copies Linux `steamclient.so` to `.steam/sdk32`/`sdk64` (F-687),
   writes `ServerSettings.ini`/password, opens UDP 17777/27015 in run;
   prints credentials; stops on departure/save/lobby reload/deadline.
   Registration: Steam `GetServersAtAddress`.
   `connection_method: "direct"` advertises Direct/uses `IpNetDriver` (F-1005).
   Once the log shows the prospect has started, verify the configured join
   password privately and match the local A2S listing to the public Steam record.
   In the build 27051353 Olympus trial, A2S showed `L_s=1` and visibility 0,
   and Steam showed `password=0` (F-1385). Confirm the password prompt on the
   stock client before submitting. For a fresh run with `game_port_check`, use the
   launcher's one-shot
   check below. Otherwise use the scoped manual challenge on UDP 17777.
   Keep the invitation on hold until that port answers, even if the listing and
   map log look correct. `capture_image` (`tools/capture.Dockerfile`),
   `capture_max_bytes`: both ports → `capture/game.pcap`;
   `examples/a2s_query`: `127.0.0.1:27015`.
4. Icarus → world's character → **Join Session** → dedicated servers →
   `icarus-research-<scenario>` → password → scenario; leave:
   **Esc > exit to the main menu**, never dropship.

### Olympus placement observations

Start with existing offline evidence for the two standing spots in the
REL-3.0.39 Olympus trial (F-1402, M-1994 to M-1996, M-1999, U-038).
For further observations, follow the [connected-run gates](../gates.md#before-any-original-server-or-client-run).
Bind the [applicable live grant](../gates.md#research-authorization) or
separate current authorization to the observation in a fresh session.
The owner confirmed loading Olympus and running on the ground on the official
server. They pasted the readings into a report-issue box to take screenshots
through GeForce NOW (F-1490). The owner reports using the game's built-in copy
coordinates function while standing on safe ground (F-1542). The trial itself
did not record the surface or clearance (F-1402). The static checks below cover
them within stated limits.

For an authorized observation, record the control separately from any text
box used to display the result. Keep the report private and leave it unsent.
Confirm the map, prospect and pinned client build
`27496592` (REL-3.1.3). Record the actual menu path, control label or key, and whether it
copies the location. The Escape-menu copy button documented in REF-038 was
for build `15834284`. The pinned server package still contains it. The button
copies the character's actor location as X, Y and Z in centimetres (F-1546, F-1613, F-1761).
Whether the pinned client ships the same button is unverified.

For each spot, stand still and privately retain the exact copied text, or the
displayed text and how it was obtained. Label it with the spot and time. Pair
each reading with a ground-level view or a specific observation of the surface
underfoot and the clearance around and above the pawn. Record whether the
surface is clear natural ground, along with slope, nearby
rocks, structures or other obstructions that affect placement. Keep the notes,
readings and any authorized images in the private case. If the control is
missing or a reading or ground view cannot be obtained in scope, record the
gap. Stop and close as agreed at the cutoff or on a scope mismatch.

To qualify the readings, cite evidence binding the control's coordinate source
on the pinned build to the selected map. Record how its axis order and
directions, units, origin and height reference map to native Unreal X/Y/Z in
centimetres with Z up. Preserve the reference or conversion used, including what
the reported height measures relative to the pawn and terrain. Establish the
mapping with documentation for that coordinate source on the pin or with
independently anchored measurements. Before converting either historical
reading, show that it came from that source and that the surface and clearance
evidence identifies the same standing spot in the saved Olympus world. For the
two historical readings, the owner reports using the game's copy coordinates
function on safe ground (F-1542). On REL-3.1.1 both lie 92 to 93 cm above the
packaged landscape, which matches a standing character's actor location in world
centimetres (F-1554). The server package's copy button agrees (F-1546). The
packaged server objects there are unchanged since the owner's character stood at
both spots on 3.0.39, apart from kelp and sea grass meshes. No tested bounding
box reaches the second reading from the ground up. Two tall firs overhang the
first (F-1553, F-1555). On REL-3.1.2 the coordinate control, map, six
sublevels and their 938 imported packages match REL-3.1.1 (F-1613). On
REL-3.1.3 (build 27496413), the same 1,892 selected server members match
REL-3.1.2 with identical sublevel header digests and 938 imports (F-1761). The
clear-ground check passes within the same limits. Water, distance-LOD
packages, procedural mesh collision, runtime objects and the client's own map,
assets and copy button are not covered. The distances assume a zero level
offset for every sublevel except the height map. Copy these limits into the
trial case. Use the second reading unchanged, and repeat the checks after any
pin move (U-038).

### Fresh prospect

Follow the connected-run gate. Bind the [applicable live grant](../gates.md#research-authorization)
to creation of the named prospect in the case. Otherwise obtain current
case-specific authorization explicitly covering that prospect.
Select `--reference-input M-<digits>`
for the accepted pin on `origin/main`, and include the accepted `release` in
the session and scope intake bindings. Replace both save input fields in the
session with `create_prospect` and set `max_players` to `1`.

```json
{"connection_method": "direct", "create_prospect": {"prospect_type": "Outpost006_Olympus", "difficulty": 3, "hardcore": false, "save_name": "Calibration01"}}
```

The launcher accepts `Outpost006_Olympus`, `OpenWorld_Styx` and
`Tier1_Forest_Recon_0` with their published spelling. Use an integer
difficulty from 1 to 4, a JSON boolean for `hardcore` and a Windows-safe save
basename of 1–64 ASCII letters, digits, underscores or hyphens. The launcher
writes the documented `CreateProspect` value into the run's private
`ServerSettings.ini` and starts with an empty `PlayerData` tree. See
[RocketWerkz launch parameters](https://github.com/RocketWerkz/IcarusDedicatedServer/wiki/Server-Config-%26-Launch-Parameters#prospect-setup-and-load)
and [prospect names](https://github.com/RocketWerkz/IcarusDedicatedServer/wiki/Prospect-Names).

Add this section to `scope.md` with the exact session values and bind its
updated hash via `scope_sha256`. With capture disabled, omit both capture
fields from the session and record `none` and `0` in the grant. For an
approved capture, use the exact local image ID and byte limit in both.
Allow time for a cold start, readiness checks, the join and closure.

```markdown
## create_prospect
- status: granted
- authorization_source: <same current instruction as in session>
- start_utc: <exact session start_utc>
- end_utc: <exact session end_utc>
- scenario_id: <exact session scenario_id>
- connection_method: direct
- capture_image: none
- capture_max_bytes: 0
- prospect_type: Outpost006_Olympus
- difficulty: 3
- hardcore: false
- save_name: Calibration01
- max_players: 1
- observation_seconds: 300
- run_timeout_seconds: 420
- max_runs: 1
- shutdown_if_not_joined_seconds: 240
- shutdown_if_empty_seconds: 30
```

If the approved fresh-prospect run includes placement observations, follow the
[collection steps](#olympus-placement-observations) for the map, prospect
and standing spots in that run. Label each observation with its own trial.

During an active creation run, a stdout line with `non_lobby_map_loaded`
signals that the operator can check the expected map and listing. When
`game_port_check` is enabled, wait for the launcher's readiness result
before inviting the player. A second probe is unnecessary. A map first seen at exit, lobby return
or the deadline can appear only in the receipt. If stopping a capped capture
crosses the deadline, the receipt retains the last pre-cleanup observation.
The `observed.json` receipt records the map and whether observation ended at
lobby return, exit or the deadline. Check `log_observation_complete` before
interpreting an absent marker. A false value means the launcher could not
establish coverage through the last observation, for example after log
rotation or a backlog at cutoff (F-1369, N-041). `save-outputs.json` records the resulting
named JSON by relative path, byte size and hash when present. Authored sessions
verified the launch settings, deadline receipts and cleanup (F-1368,
N-040). Stock prospect creation, client entry and save usability await a live trial.

#### Verify the local game port after loading the map

For a scoped fresh-prospect run, build the checker from the reviewed checkout
and copy it into the private case. Record the source commit with its digest.

```bash
(
  set -eu
  umask 077
  : "${CASE:?set the absolute case directory}"
  python3 tools/cargo_guard.py build --release --locked --example reference_game_port_check
  python3 tools/cargo_guard.py --hold-target -- \
    install -m 700 target/release/examples/reference_game_port_check "$CASE/reference_game_port_check"
  git rev-parse HEAD
  sha256sum "$CASE/reference_game_port_check"
)
```

Use `connection_method: direct` in the session and its matching creation grant.
In `session.json`, set `game_port_check.expected_map` to the expected full
map package path and `game_port_check.helper_sha256` to the printed digest.
Bind those same two values in a `## game_port_check` section of `scope.md`,
with `status: granted` once the session covers this check. Recompute
`scope_sha256` after editing the scope.

The checker sends one initial request to the published loopback game port
(`127.0.0.1:17777`) and waits up to two seconds for a normal challenge.
It stops before echoing the challenge. Before sharing the password, wait for
`game_port_ready: true` and verify a successful receipt for the expected map
in that same, still-active run. If the check window closes while the launcher
writes the receipt, the receipt can show `ready` without the launcher emitting
`game_port_ready: true`.

The launcher checks that the owned container publishes UDP 17777 on an IPv4
address covering loopback (127.0.0.1 or 0.0.0.0). A world that has started
shutdown cannot pass the check. The private `game-port-check.json` records the
helper digest, endpoint, time, result and local UDP port when known. If packet
capture is enabled, correlate the checker traffic by the receipt time and
exclude it from player observations. Docker can translate the source port.
A failed attempt ends the observation and starts cleanup. Also check the
protected Steam listing, the local query-port response, and the approved
player route. The game-port receipt establishes only that the local endpoint
answered.

## A: user PC

`pwsh tools/windows/icarus_scenario.ps1 -Action Setup`
(isolated `-UserDir`, version match, `PlayerData` backup), `start-server.cmd`,
join as above; `-Action Collect`, `-Action Restore`; send zip/hash.

## Intake

Private: logs/zips/account IDs. Preserve/inventory zips; copy unchanged to
`reference-data/<date>-scenario-<id>/` (B: case-local). Compare input/saved
prospect (M-692); inspect recorder/connection/version logs; record each as evidence
(`memory evidence add`, `.agents/rules/memory.md` "Procedures", Session close step 1).

`python3 tools/capture_rows_to_jsonl.py INPUT OUTPUT --client IPv4:port --server IPv4:port --work-root work`
Caller-exported JSONL fields map to string arrays, one value per field (`--help`: required list). Select connection by endpoints;
private raw output under work root. Inbound bindings are case-qualified:

```bash
target/debug/examples/capture_decode INPUT work/CASE/metadata.jsonl --inbound-controller-metadata --release-profile PROFILE --controller-channel CHANNEL --engine-net-version VERSION --byte-order little --backend-proxy-guid BACKEND --player-data-guid PLAYER_DATA --bestiary-guid BESTIARY
```

Required flags; order `little`/`big`; channel 1–32766; component GUIDs
distinct, >1. Inbound framing supports pinned 3.0.32 (F-1065, F-1015)
and 3.0.34 (F-1016). Match engine version; neither grants RPC semantics.
Datagrams: `event:"datagram"`,
`direction:"client_to_server"`/`"server_to_client"`, unsigned `ms`, nonempty even
ASCII `hex`. C2S only, nondecreasing timestamps; other events skip, all lines count.
No `--values-channel`. New output: 0600, checkout `work/`.
Caps: 64 MiB input, 132 KiB/line, 100000 lines/datagrams/output rows,
32 MiB datagrams/output; bounded queues/assemblies.
Rows: `ms`, `channel`, `target_class`, nullable `field_index`, `bit_length`,
`framing_disposition`; stdout: counters. No payloads/values/IDs.
`framed`: framing, not recognition/application. Unknown targets opaque;
properties/exports/must-map/client opens unsupported. Compare original/native separately; check reliable/partial EOF counters. Missing prefixes/packets/bindings block absence/progress claims;
times: capture/reassembly arrival. Errors: incomplete output; write failure may tear the final row.

`tools/controller_package_members.cjs` selects the exact two controller members
from explicitly hashed public-server packages; `tools/cooked_class_field_counts.cjs`
counts bounded metadata prefixes. Its caller example is above
`readControllerClassMetadata`; select `ZERO_VERSION_PROFILE` for the qualified
3.0.34 zero-version header (M-1198), never as an automatic fallback. The optional `examples/protocol_oodle_decode.rs` uses pinned
oozextract 0.5.7 only for reference decoding; callers enforce process memory,
CPU and wall limits. No original assets ship. Retained source/count bindings:
M-1198; bounds: F-1016. The opt-in `readControllerClassProtocolMetadata`
returns selected property/type/flag trees and root net-function identities,
never defaults or scripts. Runtime offsets, type spellings, struct schemas and
super checksums remain unresolved (M-1266). Selected 3.0.35 members match
3.0.34 (F-1026); this does not qualify its native ancestry or whole profile.

## Scenarios

S1 (≈15 min, one player, supplied prospect): stand in base near
crop plots; map/place marker/close; harvest one grown crop if any; plant/note one seed; leave.

S2 (≈5 min, one player, S1 prospect, direct/capture): join, stand 1 min,
leave (F-1006). Entry: U-038, U-079.

Plan later scenarios first.
