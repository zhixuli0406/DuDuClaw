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
# GROK_HOME and DUDUCLAW_HOME all point inside the probe directory, and Codex
# is forced to file credential storage (no OS keychain), as the gateway does.
# The CLI arguments mirror the gateway's (runtime/codex.rs, runtime/grok.rs).
#
# What `run` reports (stdout, one line per step; prompts, answers, tokens and
# session ids are never printed):
#   turn1: ok|fail            first turn started a new session
#   session-id: found|missing a session id could be read back for resume
#   turn2: ok|fail            second turn resumed that session
#   cache: up|flat|unknown    cached input tokens on turn 2 vs turn 1
#   missing-session: exact|different|fail            (codex)
#   missing-session-plain / -streaming: same values  (grok, both output modes)
#                             whether resuming a random id produces the exact
#                             diagnostic the gateway accepts (same rules as
#                             runtime/codex/native_resume.rs missing_session and
#                             runtime/grok/native_resume.rs missing_session)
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
# Compare physical, case-folded paths (symlinks, "..", case-insensitive APFS).
probe_base=$(basename -- "$probe_root")
[[ "$probe_base" != . && "$probe_base" != .. ]] || usage
probe_parent=$(cd -- "$(dirname -- "$probe_root")" 2>/dev/null && pwd -P) || { echo 'the probe directory parent must exist' >&2; exit 2; }
probe_real=$(printf '%s/%s/' "$probe_parent" "$probe_base" | tr 'A-Z' 'a-z')
if [[ -e "$probe_root" ]]; then
  # An existing DIR may itself be a symlink; resolve it too.
  probe_real=$( (cd -- "$probe_root" 2>/dev/null && pwd -P) | tr 'A-Z' 'a-z')/
  [[ "$probe_real" != / ]] || { echo 'cannot resolve the probe directory' >&2; exit 2; }
fi
home_real=$(cd -- "$HOME" 2>/dev/null && pwd -P) || { echo 'cannot resolve HOME' >&2; exit 2; }
for name in .duduclaw .codex .grok; do
  real="$home_real/$name"
  resolved=$real
  if [[ -d "$real" ]]; then resolved=$(cd -- "$real" 2>/dev/null && pwd -P) || { echo "cannot resolve $real" >&2; exit 2; }; fi
  resolved=$(printf '%s/' "$resolved" | tr 'A-Z' 'a-z')
  case "$probe_real" in "$resolved"*) echo "probe directory must not be under $real" >&2; exit 2 ;; esac
done
command -v uuidgen > /dev/null || { echo 'uuidgen is required' >&2; exit 2; }

codex_bin=$(command -v "${CODEX_PROBE_BIN:-codex}" || true)
grok_bin=$(command -v "${GROK_PROBE_BIN:-grok}" || true)
codex_file_store=(-c 'cli_auth_credentials_store="file"')

if [[ "$mode" == init ]]; then
  mkdir -m 700 -- "$probe_root"
  mkdir -m 700 -- "$probe_root/os-home" "$probe_root/os-home/.codex" "$probe_root/os-home/.grok" \
    "$probe_root/os-home/.duduclaw" "$probe_root/work"
  printf '%s\n' 'native-resume-probe-v1' > "$probe_root/.probe-root"
  envline="env -i PATH=$(printf %q "$PATH") HOME=$(printf %q "$probe_root/os-home") CODEX_HOME=$(printf %q "$probe_root/os-home/.codex") GROK_HOME=$(printf %q "$probe_root/os-home/.grok") DUDUCLAW_HOME=$(printf %q "$probe_root/os-home/.duduclaw")"
  echo 'Log in inside the isolated environment (only the CLIs you will probe):'
  if [[ -n "$codex_bin" ]]; then
    printf '  %s %q -c %q login --with-api-key   # paste a TEST key on stdin\n' "$envline" "$codex_bin" 'cli_auth_credentials_store="file"'
  fi
  if [[ -n "$grok_bin" ]]; then printf '  %s %q login\n' "$envline" "$grok_bin"; fi
  printf 'Then run:\n  bash %q run %q codex|grok\n' "$0" "$probe_root"
  exit 0
fi

[[ -f "$probe_root/.probe-root" ]] || { echo 'not a probe directory (run init first)' >&2; exit 2; }
cd "$probe_root/work"
run_isolated() {
  # The GROK_* switches mirror the gateway (runtime/grok.rs COMPAT_CONTEXT_SOURCES_OFF, GROK_MEMORY).
  env -i PATH="$PATH" HOME="$probe_root/os-home" CODEX_HOME="$probe_root/os-home/.codex" \
    GROK_HOME="$probe_root/os-home/.grok" DUDUCLAW_HOME="$probe_root/os-home/.duduclaw" \
    GROK_MEMORY=0 GROK_CLAUDE_RULES_ENABLED=false GROK_CLAUDE_SKILLS_ENABLED=false \
    GROK_CLAUDE_AGENTS_ENABLED=false GROK_CURSOR_RULES_ENABLED=false \
    GROK_CURSOR_SKILLS_ENABLED=false GROK_CURSOR_AGENTS_ENABLED=false "$@"
}
cached_tokens() { grep -Eo '"(cached_input_tokens|cache_read_input_tokens)" *: *[0-9]+' "$1" | grep -Eo '[0-9]+$' | tail -1; }
out1="$probe_root/turn1.jsonl"; out2="$probe_root/turn2.jsonl"
miss_out="$probe_root/missing.stdout"; miss_err="$probe_root/missing.stderr"
results=()
p1='Remember the word heron. Reply with only: ok'
p2='Which word did I ask you to remember? Reply with one word.'
bogus=$(uuidgen | tr 'A-Z' 'a-z')

