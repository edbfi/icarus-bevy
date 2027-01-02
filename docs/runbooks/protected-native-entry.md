# Protected native entry trial

Use one unmodified stock client and one fresh native server to observe whether
authenticated entry reaches terrain and permits brief looking and walking. The
Steam listing is discoverable and requires a password. Use a unique listing
name without personal information. The earlier protected native run was on
another release (F-1185, F-1186, U-038). Saving on leave, rejoin, and persistence
are separate trials.

## Inputs and launch scope

Before any launch, follow the [connected-run gates](../gates.md#before-any-original-server-or-client-run).
Matching native entry to the official Olympus trial requires fresh
connected-run authorization (F-1402, U-038). Bind the
[applicable live grant](../gates.md#research-authorization) to this trial
or obtain separate current authorization.
Player participation and installed build checks remain mandatory.
Prepare a fresh owned [`work/` case](../../.agents/rules/work.md#layout) and
current session with that authorization, UTC window, exact executable
and input paths and hashes, literal commands, one-person limit, and stop and
cleanup plan. Keep the case directory mode 0700 and configuration and logs mode
0600. This procedure uses an independent server and the owner’s own stock
client. Any Steam download used for preparation belongs in the case scope as
well as the connected window for hosting and joining.

- Use REL-3.1.3 with dedicated-server build `27496413` and stock-client build
  `27496592` (M-2787, M-2788, M-2789). Public branch metadata alone cannot
  verify the installed client (REL-3.1.3, CP-041). The owner checks `buildid` in
  `steamapps/appmanifest_1149460.acf` in the Steam library that holds the client.
  Check immediately before launching the client and again at the main menu
  before **Join Session**. A missing or different build ends the attempt.
- Use a native binary whose `check-config --preflight-entry` report includes
  `spawn_points`, `server_frozen_movement_release_delay_ms` and
  `pawn_move_acks`. Plain `check-config` validates configuration shape only.
- Supply a receipt-verified row projection for the pinned public
  dedicated-server distribution. Use only its row identities and independently
  authored gameplay values (F-828, F-993, F-1334, F-1355). Keep any retained pak
  under its existing retention rules.
- The operator supplies a map URL known to the stock client, the corresponding
  prospect row present in the pinned catalog, and one independently known
  spawn point on that map. Supply x, y and z in centimetres on Unreal axes,
  with Z up. The server checks row presence and coordinate bounds. Record
  the placement provenance privately in the case (F-1139, F-1140, U-079).
  For the two Olympus readings, follow the
  [placement evidence procedure](connected-scenarios.md#olympus-placement-observations).
  On REL-3.1.2 the coordinate control and selected map inputs match the
  REL-3.1.1 server packages (F-1613), and on REL-3.1.3 (build 27496413) all
  1,892 selected server members match REL-3.1.2 with identical sublevel header
  digests and 938 imports (F-1761). The owner's character stood at both
  spots on 3.0.39 (F-1402). The packaged objects there have stayed the
  same apart from kelp and sea grass meshes (F-1553). On that basis both
  spots retain their earlier clear-ground results. Two tall firs overhang
  the first spot. Use the second, which no tested bounding box reaches.
  Record the limits of F-1546, F-1553 to F-1555, F-1613 and F-1761 in the case.
  Bind the map and prospect, the verified coordinate source and frame
  (axis order, directions, units, origin and height reference), and the
  surface and clearance evidence for both spots before selecting one. Retain
  the selected spot and its converted coordinates with the evidence. The
  server uses the configured point as the pawn’s spawn location. Only a
  restored saved location receives the 50 cm lift (F-1139). Record any
  vertical offset used to convert the observed height to the pawn’s spawn
  height. See [spawn placement](network-readiness.md#spawn-placement). Stop
  preparation for this matched trial if the frame or either spot's clear ground
  remains unverified (F-1402, U-038). The repository’s example configuration
  uses placeholder map and prospect values.
- Record the expected in-game map and prospect names in the private case.
  If the client omits either name, identify a visible marker that
  distinguishes the intended world from the alternatives. Record how
  the names or marker correspond to the configured map and prospect.
  A map name alone cannot distinguish two prospects on the same map.
- The operator supplies a reachable game address, game/query bind addresses
  and distinct UDP ports, and the host IPv4 address for Steam registration.
  Record approved routing and port exposure. The owner needs a throwaway
  character suitable for the selected world, their own Steam session, and
  the session password delivered through an agreed private channel. The
  operator and owner must both be available during the bound window.

Write absolute UTC times in the case and share the applicable times with the
owner. Set the latest server start at least 525 seconds before the window
ends, plus an explicit margin for cleanup. The 525 seconds cover the 480-second
service limit and the 45-second stop limit. Set an owner client-close cutoff
inside that window with time for the server stop and cleanup. At server start,
take the earlier of the client-close cutoff and server start plus 300 seconds.
Subtract 120 seconds for observation and the agreed closure and cleanup margin.
This is the latest join time and the listing deadline.
If the owner cannot submit before the deadline, end the attempt. The owner
closes the client by the client-close cutoff even if contact is lost.

## Prepare the native inputs

Run the Bash snippets from the intended source checkout after replacing
`ABSOLUTE_CASE_PATH` with the prepared case. The checks use `jq`, `cmp` and GNU
`sha256sum`. Record the source commit. Build
with the checkout’s [Cargo guard](cargo-builds.md), then copy the executable
under the short artifact lease so the connected run can use the case-local
copy. Copy the pinned release profile into the case and keep it fixed.

```bash
CASE='ABSOLUTE_CASE_PATH'
(
  set -e
  umask 077
  git rev-parse HEAD
  python3 tools/cargo_guard.py build --release --locked \
    --bin icarus-server --example fresh_player_gameplay
  python3 tools/cargo_guard.py --hold-target -- \
    install -m 700 target/release/icarus-server "$CASE/icarus-server"
  install -m 600 config/release.toml "$CASE/release.toml"
)
```

If the case needs a fresh projection, the following installer contacts Steam,
so run it only when that preparation is within the current scope. It refuses
an official branch build that differs from the profile. A previously staged
receipt and projection for this pin may be used if verified and bound to the
case. The case’s `state` directory may contain the `official` inputs. Use it
without a prior world generation. Complete any download and profile generation
before the connected window.

```bash
(
  set -e
  umask 077
  "$CASE/icarus-server" install-official-data --data-dir "$CASE/state" \
    --branch public --release-profile "$CASE/release.toml"
  python3 tools/cargo_guard.py --hold-target -- \
    target/release/examples/fresh_player_gameplay \
    --installed-data-dir "$CASE/state" --release-profile "$CASE/release.toml" \
    --output "$CASE/fresh-gameplay.json"
)
```

If the projection is already staged, skip the installer and run the profile
generator against the verified receipt and projection. The example writes a
new profile and reports its fresh pawn stat count and five movement row
positions. Record the summary and check the values and row positions against
the selected catalog. The defaults are authored trial values (F-1355). Use the
generator’s movement and vital value flags for other authored values named in
the case.

Set up `server.toml` in the case using the block below. Replace every
`REPLACE_…` string with the agreed value. Replace the three quoted spawn
placeholders, including their quotes, with numeric coordinates in centimetres.
Set `network.port` and `network.hosting.query_port` to the agreed distinct UDP
ports. `17777` and `27015` are examples.
The case directory is the run’s working directory and relative paths are
resolved there. Use a new, nonempty [join password](join-password.md) in this
private file. Keep its value out of commands, the published scope, and logs.
Use at most 64 UTF-16 units with no control characters or `?`. For this
template, choose a random password without double quotes or backslashes so
the TOML string contains the exact password shared with the owner.

```toml
data_dir = "state"
status_interval_seconds = 2
shutdown_timeout_seconds = 10

[network]
enabled = true
bind = "REPLACE_GAME_BIND_IPV4"
port = 17777
max_players = 1
session_timeout_seconds = 30
release_profile = "release.toml"
installed_row_catalog = true
authored_gameplay = "fresh-gameplay.json"
join_password = "REPLACE_PRIVATE_PASSWORD"
controller_startup = ["restart-pawn"]

[network.authored_world]
seed = 42
seed_initialised = true
flod_tile_count = 0

[network.spawn]
points = [{ x = "REPLACE_X_CM", y = "REPLACE_Y_CM", z = "REPLACE_Z_CM" }]

[network.hosting]
query_bind = "REPLACE_QUERY_BIND_IPV4"
query_port = 27015
private_ip = "REPLACE_HOST_IPV4"
seconds = 300
name = "REPLACE_UNIQUE_LISTING"
map_url = "REPLACE_CLIENT_MAP_URL"
prospect_id = "REPLACE_CASE_PROSPECT_ID"
prospect_row = "REPLACE_CATALOG_PROSPECT_ROW"
lobby_name = "Native entry trial"
difficulty = 2
```

The single `restart-pawn` action is carried forward from the earlier protected
run (F-1185). Entry and movement on this release remain open. Keep checkpoints,
authored leave, preserved worlds, and visibility experiments disabled. Leave
the possession, connected-player records and frozen-movement release defaults
enabled (F-1077, F-1088, F-1099). Privately confirm the map, prospect, spawn and
ports match the scheduled case. Keep the default zero release delay and
leave move acknowledgements off. A comparison delay can outlast the trial.
Use the template's exact paths. Keep only
`official/` under `state/` and finish any installation before preparation.
Run preflight and launch in the same Bash terminal so both use the function
below. Keep the case private and its inputs unchanged throughout the trial.

```bash
protected_entry_inputs() {
  local file files=(icarus-server release.toml server.toml fresh-gameplay.json
    state/official/install.json state/official/row-identities.json)
  for file in "${files[@]}"; do
    [[ -f $file ]] || return 1
  done
  # A previous world or an interrupted install can change what startup reads.
  python3 - <<'PY' || return 1
from pathlib import Path

if (any(p.name != "official" for p in Path("state").iterdir())
        or any(p.name == ".install-transaction.json" for p in Path("state/official").iterdir())):
    raise SystemExit("Protected trial requires a fresh world and a completed install")
PY
  sha256sum "${files[@]}"
}

(
  set -e -o noclobber
  umask 077
  cd "$CASE"
  inputs=$(protected_entry_inputs)
  chmod 600 server.toml
  python3 - <<'PY'
from pathlib import Path
import tomllib
from typing import cast

valid = False
try:
    contents = Path("server.toml").read_text(encoding="utf-8")
    config = cast("dict[str, object]", tomllib.loads(contents))
    table = config.get("network")
    if isinstance(table, dict):
        # TOML table keys are strings. Individual values are checked below.
        network = cast("dict[str, object]", table)
        password = network.get("join_password")
        max_players = network.get("max_players")
        valid = (config.get("data_dir") == "state"
                 and network.get("release_profile") == "release.toml"
                 and network.get("authored_gameplay") == "fresh-gameplay.json"
                 and network.get("installed_row_catalog") is True
                 and not network.keys() & {"data_pak", "authored_replication",
                                           "player_inventory", "player_inventory_projection"}
                 and isinstance(password, str) and bool(password.strip())
                 and "REPLACE_" not in contents and "REPLACE_" not in password
                 and type(max_players) is int and max_players == 1
                 and network.get("controller_startup") == ["restart-pawn"])
except (OSError, ValueError):
    pass
if not valid:
    raise SystemExit("Protected trial configuration rejected")
PY
  report=$(./icarus-server check-config --config server.toml --preflight-entry \
    2> entry-preflight.stderr.log)
  printf '%s\n' "$report" > entry-preflight.json
  jq -e '.event == "entry_preflight"
    and .release_build_id == 27496413
    and .catalog_source == "installed_rows"
    and .hosting == true
    and .spawn_points == 1
    and .server_frozen_movement_release_delay_ms == 0
    and .pawn_move_acks == false
    and .player_persistence == false' entry-preflight.json > /dev/null
  checked=$(protected_entry_inputs)
  [[ $inputs == "$checked" ]]
  printf '%s\n' "$checked" > entry-inputs.sha256
)
```

Stop preparation if any check fails. If the server refuses preflight,
`entry-preflight.stderr.log` gives the refusal stage. If the trial checks
fail after preflight, inspect `entry-preflight.json`. The point count alone
cannot establish the coordinates or terrain clearance. Verify both privately.
Retain the report and keep the input manifest private because it hashes the
password-bearing file.
Preflight prepares entry and the hosting advert offline. World-dependent
preparation, listener binding, Steam listing and client entry are checked at
launch or during the trial.

## Launch and hand off to the owner

Set `UNIT` to the same approved service base name in both the launch and stop
terminals before starting the service. In the stop terminal, check
`systemctl --user show "$UNIT.service" --property=LoadState --value` and use
the name only if it reports `not-found`. Inside the approved UTC window, the
owner launches the verified client, checks the build again at the main menu,
selects **Join Session** from the agreed character, opens the dedicated-server
list and tells the operator **ready**. Start the server only after **ready**
and before the recorded latest server start. Leave the stop terminal available.

```bash
(
  set -e -o noclobber
  umask 077
  : "${UNIT:?Set the approved service name in both terminals}"
  cd "$CASE"
  current=$(protected_entry_inputs)
  cmp -s entry-inputs.sha256 - <<< "$current"
  printf 'start=%s\n' "$(date -u +%FT%TZ)" > run-status.txt
  status=0
  systemd-run --user --quiet --unit="$UNIT" --wait --collect --pipe \
    --working-directory="$CASE" \
    --property=Type=exec --property=UMask=0077 \
    --property=RuntimeMaxSec=480s --property=TimeoutStopSec=45s \
    --property=CPUQuota=200% --property=MemoryMax=2G --property=TasksMax=64 \
    --property=LimitFSIZE=64M \
    "$CASE/icarus-server" run --config server.toml \
    > server.stdout.log 2> server.stderr.log || status=$?
  printf 'end=%s\nexit=%s\n' "$(date -u +%FT%TZ)" "$status" >> run-status.txt
  exit "$status"
)
```

Wait for `network_listening` in `server.stderr.log`. Check `release_build_id`
is `27496413`, `max_players` is `1`, `join_password` is `true`,
`controller_startup` is `["restart-pawn"]`, `spawn_points` is `1`, and
`row_identity_catalog` resolves from the case directory to
`state/official/row-identities.json`. Check the first status report below
before sending the invitation.

Watch live `status` records in `server.stderr.log` during the handoff. Set
`CASE` to the same absolute case path in the monitoring terminal and run

```bash
tail -n +1 -F "$CASE/server.stderr.log" | jq -Rc --unbuffered '
  fromjson? | select(.event == "status")
  | .sessions // {}
  | {active_peers, peers_created, peers_replaced, peers_rejected, joins_succeeded,
     welcomes_sent, hosted_welcome_map_matches, io_errors,
     closed_by_authentication, closed_by_join_password, closed_by_reply}
    + with_entries(select(.key | startswith("closed_")))'
```

Require a fresh status with all displayed values zero before inviting the
owner. Stop if a required count is missing or null. A peer can arrive and
leave between samples.
`peers_created` counts new entries since bind, even after they close.
`peers_replaced` counts replacements at occupied addresses. Repeated echoes
of the same live handshake increment neither count (N-090, F-1493).
After these checks, privately send the owner the exact listing name, latest
join time and expected in-game map and prospect names or distinguishing
marker. Say where to look for them. Ask the owner to confirm the listing,
version if shown, and password prompt.

Stop on any closure, replacement, capacity refusal or socket error.
Stop if `welcomes_sent` exceeds one or differs from
`hosted_welcome_map_matches`. In a live status,
`peers_created > active_peers` means a peer left even if every displayed
closure counter is zero. Stop if any peer or join appears before
submission, if more than one peer is created or more
than one join succeeds afterward, or if the owner reports a listing mismatch
or missing password prompt. Status alone cannot establish identity or order
events within a sample interval. If the timing is ambiguous, stop and retain
the observations. Tell the owner **stop** so they close the client without
another attempt.

1. The owner confirms the listing and password prompt, reports any map
   and prospect shown on the listing, then asks for **join**.
   The operator replies **join** only after the readiness checks and zero-count
   status, and before the latest join time. The owner enters the password
   privately, reports **submitting** immediately before clicking and attempts
   one join. If the listing is absent or the instruction has not arrived by
   the latest join time, close the client and tell the operator.
2. Report the join time, whether the loading screen clears, the world and
   prospect shown in play, footing and opening stats. Mark anything the
   client does not show as unknown. Compare the names or marker in play
   with the invitation and report what you saw. Only if they confirm the
   expected world and the character stands safely, try looking and walking
   briefly and report the result. On a mismatch, unsafe placement or an
   unconfirmed world, report the result and close the client without
   walking. If entry
   stalls for two minutes after submitting the join, the pawn keeps falling, or
   the client shows an error, report the visible symptom and time. After the
   report or the brief movement check, use **Cancel** if available and close
   the client. If Cancel is absent or the client stalls, use **Alt+F4**.
   Report **closed** to the operator, who then stops the owned server. Close
   by the absolute cutoff if contact is lost.

## Stop and retain evidence

After the owner confirms the client has closed, stop the owned unit. Stop
immediately on unexpected admission, startup or authentication failure, or
the agreed deadline. Run
`systemctl --user stop "${UNIT:?Set the approved service name}.service"` from
the prepared stop terminal. Verify the unit
has exited or has been collected with
`systemctl --user show "$UNIT.service" --property=LoadState,ActiveState,MainPID`.
Check `ss -lunp` for the case’s game and query ports and confirm no listener
from this server remains.
After collecting the final counters, press Ctrl+C in the monitoring terminal
to stop both `tail` and `jq`.
Remove only forwarding or firewall rules created for this trial, recording
which rules were restored. If shutdown fails or the service manager escalates,
retain the exit status and diagnostics. Bind any retry to a new case and current
session after reconciling the previous attempt’s failure and resources.

Retain the input manifest, private stdout/stderr, run timing and exit, cleanup
receipt, and the owner’s observation with client build.

For CP-042, record the listing name and time privately. Compare the owner's
listing and in-world reports with `network.hosting.map_url`, `prospect_id`
and `prospect_row` in the verified configuration. Read the `stopped` record
in `server.stderr.log` after shutdown. Periodic `status` records can miss a
late peer, send or error. For a single successful entry, check the final
`sessions` counts.

- Require exactly one each for `peers_created`, `joins_succeeded`,
  `welcomes_sent` and `hosted_welcome_map_matches`.
- Require zero for `peers_replaced`, `peers_rejected`, `admissions_rejected`,
  `refused_draining` and `io_errors`.
- Account for the expected client close or server shutdown. Any unexpected
  closure, missing record or required count, or failed check leaves the
  comparison open.

`hosted_welcome_map_matches` counts successful UDP sends whose Welcome
map URL matched the configured hosting URL at encoding time. It omits
the URL and excludes transport retransmissions. A match cannot establish
whether the configured URL is valid for the client or names the intended world.

Record the Welcome URL separately only if the case includes an authorized
observation of that message for this connection. Otherwise mark the URL
unknown. Neither the send counts nor the offline checks (F-1614, F-1781)
establish what the stock client received or which prospect it loaded.

In `status` and
`stopped`, use `sessions` and the [entry readiness counters](network-readiness.md#readiness-counts)
under `readiness` in `status` or `readiness_before_shutdown` in `stopped`.
Check `initial_open_outcomes` there for settled controller and pawn opens.
With one expected peer, compare
`sessions.joins_succeeded`, `sessions.players_finalised`,
`sessions.connected_player_record_creations_acked`, and
`sessions.frozen_movement_releases_acked`. Keep the owner's observation
distinct from transport ACKs. When entry does not finish, record the last
observed stage and any `last_client_control_close` phase or ACK state.
Share only redacted aggregates outside the private case. Close the case and
register only the authorized evidence under the
[memory procedures](../../.agents/rules/memory.md#procedures).
