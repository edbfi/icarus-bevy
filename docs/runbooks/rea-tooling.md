# REA tooling and reference environments

Restore REA and the three reference environments. Usage rules:
[project rules](../../.agents/rules/project.md).

## REA runtime

[REA](https://github.com/morluto/rea) is pinned to `rea-agents@7.2.0` in
`.agents/rea/package-lock.json`. Codex uses `.codex/config.toml` and Claude
uses `.mcp.json`. The shared skill lives in
`.agents/skills/reverse-engineer-anything/` and is linked under `.claude/skills/`.
Run `tools/skills_install` with Bun in each checkout to restore the skills
from `skills-lock.json`. This works independently of the REA server.
When updating REA, pin the same published npm archive in the skills lock
and the runtime lock. Check the skill content against the installed package
and update the archive limits in `tools/skills_install` if needed.

Use a Node release allowed by the package's `engines.node` field. Restore the
runtime from the repository root.

```bash
npm ci --prefix .agents/rea --cache .agents/rea/.npm-cache
.agents/rea/rea.sh doctor --provider ghidra --json
```

Restart the client after configuration changes and accept project/MCP trust
prompts. The launcher and client registrations live in the checkout.

### Mandatory startup gate (`binary_session`)

Working `rea` MCP access is mandatory before starting or dispatching any
reverse-engineering work:

1. Call REA's `binary_session` tool on startup and recovery to confirm the live
   MCP server reports the pinned `rea-agents` version (`rea-agents@7.2.0`) and
   Ghidra provider availability. When the client lazy-loads the `rea` MCP server,
   discover and invoke `binary_session` through `call_mcp_tool` (or the
   client's equivalent lazy-tool loader).
2. Require every worker and subagent (including Gemini Helium subagents)
   assigned reverse-engineering work to verify `rea` MCP works via
   `binary_session` in its own session and report immediately if missing, stale
   or broken rather than silently skipping REA.
3. If `rea` MCP is missing, stale or broken, repair it before proceeding with
   RE tasks: reinstall with `npm ci --prefix .agents/rea --cache .agents/rea/.npm-cache`,
   run `.agents/rea/rea.sh doctor --provider ghidra --json`, follow
   [Checkout-local Ghidra](#checkout-local-ghidra) on `unsupported_version`,
   restart the client and re-verify `binary_session`.
4. Use a permitted `.agents/rea/rea.sh` CLI fallback (or direct analysis tools
   only for capabilities REA lacks or a diagnosed provider, connection or
   resource limitation) only after verifying the limitation, document the
   verified reason in the case and retain independent review and session-close
   bundle requirements.

### Checkout-local Ghidra

Follow “Ghidra drift” in the [project rules](../../.agents/rules/project.md#project-local-skills-and-tools)
if doctor reports `unsupported_version`. Download the build doctor recommends
for your host and verify its published SHA-256 before extraction.
[Official Ghidra releases](https://github.com/NationalSecurityAgency/ghidra/releases)

Extract the verified archive into the ignored `.agents/rea/ghidra/` directory.
Set `REA_GHIDRA_RELEASE_DIR` to the extracted directory's basename, then point
`current` at that directory and rerun doctor.

```bash
ln -sfn "$REA_GHIDRA_RELEASE_DIR" .agents/rea/ghidra/current
.agents/rea/rea.sh doctor --provider ghidra --json
```

An explicit `GHIDRA_INSTALL_DIR` takes precedence. An explicit `REA_GHIDRA_ROOT`
selects that root's `current` link. Otherwise the launcher tries the checkout's
`current` link, the main checkout's when in a worktree, the shared
`${XDG_DATA_HOME:-$HOME/.local/share}/rea-ghidra/current` link, then Homebrew.
Check the selected path, version, native decompiler and Java check in the
doctor output before using Ghidra for evidence.

### Checkout-local JDK

A compatible JDK can be installed from a verified Temurin tarball for this host.
Use the full JDK and verify its published SHA-256 before extracting it into
`.agents/rea/jdk/`. [Official Temurin releases](https://adoptium.net/temurin/releases/)

```bash
mkdir -p .agents/rea/jdk
tar -xf "$REA_JDK_ARCHIVE" --strip-components=1 -C .agents/rea/jdk
.agents/rea/jdk/bin/java -version
```

The launcher uses `JAVA_HOME` when set, then tries `.agents/rea/jdk` in the
checkout and, for a worktree, in the main checkout. Doctor
checks the selected JDK against the Ghidra minimum before evidence work. The
Homebrew fallback tries the JDK line named by Ghidra's `application.java.min`,
the unversioned JDK, and then the closest installed newer `openjdk@N`.

### Checkout-local Wireshark

REA 7 requires Wireshark 4.x `tshark` and `capinfos`. Install both tools and
their runtime dependencies under the ignored `.agents/rea/wireshark/` prefix.
[Official Wireshark releases](https://www.wireshark.org/download.html)

On Ubuntu 26.04 amd64, the following Bash commands restore the tested
4.6.10 CLI pair using signed APT repositories. Run from the checkout root with
an empty `.agents/rea/wireshark/` prefix. APT downloads and checks the package
hashes. The Debian source, package lists and build tools are private to the
temporary directory.

```bash
(
  set -eu
  repo="$PWD"
  prefix="$PWD/.agents/rea/wireshark"
  scratch=$(mktemp -d)
  trap 'rm -rf -- "$scratch"' EXIT
  cd "$scratch"
  mkdir -p lists/partial cache/archives/partial apt.conf.d "$prefix/bin"
  cp /var/lib/dpkg/status status
  apt-get download debian-archive-keyring patchelf
  for deb in ./*.deb; do dpkg-deb -x "$deb" tools; done
  key="$scratch/tools/usr/share/keyrings/debian-archive-keyring.gpg"
  snapshot=https://snapshot.debian.org/archive/debian/20261205T000000Z/
  echo "deb [arch=amd64 signed-by=$key check-valid-until=no] $snapshot sid main" > sources.list
  export APT_CONFIG="$scratch/apt.conf"
  printf 'Dir::Etc::parts "%s";\nDir::Etc::main "/dev/null";\n' "$scratch/apt.conf.d" > "$APT_CONFIG"
  apt=(apt-get -o "Dir::Etc::sourcelist=$scratch/sources.list"
       -o Dir::Etc::sourceparts=- -o "Dir::State::lists=$scratch/lists"
       -o "Dir::State::status=$scratch/status" -o "Dir::Cache=$scratch/cache"
       -o Acquire::Languages=none)
  "${apt[@]}" update
  "${apt[@]}" --download-only --yes --no-install-recommends --reinstall install \
    tshark=4.6.10-1 wireshark-common=4.6.10-1
  for deb in cache/archives/*.deb; do dpkg-deb -x "$deb" "$prefix"; done
  for cmd in tshark capinfos; do
    "$scratch/tools/usr/bin/patchelf" --force-rpath --set-rpath '$ORIGIN/../lib/x86_64-linux-gnu' "$prefix/usr/bin/$cmd"
    ln -s "../usr/bin/$cmd" "$prefix/bin/$cmd"
    "$prefix/bin/$cmd" --version
  done
  REA_TSHARK_COMMAND="$prefix/bin/tshark" \
  REA_CAPINFOS_COMMAND="$prefix/bin/capinfos" \
    "$repo/.agents/rea/rea.sh" inspect-pcap-client --json
)
```

The dated Debian snapshot keeps the tested package versions available. Its
source entry permits an expired Release date while APT verifies the archive
signature and package hashes. When qualifying a newer pair, update the
snapshot and the two package versions together.
The launcher honors absolute `REA_TSHARK_COMMAND` and `REA_CAPINFOS_COMMAND`
overrides independently, then uses the corresponding checkout-local tool when
present. REA searches absolute entries on `PATH` for the remaining tools.
In the MCP client, call `inspect_pcap_client` to check both resolved versions.

Worktrees need no setup. For the REA runtime, Ghidra, JDK and Wireshark, the
launcher uses the worktree's own install when present, then the main checkout's.
It warns on stderr when the shared REA differs from the version the worktree
pins. Run the `npm ci` command above in that worktree to use its pinned version.

For a standalone checkout, copy or reinstall the ignored Ghidra, JDK and
Wireshark directories from verified releases. Recreate the Ghidra `current`
link and rerun the readiness checks.

## Failure recovery

For active and resumed [v4.2 work](../../CLAUDE.md#live-icarus-authority)
(F-1682 to F-1689, F-1693 to F-1695),
state the authorized action, inputs, neutral question, limits
and required receipts directly. Record negative and contradictory results.
Classify failures before retrying. Verify the prior run stopped, check for
partial effects and confirm scope, session, quotas and time still permit
the operation. Never bypass enforced controls or retry prohibited actions.
An enforced denial stays in force even if the underlying research is authorized.

- **Transient failure** — respect backoff and retry the identical request
  at most twice if safe.
- **Invalid or ambiguous input** — correct the reported field or missing
  fact without changing intent or scope. Resubmit once if permitted.
- **Missing prerequisite** — fix it within scope and verify clearance.
- **Intermittent or unclear automated guard block on authorized REA work**
  (F-1686) — first distinguish a tool failure from an enforced denial.
  Never reword a request to evade a provider's safety decision. Apply the
  bounded progression only to permitted REA analysis. After checking effects,
  retry once unchanged, clarify the authorized analysis once, then give one
  shorter imperative brief. Preserve inputs, scope and restrictions throughout.
  If still blocked, consider only separately permitted smaller reads or a
  supported alternative under the [project rules](../../.agents/rules/project.md#project-local-skills-and-tools).
  Document any fallback and retain independent review and evidence requirements.
- **Access or permission denial, suspension or prohibition** — stop that
  step, record the exact denial and resume condition, and continue independent
  work. No alternate route overrides a denial.

Log category, request variation, attempt count, outcome and next step or
resume condition in the case. Share one bounded retry budget across workers
and wakes. On exhaustion stop retrying that step, record the blocker and
advance independent work.

## Direct analysis tooling

Ghidra bytes are loader-adjusted. REA requires default auto-analysis. Physical
metadata needs a reviewed bounded fallback and independent input hashes.
Preserve the bytes and producing-version evidence when the current reader
refuses a legacy bundle (M-975). Never repair identifiers or overwrite frozen
bundles.

Use the Homebrew radare2 installation from `Brewfile`. For a justified direct
Ghidra fallback, resolve the launcher's JDK and Ghidra paths in scope.

```bash
JAVA_HOME="$SCOPED_JDK" "$SCOPED_GHIDRA/support/analyzeHeadless" <arguments>
```

PE/PDB readers and other authored helpers: [research helpers](research-helpers.md).

Run `tools/ghidra/TraceBoundedFunctions.java NEW_DIRECTORY START:END_EXCLUSIVE`
with `-noanalysis`. Require `EXPORT_FINISHED.txt`, no `FAILED.txt`, physical-byte
checks and inspected statuses. Pseudocode and listing installation are disabled;
userops, overrides and noncanonical context refuse admission (M-977, M-979).

For a separate raw program, use only the hashed physical fragment with
`-loader BinaryLoader -processor x86:LE:64:default -cspec windows`, its original
VA and positive hexadecimal length. Provider hashing reads the whole input.
Retain PE metadata/prior partial traces; the raw block proves no extent (M-985).

`DecompileFlowFunctions.java` and `ListFlowInstructions.java` use forward
windows; completion proves no whole-function coverage. `struct_ops_methods`
selects inline `TCppStructOps` PDB symbols.

## Evidence at session close

The session bundle is canonical; its evidence record in the memory journal
indexes it ([memory rules](../../.agents/rules/memory.md), Session close).

1. Close `case.json` first. Call the MCP `export_evidence_bundle` tool with
   an absolute `path` ending in
   `work/<case>/rea-bundle.json`. It reports the record and unknown counts.
2. `python3 -m tools.memory evidence add work/<case>/rea-bundle.json --kind
   rea-bundle --label "<what the session observed>"`. The tool allocates the
   `M-NNN`, hashes the file and lists the bundle's records and members.
3. Cite `M-NNN/ev_<12 hex>` in findings and `M-NNN/unk_<12 hex>` in unknowns;
   never paste a full identifier. Proposing a record checks each selector
   against the bundle's members (export layout: F-494).
4. `python3 -m tools.memory verify M-NNN` checks the digest and membership; the
   pre-commit hook verifies every evidence record in staged segments.

Read summary/exact filters, never whole bundles. Get the full ID with
`python3 -m tools.memory get M-NNN/ev_<12 hex>`:

```bash
.agents/rea/rea.sh inspect-evidence-bundle \
  '{"path":"/abs/work/<case>/rea-bundle.json","detail":"summary","filters":{"evidence_id":"ev_<64 hex>"}}'
```

In a live session, use `get_evidence_bundle`, `detail: "summary"` and the same
filters without exporting.

## Private evidence backup

The journal records `local-private` evidence; its bytes stay on the analyst
machine. Back up every protected path outside the repository to
`ICARUS_EVIDENCE_BACKUP`, then prove a scratch-clone restore:

```bash
(set -o pipefail; python3 -m tools.memory protected-paths |
  rsync -a -r --relative --files-from=- ./ "$ICARUS_EVIDENCE_BACKUP/")
git clone -q . "$RESTORE_CHECK" && rsync -a "$ICARUS_EVIDENCE_BACKUP/" "$RESTORE_CHECK/"
(cd "$RESTORE_CHECK" && python3 -m tools.memory verify --all)
```

`--files-from` needs `-r` for recursion. A nonzero exit from `protected-paths`
means unreadable input (named on stderr): treat the backup as incomplete. In
the restore check `verify` resolves paths against the clone; `unavailable` or
`mismatched` names what the backup lacks. Back up after every session adding
evidence. Before deleting any bytes, follow the [evidence retirement and
cleanup rules](../../.agents/rules/work.md#routines), including the limits
on changing evidence coverage under a live grant.

## Reference environments

Maintain three environments:

1. Official server under GE-Proton using the user's Pelican reference at
   `/home/gvps/github/edbfi/pelican-eggs/games-steamcmd/icarus-proton`.
2. Official Windows server using the user's home machine for behavior and fault attribution.
3. Native replacement on Linux with matched workloads and resource limits.

The inspected Pelican egg uses `xvfb-run`/Proton, install app 2089300, runtime
game 1149460 and `Icarus/Saved`. Pin container digest, Proton version, official
build and configuration; disable automatic updates in experiments. Never run its container
installer unchanged on the host.
