#!/usr/bin/env bash
# Manual, billable probe for native conversation resume (RM-211 package 211-P0).
# Not run automatically during implementation or CI; v1.88.0 shipped without
# running it (owner decision D10), so its results are not part of the release.
#
# Usage:
#   bash scripts/live-test/native-resume-probe.sh init /absolute/new/probe-dir
#   (log in with the printed isolated commands, once per CLI you want to probe)
#   bash scripts/live-test/native-resume-probe.sh run /absolute/probe-dir codex|grok
#
# Optional: CODEX_PROBE_BIN / GROK_PROBE_BIN (absolute binaries).
# The probe never copies host credentials or config. HOME, CODEX_HOME,
# GROK_HOME and DUDUCLAW_HOME all point inside the probe directory.
#
# What `run` reports (stdout, one line per step; prompts, answers, tokens and
# session ids are never printed):
#   turn1: ok|fail            first turn started a new session
#   session-id: found|missing a session id could be read back for resume
#   turn2: ok|fail            second turn resumed that session
#   cache: up|flat|unknown    cached input tokens on turn 2 vs turn 1
#   missing-session: exact|different|fail
#                             whether resuming a random id prints the exact
#                             diagnostic the gateway matches (see
#                             runtime/codex/native_resume.rs and
#                             runtime/grok/native_resume.rs)
set -euo pipefail
umask 077

mode=${1:-}
probe_root=${2:-}
cli=${3:-}
usage() { echo 'Usage: native-resume-probe.sh init DIR | run DIR codex|grok  (DIR absolute)' >&2; exit 2; }
[[ "$probe_root" == /* ]] || usage
case "$mode" in
  init) [[ $# == 2 ]] || usage ;;
  run) [[ $# == 3 && ( "$cli" == codex || "$cli" == grok ) ]] || usage ;;
  *) usage ;;
esac

codex_bin=$(command -v "${CODEX_PROBE_BIN:-codex}" || true)
grok_bin=$(command -v "${GROK_PROBE_BIN:-grok}" || true)

if [[ "$mode" == init ]]; then
  mkdir -m 700 -- "$probe_root"
  mkdir -m 700 -- "$probe_root/os-home" "$probe_root/os-home/.codex" "$probe_root/os-home/.grok" \
    "$probe_root/os-home/.duduclaw" "$probe_root/work"
  printf '%s\n' 'native-resume-probe-v1' > "$probe_root/.probe-root"
  envline="env -i PATH=$(printf %q "$PATH") HOME=$(printf %q "$probe_root/os-home") CODEX_HOME=$(printf %q "$probe_root/os-home/.codex") GROK_HOME=$(printf %q "$probe_root/os-home/.grok") DUDUCLAW_HOME=$(printf %q "$probe_root/os-home/.duduclaw")"
  echo 'Log in inside the isolated environment (only the CLIs you will probe):'
  if [[ -n "$codex_bin" ]]; then printf '  %s %q login --with-api-key   # paste a TEST key on stdin\n' "$envline" "$codex_bin"; fi
  if [[ -n "$grok_bin" ]]; then printf '  %s %q login\n' "$envline" "$grok_bin"; fi
  printf 'Then run:\n  bash %q run %q codex|grok\n' "$0" "$probe_root"
  exit 0
fi

[[ -f "$probe_root/.probe-root" ]] || { echo 'not a probe directory (run init first)' >&2; exit 2; }
cd "$probe_root/work"
run_isolated() {
  env -i PATH="$PATH" HOME="$probe_root/os-home" CODEX_HOME="$probe_root/os-home/.codex" \
    GROK_HOME="$probe_root/os-home/.grok" DUDUCLAW_HOME="$probe_root/os-home/.duduclaw" "$@"
}
cached_tokens() { grep -Eo '"(cached_input_tokens|cache_read_input_tokens)" *: *[0-9]+' "$1" | grep -Eo '[0-9]+$' | tail -1; }
out1="$probe_root/turn1.jsonl"; out2="$probe_root/turn2.jsonl"; miss="$probe_root/missing.txt"
p1='Remember the word heron. Reply with only: ok'
p2='Which word did I ask you to remember? Reply with one word.'

if [[ "$cli" == codex ]]; then
  [[ -n "$codex_bin" ]] || { echo 'codex binary not found' >&2; exit 2; }
  if run_isolated "$codex_bin" exec --json --skip-git-repo-check "$p1" > "$out1" 2>/dev/null; then echo 'turn1: ok'; else echo 'turn1: fail'; exit 1; fi
  sid=$(grep -Eo '"thread_id" *: *"[^"]+"' "$out1" | head -1 | sed -E 's/.*"([^"]+)"$/\1/' || true)
  if [[ -n "$sid" ]]; then echo 'session-id: found'; else echo 'session-id: missing'; exit 1; fi
  if run_isolated "$codex_bin" exec --json --skip-git-repo-check resume "$sid" "$p2" > "$out2" 2>/dev/null; then echo 'turn2: ok'; else echo 'turn2: fail'; fi
  bogus=$(uuidgen | tr 'A-Z' 'a-z')
  run_isolated "$codex_bin" exec --skip-git-repo-check resume "$bogus" "$p2" > /dev/null 2> "$miss" || true
  expected="No saved session found with ID $bogus. Run \`codex exec\` without \`resume\` to start a new session."
else
  [[ -n "$grok_bin" ]] || { echo 'grok binary not found' >&2; exit 2; }
  sid=$(uuidgen | tr 'A-Z' 'a-z')
  if run_isolated "$grok_bin" -p "$p1" -s "$sid" --no-memory --output-format json > "$out1" 2>/dev/null; then echo 'turn1: ok'; else echo 'turn1: fail'; exit 1; fi
  echo 'session-id: found'
  if run_isolated "$grok_bin" -p "$p2" -r "$sid" --no-memory --output-format json > "$out2" 2>/dev/null; then echo 'turn2: ok'; else echo 'turn2: fail'; fi
  bogus=$(uuidgen | tr 'A-Z' 'a-z')
  run_isolated "$grok_bin" -p "$p2" -r "$bogus" --no-memory > /dev/null 2> "$miss" || true
  expected="No session found with ID $bogus"
fi

c1=$(cached_tokens "$out1" || true); c2=$(cached_tokens "$out2" || true)
if [[ -n "$c1" && -n "$c2" ]]; then
  if (( c2 > c1 )); then echo 'cache: up'; else echo 'cache: flat'; fi
else
  echo 'cache: unknown'
fi
if grep -qxF "$expected" "$miss"; then echo 'missing-session: exact'
elif [[ -s "$miss" ]]; then echo 'missing-session: different'
else echo 'missing-session: fail'; fi
# Raw outputs stay private under the probe directory for manual inspection.
