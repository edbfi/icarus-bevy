# Authored native worlds

Before restructure: 3e49565:docs/runbooks/authored-worlds.md

Running, autosave and recovery: [native server](native-server.md).

## Shared contracts

Creation preflights before destination access; `--dry-run` writes nothing,
omission publishes, existing/recoverable worlds reject. Strict JSON/TOML, format
1. Fixtures pin payload SHA-256, catalog/map, UTF-16 identities and the
unchanged sidecar. Owner-fixture commands share `--source`, `--catalog`,
`--lifecycle`, `--bindings`, `--data-dir` and optional `--dry-run`; `run` needs no creation
inputs.

Fixture publication checks the source, catalog, bindings and any supplied
relationships, lifecycle and contracts before opening the destination for
writes. Input paths that depend on managed snapshot files are refused.
Ordinary files in the destination directory are allowed.

Coordinates: metres, right-handed, Z-up, quaternion `[x,y,z,w]`; bindings declare
`right_handed_z_up_meters_quat_xyzw_world_space`, without inferred conversion.
Objects must fit tiles (F-919). Every mode is independent authored behavior with
no official geometry/layout/stat/row meaning, physics/navigation, callbacks,
replication, general C001/D01/C009 restore, client/save compatibility or
ICARUS performance/RSS qualification; `world_imported`/`gameplay_ready` stay
false and `import-save` stays closed.
Definitions/contracts/bindings/metadata: 4 MiB each unless noted. Schemas 4–12:
64 MiB + 4 KiB generation including sections/sidecar reference. Earlier adapters
retain acceptance; older schemas reject new fields, even null.
Runtime calls validate membership, contexts/generations, indices and
domain-ID/incarnation handles; mutations stage changes and lifecycle modes
preflight storage. Missing, malformed, stale, transplanted or hidden unregistered
state rejects; replacement invalidates handles. Costs scale with world size;
tick-loop use is unqualified (F-926).

## Spatial worlds and inert source fixtures

```bash
cargo run --locked -- create-native-world --catalog config/native-world.example.toml \
  --map workshop --data-dir work/authored-world
cargo run --locked -- run --data-dir work/authored-world
cargo run --locked -- create-c001-inert-fixture --source authored.json \
  --catalog authored.toml --bindings bindings.json --data-dir work/inert-world --dry-run
```

Schema 4 fixes topology. `update_native_actor` validates edits. Schema 5
requires an exact binding to a unique placement and its class for every
staging-retained C001, using source map/class/path/object-name units and
positive GUIDs (F-927). Unsupported retained records or decisions reject
the fixture. Staging-dropped records stay byte-for-byte in the preserved
payload. They can leave gaps in the original zero-based recorder ordinals
stored in the metadata. Reopening checks those ordinals against the preserved
payload and allows native pose edits. The inspection counts all source
recorders and reports retained bindings and placements separately.
Supported owners are inert spatial objects with neutral prospect settings.
Variables, extra state, spawning and stitching are rejected.

## Foundation relationships

`--relationships FILE`: `relationship_format = 1`, `native_catalog_id`, `map`;
each `placement` declares positive `identity.guid`, UTF-16 `identity.name`,
`role` (`spatial`, `deployable`, `foundation`). Only deployables link
`foundation`; omission/null unlinks, nonempty must resolve. Identities are
explicit: match GUID plus ASCII-folded name (non-ASCII and unpaired surrogates
exact); duplicate/unresolved pairs reject. Names: 1–1,024 units, 1,048,576 total
including links (F-922). Assignment follows F-646/F-650/F-663 except stricter
unresolved-link rejection (server 25621760/client 25793767); other setter
effects/releases are unqualified.

Schema 6 (otherwise as 4/5): immutable declarations, mutable domain-ID edges,
optional C001 metadata; links independent of source, unlinked components valid.
`reassign_native_foundation` edits (`None` unlinks; no-ops succeed);
`native_foundation_of`/`native_dependents_of` query. No parenting, support,
collapse, destruction propagation or tame permissions.

## Owner lifecycle

```bash
cargo run --locked -- create-native-world --catalog authored.toml --map workshop \
  --lifecycle lifecycle.json --restore restore.json --data-dir work/owners --dry-run
```

Lifecycle: catalog/map; each placement declares UTF-16 name, `spatial_state_v1`,
`live`/`absent`, optional positive GUID, spawn component
`missing`/`declared_kind`. Limits: 1–1,024 units/name, 1,048,576
logical/2,162,688 capacity units; 8 MiB lifecycle, 64 MiB restore, 16,384
slots/bindings/commands. Placement/tile counts have capacity guards. Schema 7
persists live/dormant slots/incarnations/bindings (F-923); only live slots
spawn. No C001 metadata; preservation/relationships optional.

