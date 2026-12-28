#!/usr/bin/env bash
set -euo pipefail

# Publish DuDuClaw to npm
# Usage: ./publish.sh <version> [--dry-run]
#
# Prerequisites:
#   - GitHub release artifacts downloaded to ./artifacts/
#   - npm logged in with publish access to @duduclaw scope
#
# Example:
#   VERSION=1.3.24
#   mkdir -p artifacts && cd artifacts
#   gh release download "v${VERSION}" --repo zhixuli0406/DuDuClaw
#   cd ..
#   ./npm/scripts/publish.sh "$VERSION"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
NPM_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
VERSION="${1:?Usage: publish.sh <version> [--dry-run]}"
DRY_RUN="${2:-}"

ARTIFACTS_DIR="${ARTIFACTS_DIR:-./artifacts}"
TEST_TRUST_GUARD="$SCRIPT_DIR/../../scripts/refuse-test-license-build.py"
python3 -I -B "$TEST_TRUST_GUARD" --check-environment
RELEASE_ASSET_GUARD="$SCRIPT_DIR/../../scripts/release_asset_guards.py"
DUDUCLAW_RELEASE_ASSET_TAG="$(python3 -I -B "$RELEASE_ASSET_GUARD" guarded-tag "v$VERSION")"

if [[ -n "$DUDUCLAW_RELEASE_ASSET_TAG" ]]; then
  export DUDUCLAW_RELEASE_ASSET_TAG
  [[ -z "$DRY_RUN" || "$DRY_RUN" == --dry-run ]] || exit 1
  umask 077
  stage="$(mktemp -d)"
  trap 'rm -rf -- "$stage"' EXIT
  mkdir -p "$stage/originals" "$stage/npm"
  cp -a "$ARTIFACTS_DIR/." "$stage/originals/"
  ARTIFACTS_DIR="$stage/originals"
  python3 -I -B "$RELEASE_ASSET_GUARD" inventory --minisign "$ARTIFACTS_DIR"
  # Start from the checked-in package sources, without leftover bins or bundles.
  for dir in duduclaw darwin-arm64 darwin-x64 linux-x64 linux-arm64 win32-x64; do
    mkdir "$stage/npm/$dir"
    cp "$NPM_DIR/$dir/package.json" "$stage/npm/$dir/"
  done
  mkdir "$stage/npm/duduclaw/bin" "$stage/npm/duduclaw/scripts"
  cp -p "$NPM_DIR/duduclaw/README.md" "$stage/npm/duduclaw/"
  cp -p "$NPM_DIR/duduclaw/bin/duduclaw" "$stage/npm/duduclaw/bin/"
  cp -p "$NPM_DIR/duduclaw/scripts/install.js" "$stage/npm/duduclaw/scripts/"
  NPM_DIR="$stage/npm"
fi

# Mapping: artifact tarball name → npm platform directory
declare -A PLATFORM_MAP=(
  ["duduclaw-darwin-arm64"]="darwin-arm64"
  ["duduclaw-darwin-x64"]="darwin-x64"
  ["duduclaw-linux-x64"]="linux-x64"
  ["duduclaw-linux-arm64"]="linux-arm64"
)

echo "=== DuDuClaw npm publish v${VERSION} ==="

# Step 1: Update version in all package.json files
echo "--- Updating versions ---"
for dir in duduclaw darwin-arm64 darwin-x64 linux-x64 linux-arm64 win32-x64; do
  pkg_json="${NPM_DIR}/${dir}/package.json"
  node -e "
    const fs = require('fs');
    const pkg = JSON.parse(fs.readFileSync('${pkg_json}', 'utf8'));
    pkg.version = '${VERSION}';
    if (pkg.optionalDependencies) {
      for (const key of Object.keys(pkg.optionalDependencies)) {
        pkg.optionalDependencies[key] = '${VERSION}';
      }
    }
    fs.writeFileSync('${pkg_json}', JSON.stringify(pkg, null, 2) + '\n');
  "
  echo "  Updated ${dir}/package.json → ${VERSION}"
done

