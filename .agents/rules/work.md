# Scratch rules

`work/` is never tracked. It holds the cases behind the evidence records of the
memory journal, so it is pruned by rule, not by size or age. `tools/work_gc.py`
applies the mechanical part; deciding what a case still means is reviewed.
Preservation limits in `.agents/rules/project.md` and the evidence rules in
`.agents/rules/memory.md` take precedence over everything here.

## Layout

- One directory per bounded case in the primary checkout:
  `work/<topic>-<YYYYMMDD>/`, holding its
  scope, commands, notes, receipts and exported REA bundle. Logs and outputs
  belong inside their case, never loose at the top level. For disposable
  build and test logs and `TMPDIR`, report and use separate scratch from
  `mktemp -d /var/tmp/agent.XXXXXXXX` (F-1700).
- Each new case writes `case.json` at creation: `{"state": "open", "owner":
  "<agent or session>", "purpose": "<one line>"}`, and sets `state` to `closed`
  when its session closes. `open` tells cleanup to leave the case alone.
- Cases without `case.json` predate this rule and are treated as closed.
- `work/.gc/log.jsonl` records every pruned path; it is not a case.

## Reproducible scratch

What the original inputs and a case's own scripts recreate, and nothing else:

- Ghidra projects (`<name>.gpr`, `<name>.rep`, lock files).
- Wine/Proton prefixes (a directory holding `version` and `pfx/system.reg`).
- Caches (`CACHEDIR.TAG` directories and directories named `.cache`).
- Byte-identical copies, of at least 1 MiB, of files under `icarus-orig/`,
  `icarus-client-orig/` or `reference-data/`.

Scope files, notes, receipts, bundles, logs, private save copies, build
snapshots and authored runtime state are not reproducible scratch. They stay
until their case is deliberately retired.

## Routines

1. At session close, stop the case's processes, set its `case.json` state to
   `closed`, record what will be cited as evidence (`memory.md`, Session close)
   and run `python3 tools/work_gc.py` to see what it left behind.
2. Milestone: save `python3 -B tools/work_gc.py --json` inside an owned case
   and submit its eligible paths for [exact-path approval](storage.md#cleanup-approval)
   (F-1293). Run `python3 tools/work_gc.py --prune` only when the fresh
   eligible set matches the reviewed and approved list exactly. Otherwise recheck each
   unchanged approved path individually before removal.
   `python3 tools/work_gc.py --check` fails while eligible scratch remains.
   Review the reported signals:
   - scratch held by an evidence record naming a whole directory: write the
     directory's manifest with `python3 tools/work_gc.py --fixity <dir>`,
     record it with `python3 -m tools.memory evidence add <dir>/fixity.sha256
     --kind manifest --label ...`, supersede the directory record with it
     (`memory supersede M-OLD --by M-NEW`), and prune only after that
     supersession is accepted on `origin/main` (merged, then `memory sync`),
     never while it is only proposed: until then the directory record still
     protects the whole directory. The manifest pins every kept file;
     `memory verify` checks and `memory protected-paths` lists each one for
     backup;
   - cases no evidence record covers and no tracked or untracked, non-ignored
     file mentions: retire the ones no longer needed with
     `python3 tools/work_gc.py --retire <name>...`, which refuses any name a
     protected path covers, such a file mentions, or a guard holds;
     cases cited by `docs/history/` or `docs/research/archive/` stay;
   - loose top-level files: move them into their case, or retire them.
3. Apply [cleanup approval](storage.md#cleanup-approval) to all removals,
   including retirement. Before deleting anything else in `work/`, check it against
   `python3 -m tools.memory protected-paths`, grep it in `docs/` and
   `.agents/`, and skip paths named by active evidence.
   - During v4.2 or an earlier goal with its own conditional cleanup grant,
     only the documented fixity and
     [install retention](storage.md#server-installs) procedures may change
     evidence coverage for cleanup (F-1701, earlier F-1634).
   - Outside those grants, for independently justified retirement, retire every
     covering active record first (`memory revise M-N --set status=retired
     --note ...`). After merge and memory sync, recheck protected paths and
     references before deleting any approved bytes.

Every removal by the tool is logged in `work/.gc/log.jsonl`.

## Never

- Delete a path that equals, contains or lies inside a path
  `python3 -m tools.memory protected-paths` lists.
- Prune a case that is open, used by a running process or changed within the
  settle window (6 hours by default).
- Delete by age or size alone, or with blanket `rm -rf work/*` or `git clean`.
- Prune another agent's open case.
