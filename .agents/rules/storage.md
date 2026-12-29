# Storage lifecycle

Keep the full game-client installation locally available for research.
Official dedicated-server installs are kept as [server installs](#server-installs)
says. Do not replace a kept installation with a partial download or depend on
hosted archives.
Preserve original inputs, private state, evidence and unfinished work under
the existing project and scratch rules. Missing references, file extensions,
case age and closed state alone never establish disposability.

The owner stated on 2026-11-11 (M-1360) that this host is used mainly for this
project and that its retained footprint may grow by about 20 to 30 GB during
development while that growth is necessary. Baseline: `df -BG /` showed 152G
used and 100G available of 252G that day. The allowance grants no deletion
authority and lowers no floor or per-case limit; the session-close and milestone
cleanup routines in [work rules](work.md) stay mandatory so the footprint does
not grow without bound.

Before substantial downloads, builds or experiments, run the
[storage report](#reporting-procedure). Account for expected peak
growth across active cases, copied binaries, official installations and all
worktree targets. Existing per-case limits and the 30 GiB floor still apply;
reporting does not reserve space or authorize an experiment.

A daily storage ledger (`tools/storage_ledger.py`, installed per the
[storage runbook](../../docs/runbooks/storage.md#daily-storage-ledger)) grades
the host; `python3 -m tools.memory status` prints its latest line. Thresholds
(F-1295): at least 55 GiB free is `ok`; 45 to 55 GiB free, used space more than
20 GiB above the newest entry at least seven days old, or a checkout Git no
longer lists is a `warning`; below 45 GiB free is an `alert`; missing or stale
system-root data is `incomplete`. An agent starting work on a `warning` plans
its growth against the free space and names the warning in its report. On an
`alert`, stop downloads, builds and experiments, report to the owner
immediately and run the storage report. Clean only eligible material under
[cleanup approval](#cleanup-approval).
Resume affected work only after fresh readings clear the alert. Report any
remaining shortfall and continue unaffected work (F-1700).
On `incomplete`, or a line marked `STALE`, the agent
does not treat the space as known and runs the storage report, and a free
figure below 45 GiB in such a line still counts as an `alert`. The ledger
deletes nothing; an unregistered checkout is reported to the owner, never
removed.

At session close, record which outputs must remain, which are reproducible
scratch, their owner and reproduction inputs. Run the report; reconcile stale
case states with their owners rather than closing them by age. At milestones,
review aggregate retained growth. Preserve required binaries as well as their
hashes: a digest alone cannot restore an artifact.

## Cleanup approval

Cleanup requires a reviewed exact-path proposal with estimated allocated
bytes, reproduction justification, evidence checks, ownership and liveness.
Obtain user approval before deletion. A verified conditional grant below
supplies it only when every condition holds. These safeguards always apply.

1. Inventory the exact manifest locally. Check ownership, reproduction or
   retirement basis, references, protected paths, leases, live users,
   retention and settle windows. Changes require new review.
2. Complete required acceptance and memory sync first. Never narrow a
   manifest or retire evidence merely to make a path eligible. Follow the
   [work rules](work.md#routines) for fixity and deliberate retirement and
   the [server install procedure](#server-installs) for F-1297 reductions.
   Preserve originals, the full client, required installs, private data,
   evidence, provenance, Hindsight state, ledgers, backups, frozen history,
   protected paths, unregistered checkouts, unrelated host data and services,
   unfinished work and other agents' files.
3. Recheck all guards, paths and sizes immediately before removal. Skip held,
   changed or ambiguous items. Run `work_gc.py --prune` only if its fresh eligible set
   equals the reviewed and approved list. Otherwise remove only individually rechecked
   unchanged approved paths. Verify the result and remeasure storage.

Verify [live authority](../../CLAUDE.md#live-icarus-authority) for each
exact manifest, including `rows.tsv`. The v4.2 conditional grant
(F-1701) and earlier grants within their own goals (F-1632 to
F-1636) cover eligible project-owned scratch, retired cases, redundant outputs,
caches, logs, build targets and install retention. Under either grant only the
documented [fixity transition](work.md#routines) and F-1297 install retention
may change evidence coverage for cleanup (F-1634, F-1701).
Require an independent agent's local review of the exact proposal without
exposing private data, plus all checks above. Bind the applicable live grant,
reviewed manifest and digest to the receipt. Never infer approval from a
previous review of different paths.

Use the [Cargo procedure](../../docs/runbooks/cargo-builds.md#target-ownership)
for build targets. Routine disposal of owned temporary build scratch and
verified Git closeout follow their respective procedures.

Keep host log retention separate from research retention. Log rotation must
name exact logs and retention limits; never treat application databases,
conversation histories or other agents' worktrees as disposable caches.

## Server installs

Official dedicated-server installs (Steam app 2089300, about 9.8 GiB each, one
per weekly release) are kept by Steam build id, as the owner decided on
2026-11-28 (F-1297):

- At most three complete installs: the build `config/release.toml` pins and
  the two highest retained builds below it.
- A build leaving that set is reduced in place to
  `Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.exe` and `.pdb`,
  `steamapps/appmanifest_2089300.acf` and `Icarus/Config/version.json`, and
  nothing else.
- At most the five most recently reduced builds are kept so; older builds are
  removed entirely. A build newer than the pin, fetched for the next pin move,
  is outside the caps until the pin moves.
- No hardlinks between installs. `icarus-orig/` and `icarus-client-orig/` are
  outside the rule and are never candidates.

An install is a directory holding `steamapps/appmanifest_2089300.acf`, either
`icarus-server-<build>/` at the repository root or `work/<case>/official/`;
two installs of one build both follow the build. Reducing or removing a build
is irreversible as far as shown: Steam refused an anonymous `download_depot`
of a superseded build by its manifest ID (F-1296).

`python3 tools/install_retention.py status` reports every install against the
rule and exits 1 while the caps are exceeded. At every pin move, and whenever
it fails, take these steps in order:

1. In an owned case, `python3 tools/install_retention.py propose --out
   work/<case>/proposal/`. It writes `rows.tsv`, one literal path per file or
   directory to remove with its allocated bytes, the totals in `summary.json`,
   and for each build to reduce `kept-<build>-<tree>.sha256`, the sha256
   manifest of its kept files (paths relative to the repository root).
2. Obtain approval for that exact `rows.tsv` under [cleanup approval](#cleanup-approval).
3. Record each kept manifest: `python3 -m tools.memory evidence add
   work/<case>/proposal/kept-<build>-<tree>.sha256 --kind manifest --label
   ...`.
4. Release every active evidence record that pins a file to be removed. The
   build's complete-install manifest is superseded by its kept manifest:
   `memory supersede M-OLD --by M-NEW`, as the scratch fixity routine does
   ([work rules](work.md)). Any other such record is superseded or retired.
   Adding a record to `REMOVAL_RECEIPTS` (`tools/sha256_manifest.py`) is not a
   release: a removal receipt keeps every entry pinned lexically for the
   guards (`tools/memory/paths.py`) and records files already gone. An install
   no record pins needs only step 3.
5. Merge that change to `origin/main`, then `memory sync`. Until the
   supersession is accepted, `memory protected-paths` still lists the old
   record's files and `apply` skips them.
6. `python3 tools/install_retention.py apply --manifest
   work/<case>/proposal/rows.tsv --authorization "<approval source and reviewed rows.tsv digest>"`. Each row
   is rechecked immediately before removal: protected paths, running
   processes, the 6-hour settle window, allocated size within 5%, still
   proposed, never a kept file or an excluded root. A failed recheck skips the
   row; only listed literal paths are removed, each logged in
   `work/.gc/log.jsonl` with a receipt beside the manifest.
7. `status` exits 0; `memory verify` the new records.

A reduced build that later falls beyond the five is removed the same way,
after its kept-manifest record is retired.

## Reporting procedure

Run `bash tools/storage_report.sh` from the repository root.

The report performs no cleanup, builds or downloads. Missing tools or unreadable
paths fail the report. Sizes are snapshots, not reservations. `du` counts shared
hardlinks once per invocation, attributing blocks to the first encountered path.
Other worktree targets and the T3 boot log are measured separately; do not add
their totals to overlapping root measurements. The scratch scan has a 15-minute
timeout; a timeout is an incomplete report, never evidence of no candidates.

For an exact-path proposal, create an owned case with `case.json`, then save
`python3 -B tools/work_gc.py --json` output inside it. Review eligible paths
against reproduction instructions and ownership. Exclude held and deferred
paths. Include allocated size and pending checks in the approval manifest;
re-scan before execution. The snapshot is never deletion authority.

If capacity is insufficient, defer new work and report the shortfall rather
than delete protected inputs or lower the floor. Identical evidence bytes may
share an immutable store only after a separately reviewed preservation design.