`RestoreBatch`: lifecycle ID/sequence, nonempty commands with GUID/kind,
placement, name, policy, source mode, creation permission, expected
presence/incarnation, complete pose/variables. Detached lookup ASCII-folds
names; ambiguity rejects. Bound lookup uses GUID, requires unchanged state,
retains even `respawn_only`. Detachment supplies expected prior binding/null;
attachment may retire incumbent GUID binding without incarnation change.
Foundation identities stay separate.

Detached `find_only` attaches live; `find_or_respawn` attaches live/spawns absent,
rejecting failed attachment; `respawn_only` replaces live/spawns absent.
Replacement keeps domain ID/edited live-endpoint edges, increments incarnation.
All commands validate before mutation; no forced/manual resolution or
undeclared spawning. Sequence starts at 1, increments, matches
`restore_sequence`. An exact retry of the latest batch preserves later edits.
Older requests and changed requests at the same sequence fail. A retry also
requires one saved outcome per command, with the same target, resolution
policy, source and prior state. Any recorded component creation needs the
command's permission. Attachment retries also check creation or reuse when
the initial slot, sequence, incarnation or prior binding establishes whether
the component existed (N-099, F-1537). After the first batch, at least one
bound slot must predate the latest restore (N-100, F-1538). Multiple bindings
can leave the history of a particular slot unknown. Reload validates the snapshot without
replaying the commands. Completion is durable only after autosave or shutdown
publishes it.

Owner mutations and capture reject managed-owner ECS hooks, requirements and
lifecycle observers, even on untouched owners or uninstantiated optional types
(F-928; modifiers too). Unrelated entity observers are allowed; global raw
lifecycle-event observers (`On<RemoveEvent>`) block even autosave capture.
Flush pending commands/registrations first; component `Drop` effects and
activation setup are outside this contract.
`live_actors` counts live; `actors` includes dormant.

## Authored owner modifiers

Schema 11 extends authored lifecycle 7 only (F-931), explicitly via
`enable_modifier_owners` or:

```bash
icarus-server create-native-world --catalog authored.toml --map workshop \
  --lifecycle lifecycle.json --modifiers --data-dir authored-world --dry-run
icarus-server apply-native-modifier --request modifier-request.json --data-dir authored-world
```

Omit creation's `--dry-run` to publish first. Preservation/foundation
relationships compose; C001/scalar/inventory fixtures never implicitly upgrade.
Live handles own per-owner modifiers; dormant slots have none; replacement
retires them, while the same incarnation keeps them across unrelated edits,
exact restore retry and reload (F-931).

```json
{"owner":{"id":1,"incarnation":1},"expected_revision":0,"action":{"type":"add","definition":{"name":"authored_boost","duration":{"type":"timed","seconds":5.0},"contributions":[{"stat":"authored_power","amount":3}]}}}
```

State format 1 stores owner handle, revision, next ID, entries and stat cache.
Definition names are unique per owner; local IDs are never reused. Duration:
`{type: indefinite}` or `{type: timed, seconds: f32}`, quantized to the nearest
nanosecond; positive durations below half a nanosecond or over 365 days reject.
Timer: `{type: indefinite}` or `{type: timed, remaining_nanos: u64, armed: bool}`;
positive timers arm, restored zero stays unarmed.

`ModifierRequest {owner, expected_revision, action}` adds a definition, removes
an ID or advances `elapsed_nanos: u64`. Flat i32 stat totals aggregate in i64
with a final range check; removal/expiry overflow rejects the whole operation
or all-owner step unchanged.
`native_owner_modifiers` returns a validated copy;
`native_lifecycle_runtime::{apply_native_modifier, advance_native_modifiers}`
stage changes with `SnapshotStore` preflight. Before `Gameplay`, tick `n`
consumes `floor((n+1)*1e9/hz)-floor(n*1e9/hz)` nanoseconds (F-931).
The persisted tick preserves fractional phase across reload; a new configured
rate applies only to future steps, leaving remaining nanoseconds unchanged.
Unexpected tick progression, fixed-interval changes or tick exhaustion latch
publication closed before any timer changes. This is an authored policy; no
original-clock parity or wall-clock catch-up on restart is implied.

Activation is system-owned and immutable; a private nonclone health anchor
latches errors closed and `run` checks it. Malformed, transplanted or missing
components/resources reject. The apply CLI requires an existing world and strict
JSON ≤64 KiB; symlinks anywhere in the request path and FIFOs reject. Admission
requires an existing regular `server.lock` and creates or synchronizes no files.
It has no `--dry-run`.

Limits: 1,024 live owners, 64 entries/owner, 16 contributions/definition,
128 stat names/owner, 4,096 entries/world, 8 MiB charged capacities.

### Modifier advance costs

