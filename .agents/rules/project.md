# Project purpose

Build a native Linux dedicated-server replacement for Icarus using Rust and
Bevy, with stability and performance as project goals. Reverse engineering of
the original server informs compatibility; compatibility and performance must
be demonstrated rather than assumed.

# Project-local skills and tools

- Restore the project skills with `tools/skills_install` in each worktree.
- Use `.agents/skills/bevy/SKILL.md` for Bevy development.
- The Bevy skill is installed from `edbfi/skills` using `bunx skills`; keep
  `skills-lock.json` with updates. The application targets Bevy 0.20.1;
  the retained skill's API baseline is Bevy 0.20.0.
- Target the latest stable project dependencies and Rust toolchain, as requested
  by the user. Verify current upstream releases, migrate APIs and run checks when
  updating; retain exact toolchain/release pins and the lockfile for reproducible
  builds. Handle routine stable upgrades autonomously. Record concrete
  compatibility blockers instead of silently retaining an obsolete baseline.
- For all reverse-engineering work, read and follow
  `.agents/skills/reverse-engineer-anything/SKILL.md` and use the `rea` MCP server
  as the primary analysis interface. This includes binary and package inspection,
  decompilation, protocol recovery, runtime observation and version comparison.
  `docs/runbooks/rea-tooling.md` restores the runtime and names the three
  reference environments.
  Use the connected server's advertised tools and schemas. Confirm live `rea`
  MCP access up front via `binary_session` (checking lazy-loaded MCP tools via
  `call_mcp_tool` or the client's equivalent when `rea` is lazy-loaded) and
  require RE workers and subagents to self-verify `rea` MCP before starting or
  dispatching RE work (`docs/runbooks/rea-tooling.md`). If `rea` MCP is
  missing, stale or broken, repair it first; use `.agents/rea/rea.sh` for
  supported CLI operations or direct analysis tools only for capabilities REA
  lacks or a diagnosed provider, connection or resource limitation, and record
  the verified reason. Do not fall back to the removed skill package.
  REA is project-local: `.agents/rea/` pins `rea-agents@7.2.0`, and
  `.agents/rea/rea.sh` launches the installed runtime. Codex uses
  `.codex/config.toml`; Claude uses `.mcp.json` and the skill link under
  `.claude/skills/`. Do not run upstream global setup or alter user-wide settings.
- Prefer Homebrew for general tool installation, as requested by the user.
  `Brewfile` records the initial binary and protocol analysis tools. REA 7
  requires Wireshark 4.x, so use the checkout-local pair documented in the
  REA tooling runbook when Homebrew supplies another major. Other package
  managers are fallbacks when a needed tool is unavailable through Homebrew.
- Check REA's installed provider from the project root with
  `.agents/rea/rea.sh doctor --provider ghidra --json`. For capture inspection,
  [check the Wireshark CLI tools](../../docs/runbooks/rea-tooling.md#checkout-local-wireshark).
- Ghidra drift. Keep the Ghidra release selection local to the checkout.
  A worktree without its own selection inherits the main checkout's.
  Doctor's `ghidra-version`
  check reports the installed build and any version limitation. Prefer REA's
  verified build for cited evidence. When doctor or a provider reports
  `unsupported_version` (usually after a Ghidra upgrade), follow this order
  and record what you did.
  1. Check REA's releases and issues (`gh release list -R morluto/rea`). If a
     newer REA admits the installed Ghidra, update REA as its own change
     (package lock, `upstream.json`, `skills-lock.json`, licenses).
  2. Otherwise install the build doctor recommends in the ignored
     `.agents/rea/ghidra/` directory and set its `current` link as described
     in [the REA tooling runbook](../../docs/runbooks/rea-tooling.md#checkout-local-ghidra).
     Use a compatible JDK from the checkout or Homebrew.
  3. Rerun doctor, restart the client (the MCP server reads its environment at
     launch) and query `binary_session`.
  Never downgrade Homebrew's Ghidra, relabel an installation, patch REA's
  policy or force an override past the gate. For other doctor failures follow
  its `remediation`; Homebrew's Linux Ghidra 12.2 also needed a matching native
  decompiler (M-975), so check that the chosen install has one for this host.
- When a direct Ghidra fallback is needed, run it headlessly with the Ghidra and
  JDK that `rea.sh` selects.
- Keep original server files under the ignored `icarus-orig/` directory,
  fetched official server installs as ignored `icarus-server-<build>/` or
  `work/<case>/official/` directories retained as the
  [storage rules](storage.md#server-installs) say (F-1297), and generated
  analysis artifacts under the ignored `work/` directory. Keep
  reusable source code and documentation outside those ignored directories.
- Preserve private supplied save archives and their inventories under ignored
  `reference-data/`; use disposable copies under `work/` for experiments.
- Preserve the REA package lock, skill provenance and third-party licenses when
  updating. Retain existing research scopes, fixity receipts and evidence;
  replacing tooling does not resume paused research or extend runtime windows.

# Input parity

- The native server may need no more than the official dedicated server needs
  (user decision, F-828). Protocol identities may come from the free, public dedicated-server
  distribution, fetched unattended at install time by our own fetcher;
  it must never require the game client or anything derived only from it.
  Do not extract or reuse packaged gameplay tables; author behavior and world
  data independently. Prefer removing even the identity dependency through reverse engineering or
  independently authored data, toward a fully standalone binary. The client
  stays a research cross-check only.

# Research scope

- Tool installation does not authorize a target experiment. Before new target
  work, record assets, activities, authorization evidence, exclusions, network
  profile and a bounded execution window under `work/`, and check the actual
  command against them.
- Separate offline and dynamic scopes; lab-only scopes permit no external service
  connections. Preserve frozen case artifacts and receipts; adapt later probes
  with fresh reviewed bindings.
- A session closes as `.agents/rules/memory.md` (Procedures) requires;
  preconditions that block actions live only in `docs/gates.md`.

# Thread coordination

During [v4.2](../../CLAUDE.md#live-icarus-authority), only the coordinator
reserves slots and creates, adopts or settles task threads
(F-1766, F-1767, F-1779, F-1768, F-1769, F-1690, F-1770 to F-1773).
Limit the whole team to two active deliverables, two task worktrees and two
open task PRs. Each independent outcome or separate PR needs a slot. Related
investigations, experiments, subagents and reviews share their deliverable's
tree and PR. Count adopted, waiting and parked work
through closeout. Never release a slot with unfinished changes, open PRs,
live runs or active delegates. If only outside participation or an event
remains, record the test and resume condition, merge useful preparation and
close out normally. Follow the [failure recovery rules](../../docs/runbooks/rea-tooling.md#failure-recovery)
for active and resumed work. The automated guard procedure applies only to
authorized REA work. The older retirement exception does not apply.

- Run the coordinator—and complex architectural synthesis, cross-cutting
  integration, conflict adjudication and escalations—on Gemini 4 Neon
  (`providerInstanceId: "antigravity"`, `model: "gemini-4-neon"`), setting
  `thought_level` to `high` or `xhigh` for difficult orchestration and decisions
  (or `medium` for routine coordination). Launch one top-level T3 worker per
  deliverable (on Gemini 4 Neon when leading a multi-stream deliverable, or
  Gemini Helium for self-contained execution) paired with heavy,
  high-concurrency fan-out across Gemini Helium subagents
  (`providerInstanceId: "antigravity"`, `model: "gemini-helium"`), recursively
  where useful and supported. Always launch Gemini Helium subagents explicitly
  via async `delegate_task` with
  `target: { providerInstanceId: "antigravity", model: "gemini-helium", options: { thought_level: "<low|medium|high|xhigh>" } }`
  so they run on Gemini Helium rather than inheriting Neon through native
  subagent slots. Aggressively decompose deliverables into small, concrete,
  independent, bounded Gemini Helium workstreams (parallel reads, competing
  hypotheses, parallel failure causes, save-class or protocol-field slices,
  input ranges, independent components, test suites, log/binary triage,
  independent cross-checks and adversarial reviews) and dispatch large parallel
  batches together when isolated context or concurrency materially speeds
  delivery or improves coverage. Match `thought_level` to the slice (`low` or
  `medium` for high-volume scans, lookups, log triage, narrow edits and
  mechanical checks; `high` or `xhigh` for deep reverse engineering, hard
  debugging, non-trivial implementation and independent verification). Keep
  trivial edits, strictly sequential chains and frequent writes to shared
  mutable state in one agent. Escalate a slice to Gemini 4 Neon only when
  Gemini Helium genuinely stalls, hits conflicting evidence requiring senior
  synthesis, or needs cross-deliverable coordination. Preserve specialist and
  council requirements, and report unavailable models without silently switching.
- Launch top-level T3 workers with `t3_thread_launch`, `notifyOnCompletion` and
  an explicit `workspaceStrategy`. Start independent work from verified
  `origin/main` with `startFromOrigin: true`. For unpublished dependencies use
  a verified local base with `false`. Adopt an existing tree with
  `existing_worktree`. Reconcile uncertain launches by `clientRequestId`. Reuse
  that ID only for the same request. Verify the binding and revision. Supply
  each worker and Gemini Helium subagent the coordinator locator, grant,
  restrictions, assignment ID, scope, verification criteria, exclusive writes,
  checks, receipts, stops, UTC deadline and numeric CPU, memory, disk, depth
  and descendant limits. Preallocate resources so large Gemini Helium batches
  never oversubscribe the host. Parents subdivide allocated budgets and
  register ownership outside Git. Count uncertain allocations. Workers and
  subagents verify authority at startup, at bounded checkpoints and before
  consequential actions. They cannot renew themselves or create top-level
  threads. Report full blockers immediately and finish any unblocked work.
  Return a self-contained report covering the revision, changes, evidence
  including negative or contradictory results, failures, remaining risks, next
  decision and resource status.
- Frame investigations as open questions. Give a fresh Gemini Helium subagent
  (or Gemini 4 Neon for decisive disputes) consequential questions without the
  first answer. Ask what would disprove the result. Compare the same builds,
  revisions, hashes and inputs. Resolve disagreements with the smallest
  distinguishing test.
- The Gemini 4 Neon coordinator reconciles duplicate or conflicting Gemini
  Helium subagent findings and owns integration, Git, review, cleanup decisions
  and exclusive build and test windows. Parallelize immutable reads heavily
  across Gemini Helium subagents. Use one writer per file, plan section and
  record, one owner per case, port, live run, mutable REA session and Ghidra
  project. Serialize all access to each Ghidra project. Run one heavy REA or
  Ghidra job team-wide until isolated capacity is proven. Respect the Cargo
  guard across trees and keep tested revisions stable.
- Dispatch ready work—and full batches of independent Gemini Helium delegates—
  before yielding. Checkpoint assignments, worker and delegate links, revisions,
  resources, restrictions and pending work in the coordinator thread at material
  changes and before side effects and yields (F-1780, F-1774, F-1775, F-1679, F-1680, F-1692).
  Keep sensitive details in the case.
  Record request IDs before acting. Reconcile actual outcomes and reuse
  completed results. Reuse top-level workers via `t3_thread_send` with fresh
  assignment IDs. Follow-up workers signal completion or blockage once to the
  coordinator. Deduplicate by thread, assignment and run.
  Use completion events and required PR watches. Never poll delegates or PRs.
  Use higher `thought_level` (`high` or `xhigh`) on Gemini 4 Neon for complex
  orchestration, architecture and conflict resolution, and on Gemini Helium for
  difficult, self-verifiable single-agent debugging, reverse-engineering or
  implementation slices; keep `low` or `medium` for wide parallel scans and
  mechanical subtasks. Track actual UTC cutoffs and reserve time for
  verification, containment and checkpointing; a turn or wait deadline never
  extends a session, token lifetime or experiment cutoff.
- Supervise runs spanning turns independently of the model. Record a durable
  run ID, progress receipts, cutoff and cleanup. After recovery, verify
  continuity from the receipts. Never combine interrupted runs to claim an
  uninterrupted result.
- For timed experiments or recovery without a reliable wake, use at most one
  queued one-shot schedule bound to the coordinator. Verify the earliest
  actionable UTC checkpoint and cancel obsolete wakes. Discard stale wakes.
  Never schedule polling, idle turns, a restart during pause or a way around
  a required yield. If scheduling is unavailable, state the resume condition.
- Before transfer or closeout, verify the exact run and its descendants have
  finished. When a top-level result is needed, use `t3_thread_wait` with
  `threadId`, `runId` and `untilDelegatedWorkSettled: true`. Read `resultRun`
  when present. Confirm no writers, queued work or resource holders remain.
  Once a worker finishes and needs no follow-up, settle it from the
  coordinator thread using `t3_thread_organize` with
  `action: "settle"` and the worker's `threadId`. Settling a thread alone
  never releases a task slot.
- On pause or termination freeze dispatch and publication, disable owned wakes
  and unwatch owned PRs. Halt workers, descendants and runs. Use `task_cancel`
  for T3 delegates and `t3_thread_interrupt` as needed for running top-level
  turns. Cancel only owned queued assignments via `t3_queue`. Reconcile
  in-flight requests by `clientRequestId` and halt late arrivals.
  Workers must halt and alert the coordinator. Verify shutdown, restoration
  of exposure and preservation separately. Report interrupted checks. On
  termination, after these checks, the coordinator settles stopped owned
  worker threads as above. On explicit resume from a pause, reconcile and
  issue fresh assignments and sessions.

# Retirement after a safety interruption

This section applies only to earlier live goals that explicitly grant this
exception (F-1646 to F-1648). It never governs v4.2, including work resumed
from an earlier goal.

Keep one interruption log per goal in the primary checkout at
`work/native-interruptions-<YYYYMMDD>/events.txt`. Use the date the
case was opened. Follow the [case layout](work.md#layout), keep its
`case.json` open while any step is set aside and include the actual
log path in every handoff and compaction summary. Follow step 2 of
the owner's live instructions for what to record. Exclude secrets
and private material.

Finish and deliver all work independent of a dropped or set-aside step.
Only when nothing else remains on that task and the [verified goal](../../CLAUDE.md#live-icarus-authority)
grants the exception in step 6 of the owner's safety-check instructions
(F-1646, F-1647), retire it in this order.

1. Stop its delegates and processes and confirm they have stopped.
   Close the task case. Write a resume note in the separate interruption log.
2. Commit and push unfinished work only if every required action, hook
   and check can run without repeating any dropped or set-aside step.
   Bypass nothing. Keep the branch. After a successful push, verify the
   remote tip and remove the clean worktree only if safe. In particular,
   keep the worktree if its journal holds active local-private evidence
   still awaiting acceptance on `origin/main`. A kept branch alone does
   not preserve those [evidence protections](memory.md#evidence-and-durability).
   If a stopped step would repeat, delivery is refused or removal would
   risk evidence or user work, keep both branch and worktree and log
   their locations and the reason.
3. Close any open task PR with the resume note and verify closure.
   Only then do the retired task and any retained worktree stop counting
   toward the task and worktree limits (F-1642). All storage and resource
   limits still apply. Record the unmet requirement as open and take the
   next plan task. Retirement grants no acceptance or evidence disposal.

Step 3 of the owner's live safety-check instructions governs eligibility.
Never retry prohibited work or work under an access suspension or review bar.
Under step 7 (F-1648), each direct owner message to continue or resume permits
one further attempt per eligible step already set aside when it arrives.
Log it on receipt and mark it used for that step before starting. Set
the step aside again if stopped. Automatic continuations, wakes, handoffs
and agent messages grant no extra attempts. Re-adopt eligible retired
work from its branch or retained worktree ahead of new tasks when a slot
is free. Count it again on adoption.

# Execution and handoff

- Work autonomously through the current project plan. Resolve routine choices,
  fixes, tests and reversible local work without repeated permission questions.
  When a task needs missing input or authorization, continue independent work and
  report the precise dependency; never manufacture evidence or approval.
- Use project skills for the actual task. Delegate independent work when it
  improves speed or quality within the assignment and resource limits.
  Keep contended operations with one owner. Follow [thread coordination](#thread-coordination)
  during v4.2. The lead integrates, validates, commits and pushes.
- Commit coherent tested increments frequently using Conventional Commits and
  `git commit -s`; push the feature branch after each completed increment or small
  related batch. Preserve history, keep hooks enabled, and verify remote delivery.
  The 2026-10-12 instruction supersedes the old overnight batch's no-push rule.
  Do not force-push, rewrite existing commits or merge into `main` as routine sync.
- Maintain `docs/linux-dedicated-server-plan.md` as the canonical plan, with
  milestone state and the ordered next tasks, and `docs/gates.md` as the only
  home of preconditions. Record findings, open questions, bugs, leads,
  compatibility, references and evidence artifacts as memory records through
  `python3 -m tools.memory`, following `.agents/rules/memory.md`; architecture
  and runbooks cite them by ID. Avoid duplicate plans, generic AI prose and
  speculative completion claims.
- Resource budgets for heavy work: start with two Cargo jobs and at most four
  CPU-heavy workers; serialize large builds, Ghidra and original-server runs when
  memory is tight. Keep owned jobs under 10 GiB; defer heavy work below 3 GiB
  available RAM or 30 GiB free disk. Cap new case artifacts at 12 GiB and total
  batch disk growth at 30 GiB, then reassess. Targeted Ghidra runs use a 4 GiB
  heap, two CPUs, at most 24 selected functions, 30 seconds per decompilation and
  15 minutes overall. Bound every experiment and clean it up on timeout.
- Route local Cargo builds, Clippy and tests through `tools/cargo_guard.py`;
  [build-cache operations](../../docs/runbooks/cargo-builds.md)
  define reviewed adoption and full generation retirement. Its external build
  lock serializes cooperating worktrees; private targets remain checkout-local.
  Use `--hold-target -- command` only for bounded short-lived target commands
  (30 minutes maximum), so cleanup waits for their shared lease. Inherited
  descriptors retain leases if a supervisor dies. Long-running servers, soaks
  and `cargo run` need a separately scoped, bounded operating procedure; they
  do not cooperate with leases. Process detection is best effort only, not
  cleanup protection. Privileged/noncooperating writers also remain outside
  the advisory protocol. CI
  explicitly sets `ICARUS_CARGO_GUARD_POLICY=ci`; `CI=true` grants no exception.
  The provisional own-target cap is 16 GiB (owner storage allowance,
  [storage](storage.md)); retain the local 30 GiB disk floor and two jobs.
  Local builds are refused while all Cargo targets on the host, unregistered
  checkouts included, sum to more than 24 GiB (F-1298). Retire only your own
  target. Report other targets to the owner unless the [documented transfer
  procedure](../../docs/runbooks/cargo-builds.md#target-ownership) applies.
  Preserve profile/debug/incremental settings.
- Shared Cargo targets can reuse another checkout's executable despite a fresh
  event naming the current manifest (M-1069). Force the library and selected
  test to compile on checkout transitions, verify embedded manifest identity
  and distinct comparison artifacts; preserve frozen inputs and existing caches.
- At milestones, reconcile stale documentation and clean reproducible scratch
  from owned work as `.agents/rules/work.md` directs. Preserve original inputs,
  private saves/backups, evidence, provenance, licenses and user changes.
  Check references before deleting stale tracked files; mark historical
  reports clearly instead of rewriting observations. Never use blanket
  `git clean -fdx`, global Docker prune or deletion by age alone.

# Checks

- Whenever writing, editing or reviewing project-authored `.py` files, use the
  `basedpyright-python-gate` skill. Its scope is our code under `src`, `tests` and
  `tools`; the user explicitly excludes `.agents/` and skills. Keep authored
  Python in those checked roots or add its new root to the include list.
- Python targets stable 3.15.2. Run `python3 tools/typing_gate.py --diff-ignores`,
  `uvx basedpyright@latest --warnings`, and the authored Python tests. Require
  zero errors and zero warnings in `recommended` mode. Fix types at input
  boundaries; do not add global overrides, baselines or blanket ignores. The
  basedpyright table permits only `pythonVersion`, `typeCheckingMode` and
  `include`. The same config gate and checker run through prek and CI.
- Run `prek install` after cloning to install pre-commit, commit-msg, and
  pre-push hooks. Direct commits to `main` are blocked by the shared baseline.
- Run `prek run --all-files --hook-stage manual` for the full check suite.
- Rust formatting and Clippy run before commits; Rust tests run before pushes
  and in the manual suite. These hooks activate when matching Rust/Cargo files
  exist. Commit `Cargo.lock` once the Cargo project is initialized; Clippy and
  tests use `--locked`.
- Vendored skills and generated analysis artifacts are excluded from file
  checks. Gitleaks independently scans the staged Git diff for secrets.
