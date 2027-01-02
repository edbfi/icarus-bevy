# Authored survival

Authored [players](../architecture.md#persistence), schemas 14–17.
Rules default absent; F-1183/F-1200 cover 14/15.

## Configuration and reopening

```toml
[network.player_consumption]
oxygen = 1
water = 1
food = 1

[network.authored_world.clock]
initial_minute = 480
seconds_per_day = 3600
tick_hz = 30
```

Integer need units/s: each 0..=10000000, ≥1 positive; clamp at zero.
`[network.player_depletion_damage]` requires consumption/checkpoints; integer
oxygen/water/food health rates share these bounds. Sum deltas for pre-batch empty
needs; clamp health at zero. Newly empty needs start next tick; prior Use
prevents replenished-need damage, never heals. No death/respawn/Use gate; maxima/placement/biome/growth/bags/allocators
unchanged. Private proof rejects damage.
Clock: minute 0..=1439, positive i32 seconds/day; server-matching `tick_hz` 1..=240.
Clock binds world input; rates/frequency bind declaration. Damage uses a distinct
domain; omission preserves legacy digests. Rule changes refuse reopen without
reset/migration. Release changes are provenance.

## Activation and time

Authenticated activated attachments and players who wait to leave;
pending/revoked/detached players incur nothing. Bounded pre-batch auth drain only detaches ineligible
epochs; later events wait for next cut.

Tick `t`: `floor((t+1)*r/hz) - floor(t*r/hz)` debit/damage. One atomic batch/revision
follows Gameplay, before Finish; unchanged currents use none.
Schemas 15–17 preflight the full generation at `t+1`. A step that changes only
players who wait to leave skips this check. Direct APIs retain current
tick. Overflow/failure refuses mutation. Projections follow Finish;
polling/pressure/NAKs never replay effects. Saved tick owns day/fractional phase;
no wall-time catch-up/extra accumulator. Offline ticks advance day, charging no
detached player. Restored sampling precedes Join/open/update; authored and legacy
monotonic clocks exclude each other.

Before fixed ticks, polling can use a newly freed send slot to carry the ACK
with already staged, changed pawn vitals for a current, non-leaving epoch
(F-1261). Bag-only revisions and new tick output follow the projection pass.

## Failed health

Owner/Fixed-timestep checks precede Time/polling/batches, even offline without a
clock. Failure stops admission, refuses Finish/capture/publication and fails
the runner; reinsertion cannot clear it. Diagnose before restart. Auth-backend
loss closes peers/detaches epochs before batches; committed state stays capturable
for shutdown.

## Checkpoint leave

F-1188: `request_leave` freezes active key/epoch/revision/location/vitals; no
survival/edits/reattachment. Limit: 64 operations, including detached/failed/durable
barriers; ≤60 monotonic seconds/attempt. During normal autosave, a domain entity
missing its position defers capture. A pending leave keeps its original cutoff
and deadline, and can request another save after five seconds. A periodic save
can complete it sooner. A leave whose deadline falls inside the backoff can
expire before another capture attempt (F-1410). Failed operator-initiated
leave attempts still need `retry_leave`; detached controller leaves retry
automatically (N-184), except under private leave proof. An old attempt
cannot complete a newer one. Worker loss is terminal; timeout never cancels or rolls
back I/O. Poll `leave_status`; `settle_leave` needs durability and original
detachment.

`network.authored_controller_leave` defaults false; needs qualified
codec/controller/checksum and checkpoints; declarations grant no dispatch.
The 3.1.3 profile is qualified for these messages (F-1743, F-1762).

What a player's request does (F-1763):

- **Quit (1), character select (2) and title screen (4)** freeze the player's
  record before the next fixed tick and save it. The server confirms the
  leave only once that exact save is on disk. If the player picks another of
  these destinations while waiting, the newest one counts. The save and its
  deadline stay the same.
- **Cancel** lets the player carry on from where they are. Hunger, thirst,
  oxygen and damage keep counting while they wait, so asking to leave does
  not pause them. A save that finishes afterwards is kept but no longer ends
  the session. They can ask again at once. A repeat within a second of the
  last attempt waits for that second to pass while they keep playing.
- **A failed save, or one that takes longer than 60 seconds,** also lets the
  player carry on and try again. The client is not told, so its menu may
  still show that it is saving until the player cancels or retries.
- **When the world cannot be saved at that moment,** for example because an
  object is still incomplete, the server tries again every five seconds until
  the 60 seconds are over (F-1410). The player can cancel at any time. After
  a cancel their hunger counts as an active player's again, and that still
  stops a server whose world is incomplete. If
  their last position could not be stored either, they are saved at the last
  saved one.
- **Leaving without saving** takes effect at once and cannot be cancelled. No
  extra save is made. The record stays as it was, and the next ordinary save
  includes it.
- **Leaving by dropship (3)** and any other value do nothing.

A confirmation that has been queued cannot be taken back. From then on, or
from the request when leaving without saving, the player is held still: no
moves, hunger, item changes or location saves. The session ends when the
client has received everything up to the confirmation. If that takes too
long, it ends about 60 seconds after the server sees the finished save, or 60
seconds after the request when leaving without saving.

If the connection drops while a save is still pending, the save finishes on
its own. If that save fails (storage failure or timeout), the server keeps
the player's frozen state (position, vitals and inventory) and blocks return
until a fresh save succeeds, retrying promptly after five seconds (or sooner
on any periodic, close or door save) without needing a restart (N-184). Once
durable, the player can return with that frozen state. If the save worker is
lost, the server stops. While the player remains attached to their own leave
cutoff, an operator request for them is refused.

Connection and epoch checks prevent a leave from reaching someone else after
a slot is reused. The receipt shows delivery only. No stock client has shown
that its menu then closes (U-038).

### Room in the snapshot

A snapshot can hold at most 64 MiB. In worlds with inventories (schemas 15 to
17) every live change must leave 4 KiB free: joining, location saves,
checkpoint edits, item actions, transfers, object moves and doors (N-183).
Hunger, damage, the tick and the player counter may use that room, so they can
no longer stop a full server.

In a world that is almost full:

- New and returning players cannot join, and changes are refused.
- A location save refused for lack of room is dropped for every player in
  that pass. A leaving player is saved at their last saved position. A player
  who closes the game loses the steps since then. Their other changes are
  still saved promptly.
- With `network.authored_controller_leave` on, the server refuses to start
  with less than 2,842 bytes free. That is the 4 KiB minus the most a running
  server can use up. Free some space with the offline inventory tools, or turn
  the setting off. With the setting off, the world starts, runs and saves, but
  joins and changes are still refused until 4 KiB are free.

A world that already used this room before the update can still outgrow the
limit, or fall below the start threshold later. Schema 14 has no such check. An oversized save is refused there, the
last good one stays, and the server keeps running.

## Saved locations

`network.checkpoint_saved_locations` (default false; needs player persistence
and `pawn_move_acks`; F-1206) writes the last accepted move location into the
checkpoint at the leave cut-off, every 10 s and at teardown. An authenticated,
joined player with an active checkpoint also gets a save when the server
receives an orderly reliable control close, even between those intervals.
An eligible close requests a snapshot even if a periodic checkpoint already
holds the position in memory. If a box would block the player's return
from the closing position, the snapshot keeps the previous position and
still saves their other changes (F-1719, F-1720). The writer runs while an empty
world is paused.
A queued orderly close waits for the missing reliable bunch. If the peer
goes idle first, the previous checkpoint remains in effect. A failed write
delays close-triggered retries for five seconds. Periodic saves, authored
leaves and shutdown retain their own schedules. The position is durable once
its snapshot commits (F-1398, F-1399, F-1400).

In inventory worlds, an entity missing its position can prevent a complete
snapshot at close. The player disconnects immediately. The server keeps the
eligible final position in memory and retries at the next 10-second location
pass or at teardown. Each failed pass counts as a refusal. A new reservation
for the same player cancels the pending edit, even if the reservation is
later cancelled. Recovery requires the original checkpoint to be unchanged
and the full snapshot to pass validation (N-054, F-1414).

Location saves require the pawn's position to descend from the stored one
(new checkpoint, pawn opened there, or relocation applied). Otherwise the stored
location is kept.

With shared object bounds, a position must also leave the player a way back.
With identity first, the opening packed from it must be clear. With an early
pawn and correction enabled, the whole 50 cm correction drop must be clear
and inside the world limit unless every spawn point matches the position.
The server keeps
the previous position if a check fails and counts the pass as refused.
It checks a deferred close again on each retry and drops the position
if a box now blocks it (F-1719, N-155). With an early pawn and correction
disabled, the server saves a position if either return method could restore it
or if it matches every spawn point. Moving an object cannot cover a
configured spawn point. Without configured points, a box over the default
opening does not stop these saves. With an early pawn nobody can enter
until it moves. With identity first it shuts out new players and anyone
offline who saved at that point, and a returning player can cause this
by moving a box there. To prevent both, configure spawn points before
creating the store.
Before changing `checkpoint_pawn_before_identity` or
`checkpoint_location_correction`, test returns on a copy. A position that
one method can restore may be blocked in the other (F-1717).

`network.checkpoint_location_correction` (default false; needs
`checkpoint_pawn_before_identity` and `pawn_move_acks`; F-1207) moves a
returning player's live pawn to the stored location plus 50 cm with a Falling
movement correction answering a client move. The server sends at most one
correction per second and stops after five attempts or 30 s. A valid move
within 300 cm of the target can apply the correction only before the deadline.
At timeout, the server withholds acknowledgement of the pending move and
preserves the stored location for the rest of the session (N-059, F-1424).
The frozen release waits at most 5 s. See the [counters](network-readiness.md)
`sessions.checkpoint_saved_locations` and `sessions.checkpoint_relocation`.
`--private-leave-proof` refuses both. On the 3.1.0 profile, the authored
loopback rehearsal reopens the committed player checkpoint after normal
shutdown. The returning pawn receives its saved vitals before the player
record, applies one location correction and persists a later move (F-1423).
F-1336 records the earlier 3.0.39 rehearsal.

### Recovering a blocked return

With shared object bounds, a pawn that opens after identity must clear
each box at its resolved position and at the single-precision position
decoded from the opening packet. The server checks before reservation
and on retry (N-138). Use the installed Bevy systems for a server
with declared bounds. A direct transport poll cannot check the live
layout. It refuses to open an early controller or a pawn. For a known
returning player, a refused pawn retry counts as a blocked return even
if the saved point is clear. The next registry update releases the
reservation (F-1658, N-148).
A new player's default opening gets the same check with or without a full
send queue (F-1649, N-140).
With an early pawn, correction and several distinct spawn points, a new
player is also refused if a box within 50 cm above their opening, or the
world height limit, would block a later return from another point (F-1721).
A refusal counts in `sessions.profile_players_failed`.
Only returning players also count in `sessions.checkpoint_returns_blocked`.
Choose clear configured spawn points before creating the store. A fixed
box over the default point can block all new players in this mode, and
the store pins the spawn list even when it is empty.

With an early pawn, the controller and pawn share an opening before
character selection. The server checks the live boxes before queuing
each actor, including on a retry after the send queue drains. If the
opening is blocked, the server drops the connection. The failure counts
in `sessions.profile_players_failed` (F-1656, N-147). This does not undo
the Join or recall a controller already queued. At reservation the
server checks the opening again, even for a returning player who might
stay there if a correction times out (F-1652, N-143).

When an early pawn needs a correction, the server also checks the entire
vertical line from the saved point at simulation precision to the raised
target before reservation. A bench touching either end or anywhere
between them blocks the return (F-1649, N-139, F-1650, N-141).
The server keeps the player's checkpoint intact.

An unavailable live layout can also prevent the server from establishing
clearance. Once a correction has been sent, the straight path from its
target to the reported landing must clear the boxes at both reported
and simulation precision, even within correction tolerance.
A blocked report counts toward `sessions.checkpoint_relocation.landings_blocked`
and `moves_held`. The player can report a clear landing while the
correction is still pending.

#### Testing a blocked default opening on a copy

With no configured points, a box at the origin can block
every early pawn. With identity first, the controller's position is
provisional. A returning player can still open at a clear saved point.
After a valid move, a living player within reach can help a Rust
host move a movable box away from the origin. The unoccupied origin
can be blocked again (F-1657). Only configured points stay clear between joins.

This trial requires an embedded Rust host and a peer that selects
the saved character before its pawn opens. A peer that waits for the
pawn before selecting cannot help. The in-memory rehearsal covers the
move only (F-1657). It cannot move a fixed box or help if nobody can
reach the obstruction from a clear saved position.

1. Stop the server and back up the store and configuration. Work on
   a separate copy. Keep persistence, the world, the spawn list,
   object declarations and bounds unchanged.
2. In `[network]`, enable `authoritative_movement` and `pawn_move_acks`.
   Disable `checkpoint_pawn_before_identity`,
   `checkpoint_location_correction` and `checkpoint_saved_locations`.
3. After the helper joins and takes an accepted step, have the host
   call [`move_shared_object`](#moving-a-shared-object) within reach.
   Leave the default, saved openings and correction paths clear.
   On this copy the server keeps only the saved openings of connected
   players clear, including the helper's. It does not check their
   correction drops or anyone who is offline.
4. Verify a successful save. Restart the copy with the original
   settings and check both new entry and returning players, including
   the helper. Keep the copy separate from the live store.

There is no supported way to apply this repair to the live store.
Moving the box on a copy leaves the original obstruction in place.
Do not promote the test copy. If the original remains blocked, test
an earlier verified backup and account for lost progress before rollback.

#### Testing a blocked saved position on a copy

The server refuses to save a walk that would block the player's return
(F-1719). A saved position can still be blocked if it predates this check,
if the return settings changed or if an object moved while the player was
disconnected or had not chosen a character. A moved object cannot stop
where it blocks a connected player's saved return (F-1721, N-156).
A fixed box can block every attempt to return, even after restart.
For a movable object,
a Rust host can call `move_shared_object` for another eligible player
within reach. There is no client command for this. To test temporary
access on a copy of the store, follow these steps. They do not work in a world
that has a [door](#placing-a-door) with a box, because such a door needs the
correction that step 2 turns off. Use a verified backup with a clear return
there, or have a helper on the test copy move the object while the correction
stays on.

1. Stop the server and back up the store and configuration. Keep the world,
   spawn list, object declarations and bounds unchanged. Use this procedure
   only when all possible configured spawns are clear and distinct from
   the saved position. Use a clear configured opening for recovery.
2. Keep player persistence enabled. In `[network]`, set `pawn_move_acks = true`,
   `checkpoint_pawn_before_identity = true`,
   `checkpoint_location_correction = false` and
   `checkpoint_saved_locations = false`. These settings affect everyone.
3. Restart on the copy. Check that the player enters at the configured
   opening and `sessions.checkpoint_locations_unapplied` increases.
   They can walk but cannot use that walk to move shared objects or replace
   the saved position. Vitals and other state can still change.
4. Stop the test server. Keep the test copy separate. Do not promote its
   changes to the live store. Keep the original backup. Restore the normal
   settings and verify the return on a fresh copy after the obstruction clears.
   Resume from the original store only once the same checks pass there.
   If a fixed obstruction persists or there is no suitable spawn, test an
   earlier verified backup with a clear return. Account for progress since
   that backup before any rollback.

## Moving a shared object

For a fresh player store, declare up to 32 public foundation objects in
increasing order of positive domain ID. This optional example uses invented
identities for scripted peers. It has no matching asset in a stock client.

```toml
[[network.shared_objects]]
id = 42
position_cm = [1060, -2000, 300]
archetype = "Default__WorkshopCart_C"
package = "/Authored/WorkshopCart"
checksum = 42
movable = true
```

Use whole centimetres within ±1,048,576 on each axis. The class name and
each part of the absolute package path accept ASCII letters, digits and
underscores. Supply a nonzero class checksum. Keep names short. The
initial export, including the map path and space for full-width network
IDs, must fit in one packet (N-109, F-1583). Use a package separate
from the map. Even offline startup checks the packet size and static
path identities against the map and release before creating the store
(F-1584, N-110). The server sends these objects to all joined peers,
so keep private state out of the declaration.
It does not wait for a level visibility report.

To check clearance between shared objects, add one box for every object,
in the same ID order. Omit `network.shared_object_bounds` to keep the
previous behaviour and store digest. For the cart above, this example
reserves 80 cm along X, 50 cm along Y and 60 cm along Z.

```toml
[[network.shared_object_bounds]]
id = 42
half_extents_cm = [40, 25, 30]
```

Each half extent is a positive whole number of centimetres. The box
stays aligned to the world axes and centred on the object. Keep the
entire box within the world bound. Even touching another box at an
edge or corner counts as a collision. Startup and capture check all
pairs. A server move checks the full straight path from the current
position to the destination. A blocked move leaves the object in place
(F-1596).

Keep each configured `network.spawn.points` location outside every box.
Both the resolved location and the single-precision location decoded
from the opening packet must clear the box. A point on a face counts
as blocked. With a [player body](#player-body-clearance), the whole body
must clear the box and its feet may rest on top. Startup, capture and
restart check the layout. A move
checks its destination against these points and may pass through an
unoccupied point on the way (F-1604, N-125). Separate checks cover
[connected players' saved returns](#moving-a-shared-object), the default
opening an early pawn uses, and [returning players](#recovering-a-blocked-return)
as they join.

Before upgrading a store that uses bounds, back it up and test startup
on a copy. If a saved object blocks a spawn point, keep the original
store and configuration intact. Changing the points or bounds breaks
the store binding. If only a saved position blocks the point, use the
previous build on a copy to move the object clear and save, then retry
startup. You can also test a copy of an earlier backup whose saved
objects leave all spawn points clear. Use the same configuration.
If the initial declaration itself blocks the point, keep using the
previous build. This build has no migration for that configuration.

These boxes apply only to declared shared objects. They do not model
terrain or client meshes, and they treat each player as a point unless
you [set a player body](#player-body-clearance). If a Rust host marks a separate object
as movable, the host checks its clearance (F-1597, N-120).

`run` seeds the objects when it creates a store. The player context
includes `network.shared_objects`, any `network.shared_object_bounds` and
any `network.player_body` in the `network.authored_world` digest. Keep
initial positions, movement permissions, bounds and the player body
unchanged across restarts.
If the world input differs, check `network.authored_world`,
`network.shared_objects` (including movement permissions),
`network.shared_object_bounds` and `network.player_body`. Restart and
offline staging name all four because they share one digest (F-1587, N-113, F-1598, N-121). A missing
object or a changed position on a fixed object stops startup. A movable
object reopens at its saved position. Omitting `network.shared_objects`
preserves the original world digest. Rust hosts that use no shared objects
can keep their own world bindings (F-1586, N-112).
Native catalog replication and preserved
prospects remain incompatible with player stores.

Rust hosts must use the same objects, bounds and player body for preparation, app
creation and installation (F-1585, N-111, F-1600, N-122). With bounds
enabled, set the spawn points before preparing the session. Preparation
pins the list, even when empty (F-1605, N-126). If you replace the lab
after preparing the app, enable player checkpoints and use the same
spawn points (F-1713, N-150). If you replace the whole session, keep
the object declarations, bounds and player body identical too. Either way keep the same
`checkpoint_pawn_before_identity` and `checkpoint_location_correction`
settings and, without configured spawn points, the same default spawn.
A lab prepared with bounds cannot be used on a host without them. Binding
checks these requirements before reserving a listener, and configured
installation checks them again. Do not change them on the installed lab
or insert a lab and its plugin into the app yourself
(F-1723, N-158). A changed box
height stopped startup before the backend callback, while an equivalent
replacement reached it (F-1714, N-151).

Use `network::install_configured` to check the live lab again against
the bounded world. The bare `network::install` cannot perform this check
and refuses the installation (F-1712, N-149).

Use `network::fresh_configured_snapshot` for fresh state. On load, call
`open_player_snapshot` before building the app. The stored digest alone
cannot tell the app which objects to check. Install the player registry and call
`PreparedSession::prepare_app` before binding. `network::install_configured`
attaches the session components by domain ID. Only objects declared
with `movable = true` receive the `MovableObject` marker. For a server
action through `move_shared_object`, enable `network.authoritative_movement`
and `network.pawn_move_acks` with checkpoints.

At an exclusive simulation boundary before replication, supply the live
player key and epoch and a `SharedObjectMove` with the current player ID,
object ID, expected position and destination. The caller chooses both
positions and must check terrain and obstacles outside the declared
boxes separately. Both positions must use whole centimetres and lie
within 200 cm of the player's last accepted move. A
nearby destination cannot bring a distant object into reach (F-1579).

When moving an object listed in `network.shared_object_bounds`, the
server also checks the straight lines from the player's reported and
simulation positions for the last accepted move to the object's current
and proposed centres. Touching any other declared
box blocks the interaction, even when the object itself would move
freely. An open door does not block these lines, but nothing can be moved into
its place. A player can step around the obstruction and try again after
the server accepts the new position (F-1602, N-124). The check includes
corner contact at fractional player positions (F-1653, N-144).
At floating-point precision, rounding outwards to keep corner
contacts blocked can also reject very small gaps (F-1654, N-145).

The moving box must clear each player's position along its straight
path, including the mover's. Protection starts at checkpoint reservation
or at an earlier committed opening. An early pawn can hold space before
character selection without gaining interaction or saving rights
(F-1652, N-143). Consider setting `network.begin_timeout_seconds`
to limit how long a connected player can defer character selection.
Until the first accepted move, the server checks the resolved opening,
the tenths of a centimetre encoded in the pawn's opening packet and the
single-precision position decoded from that packet. Rounding can put
one point on a moving face while another clears it (F-1643, N-136,
F-1655, N-146).
After a move, both the accepted position and its single-precision
simulation coordinates count, even for a walk withheld from the save
(F-1644, N-137). While a correction is pending, the server also
keeps the entire vertical line between the saved point and the raised
target clear of moving boxes. This reservation ends when the correction
fails or a reply is accepted. A reply can arrive while the player is still
falling. A pawn still counts during a staged leave until departure.
Neither a pending correction nor a staged leave permits the
player to move an object (F-1616, N-132).

From checkpoint reservation, the box must also stop clear of each
connected player's saved return, even after they walk away from it. With
identity first, that is the saved opening. With an early pawn, it is the
50 cm correction drop, or either one with correction disabled. The drop
is not needed if every spawn point matches the saved position. The box can
cross an unused return path. A box that already blocks a return can be moved
clear in stages. Until then no other box can newly block the saved opening
or drop that the player's return uses (F-1726). A refusal
reads `blocks a player return`. Move the object farther away. If
`checkpoint_saved_locations` is on, the player can also walk on until a new
position is saved.
With an early pawn and no configured spawn points, players cannot move
objects at all, because a default opening grants no reach. The check still
protects that opening as a safeguard. The saved returns of players who
are disconnected or have not chosen a character are not protected
(F-1721, N-156).

Touching a player point even at an edge or corner blocks the move. With
a [player body](#player-body-clearance), the top face may meet the feet.
The path check rounds outward, so a gap at the limit of floating-point
precision can also block the move (F-1620, N-135).
For each point already inside or touching the box, the server checks
only that the destination clears it (F-1609, N-130, F-1615). The box
can pass over that point as it moves clear, even if the overlap deepens
first (F-1621). Every other point must stay clear throughout the move. The host
still needs to check terrain, and pawn volumes if you leave out
[`network.player_body`](#player-body-clearance).

For a movable box, keep at least one half-extent below 200 cm. If all
three are 200 cm or more, every destination within reach would leave
the mover inside the box or on its surface. With a player body, first add
its size on that axis: `half_width_cm` for X and Y, and `below_actor_cm`
or `above_actor_cm` for Z. At least one of these sums must be below 200 cm.
If only the `below_actor_cm` sum is, keep it below 197 cm. Closer than
that, a player above the box counts as standing on it.

To move an object the pawn must have opened at a configured or saved
position. A default opening gives no first-step distance limit and
grants no reach (N-108, F-1581). With bounds enabled, even that first
walk must clear every declared box.

The server checks straight segments between accepted positions and
new reports at both reported and simulation precision. The first step
checks both endpoints from all three forms of the opening. A path from
the encoded tenths can cross a corner even when the path from the
decoded position clears it (F-1655, N-146).
A refusal keeps the prior position, arrival time,
facing and unused distance allowance. Acknowledgement confirms receipt.
The same checks apply to a fall after a correction reply, even within
one packet (F-1651, N-142). These checks use the player's point, or the
whole [player body](#player-body-clearance) if you set one.
The placement check covers the current opening.
It does not verify how an earlier session obtained a saved position.

The lookup requires a completed join, positive health and a location eligible
for checkpoint capture (historical rules in F-1128 and F-1206). A returning
player whose pawn opened away from its saved location needs a successful
correction first. With correction disabled or failed, the player can walk
but cannot move shared objects for that session. The last accepted location
has no age limit within the session. A skipped or rejected move leaves it
unchanged. These authored limits do not establish pawn collision or stock
movement behavior.

A different current position or a failed snapshot preflight refuses the
move. The position check cannot detect an intervening move away and back.
Issue commands immediately and discard them on session changes. Success
updates memory. Require a later save receipt for durability. Only the ID
and position persist for each object, and the state of a door. The server
exposes no client command for this operation.

### Player body clearance

Without this setting a player's shoulders can overlap a box as long as
the actor position clears it. To keep the whole body clear, add an
upright box around the actor position. It needs
`network.shared_object_bounds`.

```toml
[network.player_body]
half_width_cm = 34
below_actor_cm = 90
above_actor_cm = 90
```

Use positive whole centimetres. Each object box, widened by the body on
every side, must still fit within the world bound. You choose the
values. The example matches the standing size read from the 3.1.2 server
files, with a 34 cm radius and a 90 cm half height (F-1727). There the
actor should stand about 92 cm above a flat floor (F-1728), so 90 cm
below leaves a small gap. The server assumes no size by itself.

The body applies to spawn points, openings, saved returns, correction
drops, walks and moving objects. Reach still uses the player's point.
A player can stand on top of a box and walk across it. Touching a side
or the underside is a collision, unless you also set a step height.

#### Steps and edges

The original character is set to step up as much as 65 cm without a jump
(F-1729), and its rounded base should lower over an edge as it walks off
(F-1730). A plain square body refuses both. To allow them, also set a step
height:

```toml
step_height_cm = 65
```

It must be a positive whole number, and neither it nor `half_width_cm` may
exceed `below_actor_cm`. `half_width_cm` may not exceed `above_actor_cm`
either. The body is then an upright capsule with that radius, for players and
for the path of a moving object. A player can touch walls, corners and
ceilings and rest lowered over an edge, and such a position can be saved.
When a box blocks a walk, the server tries one route: straight up, across
and down again. The rise is measured from the lower end of the walk, and the
whole body must clear every box on the way.

A walk or fall that ends no higher than it began can also go straight
across at its starting height and then down, however far that is. This
follows a player who runs off a tall box between two reports (F-1734).

A player who slides round a corner moves on a curve, but the straight line
between two reports cuts the corner. The server allows that if both reports
are beside the box and clear it fully, they are at most twice the radius
apart horizontally, and the line stays at least 1/√2 of the radius away,
about 70.7%. With a 34 cm radius that covers up to 53 cm of travel along the
curve between reports. It never applies over or under a box, to a correction
reply or to a moving object. A player can also step up or down while rounding
a corner (F-1739).

The step height only limits the route over a box. The server knows no
terrain, so it accepts any clear straight walk, even a steep one. It cannot
tell a slope from a climb.

When the server refuses a walk or fall, the player stays at the last
accepted position. Later positions on the floor can be refused too, because
the straight path from the old one still cuts the box. Their save and reach
stay there until they report a clear path, for example by jumping on or
off. Without a step height, a step up, a lowered edge or a brushed corner
can cause this (N-162, N-169). With one it is rare, but a walk or fall close
to a corner can still be refused when its reports are far apart.

By default the server does not tell the player about a refusal. To send
them back to the last accepted position instead, turn on
[`network.refused_walk_correction`](native-server.md). No stock client has
been tried with a body or with these corrections yet, so leave these
settings out of a trial unless the trial is meant to test them.

Limits to plan for:

- Without a step height the body is square, so it can refuse a diagonal gap
  that a round body would fit through.
- With a step height, a player can use the corner rule to slip between two
  boxes that are closer than the body is wide. For a 34 cm radius, gaps of
  48 cm or less stay blocked. A gap just over 48 cm lets a player through
  walls up to about 20 cm thick, and wider gaps let them through thicker
  walls. Leave at least 68 cm where players should pass, and 48 cm or less
  where they should not.
- The corner rule does not limit how much height a player gains beside a box.
  Open air does not limit it either.
- A walk that steps up under a low ceiling can be refused if the whole route
  does not fit at one height. A report from partway usually settles it.
- The rise is measured from the actor, which floats about 2 cm above the
  floor. A box up to that much taller than the step height can pass.
- The server has no trusted posture. It always checks the standing size,
  so it refuses a crouched position on top of a box.
- A path that only grazes a top edge partway is refused with a square body.
  A walk may still start or end on the edge.
- Contacts round towards refusal so that no real collision is missed. A walk
  or a moving object that touches a round body at exactly one point can
  therefore be refused.
- An object cannot move while a player's feet are on it or up to 3 cm
  above its top. With a step height this includes a player lowered over
  its edge. The refusal reads `supports a standing player`. The feet
  are `below_actor_cm` under the opening or last accepted position. If
  that value is more than 3 cm short of the real standing height, the
  server cannot tell that the player is standing there, and the object
  can be moved from under them. A falling player can briefly hold the
  object too. Moves a client reports relative to the object it stands on
  are not accepted as positions, so they do not hold it.

Adding, changing or removing the body or its step height changes the
store binding, so use a fresh store. A configuration with a step height
from before the round body needs `above_actor_cm` to be at least
`half_width_cm`. The server refuses a smaller value before it opens the store.
Without a body, the previous digest and
point checks apply. Without a step height, the body stays square.

### Placing a door

A shared object can be a wooden door that players open and close. It is off
unless you declare one. Scripted players have used it (F-1757). No stock client
has. It may show no prompt, or the wrong one, until a trial has confirmed the
three row names.

```toml
[[network.shared_objects]]
id = 42
position_cm = [1060, -2000, 300]

[network.shared_objects.door]
item = "ITEM_ROW"
interactable = "INTERACTABLE_ROW"
interaction = "INTERACTION_ROW"
yaw_degrees = 0

[[network.shared_object_bounds]]
id = 42
half_extents_cm = [4, 70, 90]
```

The numbers are invented examples. The release profile supplies the class, so
leave out `archetype`, `package`, `checksum` and `movable`.

**Row names.** They come from the tables `D_ItemsStatic`, `D_Interactable` and
`D_Interactions`. The installer keeps only the names and their order, in
`row-identities.json`. An older installation lacks the last two tables. Run
`install-official-data` again if the server asks for it. Which three rows
belong together for this door is not known yet (F-1748). The names are not part
of the store binding, so you can correct them and restart the same world.
Adding or removing a door, or changing its ID, position, yaw or box, needs a
fresh store.

**Yaw** is 0, 90, 180 or 270 degrees. The box stays aligned to the world. Its
thin horizontal side is X for 0 and 180, and Y for 90 and 270.

**Requirements.** A door without a box is only shown. A door with a box needs
these settings, and the server says at startup what is missing:

- `pawn_move_acks`, `authoritative_movement`, `refused_walk_correction`,
  `player_body` and configured spawn points
- `server_frozen_movement_release` and `connected_player_records`
- `checkpoint_location_correction`, if `checkpoint_pawn_before_identity` is on
- with `checkpoint_pawn_before_identity`, no spawn point whose 50 cm
  correction drop crosses the door

**Use.** A player within 200 cm of the box and with a clear line to it can use
the door. The server goes by the accepted position. The client only says which
door it means. A use opens a closed door away from the player and closes an
open one. Each player and each door can be used about three times a second.

- An open door blocks nobody. Its place stays reserved, so other objects cannot
  move into it.
- A door does not close on a player, on somebody who is joining, or on the spot
  where a saved player will return. It does not open under a player who stands
  on it.
- A player who logs out in the doorway keeps their last saved position. With
  `checkpoint_saved_locations` that is about ten seconds old, or older if they
  stood in the doorway longer. Without it, their earlier position stays, which
  can be the spawn.
- Nobody can use a door once their leave has started. After a cancel they can.
- A refused use gets no answer, as on the original server (F-1747).

**Saving.** The state is saved with the door. The first change is saved at once,
later ones about every three seconds. A crash can lose the changes since the
last completed save. After a failed write the doors stay as they are until a
write succeeds. A use asks for a new attempt, at most every five seconds.
While an object has no position, no door can be used. An autosave deferred for
that reason is not a failed write, so doors work again once the position is back.

**What a trial shows.** The `status` and `stopped` records count what clients
report under `pawn_receive.fields`, without names or positions:

| Counter | Meaning |
| --- | --- |
| `door_expected_primitive`, `door_known_component`, `door_other_name`, `door_null_component` | Which part of a door the client named |
| `door_other_target` | The client looked at something else |
| `door_used` | A use that opened or closed a door |
| `door_no_target` | A press without a current door target, for example before any look |
| `door_too_far`, `door_obstructed` | Out of reach, or no clear line |
| `door_supporting`, `door_occupied`, `door_blocks_return` | Somebody stands on it, is in the doorway, or would return there |
| `door_player_state` | The player is dead, leaving or has no accepted position yet |
| `door_storage`, `door_cooldown`, `door_unavailable` | The last save failed or there is no room, too soon, or the server is not ready |

If the prompt never appears, check the row names first. If it appears but
nothing happens, look at the door itself, at these counters, and in
`fields.entries` at index 74 (what the client looks at) and 73 (the press),
with their `disposition`. If neither index is there, check the counts of
unframed blocks and dropped rows before you conclude that the client sent
something else.

## Player inventory

With player persistence enabled, omitting `network.player_inventory` keeps
schema 14. For a fresh store with an inventory recipe, select the policy
before preparing players. Both switches default to false.

| Schema | Inventory section | `network.player_inventory_transfers` | `network.player_inventory_assignments` |
| --- | --- | --- | --- |
| 15 | 1, local actions | false | false |
| 16 | 2, shared starting totals | true | false |
| 17 | 3, individual starting totals | true | true |

Schema 17 keeps a row for each bag owner with that player's positive
starting counts. Missing items started at zero. Only new players receive
the starter items. A returning player can have an empty bag even if the
recipe grants items (F-1606). See the [offline staging procedure](native-server.md#supplied-saves).
Use the same policy, recipe and context on restart. A mismatch stops
startup. The server cannot migrate, downgrade or reset the store.

`check-config` checks shape; `run` prepares recipes before state. Recipe 1:
format/items/inventories/owner-free starter. Recipe 2 adds nonempty consumables
(item/oxygen/water/food); gains are integers 0..=10000000, ≥1 positive/item.
Unknown/duplicate items refuse. Example: `config/player-inventory-consumables.example.json`.
Canonical item/inventory/eligibility/effect order binds identity; starter order
binds routing. Recipe version and inventory section version are independent.

Local move/split/merge/consume/place_overflow remain. Recipe 2 use takes only
source, consumes one on change and caps oxygen/water/food at maxima. All-full
Use validates source/CAS: exact NoChange without increment headroom. Consume
has no vital effect; health never gates Use. Distinct player/bag CAS, aggregate
revision and global stack IDs (F-1200); world preflight, no registry bypass/private
proof. Sections 2 and 3 track each owner's cumulative receipts, transfers
out and consumption. For each item, starting count plus receipts must
equal contents plus consumption and transfers out. Across all players,
receipts must equal transfers out. Consumption stays with its consumer.
Leave freezes the owner's starting counts, bag, transfers, mode and
context. Unrelated transfers can advance the global revision and stack allocator
without invalidating the leave.

`network.player_inventory_projection = "BINDING.json"` (default absent; needs
player persistence and `player_inventory`; F-1202) sends each owner's bag to its
own client: bound inventories open empty, then slot deltas precede the record.
The binding names rows per recipe key (see
`config/player-inventory-projection.example.json`). Each inventory, slot query
and item must select a nonempty name that occurs exactly once in its table
(N-057, F-1417). Startup also rejects duplicate bindings, changeable slot
counts and overflow.

Format 1 omits `unit_weight` and sends slots only. Format 2 requires an
independently authored integer `unit_weight` from 0 to 2,147,483,647 for each
item. Each inventory's `CurrentWeight` is the sum of unit weight times stack
count. Startup rejects a binding if the sum of the heaviest permitted stack in
each slot exceeds 2,147,483,647. Each reliable page carries a changed total
for the slots it leaves on the client, including explicit zero after a
nonzero total. Unchanged totals are omitted. A split update can expose
intermediate totals until all its slots arrive.

The binding is session-only and can be changed across restarts of the same
player store. Client inventory actions are unhandled. Returning-pawn inputs and
`--private-leave-proof` refuse both formats.

Stopped server: `apply-player-inventory` or `apply-player-inventory-transfer`,
with `--data-dir STATE --request PRIVATE.json [--dry-run]`. Requests: named JSON
objects, regular files ≤64 KiB, no symlink components; unknown/duplicate/positional
fields refuse. Local fields: player_id/expected_player_revision/expected_bag_revision/action.
Endpoints: owner {player_id, incarnation:1}, inventory, stack_id or slot;
local overflow slot null appends. Transfers require source/destination/positive
amount/source_cas/destination_cas; both CAS: expected_player_revision/
expected_bag_revision. Sections 2 and 3 allow transfers from a normal or
overflow slot to another owner's empty normal slot. Whole stacks keep
their IDs. A split allocates a new ID. A transfer advances each player's
revision, each bag revision and the aggregate revision once. Transfers
never return `NoChange`. Live calls
need two independently held keys and epochs after queued authentication
has been reconciled. Player IDs alone grant no authority.

Both commands report `recovered_previous` on success, including dry runs.
If true, the command used the preceding committed snapshot because the newest
one was unusable. A receipt identifies the newly published generation.

Lock spans load/save; Applied saves once. Dry-run/NoChange/rejection preserve
bytes. Success prints SaveReceipt after publication, errors none.
Caps: 4 MiB recipe, 16 MiB section, 65536 stacks, 64 MiB
generation/graph. The budget covers eight copies and 128 baseline pins.
Sections 2 and 3 also reserve space for pin roots, accounting and 64 KiB
requests. Section 3 includes a temporary dense balance for one owner.
Admission may fail below caps.
No stock RPC/consent/trade/import/player removal or client proof.

### Recover an uncertain inventory edit

Keep the server and other writers stopped throughout. Before editing, back up
the store, keep the exact private request and record `manifest.json`'s
`current.number` and `current.sha256`. Verify the SHA-256 of
`snapshot-<number>.json` against that digest. Save the command's
`--dry-run` report privately. Stop on any mismatch or fallback.

If publication is uncertain, preserve the failed store and check the current
generation and digest again. A complete newer file can be uncommitted, and
two generations can share a tick (F-1488). Never promote a file by hand.

- If the verified current generation and digest are unchanged, resolve the
  storage fault first. Recheck both values after repair and repeat the same
  dry run. Retry the original request only if the baseline still matches,
  both previews agree, show an applied change and report
  `recovered_previous: false`.
- If the manifest advanced, do not retry. Require `current.number` to be
  exactly one greater than the baseline and `previous.number` and
  `previous.sha256` to match the recorded baseline. Check the intended edit
  and revisions in the verified snapshot. Those revisions alone can match
  even after fallback (F-1489). Sync only if all checks pass.
- If the baseline is missing, any check fails or recovery selected the
  previous generation, stop and reconcile the store. A stale request can
  match the earlier revisions again (N-064, F-1436).

A visible manifest can still await directory synchronization. After resolving
the storage fault, keep writers stopped and sync the store directory.
Replace `STATE` with the path passed to `--data-dir` for the edit.
That directory directly contains `manifest.json` and `snapshot-<number>.json`.

```bash
python3 - STATE <<'PY'
import os
import sys

fd = os.open(sys.argv[1], os.O_RDONLY | os.O_DIRECTORY)
try:
    os.fsync(fd)
finally:
    os.close(fd)
PY
```

Require exit status zero, then recheck both manifest entries and the current
snapshot checksum against the verified edit. If sync or verification fails,
keep the backup and treat publication as unresolved. A successful retry of
the sync cannot establish recovery from physical storage damage.
