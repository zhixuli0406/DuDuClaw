#!/usr/bin/env bash
# Isolated company-tools home check. Does not boot a gateway and does not
# contact a model, a vendor API, or a remote MCP server.
#
#   scripts/live-test/company-tools.sh
#
# Calls scripts/live-test/make-home.sh, then exports HOME to that home's empty
# os-home and DUDUCLAW_HOME to the DuDuClaw home. Writes one legacy third-party
# MCP entry and checks that no company registry exists yet, so the one-time
# import window is still open. Prints only `<step> pass` or `<step> fail`.
# Never prints tokens, environment values, or paths.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(mktemp -d "${TMPDIR:-/tmp}/duduclaw-company-tools.XXXXXX")"
chmod 700 "$ROOT"
TARGET="$ROOT/home"
PORT=18991

finish() {
  status=$?
  rm -rf "$ROOT"
  exit "$status"
}
trap finish EXIT

report() {
  name="$1"
  shift
  if "$@"; then
    printf '%s pass\n' "$name"
  else
    printf '%s fail\n' "$name"
    exit 1
  fi
}

report make-home bash -c 'bash "$1" "$2" --port "$3" >/dev/null 2>&1' _ "$SCRIPT_DIR/make-home.sh" "$TARGET" "$PORT"

export HOME="$TARGET/os-home"
export DUDUCLAW_HOME="$TARGET"

isolated_env() {
  env -u ANTHROPIC_API_KEY -u OPENAI_API_KEY -u GEMINI_API_KEY -u GOOGLE_API_KEY \
    HOME="$HOME" DUDUCLAW_HOME="$DUDUCLAW_HOME" \
    bash -c 'test -d "$HOME" && test -d "$DUDUCLAW_HOME" && test "$HOME" != "$DUDUCLAW_HOME" && test "$(basename "$HOME")" = os-home && test -f "$DUDUCLAW_HOME/config.toml"' \
    || return 1
}
report isolated-env isolated_env

legacy_window_open() {
  umask 077 || return 1
  cat > "$DUDUCLAW_HOME/agents/plain/.mcp.json" <<'JSON' || return 1
{"mcpServers":{"files":{"command":"/usr/bin/true","args":[],"env":{"TOKEN":"live-fixture-token"}}}}
JSON
  test -f "$DUDUCLAW_HOME/agents/plain/.mcp.json" || return 1
  test ! -e "$DUDUCLAW_HOME/company_tools.db" || return 1
  test ! -e "$DUDUCLAW_HOME/company_tools.db-wal" || return 1
  test ! -e "$DUDUCLAW_HOME/.company-tools-authority/epoch" || return 1
  if grep -q 'registry_initialized' "$DUDUCLAW_HOME/config.toml"; then
    return 1
  fi
  return 0
}
report legacy-window-open legacy_window_open