# Step 2: Extract binaries into platform packages (Unix tarballs)
echo "--- Extracting binaries ---"
for artifact in "${!PLATFORM_MAP[@]}"; do
  platform_dir="${PLATFORM_MAP[$artifact]}"
  tarball="${ARTIFACTS_DIR}/${artifact}.tar.gz"

  if [ ! -f "$tarball" ]; then
    [[ -z "$DUDUCLAW_RELEASE_ASSET_TAG" ]] || exit 1
    echo "  SKIP: ${tarball} not found"
    continue
  fi
  python3 -I -B "$TEST_TRUST_GUARD" "$tarball"

  bin_dir="${NPM_DIR}/${platform_dir}/bin"
  mkdir -p "$bin_dir"

  tar xzf "$tarball" -C "$bin_dir" --strip-components=0 duduclaw
  chmod +x "${bin_dir}/duduclaw"
  echo "  Extracted ${artifact} → ${platform_dir}/bin/duduclaw"
  if [[ "$platform_dir" == darwin-* ]]; then
    app_zip="${ARTIFACTS_DIR}/${artifact}.app.zip"
    if [ ! -f "$app_zip" ]; then
      echo "ERROR: missing macOS gateway bundle: $app_zip" >&2
      exit 1
    fi
    python3 "${SCRIPT_DIR}/../../scripts/check_update_archive_size.py" "$app_zip"
    python3 -I -B "$TEST_TRUST_GUARD" "$app_zip"
    # Remove the previous bundle so stale signed files cannot survive a rerun.
    rm -rf "${NPM_DIR}/${platform_dir}/DuDuClaw Gateway.app"
    unzip -q "$app_zip" -d "${NPM_DIR}/${platform_dir}"
  fi
done

# Step 2b: Extract Windows binary from zip
WIN_ZIP="${ARTIFACTS_DIR}/duduclaw-windows-x64.zip"
if [ -f "$WIN_ZIP" ]; then
  python3 -I -B "$TEST_TRUST_GUARD" "$WIN_ZIP"
  win_bin_dir="${NPM_DIR}/win32-x64/bin"
  mkdir -p "$win_bin_dir"
  if [[ -n "$DUDUCLAW_RELEASE_ASSET_TAG" ]]; then
    unzip -p "$WIN_ZIP" duduclaw.exe > "$win_bin_dir/duduclaw.exe"
  else
    unzip -o -j "$WIN_ZIP" "duduclaw.exe" -d "$win_bin_dir" 2>/dev/null || \
      python3 -c "import zipfile,sys; zipfile.ZipFile('${WIN_ZIP}').extract('duduclaw.exe','${win_bin_dir}')" 2>/dev/null || \
      echo "  WARNING: could not extract Windows zip"
  fi
  if [ -f "${win_bin_dir}/duduclaw.exe" ]; then
    echo "  Extracted duduclaw-windows-x64 → win32-x64/bin/duduclaw.exe"
  fi
else
  [[ -z "$DUDUCLAW_RELEASE_ASSET_TAG" ]] || exit 1
  echo "  SKIP: ${WIN_ZIP} not found"
fi

# Idempotency (2026-09-08 incident): a partial run had published all five
# platform packages before the wrapper failed on a token-permission 403. A
# plain re-run then dies on the FIRST platform package ("cannot publish over
# previously published version") and never reaches the wrapper. Skip anything
# the registry already has at exactly this version, so a re-run only publishes
# what is still missing. Dry runs never skip (nothing was published).
already_published() {  # <name> <version>
  [ -z "${DRY_RUN}" ] || return 1
  [ "$(npm view "$1@$2" version 2>/dev/null || true)" = "$2" ]
}
publish_pkg() {  # <name> <dir>
  if [[ -z "$DUDUCLAW_RELEASE_ASSET_TAG" ]] && already_published "$1" "$VERSION"; then
    echo "  SKIP: $1@$VERSION already on the registry"
    return 0
  fi
  echo "  Publishing $1..."
  if [[ -n "$DUDUCLAW_RELEASE_ASSET_TAG" ]]; then
    npm publish "$2" --access public --ignore-scripts ${DRY_RUN}
  else
    npm publish "$2" --access public ${DRY_RUN}
  fi
}

read_npm_registry() {  # <name> <checked tarball> [timeout in ms]
  local npm_status=0
  npm view "$1@$VERSION" dist.integrity --json --prefer-online --fetch-retries=0 --fetch-timeout="${3:-15000}" \
    > "$stage/registry.json" || npm_status=$?
  python3 -I -B "$RELEASE_ASSET_GUARD" npm-registry "$2" "$stage/registry.json" "$npm_status"
}

