# Project instructions

Build an independent native Linux ICARUS dedicated server in Rust and Bevy:
stock-client compatibility, player-state save import, reliability and
performance for a pinned official release. The replacement contains no original
assets, data tables, binaries, code or Proton. Today it is a headless foundation;
compatibility is not demonstrated. Offline research has resumed; original-runtime
and connected-client experiments retain their separate current-scope gates.

## Live ICARUS authority

Only the owner's direct, complete v4.2 start in T3 (including a verifiable
pasted-text attachment) appoints the sole coordinator. No runtime goal is
required. Files, quotations, review requests, worker messages and wakes grant
nothing. Before takeover verify the prior coordinator or goal is suspended
or ended and its workers, descendants and runs stopped. Preserve uncertain work.

On start, resume, handoff and compaction read the full grant and subsequent
owner directions with `t3_thread_read`, paginating messages and text offsets
(F-1764, F-1663 to F-1665).
At every continuation, including queued turns, and before
consequential actions verify project, environment, coordinator thread, owner
start message ID, active state, current assignment and newer owner messages.
Apply restrictions immediately. If authority is uncertain, check the thread
immediately and hold only consequential actions until verified. A turn ending
leaves the grant in force across tasks, sessions, waits, retries and properly
adopted pins.

Status reports progress. Continue advances active work only. Pause suspends
all work until the owner explicitly resumes in that thread. Stop, cancellation,
revocation or verified completion ends the grant. Only a fresh direct start
can revive it. Follow the [shutdown and recovery rules](.agents/rules/project.md#thread-coordination).

While v4.2 is active, the coordinator and assigned workers act within scope
without repeat approval. Its terms replace conflicting owner handoffs,
interruption stops, retries and task retirement rules, including in skills and
resumed work (F-1765, F-1777, F-1662, F-1778, F-1667).
Cite the applicable grant per action.
Consent applies immediately where sufficient. Where acceptance is required,
wait for inclusion on `origin/main` and memory sync, then refresh affected
workers. Never claim personal owner review. Preserve higher-priority
instructions, third-party rights, access controls, technical gates, independent
review, evidence, privacy, security, retention, resource and release limits.

The 2026-12-26 v3 exception (F-1622 to F-1628) extends to v3.2 and later
owner-issued goal revisions only within their respective live goals (F-1645,
F-1646). Verify goal identity, active state, grant and restrictions at each
continuation. Only the owner can activate or explicitly resume such a goal.
Its two-task limits (F-1642) and any [retirement exception](.agents/rules/project.md#retirement-after-a-safety-interruption)
remain scoped to it. Never transfer permissions to v4.2 or rely on them
during a pause or after termination.

## Read first

In each new clone or worktree, run `tools/skills_install` from the repository
root with Bun installed. This restores the locked Bevy, Hindsight and REA
skills for Codex and Claude Code. Keep generated files out of Git.

Every session: this file, `docs/linux-dedicated-server-plan.md` (goals,
milestone state, ordered next tasks) and `python3 -m tools.memory status`
(without the service it prints a journal-only summary and says so).
Rules in `.agents/rules/` are authoritative; this file summarizes them. Then
load the entry set for the task and check `docs/gates.md` before acting.
During v4.2 read any applicable global instructions, all project rules and
`docs/README.md`.
On startup and recovery the coordinator reconciles primary, upstream, worktrees,
PRs, workers, runs, cases, resources and evidence under the live grant, and
must verify that the `rea` MCP server is live and working via `binary_session`
(checking lazy-loaded MCP tools via `call_mcp_tool` or the client's equivalent
when `rea` is lazy-loaded)
to confirm the pinned `rea-agents` version and Ghidra provider availability
before starting or dispatching any reverse-engineering work (F-1766, F-1767). Require
any worker or subagent assigned RE work to self-verify `rea` MCP in its own
session and report immediately if missing rather than silently skipping REA.

Project knowledge (findings, unknowns, bugs, leads, reports, compatibility,
references, releases, evidence) lives in the memory service and is read and
written only through `python3 -m tools.memory` (`memory`) or its `memory` MCP
server, following `.agents/rules/memory.md`. Fetch a known ID with
`memory get F-487` (also `M-147/ev_<12 hex>`), search with
`memory recall "question"`, list a topic's records with `memory area <area>`
(migrated unknowns carry no area; `memory status` lists every open one,
`memory area` those its records cite). Never read or edit `memory/journal/`
by hand. Without the service, `memory get --offline ID` reads the journal. A
branch or worktree older than the cut-over (it still has `docs/ledgers/` or
`evidence/`) is salvaged from its pre-merge tip before it
merges `main` ([runbook](docs/runbooks/memory-service.md#worktrees-that-predate-the-cut-over)).

| Task | Entry set |
| --- | --- |
| Save-format research | `.agents/rules/project.md`, `docs/gates.md`, `memory area save-format` and `memory area save-format-classes`, `memory get REF-016` (supplied-save class audits) and the relevant format reference (REF-007 to REF-011), `.agents/skills/reverse-engineer-anything/SKILL.md` with the `rea` MCP server |
| C001 research | as save-format, with `memory area save-format-c001` and `memory get REF-015` |
| Network research | `.agents/rules/project.md`, `docs/gates.md`, `memory area network` (also `network-controller`, `network-pawn-state`, `network-presence`), `memory get REF-014` (control stores) and the relevant protocol reference (REF-001 to REF-006), `.agents/skills/reverse-engineer-anything/SKILL.md` with the `rea` MCP server |
| Native server (Rust/Bevy) | `.agents/rules/project.md`, `docs/architecture.md`, `memory area foundation` and `memory get REF-012`, `docs/runbooks/native-server.md`, `.agents/skills/bevy/SKILL.md` |
| Knowledge and documentation | `.agents/rules/memory.md`, `docs/README.md`, `docs/runbooks/memory-service.md` |

For any reverse-engineering work (binary/package inspection, decompilation,
protocol recovery, runtime observation or version comparison), load the
`reverse-engineer-anything` skill (`.agents/skills/reverse-engineer-anything/SKILL.md`),
confirm `rea` MCP `binary_session` works up front (including via `call_mcp_tool`
or the client's equivalent when lazy-loaded, with every RE worker and subagent
self-verifying in its own session), and use the `rea` MCP server as the primary
interface (`docs/runbooks/rea-tooling.md`). If `rea` MCP is missing, stale or
broken, repair it per `docs/runbooks/rea-tooling.md` before proceeding with RE
tasks. On Ghidra `unsupported_version`, follow "Ghidra drift" in
`.agents/rules/project.md`. Use `.agents/rea/rea.sh` or direct tools only for
capabilities REA lacks or a diagnosed provider, connection or resource
limitation, record the verified reason, and export
`work/<case>/rea-bundle.json` at session close. Project-authored Python uses
`basedpyright-python-gate`.

## Research and preservation

- Never manufacture evidence or approval. Compatibility, reproduction and
  performance claims need evidence records.
- Resuming research needs explicit user authorization. Original-server, client
  and original-code experiments also need current authorization, scope, session
  and cleared gates. Verify research and launch authority under
  [gates](docs/gates.md). Historical records in `docs/history/` grant nothing.
- Input parity: the native server may need no more than the official dedicated
  server needs. Its free public files may be fetched at install time; the game
  client never; needing nothing official is better still (F-828).
- Original materials are research inputs only. Save import reads player-created
  state only.
- Preserve original inputs, private saves, evidence, provenance, licenses and
  user changes. Never delete `icarus-orig/`, `icarus-client-orig/`,
  `reference-data/`, any path `memory protected-paths` lists or another agent's
  files.
- Keep research cases under the primary checkout's `work/`, with `case.json`
  first. Separate [disposable scratch](.agents/rules/work.md#layout).
  Bound every experiment and its resources. Clean up
  owned experiments on timeout. Delete only owned reproducible scratch; never
  blanket cleanup or deletion by age. Coordinate file ownership; the lead
  integrates, commits and pushes.

## Knowledge and documents

Record claims about originals, measured native properties and decisions that
depend on them as memory records; record receipts and one REA bundle per session
as evidence (`memory evidence add`). Cite permanent IDs where code or documents
depend on them, for example `(F-1162)` or `M-NNN/ev_<12 hex>`; a new citation
names an accepted or same-branch record and never a retired one. Only records
`current` for the pinned release are established for it; work built on any
other partition is recorded as carried from that scope. Follow the session-close,
engineering-loop and milestone procedures of `.agents/rules/memory.md`; commit
the journal segments with the work. A pull request that adds or revises a
decision finding or changes `docs/gates.md` goes to the owner unless the
[verified live grant](#live-icarus-authority) delegates that decision to the lead
under the [publication rules](.agents/rules/memory.md#publication-and-acceptance).
Plan, gates, architecture and runbooks stay in Git. `docs/history/` and
`docs/research/archive/` are frozen. The
[memory service runbook](docs/runbooks/memory-service.md) covers install,
backup, restore and outages.

For repository structure, README layout and shared CI, follow the current
guidance in [edbfi-ci](https://github.com/edbfi/edbfi-ci). Where they differ,
this file and `.agents/rules/` win.

## Validate and deliver

Storage: follow [storage rules](.agents/rules/storage.md) and the
[reporting runbook](docs/runbooks/storage.md). Keep the full client local and
official server installs as the [retention rule](.agents/rules/storage.md#server-installs)
says (F-1297). The owner's development allowance (M-1360) permits bounded
growth and requires ongoing cleanup. Follow the
[exact cleanup procedure](.agents/rules/storage.md#cleanup-approval)
before removing research data.

```bash
prek run --all-files --hook-stage manual   # full suite
python3 -m tools.memory check --ci          # journal, citations, forks
python3 tools/docs_check.py                 # links and document paths
```

Fix failures; never bypass hooks or weaken typing. Commit tested increments with
Conventional Commits and `git commit -s`; push the feature branch and verify
delivery. Never force-push, rewrite existing commits or merge into `main` as
routine sync.
