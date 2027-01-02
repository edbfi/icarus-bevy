# Gates

Preconditions that block an action until a finding clears them, grouped by
action. This is their only home; status, plan and digests link here.

Before restructure: 96ddb0b:docs/gates.md

Technical gates last reconciled 2026-11-19. Authorization reconciled 2027-01-02.

## Research authorization

Verify [live authority](../CLAUDE.md#live-icarus-authority) before each
action. Without an applicable live grant, verify explicit user authorization
to resume research. Check the
[run gates](#before-any-original-server-or-client-run) for the scope of
standing authorization (F-1175), separate approvals and session requirements.

While active, v4.2 (F-1776, F-1697, F-1699) covers offline and online
research
and resumption, REA, original-code experiments, official server and client
execution, Steam and network access, stock-client trials against either
server, fresh prospects, copied worlds, ground and placement observations,
captures, isolated failure injection, dedicated physical tests and long
soaks. Earlier grants (F-1629, F-1630, F-1646) apply only within their own
live goals. Use authorized installations, project-controlled systems
and consenting participants. Use permitted Steam interfaces with anonymous
access or provisioned test accounts. Leave personal credentials and
interactive login to their holder. Bind each action to the grant and a
fresh scoped session. Separate offline, runtime and connected work. Check
scope, exclusions, release, hashes, network profile, literal commands, UTC
window, quotas, stops and cleanup before running. Never reuse expired
sessions. Record failures and verify cleanup before retry. Preserve originals
and keep research inputs private.

Working `rea` MCP access is a mandatory up-front gate for reverse-engineering
workstreams (project-wide requirement reconciled under v4.2: F-1767, F-1776):
before starting or dispatching any RE work, confirm `binary_session` succeeds
(checking lazy-loaded MCP tools via `call_mcp_tool` or the client's equivalent
when `rea` is lazy-loaded) and verify the pinned `rea-agents` version and
Ghidra provider availability. Every worker or subagent assigned RE work must
verify `rea` MCP in its own session and report immediately if missing rather
than silently skipping REA. If `rea` MCP is missing, stale or broken, repair
it per [REA tooling](runbooks/rea-tooling.md) before proceeding; use a
permitted `.agents/rea/rea.sh` CLI fallback or direct analysis tools only for
capabilities REA lacks or a diagnosed provider, connection or resource
limitation, and document the verified reason.

## Before any C001 original-code case

- Authored decoder fixtures, exact-window decodes, complete `.pdata` bounds,
  CRT registration, base-constructor receiver preservation, vftable and slot
  targets, and the `-noanalysis` cause of the M-568/M-569 rejection are
  qualified (F-474, F-476, F-477, F-905 to F-910, F-722; U-001 to U-006, U-023,
  U-041, U-042 resolved).
- Do not retry these completed reads or unchanged helpers; preserve the failed
  nine-mode receipt, strict replay and split outputs (M-307). Any new C001
  original-code case requires a fresh scope, bindings and session.

## Before new save-class work

- Completed C028/C034 finite audits and C013 coverage determine the census; do
  not repeat their completed populated value structures or D01/DA04 checks.
- Server 25621760 and client 25793767 static correspondences for string/name,
  property, migration/restore, Map/Set/Int64/Struct items, all 65 recorder
  `FClassParams`, all 38 `StateRecorderBlobs` methods, `D01` restore and
  entry-path failure matrices are qualified (F-715 to F-720, F-725 to F-728,
  F-731 to F-738, F-741 to F-744, F-893, F-899, F-902, F-904; U-020 to U-024,
  U-026, U-028 to U-033, U-039, U-046, U-048, U-050, U-053 to U-063 resolved);
  do not repeat those static reads.
- Audit selected coverage before choosing another save boundary; do not repeat
  completed header/string comparisons.
- Complete prior range/result replay and both-copy budgets precede any new unit
  decoding or native call. Fresh helpers must bind the current source/library
  transition explicitly and replay frozen parent/selection results first.
- Preserve complete fixity receipts before changing live hashes.
- Distinct native child widths require exact descriptor identity; field order or
  an equal-width multiset cannot replace that binding.
- Preserve unknown fields and private inputs; no partial importer. Exact
  class/property names and supplied values must stay private under `work/`.
- Complete C034 comparisons need per-copy batches (8 MiB cap, F-213).

## Before promoting control-store or negotiation findings

- Direct operand/p-code checks precede any owner or archive conclusion.
  Configured decompiler bodies alone do not prove bounded native flow.
- Any expanded output needs new source/classes/scope/session and byte
  qualification; old lookahead is not silently promoted to decoded evidence.
  Later decoding must honor measured spans without automatic expansion.
- Complete `UWorld`/`UPendingNetGame` constructors and `UWorld::~UWorld`,
  receiver preservation, abutting `/GR-` vftables, `UNetDriver::InitBase`,
  static `ReceivedBunch` -> `NotifyControlMessage` dispatch and S1 runtime
  exercise are qualified (F-701, F-723, F-724, F-729, F-753, F-755, F-756;
  U-007 to U-010, U-013, U-015 to U-018, U-043 resolved).
- Client and server archive/outer framing, `UControlChannel` byte-order
  persistence, fallback layouts, queued-bunch bounds, login-state gating,
  `PreLogin`/`InitNewPlayer` checks and 0 registered version/PreLogin callbacks
  are bound in `experimental` (F-688, F-710 to F-714, F-729, F-757; U-014, U-037,
  U-044, U-051 resolved); connected sessions need their own case (U-038, U-052).
- Older server build 25621760 and client build 25793767 remain distinct;
  addresses and assumptions do not transfer automatically. For 3.0.38,
  F-1287 to F-1289 qualify tags, selected classes and the row registry.
  Connected behavior and visibility still need qualification.
- Matched receive/CharacterProfile guards F-1046 to F-1048, friends-query
  path F-1051, record reads F-1072 to F-1076 and streaming reads F-1078 to
  F-1080 are qualified and gate reads F-1086/F-1087 and entry reads
  F-1110 to F-1138 done; do not repeat them or rerun F-1084/F-1089 unchanged.
  The connected runs F-1141 to F-1148 clear none of these preconditions.

## Before enabling visibility dispatch or effects

- Bound: add payloads/provenance and client encoding (F-1085, F-1090);
  native bit1 (F-1090); Gather Q+0xe8/Q+0xf0, log-only delegate members
  (F-1091); add-side actor/channel identities (F-1092, F-1093, F-1095);
  anchors ignore 62/82 (F-1113). Static only: D's final type, map owner (F-1091, F-1092). Weak/compaction:
  not applicable to effects (F-1091). Open: original live profile/layout/ops
  (replay F-1034 grants none; F-1020 to F-1022); reuse-0/hide payloads and
  hide effects, never observed (native hides close nothing); Close and
  reentrancy, authored (no close on a name, exclusive poll), test-qualified
  only (F-1097, F-1098). World entry needed no 82 answer (F-1148), so the
  probe-switch run (F-1104) is not scheduled; this gate is unchanged. The
  server binary refuses the switch; only the bounded join probe enables it
  (F-1097). F-1023/F-1024: no live binding.
- Sending level-status call 62 is server-originated and outside this gate
  (F-1078; lead decision under M-1353) but first needs the map's level list and
  order, per-level flags and LOD, and name remapping bound, each from a source
  input parity allows (F-828: the public dedicated-server distribution or
  independently authored input), never client-only or packaged game data.
  Outside this gate means building and testing it offline; sending it in a
  connected run needs only that run's own case (last section). Opening a
  level's actors after a field-82 report is a visibility effect and stays
  blocked.

## Before deriving replication schema for the server

- The user authorized (2026-10-16) offline derivation of gameplay-tag mappings
  (U-065) and replicated-property schemas (U-066) from the local stock client,
  configuration and packaged data, for use as protocol metadata in the
  independent server. This clears the decision gate, not either technical
  unknown or a compatibility claim.
- Each analysis needs a bounded case scope and session; runtime and connected
  experiments keep their gates below. Nothing original ships, is committed or
  redistributed, and packaged gameplay tables are never extracted or reused
  ([independence](linux-dedicated-server-plan.md#independence-and-provenance)).
- Input parity (2026-10-22, F-828): no dependency on the client or client-only
  data. Protocol identities come from the public dedicated-server distribution
  at install time (`icarus-fetch`, F-831, U-073); gameplay values from
  independently authored input (F-993); document this for operators.
  Client-derived metadata counts only once re-derived from or checked against
  that distribution (3.0.32: F-832, U-072 resolved).

## Before any original-server or client run

- The standing instruction (given 2026-10-28, renewed through
  2026-11-19; F-1175, M-1605) authorizes offline and online research,
  Steam/network access, matched official-server runs and connected
  stock-client scenarios against either server without per-scenario approval,
  replacing the connected-test deferral (F-421; U-038, U-047, U-052). Prefer
  offline routes that answer equally well.
- Both prepared runs listed a server
  publicly without a password and started on the owner's word, given before
  each launch (M-1375); they ran on 2026-11-12 (F-1141, F-1145). Any further
  connected run needs its own case and, if it lists a server publicly without
  a password, the owner's word again unless a verified live grant covers
  that launch. M-1353 still covers the offline decisions it lists.
  No earlier grant or decision
  starts a session or activates or resumes work.
- While active, v4.2 (F-1698) covers each necessary launch, routing
  change, temporary test port and public passwordless listing on
  project-controlled hosts. F-1631 covers only its own goal scope. Prefer
  private, protected runs. Keep protected scenarios protected. Public
  passwordless exposure, listed or unlisted, requires a necessary short
  diagnostic, active supervision, disposable nonprivate state, minimum slots,
  documented game and query ports and a hard cutoff. Never leave it unattended.
  Record prior routing and firewall state, limit changes to the trial and
  verify restoration on
  every exit. Stop on unexpected participation, exposure or scope drift.
- Every run still needs its own `work/` case and current launcher session with
  scope, exact inputs and hashes, limits and literal commands; original
  execution only through the [launchers](runbooks/original-server-launcher.md);
  bounded runs with cleanup. Historical authorization windows remain expired
  (F-218, F-252). A scenario needing the user's stock client, Steam login or
  credentials is prepared completely and requested with exact steps.