Owned advance avoids restaging (M-1259). Each fixed step still captures the
world and validates the staged generation once, even without armed timers
(F-926/M-1556). Catch-up repeats that cost.
Costs scale with world size; the 1,024-owner cap gives no 30 Hz guarantee.
Measured costs and limits: REF-012, Current answer.

## Independent inventories

Schema 12 extends authored lifecycle 7 (F-1029) via `enable_inventory_owners` or
`create-native-world --lifecycle lifecycle.json --inventory-contracts inventory.json
--inventory-items items.json` plus the usual catalog/map/destination flags.
`--dry-run` validates before destination access. Modifiers cannot compose.
Contracts use the item/class/inventory definitions below; initial JSON is
`{"items":[{"owner":1,"inventory":"bag","requested_slot":0,"item":"wood","count":3}]}`.
Owner IDs follow authored placements; the recipe must be regular JSON ≤16 MiB.

All slots must be live. No source or scalar interpretation is needed; optional
opaque preservation and foundation relationships compose. Immutable authority
pins the lifecycle, owner handles, recipe, initial totals/digest and allocator
floor. Full admission replays that recipe; runtime capture checks the loaded
activation. Actions/queries below apply; reload retains consumption and IDs.
Creation may restore schema 7 first; schema-12 owner restore/replacement,
modifier composition and replication are unsupported.
Contracts/current state/authority/replay share the 64 MiB charged budget;
this is neither an RSS nor ICARUS compatibility qualification.

Authored last-key validation measurement: F-1053; this does not qualify overall
server or stock-client performance.

```bash
python3 tools/cargo_guard.py build --release --locked --example native_inventory_bench
python3 tools/cargo_guard.py --hold-target -- timeout 150s target/release/examples/native_inventory_bench
```

### Durable inventory commands

F-1030. CLI-tested: `move`, `split`, `merge`, `consume`, `place_overflow`.

`apply-native-inventory --request FILE --data-dir DIR [--dry-run]`: schema 12,
regular `server.lock`; exclusive lock spans revision check to
publication. JSON ≤64 KiB; symlink components/FIFOs reject.
[Request example](../../config/native-inventory-request.example.json): set current
revision, owner handle and stack ID from the manifest-selected snapshot.
Dry runs/rejections/no-change leave store bytes/files intact. Receipts follow
save; post-publication errors leave durability uncertain.

## Authored C001 owners

`create-c001-owner-fixture` uses binding mode `c001_authored_owners_v1`. Supply a
lifecycle ID and one retained recorder and binding per slot. Each binding names
the placement, class, lookup name and GUID. It specifies creation permission
and the expected presence, incarnation and prior binding. The inert restrictions
apply except that the owner policies can be `FindOnly`, `FindOrRespawn` (default)
or `RespawnOnly`. Policy and pose overrides are forbidden. Sequence-1 detached
restore completes all owners. You can supply `--relationships` independently.
The command does not accept `--restore`.

The inspection counts every source record in `recorders`. Only retained owners
count toward `bindings`, `slots` and `live_owners`. Staging can drop a record
without renumbering later owners. The importer checks every wrapper and class
encoding and preserves the entire payload. On reopen it verifies each original
owner index against that payload (F-1411).

Schema 8 keeps immutable provenance/completed lifecycle (F-927). Load verifies
the initial receipt in a temporary world, then activates current state. Edits
and GUID retirement are allowed; imported slots stay live with recorders,
incarnation at least initial. Capture checks pinned state without source
reconstruction; restore preflight repeats reconstruction/receipt verification.

## Candidate Bool/I32 assessment

Library-only [`prepare_c001_variables`](../../src/native_import/c001_variables.rs)
(F-929) assesses typed C001 Bool/I32 against exact authored UTF-16
owner/property/header bindings. Module docs define coverage/rejection.
Limits: 16,384 owners, 64 properties/owner,
1,048,576 assignments, 32 MiB charged output/lookups; candidate byte/element
allowances apply even empty (F-920). Results retain
`UnqualifiedPropertyRestoreAndRepNotify`: no activation, mutation, callbacks
or publication; no official schema/handler proof (F-735, F-897).

## Authored scalar owners

`create-c001-scalar-owner-fixture --contracts FILE`, binding mode
`c001_authored_scalar_owners_v1`, adds two single-record arrays with exact
UTF-16 array/element-tag/record-type/value-field/source-variable names. Each
retained recorder requires one binding, `VariableName: NameProperty` and
canonical Bool/I32. Unknown fields in a retained component (even empty arrays),
wrong headers or types, duplicates, and incomplete bindings reject the fixture.
The adapter checks both wrapper fields and the class-string encoding even for
recorders dropped by staging. It preserves their component bytes in the full
source payload. Reopening restages that payload and verifies each retained
owner’s original recorder index. The inspection counts every source recorder,
including dropped ones. Bindings and slots count retained owners. Live owners
count the occupied slots.