# Codex: non-zero exit, no output started, and ANY stderr line (trimmed,
# minus "Error: ") equal to one of the accepted spellings.
codex_missing() {
  local code=$1 line
  [[ "$code" != 0 && ! -s "$miss_out" ]] || return 1
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line#"${line%%[![:space:]]*}"}"; line="${line%"${line##*[![:space:]]}"}"
    line=${line#Error: }
    case "$line" in
      "No saved session found with ID $bogus. Run \`codex exec\` without \`resume\` to start a new session."|\
      "No saved session found with ID $bogus"|"Session $bogus not found") return 0 ;;
    esac
  done < "$miss_err"
  return 1
}
# Grok: non-zero exit, empty stdout, and the WHOLE trimmed stderr (minus
# "Error: ") equal to one of the accepted spellings.
grok_missing() {
  local code=$1 text
  [[ "$code" != 0 && ! -s "$miss_out" ]] || return 1
  text=$(cat "$miss_err"); text="${text#"${text%%[![:space:]]*}"}"; text="${text%"${text##*[![:space:]]}"}"
  text=${text#Error: }
  [[ "$text" == "Session $bogus not found" || "$text" == "No session found with ID $bogus" \
     || "$text" == "Session not found: $bogus" ]]
}
# exact: the gateway would recognise it; different: some other output;
# fail: the CLI produced no diagnostic at all.
verdict() {
  if "$1" "$2"; then echo exact
  elif [[ ! -s "$miss_err" && ! -s "$miss_out" ]]; then echo fail
  else echo different; fi
}

if [[ "$cli" == codex ]]; then
  [[ -n "$codex_bin" ]] || { echo 'codex binary not found' >&2; exit 2; }
  codex_exec=("$codex_bin" exec --json --skip-git-repo-check --ignore-user-config "${codex_file_store[@]}")
  if printf '%s' "$p1" | run_isolated "${codex_exec[@]}" - > "$out1" 2>/dev/null; then echo 'turn1: ok'; else echo 'turn1: fail'; exit 1; fi
  sid=$(grep -Eo '"thread_id" *: *"[^"]+"' "$out1" | head -1 | sed -E 's/.*"([^"]+)"$/\1/' || true)
  if [[ -n "$sid" ]]; then echo 'session-id: found'; else echo 'session-id: missing'; exit 1; fi
  if printf '%s' "$p2" | run_isolated "${codex_exec[@]}" resume "$sid" - > "$out2" 2>/dev/null; then echo 'turn2: ok'; else echo 'turn2: fail'; fi
  code=0
  printf '%s' "$p2" | run_isolated "${codex_exec[@]}" resume "$bogus" - > "$miss_out" 2> "$miss_err" || code=$?
  results+=("missing-session: $(verdict codex_missing "$code")")
else
  [[ -n "$grok_bin" ]] || { echo 'grok binary not found' >&2; exit 2; }
  sid=$(uuidgen | tr 'A-Z' 'a-z')
  grok_args=(--no-memory --no-subagents --output-format streaming-json)
  if run_isolated "$grok_bin" -s "$sid" "${grok_args[@]}" -p "$p1" > "$out1" 2>/dev/null; then echo 'turn1: ok'; else echo 'turn1: fail'; exit 1; fi
  echo 'session-id: found'
  if run_isolated "$grok_bin" -r "$sid" "${grok_args[@]}" -p "$p2" > "$out2" 2>/dev/null; then echo 'turn2: ok'; else echo 'turn2: fail'; fi
  # The gateway checks whichever output mode it ran: plain, or streaming-json
  # when answer streaming is on. Probe both, stdout and stderr captured.
  code=0
  miss_out="$probe_root/missing-plain.stdout"; miss_err="$probe_root/missing-plain.stderr"
  run_isolated "$grok_bin" -r "$bogus" --no-memory --no-subagents -p "$p2" > "$miss_out" 2> "$miss_err" || code=$?
  results+=("missing-session-plain: $(verdict grok_missing "$code")")
  code=0
  miss_out="$probe_root/missing-streaming.stdout"; miss_err="$probe_root/missing-streaming.stderr"
  run_isolated "$grok_bin" -r "$bogus" "${grok_args[@]}" -p "$p2" > "$miss_out" 2> "$miss_err" || code=$?
  results+=("missing-session-streaming: $(verdict grok_missing "$code")")
fi

c1=$(cached_tokens "$out1" || true); c2=$(cached_tokens "$out2" || true)
if [[ -n "$c1" && -n "$c2" ]]; then
  if (( c2 > c1 )); then echo 'cache: up'; else echo 'cache: flat'; fi
else
  echo 'cache: unknown'
fi
printf '%s\n' "${results[@]}"
# Raw outputs stay private under the probe directory for manual inspection.
