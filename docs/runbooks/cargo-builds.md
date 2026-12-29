# Cargo builds

Requires Git and pinned Python 3.15.

```bash
python3 tools/cargo_guard.py build --locked
```

Supports `check`/`test`, filters, release, no-run, JSON/quiet and trailers.
Two jobs; unchanged profiles. Checkout-local targets; serialized builds.
Preserve guard locks/state. `--hold-target -- COMMAND` leases exclude cleanup for bounded
short-lived commands (30 minutes maximum). Servers, soaks and `cargo run` need a separately scoped, bounded procedure;
they do not cooperate with leases. Process detection is best effort, not
cleanup protection.

Legacy targets need `--inventory`, then reviewed exact-path
`--adopt-target /absolute/checkout/target`; next build fully retires them using
Cargo. `--retire-target` requests retirement. Failed artifacts stay reusable; interrupted cleanup retries. Adding, removing or renaming a target root also
forces a cold rebuild, including dependencies. Add ordinary tests as domain
modules to retain warm reuse.

Own cap: 16 GiB (provisional; owner storage allowance M-1360); growth reserve:
min(8 GiB, remaining cap), minimum 2 GiB headroom. Local disk floor: 30 GiB. CI explicitly sets
`ICARUS_CARGO_GUARD_POLICY=ci` for a 4 GiB floor; `CI=true` changes nothing.

Host target budget: 24 GiB over all Cargo targets on the host (F-1298): this
checkout's, every registered worktree's and every unregistered checkout's (the
storage ledger's rule). A local build is refused, with nothing built or
cleaned, while the sum is above it or cannot be measured. The refusal lists
each non-empty target largest first with branch, size and newest write. Retire
your own target with the command it prints. Follow [target ownership](#target-ownership)
for other checkouts. `--inventory` prints
the sum and the budget. Retirement, adoption, `--hold-target` and the CI policy
are not subject to it. Disk refusals state the free bytes and the requirement.
Cleanup never removes a path `python3 -m tools.memory protected-paths` lists
(the evidence pins of every worktree's journal); unreadable pins hold the
target. Contracts: [guard contracts](../../tools/cargo_guard.py).

Local measurements: M-1184.

## Target ownership

By default report other targets to the owner for exact-path approval. Preserve
unregistered checkouts. With [verified live authority](../../CLAUDE.md#live-icarus-authority)
under v4.2 (F-1702) or the earlier goal within its own scope (F-1635),
the lead may adopt an idle, relinquished cache of another registered project
checkout. Verify documented release or transfer. Follow
[cleanup approval](../../.agents/rules/storage.md#cleanup-approval) for
the exact path, including independent review, protection and lease checks.
Run inventory, any required adoption and retirement only with that checkout's
own guard. Preserve the checkout and source.