Used classes bind `recompute_use_availability_v1`, positive `authored_max`,
exactly `enabled: Bool`, `remaining_uses: I32` in `0..=authored_max`. Saved
pairs replace defaults/placement overrides on attachment/spawn/replacement.
`try_use`: `Disabled`/`Exhausted` unchanged, else decrement once, return `Used`;
`set_enabled` sets, `scalar_owner_state` queries; distinct in-memory actions, no
retry/durable ack. Availability derives from variables; its authored callback
stages before mutation. RepNotify stays unqualified. Generic edits preserve
scalars; explicit restore supplies complete pairs. Schema 9 stores contract and
binding IDs and provenance. On reload, it derives availability from the
current values without reapplying the initial scalar assignments. Relationships
compose.

## Authored inventory owners

`create-c001-inventory-owner-fixture --scalar-contracts FILE --inventory-contracts FILE`,
binding mode `c001_authored_inventory_owners_v1`: scalars plus authored item/inventory keys,
stack limits/capacities/eligibility; saved rows select exact bindings, never
packaged meanings. Pin source/catalog/lifecycle/scalar/inventory IDs and nested
array/struct/field names. UTF-16 limits: 1,023 header content units plus
terminator, 1,024 payload units. The source holds up to 16,384 recorders.
Every staging-retained recorder must be a supported C001 owner with exactly
one explicit binding. Shared staging requires exactly the class and data
fields in each recorder wrapper. Schema 10 checks the class string encoding
and wrapper headers even for recorders that staging drops, and preserves their
bytes in the sidecar. The schema-5 and schema-6 fixture commands skip their
fixture-specific checks for dropped recorders. Every declared inventory
requires an explicit source record, including inventories with no stacks.
An owner whose authored class has zero inventory recipes supplies an explicit
zero-element inventory array with the declared shared header and an empty
per-owner inventory binding. Unsupported retained records reject the fixture.

D01: location `0..=255`, nonempty static row, one `ItemableStack` dynamic
property (index 7), positive bounded count; explicitly empty additional stats,
alterations, living slots, item GUID; owner lookup ID `-1`. Selector 263 cannot
alias 7. Associated inventories/ammo/durability/decay/energy/other state reject;
canonical types/headers/terminators/widths required.

Metadata keeps each retained recorder's original ordinal, as in the
schema-5 and schema-6 fixture commands (F-1401). Stack IDs follow retained
recorder, inventory and item order. Eligible empty allocated slots accept
whole stacks. On rejection, zero slots may force-add one eligible slot; nonzero
slots defer whole stacks to ordered overflow; saturation rejects. Routing:
F-735; acceptance/growth authored.

`inventory_owner_state`/`inventory_stack` query owned state/location.
Move/split/merge/consume/place-overflow work across owners; overflow
destinations select an empty allocated slot or append one eligible next slot;
handles/global revisions guard writes. Move
keeps IDs; split allocates one; merge/full consumption retires IDs; only
consumption reduces totals.

`InventoryRestoreBatchV1` hashes complete owner/inventory state, contract IDs
and revision expectations under one lifecycle sequence/completion; no pose-only
restore. Replacement conserves targeted stack-ID/item/count multisets; bound
inventories must be unchanged. Scalar/pose/foundation edits preserve inventories.

To restore owners and their inventories in a committed native schema-10
world, stop the server so the command can take the store lock. Supply a
complete `InventoryRestoreBatchV1` request for the expected inventory
revision, lifecycle sequence and owner incarnations. Both JSON and TOML
accept up to 64 MiB of input. Before constructing a TOML parse tree, the
command limits it to 262,144 lexer tokens and 8 MiB of syntax. For larger
files it shortens validated comments and line indentation before applying
the syntax limit (F-1357). TOML accepts one optional leading UTF-8 byte
order mark (F-1358). Use JSON for batches that exceed either TOML limit.

```bash
icarus-server restore-native-inventory-owners --data-dir server-data --request restore.json --dry-run
icarus-server restore-native-inventory-owners --data-dir server-data --request restore.json
```

The dry run checks the whole batch without publishing a generation. A
successful restore publishes the owner and inventory state together. If a
save reports uncertain publication, retry the same request. When the restore
is already present, the command synchronizes the store directory and keeps
the same generation (F-1356). Keep the request under a filename the
snapshot store does not manage, such as a separate `restore.json`.

Schema 10 embeds contracts, contents/allocator/revisions/consumed totals,
lifecycle and immutable initial provenance/source; optional relationships.
Reload never resurrects consumed stacks. Limits: 16,384 owners, 1,024 item
definitions, eight inventories/owner, 65,536 instances/stacks each, 256
slots/overflow entries per inventory, 512 source items/inventory, counts
≤1,000,000; 16 MiB state, 64 MiB joint graph allowance including decoder
growth/conversions, not RSS; shared caps apply (F-927). No weight behavior.