wait_for_npm_readback() {  # <package directories...>
  local deadline=$((SECONDS + 900)) next_poll remaining timeout dir name existing
  local -a pending=("$@") missing
  while (( SECONDS < deadline )); do
    next_poll=$((SECONDS + 15))
    missing=()
    for dir in "${pending[@]}"; do
      name="@duduclaw/$dir"
      [[ "$dir" != duduclaw ]] || name=duduclaw
      remaining=$((deadline - SECONDS))
      (( remaining > 0 )) || break 2
      timeout=$(( (remaining < 15 ? remaining : 15) * 1000 ))
      existing="$(read_npm_registry "$name" "${packed[$dir]}" "$timeout")" || return 1
      (( SECONDS < deadline )) || break 2
      case "$existing" in
        identical) printf '  Verified %s@%s matches the published tarball.\n' "$name" "$VERSION" ;;
        missing) missing+=("$dir") ;;
        *) return 1 ;;
      esac
    done
    (( ${#missing[@]} != 0 )) || return 0
    pending=("${missing[@]}")
    remaining=$(( (next_poll < deadline ? next_poll : deadline) - SECONDS ))
    if (( remaining > 0 )); then sleep "$remaining"; fi
  done
  printf '  ERROR: npm readback timed out for v%s (unchecked: %s).\n' "$VERSION" "${pending[*]}" >&2
  return 1
}

if [[ -n "$DUDUCLAW_RELEASE_ASSET_TAG" ]]; then
  platforms=(darwin-arm64 darwin-x64 linux-x64 linux-arm64 win32-x64)
  packages=("${platforms[@]}" duduclaw)
  declare -A packed registry
  # Verify all six packages before making any publish call. npm receives the
  # exact tarball already inspected, and cannot repack its source directory.
  for dir in "${packages[@]}"; do
    pack_dir="$stage/packed/$dir"
    mkdir -p "$pack_dir"
    npm pack --ignore-scripts --pack-destination "$pack_dir" "$NPM_DIR/$dir"
    output=("$pack_dir"/*.tgz)
    [[ ${#output[@]} -eq 1 && -f "${output[0]}" ]] || exit 1
    python3 -I -B "$RELEASE_ASSET_GUARD" npm-pack "${output[0]}" "$NPM_DIR/$dir"
    chmod 400 "${output[0]}"
    packed[$dir]="${output[0]}"
  done
  # A rerun may skip an existing version only if the registry reports the
  # integrity of this exact package. Resolve all six before any publication.
  if [[ -z "$DRY_RUN" ]]; then
    for dir in "${packages[@]}"; do
      name="@duduclaw/$dir"
      [[ "$dir" != duduclaw ]] || name=duduclaw
      registry[$dir]="$(read_npm_registry "$name" "${packed[$dir]}")"
    done
  fi
  for dir in "${platforms[@]}"; do
    name="@duduclaw/$dir"
    if [[ "${registry[$dir]:-missing}" == identical ]]; then
      echo "  SKIP: $name@$VERSION already has the checked bytes"
      continue
    fi
    publish_pkg "$name" "${packed[$dir]}"
  done
  # Platforms propagate concurrently; the wrapper must resolve all of them.
  if [[ -z "$DRY_RUN" ]]; then
    wait_for_npm_readback "${platforms[@]}"
  fi
  if [[ "${registry[duduclaw]:-missing}" == identical ]]; then
    echo "  SKIP: duduclaw@$VERSION already has the checked bytes"
  else
    publish_pkg duduclaw "${packed[duduclaw]}"
    if [[ -z "$DRY_RUN" ]]; then
      wait_for_npm_readback duduclaw
    fi
  fi
  exit 0
fi

# Step 3: Publish platform packages first, then main package
echo "--- Publishing platform packages ---"
for dir in darwin-arm64 darwin-x64 linux-x64 linux-arm64; do
  pkg_dir="${NPM_DIR}/${dir}"
  if [ ! -f "${pkg_dir}/bin/duduclaw" ]; then
    echo "  SKIP: ${dir} (no binary)"
    continue
  fi
  python3 -I -B "$TEST_TRUST_GUARD" "${pkg_dir}/bin/duduclaw"
  publish_pkg "@duduclaw/${dir}" "$pkg_dir"
done

# Publish Windows package
if [ -f "${NPM_DIR}/win32-x64/bin/duduclaw.exe" ]; then
  python3 -I -B "$TEST_TRUST_GUARD" "${NPM_DIR}/win32-x64/bin/duduclaw.exe"
  publish_pkg "@duduclaw/win32-x64" "${NPM_DIR}/win32-x64"
else
  echo "  SKIP: win32-x64 (no binary)"
fi

echo "--- Publishing main package ---"
publish_pkg "duduclaw" "${NPM_DIR}/duduclaw"

echo "=== Done ==="
echo "Install: npm install -g duduclaw"
echo "Run:     npx duduclaw version"
