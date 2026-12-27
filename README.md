<p align="center">
  <img src="assets/icarus-bevy.svg" alt="icarus-bevy logo" width="160" height="160">
</p>

<h1 align="center">icarus-bevy</h1>

<p align="center"><strong>Independent native Linux dedicated-server research in Rust and Bevy.</strong></p>

<p align="center">
  <a href="https://github.com/edbfi/icarus-bevy/blob/main/LICENSE">
    <img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-blue?style=flat" alt="License: AGPL-3.0-or-later">
  </a>
  <a href="https://github.com/bevyengine/bevy" title="Bevy engine source">
    <img src="https://img.shields.io/badge/Bevy-232326?style=flat&amp;logo=bevy&amp;logoColor=white" alt="Bevy">
  </a>
  <a href="https://github.com/rust-lang/rust" title="Rust language source">
    <img src="https://img.shields.io/badge/Rust-CE422B?style=flat&amp;logo=rust&amp;logoColor=white" alt="Rust">
  </a>
  <a href="https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/" title="Linux kernel source">
    <img src="https://img.shields.io/badge/Linux-FCC624?style=flat&amp;logo=linux&amp;logoColor=black" alt="Linux">
  </a>
  <a href="https://github.com/edbfi/icarus-bevy/actions/workflows/ci.yml?query=branch%3Amain"><img src="https://img.shields.io/github/actions/workflow/status/edbfi/icarus-bevy/ci.yml?branch=main&amp;event=push&amp;label=CI&amp;style=flat" alt="CI"></a>
</p>

**This currently runs a headless foundation, not an ICARUS-compatible server.**
Networking, authentication, gameplay, original-world compatibility and
official-save import remain unimplemented and unvalidated. Offline research has resumed; milestone state and next tasks are in the
[plan](docs/linux-dedicated-server-plan.md#milestone-state).

## Quick start

Requires native Linux, Git, Python 3.15 and Rust 1.100.0 (pinned with Rustfmt and Clippy). Bevy
0.20.1 runs headless; no GPU, display, original game files or Proton are needed.

```bash
python3 tools/cargo_guard.py build --release --locked
python3 tools/cargo_guard.py --hold-target -- target/release/icarus-server check-config --config config/server.example.toml
python3 tools/cargo_guard.py --hold-target -- target/release/icarus-server run --data-dir work/smoke-world --max-ticks 10
```

The [native server runbook](docs/runbooks/native-server.md) covers configuration,
persistence, recovery and save inspection.

**Experimental data inputs:** protocol row identities come from the free
official dedicated server (Steam app 2089300);
`icarus-server install-official-data --data-dir DIR` downloads them anonymously
without steamcmd or prompts. The installer uses the cwd-relative
`config/release.toml` by default, checks the fetched app and build against that
pin before writing, and accepts `--release-profile PATH` for another location.
After an official update, qualify and pin the new build before rerunning. Gameplay values
must be independently authored in `network.authored_gameplay`; packaged
gameplay tables are not runtime inputs. Nothing original is bundled here.

## Documentation

The [documentation map](docs/README.md) lists the documents kept in Git: plan,
gates, architecture and runbooks. Findings, unknowns, bugs, references and
evidence are project records in the memory service, read and written only
through `python3 -m tools.memory` ([memory rules](.agents/rules/memory.md)).

## Contributing

Put [uv](https://docs.astral.sh/uv/) and prek 0.5.0 or later on your PATH.
Project scripts use the managed interpreter pinned in `.python-version`.
The basedpyright, privileged-jobs and just-check hooks accept any uv-managed Python 3.15 patch release.

```bash
prek install
prek run --all-files --hook-stage manual
```

With [just](https://just.systems/) installed, run `just` to list shortcuts.
`just hooks-install` and `just check` run the commands above. The full check,
build and test recipes require Linux. For individual checks, use
`just docs-check` or `just memory-check`. Run `just skills-install` to restore
the locked project skills. Save any local edits before a frozen restore.

Preview a Bevy skill update with `just skills-update --check` (0 unchanged,
1 available, 2 error). Run `just skills-update` in a terminal to review the
diff and confirm. Check the Bevy API baseline against `Cargo.toml` before
committing `skills-lock.json`. Pull and run `just skills-install` elsewhere.
The prek hook checks pins and ignore rules offline. Upgrade [REA](docs/runbooks/rea-tooling.md)
and [Hindsight](docs/runbooks/memory-service.md) with their runtimes.

Rules for agents and people are in [`.agents/rules/`](.agents/rules/): project
workflow in `project.md`, knowledge and documentation in `memory.md`. Rust checks
use `--locked`; Python helpers pass basedpyright in recommended mode; commits are
signed-off Conventional Commits on feature branches. CI runs the same hooks plus a release
build and headless smoke test with authored fixtures only.

Original files stay under ignored `icarus-orig/`, supplied saves under ignored
`reference-data/`, and generated analysis under ignored `work/`. No original
assets are extracted or reused. Historical research approvals are indexed in
[docs/history](docs/history/authorizations-index.md); none extends a runtime window.

Original code authored for this project by edbfi is licensed under the
[GNU Affero General Public License](LICENSE), version 3 or (at your option) any
later version (`AGPL-3.0-or-later`). Third-party dependencies, vendored tools and
copied skills retain their own licenses and notices, including the
[MIT-licensed reverse-engineer-anything skill](.agents/rea/LICENSE).
