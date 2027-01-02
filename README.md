<p align="center">
  <img src="assets/icarus-bevy.svg" alt="icarus-bevy logo" width="160" height="160">
</p>

<h1 align="center">icarus-bevy</h1>

<p align="center">
  <strong>Early research towards an independent ICARUS dedicated server for Linux</strong>
</p>

<p align="center">
  <a href="https://github.com/edbfi/icarus-bevy/actions/workflows/ci.yml?query=branch%3Amain"><img src="https://img.shields.io/github/actions/workflow/status/edbfi/icarus-bevy/ci.yml?branch=main&amp;event=push&amp;label=CI&amp;style=flat" alt="CI"></a>
  <a href="https://github.com/rust-lang/rust" title="Rust language source"><img src="https://img.shields.io/badge/Rust-CE422B?style=flat&amp;logo=rust&amp;logoColor=white" alt="Rust"></a>
  <a href="https://github.com/bevyengine/bevy" title="Bevy engine source"><img src="https://img.shields.io/badge/Bevy-232326?style=flat&amp;logo=bevy&amp;logoColor=white" alt="Bevy"></a>
  <a href="https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/" title="Linux kernel source"><img src="https://img.shields.io/badge/Linux-FCC624?style=flat&amp;logo=linux&amp;logoColor=black" alt="Linux"></a>
  <br>
  <a href="https://github.com/edbfi/icarus-bevy/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--or--later-blue?style=flat" alt="License: AGPL-3.0-or-later"></a>
</p>

> [!IMPORTANT]
> **This is not a working ICARUS server. You cannot play on it.** What runs today is a headless foundation: by default, an empty simulation that reports its status, saves its own state and recovers it after a restart.

The goal is a native server in Rust and Bevy that unmodified ICARUS clients can join, without Proton. Compatibility with the game has not been demonstrated, and official saves cannot be imported. Network sessions exist only as an experiment and are off by default. The [plan](docs/linux-dedicated-server-plan.md#milestone-state) has the current state of the work.

<p align="center">
  <img src="assets/readme/smoke-run.gif" alt="Terminal running icarus-server twice for ten ticks. It reports icarus_compatible and gameplay_ready as false, saves at tick 10, then starts again from tick 10 and saves at tick 20" width="720">
</p>

## Quick start

You need Linux, Git, a C compiler, Python 3.15 and [rustup](https://rustup.rs/). The build asks for 3 GiB of available memory and 38 GiB of free disk space. You don't need a GPU, a display or any game files.

```bash
git clone https://github.com/edbfi/icarus-bevy
cd icarus-bevy
rustup toolchain install
python3 tools/cargo_guard.py build --release --locked
python3 tools/cargo_guard.py --hold-target -- \
  target/release/icarus-server run --data-dir work/smoke-world --max-ticks 10
```

The server runs ten ticks, saves and stops. Run the last command again and it continues from the saved tick.

The [native server runbook](docs/runbooks/native-server.md) covers configuration, recovery, save inspection and the network experiments.

## Official data

This is an unofficial project, not affiliated with RocketWerkz, the developer of ICARUS. It contains no original assets, data tables, binaries or code, and no original assets are extracted or reused.

The quick start needs nothing official. Some experiments use row names from the free dedicated server (Steam app 2089300). `icarus-server install-official-data --data-dir DIR` downloads the file that holds them, anonymously from Steam, and only if the public build matches the one pinned in `config/release.toml`. Gameplay values must be written independently: the packaged gameplay tables are not used.

## Development

You need [uv](https://docs.astral.sh/uv/), Node.js and [prek](https://github.com/j178/prek) 0.5.0 or later. Install the Git hooks, then run every check:

```bash
prek install
prek run --all-files --hook-stage manual
```

Work on a feature branch, with signed-off [Conventional Commits](https://www.conventionalcommits.org/). With [just](https://just.systems/), `just` lists shortcuts for building, testing and the project skills. `just skills-install` restores the skills with [Bun](https://bun.sh/) and can overwrite local edits to them, so save those first.

Never commit original game files or supplied saves. Keep them in the ignored folders `icarus-orig/` and `reference-data/`, and generated analysis in `work/`.

Start with the [documentation map](docs/README.md) and the [project rules](.agents/rules/project.md). Findings and evidence are kept as [project records](.agents/rules/memory.md). Past [research approvals](docs/history/authorizations-index.md) don't cover new runs.

## License

[AGPL-3.0-or-later](LICENSE) for the original code written for this project by edbfi. Dependencies, vendored tools and copied skills keep their own licenses and notices, including the [MIT-licensed reverse-engineer-anything skill](.agents/rea/LICENSE).
