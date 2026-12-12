# SPDX-License-Identifier: AGPL-3.0-or-later
set shell := ["bash", "-euo", "pipefail", "-c"]

# List the recipes
default:
    @just --list

# Install this repository's Git hooks
hooks-install:
    prek install

# Preview bevy updates with --check or review and apply interactively
[no-exit-message]
[positional-arguments]
skills-update *args:
    @python3 tools/skills_update.py "$@"

# Restore locked project skills for Codex and Claude Code
skills-install:
    tools/skills_install

# Run the full manual prek suite, including guarded Rust checks (Linux)
check: _require-linux
    prek run --all-files --hook-stage manual

# Check documentation links and structure
docs-check:
    python3 tools/docs_check.py

# Validate memory records offline
memory-check:
    python3 -m tools.memory check --ci

# Build the release server (Linux)
build: _require-linux
    python3 tools/cargo_guard.py build --release --locked

# Test the workspace and all targets (Linux)
test: _require-linux
    python3 tools/cargo_guard.py test --workspace --all-targets --locked

_require-linux:
    @[[ "$(uname -s)" == Linux ]] || { echo "Guarded Rust commands require Linux." >&2; exit 1; }
