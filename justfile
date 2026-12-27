# SPDX-License-Identifier: AGPL-3.0-or-later
set shell := ["bash", "-euo", "pipefail", "-c"]

# Keep the caller's uv preferences and active environments out of these recipes.
managed_python := 'env -u UV_PYTHON -u UV_PYTHON_PREFERENCE -u UV_MANAGED_PYTHON -u UV_NO_MANAGED_PYTHON -u VIRTUAL_ENV -u CONDA_PREFIX uv run --isolated --no-project --managed-python python'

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
    @{{ managed_python }} tools/skills_update.py "$@"

# Restore locked project skills for Codex and Claude Code
skills-install:
    tools/skills_install

# Run the full manual prek suite, including guarded Rust checks (Linux)
check: _require-linux
    prek run --all-files --hook-stage manual

# Check documentation links and structure
docs-check:
    {{ managed_python }} tools/docs_check.py

# Validate memory records offline
memory-check:
    {{ managed_python }} -m tools.memory check --ci

# Build the release server (Linux)
build: _require-linux
    {{ managed_python }} tools/cargo_guard.py build --release --locked

# Test the workspace and all targets (Linux)
test: _require-linux
    {{ managed_python }} tools/cargo_guard.py test --workspace --all-targets --locked

_require-linux:
    @[[ "$(uname -s)" == Linux ]] || { echo "Guarded Rust commands require Linux." >&2; exit 1; }
