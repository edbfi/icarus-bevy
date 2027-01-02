# Independent ICARUS Linux dedicated server

Goal, constraints, milestones with their state, the ordered next tasks, exit
criteria and release targets. Related: [gates](gates.md),
[architecture](architecture.md) and research rules in
[`.agents/rules/project.md`](../.agents/rules/project.md). This document
authorizes no tool execution or target activity.

Before restructure: 96ddb0b:docs/linux-dedicated-server-plan.md

## Goal and constraints

Build an independent native Linux dedicated server with authoritative simulation
in Rust and Bevy. Demonstrate compatibility with unmodified ICARUS clients,
existing-save import, reliable persistence, improved stability and improved
performance for a pinned official client/server release, a pin that moves
with ICARUS's weekly releases ([architecture](architecture.md#release-tracking)).

Investigation priorities, in order: crashes, hangs and save integrity;
long-session degradation; joining, reconnecting and session cleanup; large worlds
with substantial bases, tamed animals, production, environmental activity and
many players. A handshake or small playable slice is an intermediate milestone.
Completion requires all applicable server behavior in the pinned release,
including supported content variants, with an explicit compatibility matrix,
demonstrated compatibility, reliability and performance improvement, and the
independent Rust/Bevy, no-original-assets rules.

### Independence and provenance

- Independently implement simulation, protocols, persistence and server data.
  Bevy provides the application, ECS and scheduling foundation; legitimate Linux
  platform SDKs may provide authentication and discovery.
