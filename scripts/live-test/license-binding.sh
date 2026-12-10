#!/usr/bin/env bash
# Manual probe for license machine-binding migration (RM-235, public half of
# package RM235-P10). Not run automatically during implementation or CI;
# v1.88.0 shipped without running it (owner decision D10).
#
# Usage:
#   DUDUCLAW_BIN=/abs/path/duduclaw \
#   DUDUCLAW_TEST_CONTROL_PLANE=http://127.0.0.1:PORT \
#   bash scripts/live-test/license-binding.sh /absolute/new/probe-dir [/abs/license-key-file]
#
# Prerequisites: a LOCAL control plane (never production) and, optionally, a
# test license key file to activate first. HOME and DUDUCLAW_HOME point inside
# the probe directory; the operator's own license, logins and config are never
# read. The probe refuses a control plane URL that is not loopback.
#
# stdout (fingerprints, license keys and subscription ids are never printed):
#   activate: ok|fail|skipped
#   fingerprint-lines: N           lines printed by `license fingerprint --all`
#   format-before: <format line from `license status`>
#   refresh: ok|fail
#   outcome: <first line of `license refresh` output with hex runs masked>
#   format-after: <format line from `license status`>
set -euo pipefail
umask 077

probe_root=${1:-}
key_file=${2:-}
[[ "$probe_root" == /* && $# -ge 1 && $# -le 2 ]] || { echo 'Usage: license-binding.sh /absolute/new/probe-dir [/abs/license-key-file]' >&2; exit 2; }
bin=${DUDUCLAW_BIN:-}
[[ "$bin" == /* && -x "$bin" ]] || { echo 'DUDUCLAW_BIN must be an absolute executable path' >&2; exit 2; }
cp_url=${DUDUCLAW_TEST_CONTROL_PLANE:-}
case "$cp_url" in
  http://127.0.0.1:*|http://localhost:*|http://\[::1\]:*) ;;
  *) echo 'DUDUCLAW_TEST_CONTROL_PLANE must be a loopback URL (local control plane only)' >&2; exit 2 ;;
esac

mkdir -m 700 -- "$probe_root"
mkdir -m 700 -- "$probe_root/os-home" "$probe_root/os-home/.duduclaw"
run_isolated() {
  env -i PATH="$PATH" HOME="$probe_root/os-home" DUDUCLAW_HOME="$probe_root/os-home/.duduclaw" \
    DUDUCLAW_CONTROL_URL="$cp_url" "$bin" "$@"
}
mask() { sed -E 's/[0-9a-fA-F]{8,}/<hex>/g; s/macos-uuid-v2:[^ ]*/macos-uuid-v2:<masked>/g'; }
format_line() { run_isolated license status 2>/dev/null | grep -E '識別格式|binding format|識別形式' | head -1 | mask || true; }

if [[ -n "$key_file" ]]; then
  [[ -f "$key_file" ]] || { echo 'license key file not found' >&2; exit 2; }
  # Pass the path (activate accepts a path) so the key never appears in argv.
  if run_isolated license activate "$key_file" > /dev/null 2>&1; then echo 'activate: ok'; else echo 'activate: fail'; fi
else
  echo 'activate: skipped'
fi

lines=$(run_isolated license fingerprint --all 2>/dev/null | wc -l | tr -d ' ')
echo "fingerprint-lines: $lines"
echo "format-before: $(format_line)"
if out=$(run_isolated license refresh 2>&1); then echo 'refresh: ok'; else echo 'refresh: fail'; fi
echo "outcome: $(printf '%s\n' "$out" | head -1 | mask)"
echo "format-after: $(format_line)"
