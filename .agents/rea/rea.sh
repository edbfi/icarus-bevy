#!/usr/bin/env bash
# Use this repository's pinned REA runtime and existing analysis tools.
set -euo pipefail
rea_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
# Ignored installs are absent from new worktrees, so share the main checkout's.
rea_main="$(git -C "$rea_root" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)"
rea_main="${rea_main:+$(dirname -- "$rea_main")}"
# Print the checkout's path when it exists there, else the main checkout's.
rea_installed() {
  if [[ ! -e "$rea_root/.agents/rea/$1" && -n "$rea_main" && -e "$rea_main/.agents/rea/$1" ]]; then
    printf '%s\n' "$rea_main/.agents/rea/$1"
  else
    printf '%s\n' "$rea_root/.agents/rea/$1"
  fi
}
rea_entry="$(rea_installed node_modules/rea-agents/scripts/rea.mjs)"
if [[ ! -f "$rea_entry" ]]; then
  echo 'Install REA first: npm ci --prefix .agents/rea --cache .agents/rea/.npm-cache' >&2
  exit 1
fi
if [[ "$rea_entry" != "$rea_root/.agents/rea/node_modules/rea-agents/scripts/rea.mjs" ]]; then
  rea_pinned="$(sed -n 's/.*"rea-agents": *"\([^"]*\)".*/\1/p' "$rea_root/.agents/rea/package.json" 2>/dev/null || true)"
  rea_shared="$(sed -n 's/^  "version": *"\([^"]*\)".*/\1/p' "${rea_entry%/scripts/rea.mjs}/package.json" 2>/dev/null || true)"
  echo "rea.sh: using REA ${rea_shared:-unknown} from $rea_main" >&2
  if [[ "$rea_pinned" != "$rea_shared" ]]; then
    echo "rea.sh: this checkout pins REA ${rea_pinned:-unknown}; run npm ci --prefix .agents/rea --cache .agents/rea/.npm-cache" >&2
  fi
fi
# Prefer the checkout's Ghidra before the shared fallback.
rea_ghidra_current="${REA_GHIDRA_ROOT:-${XDG_DATA_HOME:-$HOME/.local/share}/rea-ghidra}/current"
rea_checkout_ghidra_current="$(rea_installed ghidra/current/support/analyzeHeadless)"
rea_checkout_ghidra_current="${rea_checkout_ghidra_current%/support/analyzeHeadless}"
if [[ -z "${REA_GHIDRA_ROOT:-}" && -f "$rea_checkout_ghidra_current/support/analyzeHeadless" ]]; then
  rea_ghidra_current="$rea_checkout_ghidra_current"
fi
if [[ -z "${GHIDRA_INSTALL_DIR:-}" && -f "$rea_ghidra_current/support/analyzeHeadless" ]]; then
  GHIDRA_INSTALL_DIR="$(cd -- "$rea_ghidra_current" && pwd -P)"
  export GHIDRA_INSTALL_DIR
  # Name the override so a stale link shows up in session logs.
  echo "rea.sh: using Ghidra $GHIDRA_INSTALL_DIR from $rea_ghidra_current" >&2
fi
rea_checkout_jdk="$(rea_installed jdk/bin/java)"
rea_checkout_jdk="${rea_checkout_jdk%/bin/java}"
if [[ -z "${JAVA_HOME:-}" && -x "$rea_checkout_jdk/bin/java" ]]; then
  export JAVA_HOME="$rea_checkout_jdk"
  echo "rea.sh: using checkout JDK $JAVA_HOME" >&2
fi
if command -v brew >/dev/null 2>&1; then
  brew_prefix="$(cd -- "$(dirname -- "$(command -v brew)")/.." && pwd)"
  if [[ -z "${GHIDRA_INSTALL_DIR:-}" ]]; then
    rea_ghidra="$brew_prefix/opt/ghidra"
    [[ -f "$rea_ghidra/libexec/support/analyzeHeadless" ]] || rea_ghidra="$(brew --prefix ghidra 2>/dev/null || true)"
    if [[ -f "$rea_ghidra/libexec/support/analyzeHeadless" ]]; then
      export GHIDRA_INSTALL_DIR="$rea_ghidra/libexec"
    fi
  fi
  if [[ -z "${JAVA_HOME:-}" ]]; then
    # Use the JDK line the selected Ghidra declares, else Homebrew's newest.
    rea_java_min="$(sed -n 's/^application\.java\.min=//p' "${GHIDRA_INSTALL_DIR:-/nonexistent}/Ghidra/application.properties" 2>/dev/null || true)"
    for rea_java in ${rea_java_min:+"openjdk@$rea_java_min"} openjdk; do
      if [[ -x "$brew_prefix/opt/$rea_java/libexec/bin/java" ]]; then
        export JAVA_HOME="$brew_prefix/opt/$rea_java/libexec"
        break
      fi
    done
    # Homebrew may keep only a versioned newer JDK (for example openjdk@25).
    # Prefer the closest installed line meeting Ghidra's declared minimum.
    if [[ -z "${JAVA_HOME:-}" && "$rea_java_min" =~ ^[1-9][0-9]*$ ]]; then
      rea_java_selected=""
      for rea_java_home in "$brew_prefix"/opt/openjdk@*/libexec; do
        rea_java_line="${rea_java_home%/libexec}"
        rea_java_line="${rea_java_line##*@}"
        if [[ "$rea_java_line" =~ ^[1-9][0-9]*$ && -x "$rea_java_home/bin/java" ]] &&
          (( rea_java_line >= rea_java_min )) &&
          [[ -z "$rea_java_selected" || "$rea_java_line" -lt "$rea_java_selected" ]]; then
          rea_java_selected="$rea_java_line"
          export JAVA_HOME="$rea_java_home"
        fi
      done
    fi
  fi
fi
rea_checkout_tshark="$(rea_installed wireshark/bin/tshark)"
rea_checkout_capinfos="$(rea_installed wireshark/bin/capinfos)"
if [[ -z "${REA_TSHARK_COMMAND:-}" && -x "$rea_checkout_tshark" ]]; then
  export REA_TSHARK_COMMAND="$rea_checkout_tshark"
fi
if [[ -z "${REA_CAPINFOS_COMMAND:-}" && -x "$rea_checkout_capinfos" ]]; then
  export REA_CAPINFOS_COMMAND="$rea_checkout_capinfos"
fi
cd -- "$rea_root"
exec node "$rea_entry" "$@"
