#!/usr/bin/env bash
# Manual, billable probe. Do not run automatically during implementation/CI.
# Usage: bash scripts/live-test/grok-stream-probe.sh init /tmp/grok-stream-probe
# Log in using the printed isolated environment, then use `run` with that root.
# Optional GROK_PROBE_BIN (absolute binary) and GROK_PROBE_MODEL.
# No host credentials/config are copied. stdout contains event types only;
# stderr and raw JSON are discarded. Grok's own isolated session files and
# login remain private under the probe root for manual cleanup.
set -euo pipefail
umask 077

mode=${1:-}
probe_root=${2:-}
if [[ $# != 2 || "$probe_root" != /* || ( "$mode" != init && "$mode" != run ) ]]; then
  echo 'Usage: grok-stream-probe.sh {init|run} /absolute/new/probe-directory' >&2
  exit 2
fi
grok_bin=$(command -v "${GROK_PROBE_BIN:-grok}")
case "$grok_bin" in /*) ;; *) echo 'Grok binary must resolve to an absolute path' >&2; exit 2 ;; esac

if [[ "$mode" == init ]]; then
  mkdir -m 700 -- "$probe_root"
  mkdir -m 700 -- "$probe_root/os-home" "$probe_root/os-home/.grok" \
    "$probe_root/os-home/.duduclaw" "$probe_root/work"
  printf '%s\n' 'grok-stream-probe-v1' > "$probe_root/.probe-root"
  printf 'Log in separately:\n  env -i PATH=%q HOME=%q USERPROFILE=%q GROK_HOME=%q DUDUCLAW_HOME=%q %q login\n' \
    "$PATH" "$probe_root/os-home" "$probe_root/os-home" "$probe_root/os-home/.grok" \
    "$probe_root/os-home/.duduclaw" "$grok_bin"
  printf 'Then run:\n  bash %q run %q\n' "$0" "$probe_root"
  exit 0
fi

[[ -d "$probe_root" && ! -L "$probe_root" ]] || { echo 'Run init first' >&2; exit 2; }
probe_root=$(cd "$probe_root" && pwd -P)
[[ -f "$probe_root/.probe-root" && ! -L "$probe_root/.probe-root" \
  && "$(cat "$probe_root/.probe-root")" == grok-stream-probe-v1 ]] || {
  echo 'Not an initialized probe directory' >&2; exit 2;
}
for probe_dir in "$probe_root/os-home" "$probe_root/os-home/.grok" \
  "$probe_root/os-home/.duduclaw" "$probe_root/work"; do
  [[ -d "$probe_dir" && ! -L "$probe_dir" ]] || { echo 'Probe directories must not be symlinks' >&2; exit 2; }
done
probe_home="$probe_root/os-home"
[[ "$probe_home" != "$(cd "$HOME" && pwd -P)" ]] || { echo 'Refusing the current HOME' >&2; exit 2; }
probe_env=(env -i "PATH=$PATH" "HOME=$probe_home" "USERPROFILE=$probe_home" \
  "GROK_HOME=$probe_home/.grok" "DUDUCLAW_HOME=$probe_home/.duduclaw" "LANG=${LANG:-en_US.UTF-8}" \
  GROK_MEMORY=0 GROK_CLAUDE_MCPS_ENABLED=false GROK_CURSOR_MCPS_ENABLED=false \
  GROK_CLAUDE_HOOKS_ENABLED=false GROK_CURSOR_HOOKS_ENABLED=false \
  GROK_CLAUDE_RULES_ENABLED=false GROK_CURSOR_RULES_ENABLED=false \
  GROK_CLAUDE_SKILLS_ENABLED=false GROK_CURSOR_SKILLS_ENABLED=false \
  GROK_CLAUDE_AGENTS_ENABLED=false GROK_CURSOR_AGENTS_ENABLED=false)
model_args=()
if [[ -n "${GROK_PROBE_MODEL:-}" ]]; then model_args=(--model "$GROK_PROBE_MODEL"); fi
cd "$probe_root/work"
"${probe_env[@]}" "$grok_bin" --output-format streaming-json --no-memory --no-subagents \
  --disable-web-search --tools '' --permission-mode dontAsk --sandbox enabled --max-turns 1 \
  "${model_args[@]}" \
  -p 'Do not call tools, run commands, or read files. Reply with twelve short numbered sentences about fictional colorful pebbles.' \
  2>/dev/null | python3 -c '
import json, sys
known = set("text thought tool_call tool_call_update usage end error plan available_commands max_turns_reached auto_compact_started auto_compact_completed auto_compact_failed auto_compact_cancelled auto_continue_completed image_compressed memory_flush_started memory_flush_completed memory_capture_activity".split())
ended = False
failed = False
while True:
    line = sys.stdin.buffer.readline(1024 * 1024 + 2)
    if not line:
        break
    if len(line) > 1024 * 1024 + 1:
        print("malformed", flush=True)
        sys.exit(1)
    try:
        event = json.loads(line)
        kind = event.get("type") if isinstance(event, dict) else None
        if not isinstance(kind, str):
            raise ValueError()
    except (ValueError, UnicodeError):
        print("malformed", flush=True)
        sys.exit(1)
    print(kind if kind in known else "unknown", flush=True)
    ended |= kind == "end"
    failed |= kind == "error"
sys.exit(0 if ended and not failed else 1)
'
