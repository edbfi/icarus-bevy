# Original-server offline launcher

## Current launcher

Use a current case and session under `work/` for `tools/run_reference_offline.py`
or its shell wrapper. See the [runtime gates](../gates.md#before-any-original-server-or-client-run).
In `scope.md`, set `status: granted` under `## auth`, `mode: offline` under
`## network_profile`, and `ready_for_act: true` under `## signoff` as Markdown
list fields. The launcher rejects duplicate fields and rechecks the scope,
session and input hashes before launch. The session JSON requires these fields.

| Field | Required value |
| --- | --- |
| `scope` | `reference-offline` |
| `authorization_source` | Nonempty reference to the applicable user instruction |
| `case_root` | Absolute case directory |
| `scope_sha256` | Lowercase SHA-256 of that case's scope file |
| `start_utc`, `end_utc` | Timezone-aware timestamps covering the entire attempt |
| `image` | Exact pinned image string shown below |
| `reference_root` | Absolute install of the [kept build](#kept-build-intake) the session selects, or a legacy repo-root `icarus-orig` / `icarus-server-<digits>` directory |
| `reference_executable` | Absolute `Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.exe` below that root |
| `reference_sha256` | Lowercase SHA-256 of that executable |
| `observation_seconds` | 15–780, matching `--seconds` |
| `run_timeout_seconds` | At least observation + 120, at most 900 |
| `max_runs` | 1–12 attempts; failed attempts also consume quota |
| `allowed_modes` | Selected base mode: `startup`, `resume`, `missing`, `truncated-json` or `save-load`; add `handshake` / `complete-stateless` if needed |

For `handshake`, bind a case-local executable `probe` and `probe_sha256`, and
allow at least 60 observation seconds. `--complete-stateless` requires
`--handshake-probe` and both mode permissions. Mounts include only the probe file.

The pinned image is
`ghcr.io/pelican-eggs/steamcmd@sha256:967e40780cb46a5343bd7a5fd372612d1a1b90fbc95fdd803d74ec5b3bede237`.
Use canonical paths without commas or newlines. Legacy bindings hash only the
executable. Retain the inventory separately.

For a startup observation, run the launcher with the case-local session.

```bash
bash tools/run_reference_offline.sh \
  --case-root "$PWD/work/current-reference-case" \
  --session "$PWD/work/current-reference-case/session.json" \
  --run-name startup-01 --seconds 120
```

The launcher holds the case quota lock through cleanup and records the
invocation, hashes, inspections, logs, resource samples and `cleanup.json`.
Session expiry caps the deadline, including 120 seconds reserved for cleanup.
Cleanup verifies container ownership by token, name and ID before removal.
Interruption still triggers removal. Investigate inspection or removal failures before another run.

The offline run disables networking, published ports, downloads, identity overrides
and reference writes. The pinned image is local-only. CPU, memory and PID
limits and the 3 GiB available-memory / 30 GiB disk floors apply. See the
[connected launcher](connected-scenarios.md) for connected scenarios.

`--hello-probe` (with `--handshake-probe`, without `--complete-stateless`)
runs the probe with `--hello <hello_version>`; the session allows `hello`
beside `handshake` and binds `hello_version`, an unsigned 32-bit value.
`--join-probe` adds `--join <join_seconds>` (30 to 600): synthetic ids log in,
join and hold the connection from `probe_delay_seconds` after start (F-858);
allow `join` too. `--initialise-probe` (with `--join-probe`) adds
`--initialise --player-id <id> --chr-slot <n>`: the probe logs in as that
player id, initialises as a stock client does (character slot, friends list,
profile, loadout and bestiary answers; F-973, F-974) and keeps recording. The
session allows `initialise` beside `join` and binds `initialise_player_id`
(1 to 64 letters, digits, `_` or `-`, starting with a letter or digit) and
`initialise_chr_slot` (0 to 99). A saved character's id is private and stays
in the case.

## Kept-build intake

For a new offline case, verify [current authority](../gates.md#research-authorization)
and choose the reference install by the
evidence record of a kept build's complete sha256 manifest:
`--reference-input M-<digits>`. Under the install
retention decision (F-1297) complete installs are kept only for the pinned
build and the two builds below it, each at `work/<case>/official`.
The table lists the three builds selected on 2026-12-25.

| Build | Selection | Manifest record |
| --- | --- | --- |
| 27490109 (pin) | `--reference-input M-2559` | M-2559 |
| 27435261 | `--reference-input M-2416` | M-2416 |
| 27305548 | `--reference-input M-2063` | M-2063 |

Older installs, including the repository-root `icarus-server-<buildid>`
directories, retain the server executable, PDB, Steam app manifest and version
file after reduction. The launcher refuses a reduced or otherwise incomplete
install before hashing. `icarus-orig` and repository-root
`icarus-server-<digits>` bindings still work for now and hash only the
executable.

The launcher accepts the selection only when all of these hold:

- the record is active in `origin/main`'s journal (accepted) and in this
  checkout's, with the same path and sha256, and its file lies in a case
  under `work/`;
- the manifest's bytes match the record's sha256, and every line is a
  `sha256sum` line naming a repository-relative file in one install,
  `work/<case>/official`; a manifest that lists anything outside that
  install, or that lies inside it, is refused;
- the manifest lists the server executable and
  `steamapps/appmanifest_2089300.acf`; that app manifest matches its listed
  digest, states app 2089300, `StateFlags` 4 and one `buildid` (the build
  the session must bind), and the other listed files total exactly its
  `SizeOnDisk`;
- before launch the whole tree is hashed: every file a regular file with one
  link, listed and matching its digest, nothing listed missing and nothing
  unlisted present, except an install-root `fixity.sha256` (the partial
  in-tree fixity some intakes keep) that is itself the file of an active
  accepted evidence record and whose every line repeats a manifest line.

Set the session's `reference_input` fields:

- `evidence` = the record ID, `build_id` = the install's build (an integer)
- `manifest` (absolute path) and `manifest_sha256` from the record
- `authorization_source` for the current run
- optionally `release`, which must then be the version string of the
  accepted release record for that build

Repeat these fields, `status: granted`, `reference_root` (the absolute
`work/<case>/official`), `reference_executable` and `reference_sha256` (the
manifest's digest of the executable) as list entries under
`## reference_input` in `scope.md`. The runtime case must be separate from the
cases holding the install and its manifest. Keep the install quiescent during
verification and execution. Allow five minutes for hashing. Unset Docker
host/context overrides and use the local root daemon at `/run/docker.sock`.
The mapped image user needs read access to the install and write access to
the private 0700 run home.

## Save-load mode

`--save-load` loads one disposable save copy. The session adds `save-load` to
`allowed_modes` and binds `save_input` (a case-local `<prospect>.json`: letters,
digits, `_` and `-`), its `save_input_sha256` and
`shutdown_if_not_joined_seconds` (0 to 780; the dedicated-server wiki gives 0
as "as soon as possible" and negative values as never, which the launcher
rejects). The launcher copies the file into the run's own
`home/Icarus/Saved/PlayerData/DedicatedServer/Prospects/`, re-verifies the
copy's digest, writes a `ServerSettings.ini` with `ResumeProspect=False` and
both shutdown timers set to that value, and adds `-LoadProspect=<prospect>`.
With no player joining, the server returns to its lobby after the timer. After
cleanup, `save-outputs.json` digests every file left under the run's
`PlayerData` tree and states whether the input survived unchanged. Never point
`save_input` at `reference-data/`; extract a copy into the case first.