- No dependency on the original server executable, Unreal runtime, Wine or Proton.
- **Input parity** (F-828, F-831;
  [project rules](../.agents/rules/project.md#input-parity)): the native server
  may need no more than the official dedicated server needs. Protocol row identities from that free,
  public distribution may be fetched
  unattended at install time by our own fetcher; anything only the game client
  provides is never a runtime or build input. Needing nothing official is better
  still, toward a fully standalone binary.
- Do not extract or reuse original art, audio, terrain, collision,
  navigation or gameplay data tables; record provenance of independently
  authored data.
- Record protocol identifiers and experimentally established behavior as
  memory records; do not bulk-convert original assets. Save import may consume
  player-created state, never packaged game assets. Stock clients keep their
  normal installations.
- Preserve the repository license and third-party notices. Verify platform SDK
  distribution constraints before shipping an integration.

[benilla](https://github.com/samwhosung/benilla) and
[Skate 3 Rust Engine](https://github.com/SK8-ENGINE/skate-3-rust-engine) are
architectural references only; both use original game data in ways excluded here.

**Early gate:** demonstrate that stock clients correctly interact with
independently authored server world data. If original data proves indispensable,
document the blocker and keep the full goal unmet. Do not substitute modified
clients, asset extraction or reduced functionality without an explicit scope decision.

## Milestones and exit criteria

| Milestone | Scope | Exit |
| --- | --- | --- |
| M0 Frozen baseline | Inventory and hash binaries; record build IDs, manifests, configuration, environment; preserve failing worlds and logs; maintain the compatibility matrix with unknown, observed, specified, implemented and validated states | Reproducible startup, verified build pairing, preserved state, actionable matrices |
| M1 Bug reproduction and performance baseline | Campaigns in priority order: startup/load/autosave/shutdown/recovery; repeated cycles and long sessions; join/disconnect/reconnect; large bases, tames, production, players. Distinguish original defects from Proton faults, resource exhaustion and configuration; link a regression test to every confirmed bug | Baseline measurements, ranked bug ledger, repeatable tests; unreproduced reports stay unresolved |
| M2 Protocol, platform and world-data feasibility | Recover discovery, negotiation, authentication, session lifecycle, framing, reliability, replication, world selection and save loading from controlled captures and serializer cross-references; preserve unknown fields as unknown | Three gates: stock client authenticates into an independent session; loads a representative region with independently authored data; a small official save imports without packaged assets. Or a precise blocker and next discriminating experiment |
| M3 Bevy foundation and gameplay slice | Configuration, lifecycle, health, diagnostics; then stock-client sessions, spawn, movement, interaction, inventory, save/restart/reconnect, two-client consistency | Native gameplay survives persistence and reconnect with verified authoritative state; a headless foundation alone does not complete M3 |
| M4 Complete behavior matrix | Subsystems in dependency order: world and movement; player lifecycle; items and crafting; construction; wildlife and taming; weather and resources; prospects and missions; administration. Each needs specification, provenance, implementation, stock-client scenarios, persistence coverage and regression evidence; seed from [official documentation](https://github.com/RocketWerkz/IcarusDedicatedServer/wiki) including the eight-player limit | All applicable matrix entries validated |
| M5 Migration and reliability hardening | Recover formats and relationships; import copies, preserve originals and player-created state; reject incomplete imports with field-level reports; test interrupted writes, full disks, corruption, termination loops; re-run confirmed original failures | Migration fidelity, crash consistency, bounded failure handling, bug regressions |
| M6 Optimization, qualification, packaging | Profile, change one mechanism, compare; package native releases, services, a native Pelican egg, migration guidance and qualification reports | All release gates pass; earlier milestones support experimental releases only |

## Milestone state

Moved from the status file at the cut-over (last reconciled 2026-11-19); its
whole text, summary included, is REF-036. Update a state or a task here when it
changes, citing the records that justify it.

| Milestone | Status | Evidence or next gate |
| --- | --- | --- |
| M0: reference baseline | In progress | 435 files hashed; build 25621760; entry-map startup and save outer format observed; PE/PDB/MSF identities verified (F-878; U-034 resolved); producing log U-040 pending |
| M1: original bug reproduction | Pending | No reported crash reproduced or official bug fixed (F-217); controlled workloads pending |
| M2: interoperability/data feasibility | In progress, partial observations | Stateless exchange observed. Anonymous official data fetch and table row handles (F-830, F-831). Offline native plans used the build 27305548 receipt and row catalog on the historical Olympus pair from F-1388 (3.0.39). They mapped 562 of 697 distinct data-row names in the supplied save and 563 of 699 in its build 27051353 resave. All actor paths and classes remained unmapped in both, blocking import (F-1447). Protocol, world and import gates remain open. |
| M3: Bevy gameplay slice | In progress, foundation only | Rust 1.100.0/Bevy 0.20.1 tested; opt-in authored loopback F-875; stock-client slice awaits M2 |
| M4: complete behavior | Pending | All required compatibility matrix entries must pass |
| M5: migration/hardening | Pending, native hardening underway | Filesystem faults, lossless save generations/autosaves F-567/F-873; randomized readers/peer lab never panic, corrupt stores recover committed state or fail closed F-764 (it supersedes the rows REF-036 cites here). Lossless typing/import blockers F-766/F-898; meanings/migration fidelity unvalidated |
| M6: optimization/qualification | Pending | Matched reference workloads and full release gates required |

## Next tasks

In priority order.

1. Data F-828/F-829/F-831/F-832/F-993 and saved rows F-861/F-866.
   REL-3.1.3 pins public server build 27496413 (`3.1.3.161830-rel-Ursa`) and
   identifies client build 27496592 from public branch metadata (M-2787,
   M-2788, M-2789). Its tag metadata, row widths, selected class identities
   and bounds match 27490109 (F-1759, F-1760), and controller leave (F-1743),
   interaction (F-1747) and wooden door (F-1748) surfaces also match (F-1762).
   Five tables changed row counts (`D_Vocalisations`, `D_ProcessorRecipes`,
   `D_ItemsStatic`, `D_ItemTemplate` and `D_Talents`). The two historical
   Olympus placement checks carry over within their server-side limits
   (F-1761).

   The native installer rebuilt the 3.1.3 row catalog from the public
   data package. The package digest matched the `data.pak` entry in M-2787.
   Following the 3.1.2 rehearsal (F-1614), offline hosted preflight used
   the second 3.0.39 reading (F-1402) as the only spawn point. It accepted
   the control and rejected both an unknown prospect and a stale 27490109
   receipt. The offline advert selected Olympus and the configured prospect.
   In a separate unhosted loopback run, Welcome named the default lab map.
   A scripted peer received its pawn at the configured position and got
   the movement release only after acknowledging its player record (F-1781).

   In a hosted loopback test a scripted peer decoded the authored Workshop
   map in Welcome and its level in the pawn open, both before and after
   restart. Each boot counted one Welcome matching the configured map.
   A different map and a failed send added no matches (F-1617).

   For the [protected entry trial](runbooks/protected-native-entry.md),
   verify the server and the owner's installed client. Check the final
   peer and Welcome counts against the configured map. Compare the listing
   and selected prospect with the world the client loads. A successful send
   leaves client receipt and arrival unverified (CP-042). Check footing and
   stats before walking (CP-041). Qualify authenticated entry and movement
   before testing leave or rejoin (U-038).

   On REL-3.1.1 the native installer rebuilt the row catalog, and the hosted
   Olympus preflight passed with the second Olympus reading (F-1402) as its
   only spawn point.
   In an isolated loopback run an authored peer received its pawn there and
   got the movement release after acknowledging its record. No server was
   hosted and no stock client connected (F-1556).
   On REL-3.1.1 loopback, two authored clients decoded each other's actor opens,
   movement and closes with `remote_player_pawns` (F-1561; default off), and
   one decoded the other's changed vitals (F-1564). After a save and restart,
   two scripted clients rejoined in reverse order. Each recovered its own ID
   and vitals and saw the other at its corrected position. The latest save
   matched both player records (F-1569). In a separate rehearsal, the
   server transferred an item between two scripted players and saved
   both bags. After restart the players rejoined in reverse order and
   each recovered their own bag.
   The recipient consumed the saved item and received the rest of the
   stack. Each client saw its own updated count and weight. The latest
   save matched the inventory and transfer totals after each shutdown
   (F-1572, F-1574).
   In a separate rehearsal both scripted clients saw the server move an
   authored cart for the first player. After restart and reverse rejoin,
   both saw the saved cart and each recovered their own bag. The second
   player then moved the cart through the server and consumed water.
   The latest save matched the cart, players and inventories after both
   shutdowns (F-1577). The test installed the replication plugins itself.
   The same rehearsal now uses the server's startup path. Both peers
   saw the saved cart and a fixed bench after restart. Changing the
   bench's movement permission prevented reopening the store. Offline
   startup refused a missing object without replacing the manifest and
   rejected an oversized object export before creating state (F-1583, N-109).
   Offline startup also refused an object package that conflicted with
   the map. A Rust host could not drop the declaration from a prepared
   store on restart (F-1584, F-1585, N-110, N-111).
   With authored boxes around the cart and bench, the server refused
   to move the cart onto or through the bench before and after reverse
   rejoin. Both scripted peers saw the permitted moves. Changed bounds
   and a saved collision each stopped offline startup without replacing
   the manifest (F-1596). Stock-client placement remains open (CP-040).
   After reverse rejoin, a bench blocked a scripted player's reach to
   the cart even though the cart had a clear path. A sidestep cleared
   the pickup. The server refused a placement behind the bench, then
   both peers saw a permitted move and the new position persisted
   (F-1602, N-124).
   Offline startup rejected a box covering a configured spawn point,
   including a point that rounded onto a cart face in the opening packet.
   The server refused to move the cart onto the point and kept the
   previous snapshot. Capture and restart also rejected an obstructed
   point (F-1604, N-125). With bounds enabled, session preparation
   now rejects a replacement lab with different spawn points
   (F-1605, N-126).
   The REL-3.1.2 rehearsal repeated the 3.1.1 check (F-1609, N-130).
   Before restart and after reverse rejoin, the server rejected a move
   that would put the cart's face against the mover's last accepted
   position. After rejoin, the server also refused to place the cart on
   the other player's new position even though it withheld that walk
   from the save. Each refusal left the captured snapshot unchanged.
   Both scripted peers saw the permitted moves and recovered their own
   bags (F-1615). In separate native tests with historical fixtures,
   the server counted the pawn's opening position before its first move,
   both endpoints of a pending correction and the live position during
   a staged leave (F-1616, N-132). The messages for a normal leave are now
   qualified for 3.1.2 (F-1743) and carried to REL-3.1.3 (F-1762). In authored tests a player can leave,
   cancel, retry and return to the saved state (F-1763). A stock client has
   not tried it. If a leave save fails after its player disconnects, the
   server keeps their frozen state and blocks return while retrying
   automatically (after five seconds, or sooner on another save) until
   durable, without needing a restart (N-184). Worker loss still stops
   the server.
   After restart and reverse rejoin, the server also refused to move
   the cart through the other player's unsaved position even when both
   ends of the path were clear. The snapshot stayed unchanged. The cart
   could still move clear of a player already inside it (F-1620, N-135).
   Before the second scripted player's first move, the cart could sweep
   through the rounded opening point while clearing the configured point.
   The updated server refused that move without changing the snapshot. A
   separate reload test on a 3.0.32 fixture checked both the restored
   and transmitted positions (F-1643, N-136).
   In the 3.1.2 rehearsal a fixed bench blocked a returning player's
   raised correction target. The server refused the return and kept
   the save. With correction and location saves disabled, the player
   entered at a clear configured spawn and walked without replacing
   the saved position (F-1644, N-137). A bench on the saved point
   also blocked return when the raised target was clear. With identity
   first, an obstructed default opening for a new player was refused
   before reservation with or without a full send queue (F-1649, N-139, N-140).
   A bench between the clear endpoints blocked the return too. The
   cart path check rejected a crossing while correction was pending
   and allowed it after a clear reply above the path (F-1650, N-141).
   In the 3.1.2 rehearsal a walk into a bench stopped at the last
   clear position. The server refused a correction reply crossing a
   bench and a fall through it in the same packet as a clear reply.
   The saves reopened at the last accepted positions (F-1651, N-142).
   Before checkpoint reservation a second pawn blocked a moving bench
   at its opening and then at its first step. The saved world kept the
   permitted bench move and only the identified player (F-1652, N-143).
   A separate geometry test blocked a pickup grazing a corner (F-1653, N-144).
   The first walk also stopped where only the path from the transmitted
   opening to the simulation point crossed the bench. Exact corner
   contact blocked a walk and a cart move even when decoding hundredths
   shifted the point just clear of the corner (F-1654, N-145).
   The early controller and pawn now require a clear opening before
   either can enter the send queue (F-1656, N-147). With identity first,
   the pawn can use a clear saved point even when the default is blocked
   (F-1657). With bounds enabled, the server refused a replacement
   network lab without player checkpoints even when its spawn points
   matched. A replacement with checkpoints passed preparation, and an
   offline store still reopened (F-1712, N-149). After app preparation,
   binding rejected a lab with different spawn points (F-1713, N-150)
   and a session with changed object bounds (F-1714, N-151) before
   calling the hosting backend.
   A walk no longer replaces the player's checkpoint if a box would
   block the opening or correction drop their return needs. This covers restart,
   the world height limit and disconnect saves retried after a box
   moves (F-1719, N-155). A blocked walk at disconnect still gets a
   prompt save of the player's other changes. With an early pawn and
   correction disabled, the server saves a walk only if a return method
   could restore it or it matches every spawn point (F-1717).
   A moved object can no longer stop where it blocks a connected player's
   saved return. With an early pawn and correction, a new player is refused
   if another spawn point could not return them to their first position
   (F-1721, N-156). Binding refuses a
   swapped session whose bounds, return modes or effective default spawn differ
   from the host (F-1723, N-158). Saved points of disconnected players
   remain unprotected from moved objects.
   An optional player body now keeps a pawn's whole box clear of objects,
   including on a return and while an object moves (F-1731). An
   optional step height rounds the body and lets players step up, lower over
   an edge, slide round a corner and fall from a tall box (F-1734, F-1739).
   There is no posture input, so crouching is still checked at standing
   size. An optional correction sends a player back
   after a refused walk, including after a lost report on a detour
   (F-1737). A player who stops reporting is not corrected. After a server
   stall, buffered reports are followed step by step (F-1742). Verify
   terrain support and clearance before matched stock-client trials
   (CP-041, CP-043).
   A placed wooden door is the first object that players can use. It
   follows the request and state fields of the original server (F-1747,
   F-1748). Scripted players open and close it, and it keeps its state
   over a restart (F-1757). A stock client still has to confirm the three
   row names, the prompt and the part of the door it reports, and both
   players still have to resume play in a shared region (CP-037).
   For the 3.1.0 offline entry case, the native publisher rebuilt the row catalog
   from a verified copy of build 27305548. In an isolated filesystem and
   network namespace without the package or checkout, the generator reproduced
   the fresh-player recipe and all five movement row positions. Hosted
   preflight used the Olympus map and prospect selected for 3.0.39 and
   passed without an explicit spawn. A stale receipt and a missing prospect
   each failed input validation (F-1426). In a separate case, the native
   installer fetched the public data package for build 27305548 from Steam
   and produced a byte-identical catalog. With only the new receipt and
   catalog staged, the recipe and preflight output matched the offline case
   (F-1427). Neither case launched a server or connected a client.
   In an offline check with those installed identities, the protected entry
   procedure wrote its launch manifest only for one explicit spawn point.
   It kept the redacted preflight report for zero or two points and rejected
   the unchanged template. The count cannot establish terrain clearance
   (N-061, F-1431). The protected procedure now checks the same six files
   across preflight and before launch. Offline checks rejected alternate
   paths, a pending installation, prior world state, a shortened manifest
   and a changed gameplay file (N-088, F-1487).
   In five offline trials with authored inputs, the protected procedure
   wrote a launch manifest even for a ten-minute movement release delay.
   After the fix, only immediate release with move acknowledgements
   disabled produced a manifest. All five configurations retained their
   redacted preflight reports (N-095, F-1508).
   In an authored loopback check, status showed two peers created and
   none active after both had closed. The protected entry procedure now
   checks cumulative counts for activity between reports. They cannot
   identify the connecting player (N-090, F-1493).
   In an isolated native CLI run, the only official inputs were the
   installed row catalog and receipt for build 27305548. An authored
   loopback peer received the configured synthetic position in its pawn
   opening and acknowledged its player record. One peer remained active
   with no replacement. This checks delivery of a position, leaving
   terrain and stock-client behavior unverified (F-1502).
   A second isolated run used the same installed identities with
   `restart-pawn` enabled. The authored peer received the movement
   release only after acknowledging its own record. The server then
   reported the release acknowledged and the startup action settled
   (F-1506). Actual movement in a stock client remains unverified.
   Verify placement before a matched stock-client trial (U-038).
   On the previous 3.0.39 profile, native startup verifies the installed row catalog and refuses stale receipts before opening a listener (F-1334, authored fixtures). With the source pak removed, the projected catalog produced the same fresh-pawn payload and the sole authored peer acknowledged its player record (F-1337, F-1338). Empty clocks F-1271/F-1272; native opt-in pause F-1286 (off by default, 3.0.37 behaviour unobserved). Crop key comparison F-1274; gameplay fidelity open. No client dependency or packaged values.
   After both authored pak paths were removed, the fresh-player profile
   generator reproduced the complete recipe bytes and all five movement stat
   row positions from the installed catalog (F-1355).
   Offline entry preflight accepted an authored hosted configuration using
   installed rows with both UDP ports occupied. It rejected a damaged catalog
   receipt, a missing prospect row and an incomplete entry plan before
   opening world storage (F-1359). Without a replication declaration, hosted
   preflight now rejects conflicting load flags on a package shared by the
   map and controller or by an enabled connected-player record and another
   class. Both authored conflicts previously passed (N-052, F-1412).
   Hosted preflight accepted a configured authored package with the requested
   prospect second in a list of distinct names. It refused a duplicate or
   empty name even when the recipe omitted the table. Both malformed lists
   previously passed (N-055, F-1415).
   Hosted preparation now refuses an empty item name even when one row
   has that name. A named item in the same authored table still passed.
   The binding compiler also refused empty inventory and slot query names
   (N-057, F-1417).
   With authored installed rows, fresh hosted
   entry and native checkpoints accepted recipes that omitted values used only
   to restore legacy pawns. A loopback player recovered its bag counts and
   weight after a catalog-only restart with an authored base inventory
   (N-036, F-1362). The native installer verified the data package fetched
   from public server build 27051353. Staging just its row projection and
   receipt reproduced the fresh-player recipe generated with the package
   present. Offline hosted preflight passed with the Olympus prospect and
   no explicit spawn (F-1363). Authored native hosting reserves the game UDP
   listener before starting the backend and hands that same socket to the
   session (N-047, F-1393). With both loopback ports occupied, the production
   CLI reported the game bind error first. With only the query port occupied,
   the CLI reported the query bind error. The test rebound the game port
   after the CLI exited. Neither failure published a generation (F-1395).
   On the first protected reference trial, the official server requested a
   fresh Olympus outpost but stayed in its lobby through the invitation cutoff.
   The operator stopped the run before inviting the player (F-1374).
   With networking disabled, the same official build loaded Olympus from a
   disposable copy of a previously supplied save, saved its working copy and
   returned to the lobby (F-1375). The protected saved-world trial also reached
   Olympus. The local game-port check failed even though the world driver logged
   a listener on UDP 17777. The operator stopped before inviting the player
   (F-1376). The check began 0.87 seconds after the map loaded. In the
   offline run, the server logged its empty-world startup 34.83 seconds
   after the map loaded (F-1377). The same helper received a valid reply
   from a project-authored responder on a local Docker port (M-1941).
   The operator stopped the server-only trial during travel to Olympus after
   the verifier interpreted the lobby network driver's shutdown as an engine exit.
   The earlier offline run logged the same shutdown before Olympus loaded and
   reported empty-server startup. The stopped server-only trial sent no game-port request
   (F-1381).
   In the next server-only run, the same checker started 1.30 seconds after
   Olympus reported empty-server startup and 37.17 seconds after the map
   loaded. It received a valid challenge on its one local attempt (F-1382).
   In a later Olympus trial, the official server had a configured join password
   and answered the local game-port check after empty startup. Local A2S reported
   zero players, one slot, Direct mode, `L_s=1` and visibility 0. The public
   Steam record matched the endpoint, app and server identity and reported
   `password=0`. The invitation expired with zero accepted connections, login
   requests, join requests or successful joins in the server log. Listing
   visibility, reachability and the password prompt on the player's machine
   were unverified in that trial (F-1385).
   The first December 9 invitation reached its submission cutoff without an
   observed owner submission (M-1993). In the second trial, the owner saw the
   expected listing and password prompt on client build 27051540. Official
   server build 27051353 recorded one successful join with the issued password.
   The owner reported that Olympus loaded correctly through GeForce NOW.
   They ran on the ground, saw their position on the map and saw animals
   moving. Whether existing bases loaded is unknown (F-1490). They sent
   screenshots of two distinct readings from where they stood and quit.
   The server detected the disconnect. Cleanup verified that the container was
   gone, the ports were free, the original and staged saves were unchanged,
   and the trial ended within the approved window. Wrong-password rejection and reconnect remain
   untested. The placement objective remains incomplete. The owner pasted the readings into
   the report-issue box for the screenshots (M-1999, F-1490). They report
   using the game's copy coordinates function while standing on safe ground
   near a stream (F-1542). Compared with the spawn location saved for their
   drop ship, the readings fit world X, Y and Z in centimetres best. That
   comparison alone is only a candidate (F-1543). In the public server package
   the copy button copies the character's actor location without an offset or
   axis change (F-1546). On 3.1.1 both readings lie 92 to 93 cm above the
   packaged landscape, the height of a standing character (F-1554). The packaged
   objects there are unchanged since 3.0.39 apart from kelp and sea grass meshes.
   No tested bounding box reaches the second reading from the ground up. Two tall
   firs overhang the first (F-1553, F-1555). Water, runtime objects and the
   client's own map, assets and copy button remain unchecked. On REL-3.1.2 the
   selected server inputs match 3.1.1, including the control and the 938
   imported packages (F-1613). On REL-3.1.3 (build 27496413), the same 1,892
   selected server inputs match REL-3.1.2 (27490109) with identical sublevel
   header digests and 938 imports (F-1761). A bounded offline search for client build
   27051540 found only a build 25793767 manifest in the local installations
   searched (U-038, M-2000). Native stock-client entry remains open (U-038).
2. Import U-045/U-025. Restoration remains unproven (F-766/F-916).
   On the 3.0.39 server build 27051353, one dispatch wrapper calls a helper
   that copies 24 bytes into a stack argument. On the modeled normal-return
   path the wrapper passes that destination to removal (F-1344). F-1260 and
   F-1301 cover the older build 25621760. On build 27051353 the observed
   prefix of the continuation's tail target tests the field at offset 4 of the
   modeled destination for zero. The value-producing call uses a 24-byte slot
   stride on one path. Both exits of its final observed branch leave the
   recorded span (F-1354). A follow-up traced those exits and both paths of
   the tail test (F-1379). The tail returns zero if the second destination
   field or the resolved slot address is zero, or if an index, field-equality
   or flag check fails. Passing all checks returns the first 64-bit slot
   value, which can itself be zero. On the below-bound path the separate
   value call returns the slot's existing nonzero field at offset 16, the
   candidate it successfully installs there, or the value observed when the
   atomic compare-and-exchange fails. For signed candidates at or below 1,000,
   reaching that exchange assumes both opaque calls return normally and
   preserve registers according to the calling convention. On the modeled
   non-null path, the row-writing helper stores the result at destination
   offset 4 (F-1344). Both operations use the same static table fields.
   Whether they select the same slot is open.
   Trace the shared predicate and the removal entry to establish when the
   pair is copied or resolved again, what the comparator receives, and
   whether the runtime fields correspond to a saved identity. Branch
   feasibility, aliases, lifetimes, element storage and the ABI remain open.
   Candidates F-920/F-927/F-929, the older list/base join F-1195 and lifecycle
   findings F-930/F-937/F-940/F-931 guide the remaining work. An authored
   schema-10 restore published owner and inventory changes in one native
   generation. An exact retry kept that generation (F-1356). On authored actor
   Boolean and integer variable records, the native planner accepted name-typed
   identities and reported the recorder index for rejected string and integer
   identities (N-035, F-1361). On an authored save, the import planner
   resolved a row from a verified installed identity table. A row outside
   the survey required an authored mapping. The planner refused direct
   package input and preserved the save and destination (F-1364). An authored
   schema-10 fixture preserved one owner with zero inventory recipes alongside
   two inventory-bearing owners through autosave and reload. An owner missing
   a required inventory was rejected before publication (N-042, F-1370).
   The earlier native executable refused an authored sparse schema-9 scalar-owner
   fixture. The revised executable published that input and its dense control.
   Both kept the same three native actor IDs and their Boolean and integer
   values through two source-free starts, reaching generation 3 at tick 2.
   The sparse store retained source ordinals 0, 2 and 3 and the full source
   payload, including the dropped record (F-1407).
   On authored input,
   projected poses kept their original recorder indices across skipped records.
   A reopened schema-5 fixture matched both owners’ transforms by recorder
   index and native actor ID despite reversed placement order (F-1386).
   On authored input with a dropped recorder between two retained owners,
   schemas 5 and 6 reopened without the input files and kept the owners’
   original ordinals and actor IDs. The schema-6 world retained its declared
   foundation link (F-1401).
   The schema-8 lifecycle fixture now restores owners after a dropped record.
   The dense and sparse inputs each attached one owner, spawned one and
   replaced one. Both kept their full payloads and original owner indices
   through a source-free restart and 3,601 ticks (N-051, F-1411).
   For schema 10, the earlier executable refused an authored sparse input at
   owner coverage. The revised executable published the same input and kept
   ordinals 0, 2 and 3 bound to native IDs 3, 1 and 2, four stacks, and the
   complete source sidecar through source-free reopen. Focused tests recovered
   the same state from an intermediate autosave and refused checksum-valid
   edits that retargeted a binding to a dropped or already-bound ordinal
   (F-1403, F-1404). The revised executable also reopened the earlier dense
   generation and saved the next generation with only tick changed (F-1405).
   A targeted schema-10 restore moved one stack without changing its ID or
   count and retained the edit after a request-free restart (F-1406).
   Four read-only native plans typed all 2,743 retained recorders in one
   supplied Olympus save and all 2,742 in its resave from official build
   27051353. The cause of the count difference is unknown. Adding the public
   row catalog for build 27051353 reduced distinct unmapped names from 3,772 to
   3,211 in the supplied save and from 3,770 to 3,208 in the resave (M-1966).
   A name can occur in multiple roles. For the resave, the catalog mapped 563
   of 699 distinct data-row names. All 2,742 distinct actor paths and 190
   distinct actor classes remained unmapped. All four plans blocked import.
   Semantic fidelity remains unverified (F-1388).
   On authored fixtures the planner counted every unmapped occurrence by role,
   including repeats beyond the 4,096 field diagnostics (F-1389).
   On an authored character save, the dry run required each cosmetic armour
   override to resolve in the ordered item table. Two repeated overrides that
   the baseline accepted through a flat catalog both blocked import when the
   matching row belonged to an unrelated table (N-045, F-1391).
   On an authored C026 character, the dry run and refused write reported
   an explicit food name alongside both cosmetic overrides when only an
   unrelated table matched. All three resolved in the ordered item table.
   A malformed stomach list blocked import while preserving a readable
   modifier reference. Full entry restoration remains open (N-063, F-1435).
   On another authored character, the planner rejected duplicate, nonzero-index
   and integer modifier fields and an unknown stomach entry field. It kept the
   original recorder index for all four issues and counted all three readable
   modifier references (N-065, F-1437).
   The native reader rejected an authored C026 character that the planner
   had accepted. The revised plan flagged all eleven mistyped fields at
   recorder index 1, including swapped position and rotation types. Both
   paths accepted the correctly typed character (N-067, F-1439).
   On one authored save, native player preparation kept two controllers
   and three characters in saved order, including a repeated slot. After
   removing the test envelope, two fresh runs kept both lists, their
   original recorder indices and the entire payload through generation 3.
   A malformed character or controller prevented preparation of both
   lists. This verifies readback only. Account binding and conversion to
   playable native state remain open (F-1460).
   With actor UIDs enabled, native startup now refuses a preserved world
   if staging or either player list fails. Two malformed test saves stayed
   byte-identical after refusal. On a valid save, a scripted peer received
   the saved UID, health and respawn count on two starts without a new
   History entry. This checks replay of saved state. Persistence of new
   progress for imported players remains open (N-086, F-1461).
   On an authored save, six controllers and seven characters formed seven
   groups by saved player ID and slot. Five groups had only one record
   type. Two restarts preserved every group and original recorder index.
   A separate test at the 16,384-recorder limit retained all records in
   8,192 groups. Grouping does not establish account ownership (F-1462).
   On another authored save, two restarts preserved the indices of a
   character and a controller excluded by staging alongside five retained
   player records. On a version-zero save, inspection counted 8,192
   excluded controllers and 8,192 excluded characters. The roster was
   empty and all original indices remained available (F-1463).
   The native CLI preserved copies of the historical 3.0.39 Olympus
   pair (F-1388) in separate stores. Two fresh processes per store ran
   without the source file. A private read-only test compared each
   generation with its own copied input. All three generations reopened
   without fallback and matched the inner payload byte for byte. The
   test also matched each controller’s saved ID and slot and each decoded
   character. Staging dropped no player records. Each save had seven
   groups with one controller and one character apiece. The characters
   in each save had 234 item entries and 17 modifiers in total. Gameplay
   and new progress remain unverified (F-1464).
   On copies of the same historical 3.0.39 pair, each of the seven
   controllers per save had three signed assignment IDs. A private
   read-only test matched all 42 values and their recorder indices
   against the typed source after reconstructing the preserved sections.
   Each dropship spawn and ship ID matched one retained actor by number.
   Every gravestone ID was zero. Actor roles and eligibility remain
   unverified (F-1465).
   A private read-only test reopened generation 3 of each copied
   historical 3.0.39 Olympus store (F-1464) without the source file and
   rebuilt its import plan with an empty catalog. A separate comparison
   used the same planner on each store's own copied input. The plans
   matched except for the envelope check, which requires the source file.
   Every recorder body matched byte for byte, including one non-player
   record that staging excluded from the supplied copy. All 2,626 actor
   poses in that copy and 2,625 in the build 27051353 resave matched
   the saved float bits.
   Unmapped content still blocked both imports (F-1470).
   A private, read-only native test ran the item-level checks from F-1472
   on generation 3 of each copied historical 3.0.39 Olympus store.
   In each store, 179 items had multiple dynamic entries, 107 had metadata
   the converter rejects and 88 had both. In total, 198 of 234 items per
   store failed one or both checks. All seven characters had affected items.
   Equal counts do not establish that the stores contain the same items.
   The 36 items per store that passed are an upper bound before layout,
   binding, recipe and eligibility checks. Items without dynamic entries
   require an explicit singleton row binding. The test did not attempt
   conversion (F-1475).
   On 29 authored controller saves, the planner accepted seven that
   player preparation rejected. Six others failed content lookup because
   the planner treated mistyped assignments as names or paths. The
   corrected planner and preparation agreed on all 29. Both accepted 13
   and rejected 16 (N-087, F-1467).
   On an authored map, two saved controllers linked to three fixed
   placements using caller-declared class roles. Both orders of the
   declarations produced the same domain IDs as the independently
   prepared native world. The other 21 cases rejected the whole batch.
   Live actor resolution remains unverified (F-1468).
   The offline reader can also follow a saved controller assignment to
   a unique retained actor without a native catalog. On authored inputs,
   it distinguished omission from zero and found a respawn-only ship
   that the fixed placement path refused (F-1532).
   With a verified native map and catalog, the planner now flags each
   nonzero controller assignment without a unique retained actor. On
   authored saves, two controllers could share one spawn. A disputed
   spawn flagged both controllers. The dry run and refused write reported
   the same two unresolved fields after 4,096 dropped records and left the
   inputs and destination unchanged (F-1618, N-133).
   In each historical 3.0.39 Olympus store, the seven spawn assignments
   and seven ship assignments led to 14 distinct actors. Each used
   respawn-only resolution and had a finite saved transform. None skipped
   default resolution or required stitching. The lookup establishes
   no gameplay role, ownership or native placement (F-1533).
   After an authored schema-7 world reopened, two controllers resolved
   the same spawn and one resolved a ship. Replacing the ship returned
   its new incarnation. A restore that omitted the ship withheld all
   controller links even though the earlier binding remained. The lookup
   checked caller-declared roles and mappings. It did not establish
   which source produced the restore commands or who owns the actors
   (F-1535).
   In an authored schema-7 fixture, the first restore now reads the
   assigned actors’ poses from the preserved prospect. After reopening,
   two controllers shared one spawn and the second also resolved a ship.
   An invalid final pose or an extended header on a member field or
   controller assignment withheld the batch (F-1570, F-1571, N-107).
   The fixture uses caller-declared roles and native coordinates.
   After another authored world reopened, an offline lookup matched
   three characters to their saved controllers, including two players
   on the same slot. Using the right account with a different slot
   returned no links. Missing or ambiguous pairs and a different encoding
   of the same payload withheld the whole batch (F-1575, F-1576).
   After an item transfer, an offline test reopened the inventory
   checkpoint and restored world separately. Both players still shared
   a spawn. Only the sender kept the ship assignment, and the recipient
   held the transferred stack. The lookup returned no links for a
   different map in the same catalog or for the same map name in a
   different catalog (F-1580, F-1582).
   Mapping official saves, verifying ownership and continuing play with
   stock clients remain open (CP-038 for 3.1.1, CP-044 for 3.1.2).
   On 40 authored saves with two retained characters sharing an identity,
   a test compared checkpoint preparation with native pawn restore for
   health, oxygen, water and food. Values matched on 23 saves under
   the same supplied bounds. The other 17 batches failed on zero health
   or out-of-range values. Reopening the preserved stores without the
   source files gave the same results. Gameplay limits, account binding
   and saving new progress remain open (F-1466).
   Using caller-supplied array types, item and inventory bindings and
   quantity rules, a native test prepared one character’s inventory at
   a time. Direct and preserved reads agreed on 45 authored cases. Nine
   kept the saved slots, counts and totals without starter items. The
   other 36 refused conversion. Stack IDs and totals apply only to the
   selected character. Saving inventory changes remains open (F-1472).
   A separate test prepared every retained character together with one
   stack allocator and separate totals per character. Eight authored
   batches passed and ten failed as a unit. After the source file was
   removed, a preserved store reproduced the initial slots, totals and
   stack IDs with the same external recipe and bindings (F-1474).
   On 33 authored cases, the plain inventory methods accepted three.
   Keeping a reference to each stack’s saved item allowed ten to pass,
   including cases with multiple properties, named stats or alterations.
   Direct and preserved reads agreed. In three separate batches near the
   memory limit, the bags fit but the extra lookup did not. The test
   established no item effects or persistence of edits (F-1476).
   A private read-only test checked generation 3 of both historical
   3.0.39 Olympus store copies (F-1464). In each store, retaining stack
   state raised the number of character items passing the item checks
   from 36 to 79 of 234. The 155 failures affected all seven characters.
   Selector 13 on 47 items pointed to 47 distinct occupied positions in
   the saved container list. All 47 items failed. For 20, the reference
   was the only failing check. The other 27 were among 118 failed items
   with properties at both low-byte indices 0 and 1. The 79 are an upper
   bound before checking layout, row and inventory bindings, recipe,
   eligibility and batch limits (F-1478).
   In a separate read-only test, each of those 118 items per store had
   explicit indices 0 and 1 in that order, both with explicit zero values.
   Neither store had a retained character with a saved inventory ID of
   zero. The pairs therefore matched no inventory and slot on the same
   character (F-1479).
   A read-only native test checked generation 3 of the same two stores
   against the installed row catalog for build 27305548. In each store,
   the native lookup matched 227 of 234 character items exactly and
   seven only after ASCII case folding. Five of those seven were among
   the 79 that passed the checks with saved stack state (F-1478).
   All 98 container inventory names and all 63 contained items matched
   exactly. A row match does not bind the saved spelling to a native
   item. Unmapped content was the sole blocker in both whole-save
   plans (F-1481).
   These tests did not convert items, establish what the fields mean
   in play or show that both stores contain the same items. They
   covered no 3.1.0 saves.
   In 29 authored cases, six batches passed and 23 failed when binding
   character stacks to ordered catalog rows. Two stacks shared a row and
   kept their original spellings and quantities when the names differed
   only in ASCII case. A binding to a later exact match failed. Direct
   and preserved reads agreed (F-1482).
   In an authored loopback test, a missing, zero or negative actor ID
   prevented a returning character from receiving its saved ID. A zero
   ID on the first matching record also hid a later positive ID. The
   planner now blocks those saves and still allows repeated positive
   IDs (N-081, F-1455).
   In an authored test, native restore kept a four-item stack at inventory
   ID 2 and skipped it at −1 and 65,536. The planner now blocks populated
   character inventories with IDs outside the native table bounds.
   With the installed build 27305548 catalog, ID 25 passed and 26 failed.
   In a separate authored loopback test, ID 0 existed in the table but
   the pawn lacked that inventory. The peer received no update for ID 0
   even when it received one for ID 1. The server recorded no inventory
   gap in either case (N-082, F-1456).
   In six authored loopback cases, the returning pawn now receives no
   inventory update when a populated inventory or item row cannot be
   matched. Each case previously sent a partial update. The server now
   counts one gap. Separate checks confirmed that derived stats and
   dependent vitals were withheld. The peer received independent
   fields and the server counted one modifier sent (N-083, F-1457).
   In a loopback test the server withheld inventory and derived stats
   for nine of 15 authored character inventories. The planner previously
   accepted all 15 saves. It now blocks those nine and accepts the six
   for which the server sent both updates.
   The failures involved living slots, indexed stats or dynamic property
   indices whose low byte exceeded 13 (N-085, F-1459).
   On another authored character the planner flagged an unreadable inventory
   and an unreadable modifier list independently. A separate unsigned link
   to an occupied position blocked inventory readback and still counted
   as one unknown item (N-068, F-1440).
   On an authored C026 character, a flat list and a matching quest row
   could not satisfy a saved modifier reference. The dry run and refused
   write reported both occurrences at recorder index 1. The ordered
   modifier table resolved both. Modifier effects remain unverified
   (N-069, F-1441).
   On an authored C016 input, the dry run and refused write reported two
   container names covered only by a flat catalog. The ordered inventory
   table resolved both. A separate fixture accepted row 255 and rejected
   row 256, a case mismatch and a match in an unrelated table (N-062, F-1432).
   In a separate authored pair, native restore skipped both containers
   when either inventory name was missing, even on the empty container.
   With both names present it restored both inventories and the stack of
   four. The planner now blocks each missing name while retaining both
   occupied positions and the character link in its report (N-073, F-1445).
   On 49 authored saves, direct and preserved reads agreed on character
   item links. Preparation accepted 14 saves and rejected 35. A sparse manager
   stored position 9 before position 0. Both resolved to their original
   entries. An omitted selector and an explicit no-link value stayed
   distinct. Live inventory attachment and ownership remain open (F-1477).
   A native test checked initial character stacks and saved container
   references on 27 authored saves. Seven batches passed with 21 stacks
   and nine saved targets. Ten failed link preparation and ten failed
   stack preparation. Direct and preserved reads agreed. The contents of
   a populated target stayed outside the character totals (F-1480).
   On an authored save, a flat item declaration left two slot items
   unmapped. The dry run and refused write reported both at their recorder
   indices. A case variant in the ordered item table resolved only the
   character slot. A later exact match also resolved the container slot.
   In a separate fixture both paths accepted row 65,535. Placement and
   full restoration remain open (N-070, F-1442).
   On an authored save, native character restore skipped a nameless
   four-item stack and container mapping failed on another. Supplying
   matching names restored both stacks. The planner now blocks both
   omissions at their source recorder indices without inventing row
   references. An empty slot list remains valid (N-072, F-1444).
   On an authored C016 manager, the planner and native reader agreed
   on a valid container and rejected a mistyped tick flag, an unsigned
   dynamic item value and both errors together. In a separate case with
   three containers, the planner reported each error once for the manager
   and counted all six data row references (N-071, F-1443).
   On two authored three-slot inventories, native restore accepted slot
   zero in both containers. A collision within one container or a location
   outside its capacity caused restore to skip the whole manager. Planning
   now blocks collisions and locations outside 0 through 1,023. It still
   accepted slots 3 and 1,023 in this example because the row catalog
   cannot establish each inventory’s capacity (N-074, F-1446).
   The planner previously accepted all 19 authored C016 inputs
   even though native mapping skipped 13 managers. For example, an
   omitted item owner ID decoded as zero and prevented both inventories
   from loading. Planning now blocks the same 13 cases and accepts the
   six that mapped. Each refusal still counted two occupied positions
   and four item and inventory name references (N-084, F-1458).
   The planner now reports each distinct unsupported item field once
   per character or container manager. On authored input with one manager
   and 1,025 characters, the dry run and refused write reported the same
   4,096 issues and counted ten omitted entries. Both retained the full
   blocker counts. The source stayed unchanged and no destination appeared
   (N-092, F-1500).
   With explicit starting capacities and ordered rows, native container
   preparation accepted eight of 45 authored cases and rejected 37.
   Direct and preserved reads agreed. A separate disk test recovered
   two managers that used position 0 independently. The first kept
   position 9 before position 0 in saved order. Live attachment and
   ownership remain open (F-1483).
   In 28 authored cases that combined character and container checks,
   nine batches passed. Seven failed on links, two on containers and
   ten on character stacks. Direct and preserved reads agreed. In a
   disk test, the same spelling selected the first character row by
   ASCII case folding and a later container row by exact match. Mixing
   original and reopened inputs failed even with identical bytes (F-1484).
   With explicit native layouts and quantity rules, six of 34 authored
   container batches passed slot preparation. The other 28 failed.
   Direct and preserved reads agreed. A disk test kept separate totals
   of 4, 0 and 9 for one item across three containers in two managers.
   Native V1 supports up to 256 slots. Larger containers remained
   readable but failed conversion. Live attachment, weight and ownership
   remain open (F-1485).
   The read-only inventory replay matched direct and preserved reads on
   44 authored batches. Ten passed and 34 failed. With 1,024 item
   definitions on each side, 650 characters and 650 containers passed
   separately but exceeded the shared allocation limit together. After
   source removal, a mistyped controller assignment blocked replay and
   the store stayed unchanged (F-1486). The receipt covers initial slots
   and links. On a synthetic prospect, a separate offline checkpoint
   reproduced the receipt for three character stacks and one container
   stack without access to the original store, catalog or replay file.
   All eleven simulated sync errors withheld the receipt. Only the final
   parent directory error left a visible checkpoint, which reopened with
   the expected contents (F-1491). Two further offline checkpoints moved a
   linked character stack and then a stack inside its container. Both
   projections matched the expected slots and links. The last checkpoint
   reopened without its parents. Inspection accepted 256 moves and refused
   257 (F-1495).
   In an authored test, strict replay refused unresolved character item
   associations. With preservation enabled, the checkpoint kept the
   source sidecar byte for byte. It reported two unresolved pairs and one
   container link after the inputs were removed. Both a character move
   and a container move failed without changing the checkpoint (F-1498).
   The meaning of the pairs in the historical stores remains open (F-1479).
   In each historical 3.0.39 Olympus store copy, resolving container
   links raised the number of character items passing the individual
   checks from 79 to 99 of 234. Preserving unresolved pairs raised it
   to 213. All 21 remaining items had both a GUID and an owner lookup
   value other than −1. Separately, 49 of 63 container items passed.
   Of the 14 refused items, 13 had one explicit property at index 0
   immediately followed by one at index 1. Both values were zero.
   Removing only those adjacent entries from temporary item copies
   raised the pass count to 61. The two remaining items had explicit
   zero quantities. One also had the pair. The meaning of these fields
   remains open (F-1520).
   Those counts cover individual quantity and metadata checks (F-1518).
   A later native test used the installed build 27305548 row identities
   and a test recipe derived separately from each historical copy.
   In each copy, enabling both character preservation options placed
   all 234 native stacks for seven characters in their saved slots
   with the original quantities and no overflow. A separate lookup by
   stack ID returned each saved item with its metadata. All 47 links
   reached the original container positions. Each copy had 118 unresolved
   pairs and 21 items with owner fields. Strict preparation and each
   option alone refused the batch. Each recipe allowed only the rows
   seen in each slot. Gameplay recipe bindings, capacity and eligibility
   remain open.
   The test checked container records without converting their contents
   to native stacks (F-1522).
   A follow-up test reopened both historical stores and tried to place
   container contents using layouts based on observed slots and rows.
   Each item required a positive saved quantity. Native stack placement
   rejected each full batch of 98 positions under strict rules and again
   with opaque pairs preserved. Testing each position separately in each
   copy gave 94 passing positions and 49 stacks under strict rules, or
   96 passing positions and 61 stacks with pairs preserved. Passing
   positions included empty containers. The two remaining positions each
   held only one item with a zero quantity. One was linked from a character
   and one was unlinked. The test published no partial inventory (F-1524).
   In a separate authored test, offline replay preserved an explicit
   character item GUID and owner lookup together. After removing the
   inputs, the private reader recovered both fields and the container
   link. The receipt reported only a count for unresolved owners.
   Replay refused character and container moves, including a rehashed
   container move. Ownership remains unresolved (F-1519).
   With a separate option for container items, an authored checkpoint
   retained the exact association pairs in a linked container and an
   unlinked one. The receipt counted both separately from one affected
   character item. Replay refused zero quantities and blocked all moves
   while container associations remained unresolved (F-1521).
   In an authored preview, a zero count and an over-limit count each
   produced a quantity issue identifying the container manager recorder.
   The preview withheld both details when an item binding was missing
   or the request supplied an expected digest. With 4,098 invalid items
   across three managers it reported 4,096 and counted two omitted.
   The source stayed unchanged (F-1523).
   An opt-in offline checkpoint kept a container item with an explicit
   zero quantity in its saved slot without granting units or a stack ID.
   The private reader recovered both saved items. Moves and both assigned
   readers refused the checkpoint (F-1525).
   A native test then published one offline inventory checkpoint for each
   historical 3.0.39 Olympus copy under synthetic recipes. Strict preview
   failed, as did each trial with one of the four preservation options
   disabled. With all four enabled, each checkpoint recorded 234 character
   stacks, 47 links and 61 container stacks. All 63 saved container items
   matched in order, including their locations and metadata. A fresh
   process without the source store or installation verified each receipt
   and counted all 63 items, including both zero quantities. Gameplay
   rules, ownership and current-release save compatibility remain open
   (F-1526).
   The offline reader now returns saved character inventories, checked
   links and container contents together after verifying the checkpoint.
   An authored test recovered the original slots and counts after moves
   and splits. A rehashed edit to projected food failed verification
   before the reader returned any records (F-1528).
   For each historical Olympus checkpoint, the reader matched all 42
   inventory arrays, including ten empty ones, against the corresponding
   source store. It also matched the links and all 63 saved container
   items. Without the source store, a fresh process reproduced the
   receipt and counts for each copy (F-1529).
   In an offline checkpoint, a linked stack moved between two saved
   inventories of one assigned player. After a second move inside the
   container, both stacks reopened in their new slots with their original
   IDs and saved properties. Replay refused a history that named the
   other player (F-1505).
   In a further offline test, the linked stack transferred to a second
   assigned player. After the parent checkpoints were removed, the
   recipient held both character stacks. The sender held neither. The link
   still led to the edited container. Removing the recipient from the
   history and recalculating the digest failed inspection (F-1510).
   The offline reader can now check each assigned player's item counts
   against the original quantities and transfers. In an authored test,
   returning the stack restored both players' original quantities. Each
   still had four ore sent and four received. Moves inside a character's
   bags and a linked container contributed nothing to those totals (F-1512).
   In an offline test, one assigned player sent two units from a plain
   stack of three. The recipient returned one from the new stack.
   After the parent checkpoints were removed, all three parts reopened
   with one unit each and referred to the same original item. For
   each player, the initial quantity plus receipts minus transfers
   out matched the final quantity (F-1514).
   Two characters had identical ore in the same numbered slot. After
   transfers and repeated splits, the offline reader traced each part
   to its original stack, character recorder and position in the saved
   inventory and slot arrays without the parent checkpoints (F-1516).
   Splitting items with additional state, live ownership and playable
   import remain open.
   In an authored test using the 3.0.32 profile, a nonpositive or repeated
   quest actor ID caused native restore to skip all three quests and their
   manager. Planning now requires a unique positive integer ID for each
   retained, typed C019 actor (N-075, F-1449).
   In the same historical test profile, a missing initial quest target
   or a case difference in its class also caused the whole batch to be
   skipped. Planning now checks that a retained manager is unique and
   readable. With saved quests and unambiguous IDs, it checks the initial
   link and any supplied class (N-076, F-1450).
   In an authored loopback test with no saved quests and no quest table,
   the manager packet kept its persistent actor references and omitted the
   stale initial quest link. The decoded save kept the ID (N-077, F-1451).
   In the historical 3.0.32 fixture, eight child link errors each caused
   native stitching to skip three quests and their manager. Planning now
   checks readable child records and positive IDs. With unique, complete
   actor IDs it checks targets, classes, conflicting claims and cycles
   (N-078, F-1452).
   In that fixture, mistyped quest variables or relevant records failed
   decoding. Inherited modifiers, nonidentity rotation or nonunit scale
   each caused the entire batch to be skipped. Planning now checks these
   constraints and counts each affected actor once (N-079, F-1453).
   In the same historical fixture, omitting a quest name, its actor class
   or the manager’s faction mission name skipped three quests and their
   manager. Planning now requires those names. A literal `None` row name
   resolved when its table contained that row. The catalog cannot verify
   the pairing of a quest row with its class (N-080, F-1454).
   Quest restoration on 3.1.3 remains unverified.
   Native schema-3 and schema-10 publication refused authored inputs that
   would be consumed by snapshot cleanup and preserved their bytes. With
   matching bytes behind a sidecar symlink, schema 3 published its own
   regular file and reopened generation one (N-046, F-1392).
   On authored Linux fixtures, the inert, owner and scalar-owner commands
   accepted dry runs and refused publication when an explicit declaration
   resolved to the managed manifest. Source bytes and destination entries
   stayed intact. All 61 tests passed across seven native CLI targets.
   The native generation-name check constructed the expected lookup number
   with an intervening Unicode character in the authored unit test. The
   filesystem did not support case folding (F-1394, F-1396).
   On the mixed authored sparse save, the import dry run linked source
   recorders 0 and 2 to native placement IDs 3 and 1. It withheld recorder 3
   because its policy was unsupported. In the all-eligible variant, recorder 3
   linked to placement 2. A repeat at recorder 4 linked to placement 3.
   Conflicting identities and a wrong placement class withheld the
   affected links. A stale catalog yielded no links. The archived executable
   at `f63d5cd0` ran without native target files and recorded format-2
   coverage and write refusal (M-2029, M-2030). At `b4225689`, 117 focused
   tests passed. Eight offline CLI runs used the sealed release executable
   and authored inputs. The dry run without target files matched the archived
   coverage report. The CLI refused publication and preserved the destination
   (M-2033 to M-2038, F-1408).
   A payload-pinned map declaration let the normal importer prepare two
   authored inert C001 owners in memory. Source ordinals 1 and 3 matched
   placement IDs 2 and 1. The importer reported the unsupported direct-state
   class at its original ordinal and kept the blocking transform field visible
   at the 4,096-issue limit. The write command preserved the destination
   (F-1409, N-048).
   After removal of the source files, three authored stores reproduced
   the original plans except for the unavailable envelope inspection.
   One prepared the same two inert placements. The others again rejected
   a stale payload digest and an invalid rotation. Each retained its
   original sidecar and manifest (F-1469).
   On an authored store, the CLI reproduced the file plan with an
   installed catalog fixture after the source file was removed. It
   reported the current generation, schema and tick in place of envelope
   inspection. With a damaged current generation, planning failed without
   opening the previous one. Ordinary recovery still opened it (F-1473).
   On an authored fixture with 16,384 recorders, the streaming reader
   and full tree decoder reproduced the same 16,087,693 bytes. Over
   five fresh processes per reader after warm-up, median peak memory
   was 38,048 KiB for streaming and 135,432 KiB for tree decoding.
   This measured the debug readers only (F-1471). Server performance
   remains unqualified.
   On authored inputs, the inert planner now reports unsupported retained
   classes even after a duplicate owner or missing catalog blocks preparation.
   The dry run counted all 4,097 unsupported records with 4,096 details and
   one omission (N-053, F-1413).
   On an authored input with a dropped recorder, the native placement check
   reported both the invalid object name and the zero GUID at source ordinal 1.
   The dry run counted one unresolved recorder. The write refusal returned
   the same issues (N-056, F-1416).
   With 4,096 dropped records before the same invalid actor, the ordinary
   placement plan now reports both fields at ordinal 4,096. The dry run
   and refused write kept 4,094 notices and counted two omissions
   (N-058, F-1418).
   On an authored actor at ordinal 1, the planner identified all three
   unsupported decisions together (resolution policy, skipped default
   resolution and required stitching). It counted one unresolved recorder,
   withheld the link and returned identical issues on dry run and write
   refusal (N-060, F-1430).
   A private offline native test checked owner identities in the historical
   Olympus pair from F-1388 (3.0.39). Of 2,626 retained actor recorders in
   the supplied save and 2,625 in its build 27051353 resave, 162 in each
   had a zero GUID and four more had disputed GUIDs. Of the rest, owner
   policy, skipped default resolution or required stitching excluded
   1,767 and 1,766 respectively. In each save, 693 actors passed these
   checks with distinct owner identities. Two were C001 recorders.
   The test verified no native placements (F-1448).
   A later test declared synthetic placements for every complete actor
   identity in each preserved store. The native planner linked 693 actors
   per copy. Every linked domain ID matched the separately prepared test
   world. Changing one object name removed just that link. A stale catalog
   digest removed all links. In each copy, the seven controllers’ dropship
   spawn and ship IDs matched 14 distinct actors by GUID. None qualified
   for fixed placement under the planner’s resolution and stitching rules.
   The whole plan still blocked controller preparation (F-1531).
   In a separate test, the native lifecycle spawned 129 respawn-only
   actors from the historical Olympus copy and 127 from its resave in
   synthetic slots. Each batch included all 14 actors referenced by
   positive controller assignments. The test deliberately supplied a
   stale incarnation on the last request and verified that the whole
   batch failed. After correction, each synthetic world reopened under
   schema 7 with its expected bindings and its own source’s exact pose
   bits and preserved payload. An exact retry left each snapshot unchanged.
   The test used one synthetic class and established no gameplay roles
   or coordinate mapping (F-1534).
   All-or-nothing import still needs overrides, source-backed owner and subclass bindings, and
   coordinates. Publication stays closed (F-660). See the
   [procedures](runbooks/authored-worlds.md) and costs F-926.
3. Player state F-668/F-643; build ambiguity/time window F-635/F-896/F-685/F-878. Writer unconfirmed after host search (U-040). Authored coverage: checkpoints F-1172, leave F-1188, survival F-1183, bags/Use recovery and transfers F-1200, owner bag projection F-1202, saved location and its restore F-1206/F-1207, and REL-3.0.38 initialization, inventory, modifier and history restoration F-1314 ([operations](runbooks/authored-survival.md)). On REL-3.0.39, native shutdown and loopback rejoin preserve one player’s ID, checkpoint revision, depleted vitals and accepted location; a distinct move persists after correction (F-1336). An authored owner acknowledged a changed bag before shutdown. After the authored pak was projected to an identity catalog and removed, the server reopened the saved inventory from that catalog. The returning owner received the saved counts and weight before its own player record, which it acknowledged (F-1339, F-1352). Two authored accounts using the same character slot recovered their distinct checkpoints and bags when a fresh native registry reattached them in reverse order after a save-worker commit (F-1383). Two separate offline native server processes preserved both accounts across an intervening inventory edit. The second boot selected the edited generation even though the previous generation had the same tick (F-1387). In authored inventory schemas 15 and 16, an active player stayed connected when an unrelated incomplete entity prevented world capture. Removing that entity restored the prior snapshot (N-044, F-1390). In an authored 3.0.39 rehearsal, a player sent a final move with an orderly close. After the world reopened, the returning peer applied the correction to that saved position (F-1398). With the native world paused after its last player disconnected, the snapshot writer committed that player’s final position before the next periodic autosave. Reopening without a shutdown save restored the position (F-1399). The authored retransmission case saved the final move once, and the writer test verified a five-second delay for close-triggered retries after a storage failure (F-1400).
   An authored orderly close in inventory schemas 15 and 16 detached the
   player immediately when an unrelated entity lacked its position. After
   two refusals and repair, the paused server committed one location update.
   Reopening without a shutdown save recovered the final position and the
   unchanged bag. The returning peer applied the correction (N-054, F-1414).
   On REL-3.1.0 the authored host passed catalog-only preflight with both
   ports occupied. After shutdown and restart a returning player recovered
   depleted vitals and location, applied one correction and saved a later
   move. An acknowledged bag edit survived both restart paths, including
   the one with the authored package removed (F-1423).
   When a test held the loopback port after shutdown, the restart
   rehearsal failed to bind. With up to two retries, the second app
   reopened the same store on another port and the returning peer
   recovered its checkpoint. Only the test harness retries this way
   (N-097, F-1513).
   With only the installed 27305548 row catalog and receipt as official
   inputs, an authored schema 14 loopback peer entered with 431 health.
   After normal shutdown the second native app restored the same player ID,
   depleted food and water and saved position at revision 6. After one
   correction a later move persisted at revision 38. Generation 3 reopened
   without fallback. Both apps ran in one library test process with test
   authentication and a synthetic spawn. A private test patch adapted the
   setup and assertions for the map and prospect selected on 3.0.39
   (F-1427, F-1429).
   A separate schema 15 test used the map and prospect selected on 3.0.39
   and only the installed 27305548 receipt and catalog as official inputs.
   The test selected item and query identities by row position and used
   an authored recipe and weights. It invoked Use directly on the server.
   The loopback peer acknowledged one update as the stack fell
   from three to two and the bag weight from 22 to 17. On rejoin the owner
   received the saved counts and weight before its player record and
   acknowledged that record. Both apps saved the same edited inventory on
   shutdown, first in generation 1 and then in generation 2. A private test
   patch ran both apps in one process with test authentication and synthetic
   placement (F-1427, F-1433).
   After damage to generation 2, both offline player inventory commands
   reported fallback to the previous snapshot. The schema 15 dry run left the
   store unchanged. The schema 16 transfer published generation 3, which
   reopened without fallback and matched a single transfer from generation 1
   (N-064, F-1436).
   In an authored test, two characters with the same saved identity supplied
   vitals for separate schema 14 checkpoints. The fixture assigned distinct
   account keys and positions. After reopening, only the active player
   consumed food. Both IDs and the updated checkpoints survived a second
   save and reopen in reverse reservation order. The preserved store stayed
   byte-identical. Real account binding remains open (F-1494).
   Offline checkpoint preparation now requires the preserved section digest
   and one explicit key and baseline per retained character in source order.
   A wrong slot, repeated key or mismatched assignment refused the batch.
   In an authored schema 14 test, IDs followed source order and survived
   two reopens. The next reservation received ID 3 (F-1497). The caller
   must still establish ownership, placement and gameplay bounds. The
   standalone player snapshot does not store the assignment history.
   In an authored fixture, two offline native server processes reopened
   a schema 14 store seeded directly from those assignments. On restart
   the IDs and positions stayed fixed. Between runs, one direct update
   changed only the active player's food and revision. A separate run
   with a mismatched map left generation 3 unchanged. The original
   configuration then reopened it and saved generation 4 (F-1511).
   After the test damaged generation 4, the next offline process
   reported recovery from generation 3. It saved generation 5 at
   tick 6 with both players and the food edit intact. In a separate
   run with both retained generations damaged,
   startup failed and left all four top-level files unchanged (F-1515).
   In an authored test, three characters sharing a saved identity had
   different native keys. Their player IDs and keys retrieved the correct
   bags despite different recorder, key and reservation orders. One bag
   stayed empty. The others retained their stack IDs and individual totals.
   In a separate run, the same lookups worked after the player records
   reopened in schema 14. The bags still came from the prepared source.
   That lookup still needed the prepared bags (F-1499).
   A separate offline checkpoint now keeps the assignments, player
   snapshot and bags together. After a linked stack moved, an authored
   test removed the inputs and parent checkpoint. Both players reopened
   with the expected vitals and the stack in its new slot. Editing a food
   value and recomputing the outer digest failed replay. A fractional
   location that had drifted by one binary64 step survived both the move
   and a separate player generation reload exactly (N-093, F-1501).
   After a second move inside the linked container, the offline reader
   recovered both players' bags without the original inputs or either
   parent checkpoint. Both moved stacks kept their counts and distinct
   saved properties. The reader exposed their new slots separately from
   their original locations. A rehashed food edit failed before the
   reader called the consumer (F-1503, authored inputs).
   When the caller establishes a common coordinate frame, offline replay
   can use saved positions for all assigned characters. In an authored
   test, both positions reopened exactly after the inputs were removed.
   A missing position refused the batch without publishing a checkpoint.
   The default still uses baseline positions (F-1507).
   Direct player preparation supports the same choice. In an authored
   offline test, both saved positions survived two native server restarts
   and recovery after damage to the newest generation. Each component
   matched the widened saved value bit for bit (F-1517).
   In each historical 3.0.39 Olympus copy, all seven characters exceeded
   the native fresh limits of 100 for health, oxygen, water and food.
   The whole batch failed with either baseline or saved positions. Both
   choices passed with the diagnostic ceiling of 10,000,000 for each vital.
   At that ceiling, the test wrote a player-only schema 14 store per copy
   using synthetic keys and the saved positions in a test coordinate frame.
   After three offline server ticks without the source store, generation 2
   reproduced the prepared player snapshot byte for byte on serialization.
   Gameplay limits and real-world placement remain unverified (F-1527).
   Combining those assignments with the inventory rules from F-1526
   produced 28 field errors per copy at the default limits, one for each
   vital on each character. At the diagnostic ceiling, the checkpoint
   reproduced the inventory stream and appended a player frame matching
   the serialized F-1527 snapshot byte for byte. A fresh process verified
   each receipt without the source store or installation. Both assigned
   readers refused access because the two zero-quantity items had no
   native stacks (F-1530).
   On a failed preview with two assigned characters, the CLI identified
   seven field errors by original recorder index. It reported explicitly saved
   zero health and omitted inherited zero health. An authored batch of
   683 characters reached the 4,096 issue limit with two more counted
   as omitted (N-096, F-1509).
   In an offline rehearsal, two authored characters started with equal
   quantities in different slots. After a split transfer, both characters
   and their bags reopened together in a native schema 16 store. The
   characters activated in reverse order. The recipient consumed one
   transferred item and the next generation retained the edited stacks
   and transfer totals (F-1588, N-114).
   Using the offline server configuration, the same rehearsal staged
   both players, their bags and an authored cart together. Two separate
   server processes reopened the store before and after the inventory
   edit without the replay directory (F-1592). A mismatched food limit
   stopped staging and identified the player and field (F-1593).
   In memory, two assigned bags retained different starting quantities
   after a split transfer. Schema 16 still refused to store those bags
   (F-1599). In an offline schema 17 rehearsal, two characters started
   with eight and seven units of ore. The first sent two to the second.
   After restart and reverse activation, the second consumed one unit
   and sent three back. A second restart restored nine and five units
   respectively and retained both starting counts (F-1606).
   The caller supplied the keys and baselines. Live import remains open.
   Verify ownership, linked contents and all retained fields through
   continued play after restart on supported saves (CP-039).
   Stock-client qualification remains open.
4. Network bounds F-841/F-975/F-1015/F-1016; restore F-973/F-978 to F-993/F-1054 to F-1056/F-1063/F-1064/F-1066; ticks F-995 to F-1000. Entry F-1185; failed leave F-1186. F-1197 conditional leave codec retains inherited-layout/old-trace limits. F-1188 adds default-off private leave/restart checks; client proof remains open. F-1265 compares both entry paths through the first record ACK. Authored REL-3.0.38 food consumption is qualified by F-1311. The leave codec is bound for 3.1.2 (F-1743) and carried to REL-3.1.3 (F-1762). F-1280 covers 3.0.37 only; Begin limit F-1209; membership F-1171. F-1177 active; preserved-world hosting refuses; U-069/U-070/U-076 open.
5. Replication replay/scheduling F-762/F-761, lifecycle/costs F-938/F-952. Authored speed stats accompany stock-client locomotion F-1185; authoritative motion/physics, collision, audio and stat UI remain unqualified (U-025/U-080). Corrections: layout F-1204, codec F-1205. REL-3.0.38 authored spawn placement reaches both controller and pawn opens, with invalid points refused before admission (F-1316). The authored checkpoint path persists an accepted location, withholds pre-correction moves, applies one correction and accepts a later replacement (F-1318). An authored pawn-channel field reaches the production receive path and its bounded diagnostic metadata survives client close and server shutdown (F-1319). These findings cover native placement, checkpoint and parser accounting. Inventory-action field semantics and stock-client behavior remain open. Protocol: REF-001; [configuration](runbooks/native-server.md#network-sessions-experimental).
   On REL-3.1.0, an authored report 1 ms before the relocation deadline
   applied. The same position at the deadline previously overwrote the
   checkpoint. It now receives no acknowledgement and leaves the checkpoint
   intact. After a late reply, schemas 14, 15 and 16 reopened with the
   original revision and position (N-059, F-1424).
   Authoritative movement now shares one 500 cm jitter allowance across
   reports. In a scripted two-player rehearsal, the server acknowledged
   the last of three reports in a packet but refused its position. Both
   before and after restart, the previous position governed cart reach
   and was saved at shutdown (N-116, F-1591). Checkpoint saving and
   remote player updates each enforced the same limit independently
   of the movement bridge (N-118, F-1594). Pawn collision and stock-client
   movement remain unverified.
6. Reliability F-1029/F-1030/F-872/F-873/F-875/F-833/F-932/M-1055/F-877. REL-3.0.38 authored durability covers corrupt-generation recovery F-1302, worker-termination recovery F-1303, SIGKILL recovery F-1304, and 24 alternating termination cycles across a 10,000-entity campaign F-1306. Matched-tick synthetic runs add native evidence F-1305. The first paced 72-hour synthetic hold failed its zero-miss target with six misses. It verified the final snapshot and met the numeric tick targets. Retained RSS grew 1.78%, below the 5% bound, with an unexplained upward trend of 6.04 KiB/hour (F-1326). The three-run heavy stability gate, physical power loss U-035, and matched ICARUS performance proof F-871 remain open.
   In an authored native recovery test, a transient missing position left the
   active peer and published manifest intact. The next periodic save committed
   after the fault cleared, and the new generation reopened. A pending leave
   retained its original deadline through the refusal (F-1410, N-049).
   After an authored schema-7 world reopened, an owner restore retry
   accepted two changes to the in-memory completion with the original
   request digest. One removed a spawn outcome and the other changed
   its policy. The retry now rejects both. Reversing the original command
   order still returns the unchanged world (N-098, F-1536).
   In an authored schema 14 test, the writer committed a fractional
   player position that the private leave verifier rejected. Correcting
   the retained generation read exposed the same mismatch in the sealed
   exit files. Both reads now use the store's coordinate decoder. After
   pruning and reopening in the same process, the returning reservation
   matched all three coordinate bit patterns, including signed zero
   (N-094, F-1504). A stock-client return remains unverified.
   On REL-3.1.0, after SIGKILL following a save commit, the offline native
   store reopened a generation newer than its seed and recovered the same
   authored player checkpoint without fallback (F-1423).
   In one offline schema 14 case, the only official inputs to an isolated
   native release build were the installed 27305548 row catalog and receipt.
   After SIGKILL, the store reopened generation 2 at tick 30. A fresh process
   committed generation 5 at tick 90 during normal shutdown. Both reads
   selected the latest generation and matched the full player snapshot after
   growth row rebinding for two authored accounts sharing a character slot.
   A stale receipt on a separate copy failed the build check. All six file
   names and hashes on that copy matched before and after the refused start
   (F-1428).
   In a separate offline test, the release CLI from `c0bd9493` (F-1428)
   opened a copy of the full schema 15 generation 2 save from the later
   `1e052c9f` rehearsal (F-1433). With the installed 27305548 catalog and
   receipt, it committed generation 3 at tick 59 before SIGKILL. A fresh
   process resumed there without fallback and shut down at tick 119.
   The test made no new inventory edits. The parsed snapshots in
   generations 3 through 5 matched generation 2 except for the tick
   (F-1434). On another copy, a failed manifest replacement left a complete
   generation 3 file at tick 29. Restart before retry preserved both units
   of the edited stack. After the fault cleared, one retry matched the
   successful control, and restart retained one unit (F-1488). With a
   simulated sync error after manifest replacement, an edit from generation
   2 and one from fallback both showed the same inventory revisions. Their
   manifests identified different previous generations (F-1489,
   [inventory recovery](runbooks/authored-survival.md#recover-an-uncertain-inventory-edit)).
   Physical power loss remains open (U-035).
7. REL-3.1.3 static profile F-1759 and F-1760, with controller leave (F-1743),
   interaction (F-1747) and wooden door (F-1748) continuity in F-1762. Previous profiles include
   F-1611 and F-1612 (3.1.2), F-1544 and F-1545 (3.1.1), F-1419 to
   F-1422 (3.1.0) and F-1328 to F-1332 (3.0.39). Qualify matched native entry before testing leave or rejoin. Offline authored captures yield two scoped walking positions (F-1365, F-1366), including after reuse of a closed pawn channel (F-1367). A scoped launcher check received one local game-port challenge on an authored active map and sent no request after another map had loaded (F-1371). Across twelve matched authored replays, the launcher withheld eight stale invitations and preserved both valid readiness signals after the map-lifetime check was added (F-1372). Both 3.0.39 readings now have a verified coordinate frame and natural ground on 3.1.1 (F-1546, F-1554), consistent with the owner's account (F-1542). A character stood at both spots on 3.0.39 and the packaged server objects there are unchanged (F-1553). The 3.1.2 comparison (F-1613) and 3.1.3 comparison (F-1761) confirmed the same 1,892 selected server inputs. Use the second as the native spawn for the matched trial, because no tested bounding box reaches it. Record the limits of F-1546, F-1553 to F-1555, F-1613 and F-1761 in its case. Matched native entry requires fresh connected-run authorization (F-1402, U-038). Prior 3.0.36 entry F-1185, failed leave F-1186; placement and properties/poses U-038/U-025. Visibility remains gated; the probe-switch run is not scheduled. [Gates](gates.md).

## Validation and release gates

Test protocol vectors and malformed, duplicate, reordered and fragmented inputs;
controlled-time schedules, deferred changes and obsolete jobs; gameplay
invariants; persistence migration, corruption and interrupted storage; actual
stock-client flows; original bug regressions, churn, pressure and long soaks.
Synthetic traffic never replaces interoperability proof. Differential tests
compare semantic results and require byte equality only for established wire
encodings. Benchmark small, representative and heavy worlds at 1/4/8 players,
five repetitions after warm-up, frozen resources and seeds, matched Linux/Proton
workloads; separate platform effects.

| Outcome | Release gate |
| --- | --- |
| Compatibility | All required scenarios pass for the declared build and content |
| Independence | Runs with original directories unavailable and no prohibited data |
| Save fidelity | Complete supported import, no silent loss, verified play/save/reload |
| Durability | No loss of acknowledged saves; valid abrupt-failure recovery |
| Recovery point | At most 60 seconds unsaved progress normally; overruns surfaced |
| Stability | Three independent 72-hour heavy runs without crashes, hangs or restarts |
| Cleanup | 1,000 join/leave cycles without retained sessions, entities or jobs |
| Memory | No sustained unexplained growth; below 5% retained growth after warm-up |
| Tick budget | p99 below 80% of interval; deadline misses below 0.1% |
| Improvement | 20% lower CPU and peak memory than the matched Proton baseline; no join/save latency regression |

These are targets, not results. Record explicit decisions before changing thresholds.

Ordinary CI runs authored fixtures, a release build and a headless smoke test;
authorized reference comparisons run in a private lab. Roll out experimental
builds, copied-world trials, then a limited pilot, with backup/restore and
rollback procedures. For each official update, preserve a baseline, compare
binaries and protocols, rerun affected scenarios and publish support status.
Unknown versions are not supported by assumption.
