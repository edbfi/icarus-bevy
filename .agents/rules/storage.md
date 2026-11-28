# Storage lifecycle

Keep full game-client and server installations locally available for research.
Do not replace them with partial downloads or depend on hosted archives.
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
its growth against the free space and names the warning in its report; on an
`alert`, it runs the storage report and raises it with the owner before
downloads, builds or experiments; on `incomplete`, or a line marked `STALE`, it
does not treat the space as known and runs the storage report, and a free
figure below 45 GiB in such a line still counts as an `alert`. The ledger
deletes nothing; an unregistered checkout is reported to the owner, never
removed.

At session close, record which outputs must remain, which are reproducible
scratch, their owner and reproduction inputs. Run the report; reconcile stale
case states with their owners rather than closing them by age. At milestones,
review aggregate retained growth. Preserve required binaries as well as their
hashes: a digest alone cannot restore an artifact.

Cleanup requires a reviewed exact-path proposal with estimated allocated
bytes, reproduction justification, evidence checks, ownership and liveness.
Obtain user approval before deletion; recheck all guards at execution time.
Never run a broad prune when approval covers only a subset of its candidates.
Do not narrow evidence manifests merely to make cleanup possible.

Keep host log retention separate from research retention. Log rotation must
name exact logs and retention limits; never treat application databases,
conversation histories or other agents' worktrees as disposable caches.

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
