#!/usr/bin/env bash
# Manual probe for license machine-binding migration (RM-235, public half of
# package RM235-P10). Not run automatically during implementation or CI;
# v1.88.0 shipped without running it (owner decision D10).
#
# Usage:
#   DUDUCLAW_BIN=/abs/path/duduclaw \
#   DUDUCLAW_TEST_CONTROL_HOST=license-test.example.org \
#   bash scripts/live-test/license-binding.sh /absolute/new/probe-dir [/abs/license.json]
#
# The CLI only talks to an HTTPS control plane on port 443 with a public DNS
# hostname (no IP literals, no localhost). To probe a NON-production control
# plane, point a test hostname at it (for example an /etc/hosts entry), serve
# it on 443 with a certificate the system trusts, and pass that hostname in
# DUDUCLAW_TEST_CONTROL_HOST. Production hosts (anything under
# dudustudio.monster) are refused.
#
# The optional second argument is a test license file (the signed license
# JSON, not a bare key). HOME and DUDUCLAW_HOME point inside the probe
# directory; the operator's own license, logins and config are never read.
#
# stdout (fingerprints, license keys and subscription ids are never printed):
#   activate: ok|fail|skipped
#   fingerprint-lines: N|fail     lines printed by `license fingerprint --all`
#   format-before: <masked format line>|unknown
#   refresh: ok|fail|skipped
#   outcome: <masked result line>|none
#   format-after: <masked format line>|unknown
set -euo pipefail
umask 077

usage() { echo 'Usage: license-binding.sh /absolute/new/probe-dir [/abs/license.json]' >&2; exit 2; }
[[ $# -ge 1 && $# -le 2 ]] || usage
probe_root=$1
key_file=${2:-}
[[ "$probe_root" == /* ]] || usage
bin=${DUDUCLAW_BIN:-}
[[ "$bin" == /* && -x "$bin" ]] || { echo 'DUDUCLAW_BIN must be an absolute executable path' >&2; exit 2; }

host=${DUDUCLAW_TEST_CONTROL_HOST:-}
# Exact hostname syntax only: no scheme, port, userinfo, path or IP literal.
label='[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?'
if ! [[ "$host" =~ ^${label}(\.${label})+$ ]] || [[ "$host" =~ ^[0-9.]+$ ]]; then
  echo 'DUDUCLAW_TEST_CONTROL_HOST must be a bare lowercase DNS hostname (test control plane on HTTPS 443)' >&2; exit 2
fi
case "$host" in
  dudustudio.monster|*.dudustudio.monster) echo 'refusing a production control-plane hostname' >&2; exit 2 ;;
esac

# Never place the probe inside the operator's real state directories.
for real in "$HOME/.duduclaw" "$HOME/.codex" "$HOME/.grok"; do
  case "$probe_root/" in "$real"/*) echo "probe directory must not be under $real" >&2; exit 2 ;; esac
done

mkdir -m 700 -- "$probe_root"
mkdir -m 700 -- "$probe_root/os-home" "$probe_root/os-home/.duduclaw"
run_isolated() {
  env -i PATH="$PATH" HOME="$probe_root/os-home" DUDUCLAW_HOME="$probe_root/os-home/.duduclaw" \
    DUDUCLAW_CONTROL_URL="https://$host" "$bin" "$@"
}
mask() {
  sed -E 's/macos-uuid-v2:[^ ]*/macos-uuid-v2:<masked>/g; s/sub_[A-Za-z0-9]+/sub_<masked>/g; s/[0-9a-fA-F-]{8,}/<hex>/g'
}
format_line() {
  local line
  line=$(run_isolated license status 2>/dev/null | grep -E '識別格式|binding format|識別形式' | head -1 || true)
  # A label with no value after the colon is as good as no line.
  if [[ -z "$line" || "$line" =~ [:：][[:space:]]*$ ]]; then echo unknown; else printf '%s\n' "$line" | mask; fi
}

activated=no
if [[ -n "$key_file" ]]; then
  [[ -f "$key_file" ]] || { echo 'license file not found' >&2; exit 2; }
  # Pass the path (activate accepts a license file path) so nothing secret enters argv.
  if run_isolated license activate "$key_file" > /dev/null 2>&1; then echo 'activate: ok'; activated=yes; else echo 'activate: fail'; fi
else
  echo 'activate: skipped'
fi

if fp=$(run_isolated license fingerprint --all 2>/dev/null); then
  echo "fingerprint-lines: $(printf '%s\n' "$fp" | grep -c . || true)"
else
  echo 'fingerprint-lines: fail'
fi
unset fp
echo "format-before: $(format_line)"

if [[ "$activated" != yes ]]; then
  echo 'refresh: skipped'
  echo 'outcome: none'
else
  status=ok
  out=$(run_isolated license refresh 2>&1) || status=fail
  # "No license installed" exits 0 but refreshed nothing.
  if printf '%s\n' "$out" | grep -q 'No license installed'; then status=skipped; fi
  echo "refresh: $status"
  result=$(printf '%s\n' "$out" | grep -E '^[[:space:]]*(✓|✗|Error|error|pending)' | tail -1 || true)
  [[ -n "$result" ]] || result=$(printf '%s\n' "$out" | grep -v '^[[:space:]]*$' | tail -1 || true)
  if [[ -n "$result" ]]; then echo "outcome: $(printf '%s\n' "$result" | mask)"; else echo 'outcome: none'; fi
  unset out result
fi
echo "format-after: $(format_line)"
