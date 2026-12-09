#!/usr/bin/env bash
# Manual, billable probe; never run automatically in CI or during implementation.
# Usage:
#   bash scripts/live-test/codex-stream-probe.sh init /tmp/codex-stream-probe
#   env HOME=/tmp/codex-stream-probe/os-home \
#       CODEX_HOME=/tmp/codex-stream-probe/os-home/.codex codex login
#   bash scripts/live-test/codex-stream-probe.sh run /tmp/codex-stream-probe
# Optional: CODEX_PROBE_BIN=/absolute/path/to/codex, CODEX_PROBE_MODEL=model-id.
# The probe never copies the operator's auth/config. Log in separately under
# the printed isolated HOME. Raw events may contain sensitive data: keep the
# output private, inspect locally, and sanitize before sharing or committing.
# 0.175.0 exec --help confirms --json but does not document incremental text.
# Baseline support is message-level item.completed; item.updated agent-message
# cumulative diffs remain unverified until a human captures a real sample.
# Protected Codex execution remains buffered. This script probes normal exec.
set -euo pipefail
umask 077

mode=${1:-}
probe_root=${2:-}
if [[ $# != 2 || "$probe_root" != /* || ( "$mode" != init && "$mode" != run ) ]]; then
  echo 'Usage: codex-stream-probe.sh {init|run} /absolute/new/probe-directory' >&2
  exit 2
fi
codex_bin=$(command -v "${CODEX_PROBE_BIN:-codex}")
case "$codex_bin" in /*) ;; *) echo 'Codex binary must resolve to an absolute path' >&2; exit 2 ;; esac

if [[ "$mode" == init ]]; then
  # mkdir (without -p) refuses existing paths and symlinks; never overwrite a home.
  mkdir -m 700 -- "$probe_root"
  mkdir -m 700 -- "$probe_root/os-home" "$probe_root/os-home/.codex" "$probe_root/work"
  printf '%s\n' 'codex-stream-probe-v1' > "$probe_root/.probe-root"
  printf 'Created isolated probe. Log in manually:\n  env HOME=%q CODEX_HOME=%q %q login\n' \
    "$probe_root/os-home" "$probe_root/os-home/.codex" "$codex_bin"
  printf 'Then run:\n  bash %q run %q\n' "$0" "$probe_root"
  exit 0
fi

[[ -d "$probe_root" && ! -L "$probe_root" ]] || { echo 'Run init first' >&2; exit 2; }
probe_root=$(cd "$probe_root" && pwd -P)
[[ -f "$probe_root/.probe-root" && ! -L "$probe_root/.probe-root" \
  && "$(cat "$probe_root/.probe-root")" == codex-stream-probe-v1 ]] || {
  echo 'Not an initialized probe directory' >&2; exit 2;
}
for probe_dir in "$probe_root/os-home" "$probe_root/os-home/.codex" "$probe_root/work"; do
  [[ -d "$probe_dir" && ! -L "$probe_dir" ]] || { echo 'Probe directories must not be symlinks' >&2; exit 2; }
done
probe_home="$probe_root/os-home"
[[ "$probe_home" != "$(cd "$HOME" && pwd -P)" ]] || { echo 'Refusing the current HOME' >&2; exit 2; }
capture_dir=$(mktemp -d "$probe_root/capture.XXXXXX")
probe_env=(env -i "PATH=$PATH" "HOME=$probe_home" "CODEX_HOME=$probe_home/.codex" "LANG=${LANG:-en_US.UTF-8}")
"${probe_env[@]}" "$codex_bin" --version > "$capture_dir/version.txt" 2> "$capture_dir/version.stderr"
"${probe_env[@]}" "$codex_bin" exec --help > "$capture_dir/exec-help.txt" 2> "$capture_dir/help.stderr"
model_args=()
if [[ -n "${CODEX_PROBE_MODEL:-}" ]]; then model_args=(--model "$CODEX_PROBE_MODEL"); fi
# Fixed harmless text, no shell/MCP work requested, read-only sandbox. Ignore
# config/rules so logging in cannot accidentally enable personal integrations.
set +e
"${probe_env[@]}" "$codex_bin" exec --json --ephemeral --ignore-user-config --ignore-rules \
  --sandbox read-only -c approval_policy='"never"' --skip-git-repo-check \
  --cd "$probe_root/work" "${model_args[@]}" \
  'Do not call tools, run commands, or read files. Reply with twelve numbered short sentences about fictional colorful pebbles, then finish with PROBE_DONE.' \
  > "$capture_dir/events.jsonl" 2> "$capture_dir/stderr.txt"
probe_status=$?
set -e
printf '%s\n' "$probe_status" > "$capture_dir/exit-status.txt"
printf 'Captured privately in %s (exit %s).\n' "$capture_dir" "$probe_status"
printf '%s\n' 'Inspect item.started/item.updated/item.completed, item.type/id/phase/channel/text.' \
  'Compare repeated ids: is text cumulative, delta-only, or emitted only on completion?' \
  'Absence of agent_message updates in this sample supports message-level fallback only.' \
  'Raw output and the isolated login remain on disk for manual review and cleanup.'
exit "$probe_status"
