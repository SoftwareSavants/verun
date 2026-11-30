#!/usr/bin/env bash
# Local signed + notarized macOS release script for Verun.
# Builds, signs, notarizes, generates latest.json, tags v<VERSION>, and publishes to GitHub Releases.
#
# Config: ~/.verun-release.env (or environment variables):
#   APPLE_API_ISSUER=<uuid>                    # required (App Store Connect Issuer ID)
#   APPLE_API_KEY_ID=PXA7A5F2JH                # optional default
#   APPLE_API_KEY_PATH=...                     # optional default
#   APPLE_SIGNING_IDENTITY=...                 # optional default
#   TAURI_SIGNING_PRIVATE_KEY_PATH=~/.tauri/verun.key
#   TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""      # optional if key has no password
#
# Usage:
#   bash scripts/release.sh [--with-intel] [--dry-run]
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

WITH_INTEL=false
DRY_RUN=false
REUSE_ARM=false
for arg in "$@"; do
  case "$arg" in
    --with-intel) WITH_INTEL=true ;;
    --dry-run) DRY_RUN=true ;;
    --reuse-arm) REUSE_ARM=true ;;
    -h|--help)
      sed -n '2,15p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

ENV_FILE="${VERUN_RELEASE_ENV:-$HOME/.verun-release.env}"
if [ -f "$ENV_FILE" ]; then
  set -a
  # shellcheck disable=SC1090
  source "$ENV_FILE"
  set +a
fi

# Ensure cargo, homebrew, and Node 22 (if nvm installed) are on PATH
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
if [ -d "$HOME/.nvm/versions/node" ]; then
  NODE22_BIN="$(find "$HOME/.nvm/versions/node" -maxdepth 2 -type d -name "v22.*" | sort -V | tail -1)/bin"
  if [ -d "$NODE22_BIN" ]; then
    export PATH="$NODE22_BIN:$PATH"
  fi
fi

# Defaults matching local Software Savants setup
APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:-Developer ID Application: Software Savants LLC (5Y6UKMM68W)}"
APPLE_API_KEY_ID="${APPLE_API_KEY_ID:-PXA7A5F2JH}"
APPLE_API_KEY_SOURCE="${APPLE_API_KEY_PATH:-$HOME/Desktop/SoftwareSavants/Certificates/Verun - AuthKey_${APPLE_API_KEY_ID}.p8}"
TAURI_SIGNING_PRIVATE_KEY_PATH="${TAURI_SIGNING_PRIVATE_KEY_PATH:-$HOME/.tauri/verun.key}"
TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}"

# Validate prerequisites
missing=()
[ -n "${APPLE_API_ISSUER:-}" ] || missing+=("APPLE_API_ISSUER (set in $ENV_FILE or env)")
[ -f "$APPLE_API_KEY_SOURCE" ] || missing+=("Apple .p8 key at $APPLE_API_KEY_SOURCE")
[ -f "$TAURI_SIGNING_PRIVATE_KEY_PATH" ] || missing+=("Tauri signing key at $TAURI_SIGNING_PRIVATE_KEY_PATH")
command -v gh >/dev/null || missing+=("gh CLI")
command -v jq >/dev/null || missing+=("jq")
command -v pnpm >/dev/null || missing+=("pnpm")
command -v cmake >/dev/null || missing+=("cmake")

if [ ${#missing[@]} -gt 0 ]; then
  echo "Missing prerequisites:" >&2
  printf '  - %s\n' "${missing[@]}" >&2
  exit 1
fi

if ! security find-identity -v -p codesigning | grep -Fq "$APPLE_SIGNING_IDENTITY"; then
  echo "Signing identity not found in Keychain: $APPLE_SIGNING_IDENTITY" >&2
  exit 1
fi

VERSION="$(tr -d '[:space:]' < VERSION)"
TAG="v${VERSION}"
echo "Preparing Verun ${TAG} (intel=${WITH_INTEL}, dry_run=${DRY_RUN})..."

if [ "$DRY_RUN" = false ]; then
  if git rev-parse "$TAG" >/dev/null 2>&1 || git ls-remote --tags origin "refs/tags/${TAG}" | grep -q "$TAG"; then
    echo "Tag ${TAG} already exists. Bump VERSION first or remove the tag." >&2
    exit 1
  fi
fi

# Stage Apple .p8 key at ~/private_keys/AuthKey_<ID>.p8 (expected by Tauri / notarytool)
mkdir -p "$HOME/private_keys"
STAGED_KEY_PATH="$HOME/private_keys/AuthKey_${APPLE_API_KEY_ID}.p8"
if [ "$APPLE_API_KEY_SOURCE" != "$STAGED_KEY_PATH" ]; then
  cp "$APPLE_API_KEY_SOURCE" "$STAGED_KEY_PATH"
  chmod 600 "$STAGED_KEY_PATH"
fi

export APPLE_SIGNING_IDENTITY
export APPLE_API_KEY="$APPLE_API_KEY_ID"
export APPLE_API_ISSUER
export APPLE_API_KEY_PATH="$STAGED_KEY_PATH"
export TAURI_SIGNING_PRIVATE_KEY="$(cat "$TAURI_SIGNING_PRIVATE_KEY_PATH")"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD

# Fail fast if updater key password is wrong
VERIFY_TMP="$(mktemp /tmp/verun-sign-check-XXXXXX)"
if ! pnpm tauri signer sign "$VERIFY_TMP" >/dev/null 2>&1; then
  rm -f "$VERIFY_TMP" "${VERIFY_TMP}.sig"
  echo "Tauri updater key validation failed — check TAURI_SIGNING_PRIVATE_KEY_PASSWORD in $ENV_FILE" >&2
  exit 1
fi
rm -f "$VERIFY_TMP" "${VERIFY_TMP}.sig"

pnpm install --frozen-lockfile

OUT_DIR="$(mktemp -d /tmp/verun-release-XXXXXX)"
trap 'rm -rf "$OUT_DIR"' EXIT
ASSETS_DIR="$OUT_DIR/release-assets"
mkdir -p "$ASSETS_DIR"

if [ "$REUSE_ARM" = true ]; then
  echo "==> Reusing existing notarized macOS (aarch64-apple-darwin) artifacts..."
  ARM_TAR="$(ls src-tauri/target/aarch64-apple-darwin/release/bundle/macos/*.tar.gz | head -1)"
  if [ ! -f "${ARM_TAR}.sig" ]; then
    pnpm tauri signer sign "$ARM_TAR"
  fi
else
  echo "==> Building, signing, and notarizing macOS (aarch64-apple-darwin)..."
  pnpm tauri build --target aarch64-apple-darwin
fi
ARM_DMG="$(ls src-tauri/target/aarch64-apple-darwin/release/bundle/dmg/*.dmg | head -1)"
bash scripts/clean-dmg.sh "$ARM_DMG"
cp "$ARM_DMG" "$ASSETS_DIR/Verun_aarch64.dmg"
cp src-tauri/target/aarch64-apple-darwin/release/bundle/macos/*.tar.gz "$ASSETS_DIR/Verun_aarch64.app.tar.gz"
cp src-tauri/target/aarch64-apple-darwin/release/bundle/macos/*.tar.gz.sig "$ASSETS_DIR/Verun_aarch64.app.tar.gz.sig"

if [ "$WITH_INTEL" = true ]; then
  echo "==> Building, signing, and notarizing macOS (x86_64-apple-darwin)..."
  # tauri-plugin-notifications runs `swift build` without --arch and links
  # `macos/.build/release`. Shim `swift build` to compile x86_64 and point
  # `.build/release` at the x86_64 output, then restore arm64 symlink after.
  X64_SHIM_DIR="$OUT_DIR/x64-bin"
  mkdir -p "$X64_SHIM_DIR"
  cat > "$X64_SHIM_DIR/swift" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "build" ]; then
  shift
  /usr/bin/swift build --arch x86_64 "$@"
  status=$?
  if [ "$status" -eq 0 ] && [ -d ".build/x86_64-apple-macosx/release" ]; then
    ln -sfn x86_64-apple-macosx/release .build/release
  fi
  exit "$status"
fi
exec /usr/bin/swift "$@"
EOF
  chmod +x "$X64_SHIM_DIR/swift"
  # Force tauri-plugin-notifications to re-run build.rs only if its static lib isn't already x86_64
  NEED_X64_NOTIF=true
  for lib in "$HOME"/.cargo/registry/src/*/tauri-plugin-notifications-*/macos/.build/release/libtauri-plugin-notifications.a; do
    if [ -f "$lib" ] && lipo -archs "$lib" 2>/dev/null | grep -qw x86_64; then
      NEED_X64_NOTIF=false
    fi
  done
  if [ "$NEED_X64_NOTIF" = true ]; then
    rm -rf \
      src-tauri/target/x86_64-apple-darwin/release/build/tauri-plugin-notifications-* \
      src-tauri/target/x86_64-apple-darwin/release/.fingerprint/tauri-plugin-notifications-* \
      src-tauri/target/x86_64-apple-darwin/release/deps/libtauri_plugin_notifications*
  fi
  PATH="$X64_SHIM_DIR:$PATH" pnpm tauri build --target x86_64-apple-darwin
  # Restore arm64 .build/release symlink in cargo registry so future local arm64 builds stay clean
  for notif_build in "$HOME"/.cargo/registry/src/*/tauri-plugin-notifications-*/macos/.build; do
    if [ -d "$notif_build/arm64-apple-macosx/release" ]; then
      ln -sfn arm64-apple-macosx/release "$notif_build/release"
    fi
  done
  X64_DMG="$(ls src-tauri/target/x86_64-apple-darwin/release/bundle/dmg/*.dmg | head -1)"
  bash scripts/clean-dmg.sh "$X64_DMG"
  cp "$X64_DMG" "$ASSETS_DIR/Verun_x64.dmg"
  cp src-tauri/target/x86_64-apple-darwin/release/bundle/macos/*.tar.gz "$ASSETS_DIR/Verun_x86_64.app.tar.gz"
  cp src-tauri/target/x86_64-apple-darwin/release/bundle/macos/*.tar.gz.sig "$ASSETS_DIR/Verun_x86_64.app.tar.gz.sig"
fi

# Extract changelog notes matching .github/workflows/release.yml
ESCAPED_VERSION="${VERSION//./\\.}"
awk "/^## ${ESCAPED_VERSION}( |\$)/{found=1; next} found && /^## [0-9]/{exit} found" CHANGELOG.md > "$OUT_DIR/release_notes.md"
if [ ! -s "$OUT_DIR/release_notes.md" ]; then
  echo "Release ${TAG}" > "$OUT_DIR/release_notes.md"
fi

# Generate latest.json for Tauri updater
BASE_URL="https://github.com/SoftwareSavants/verun/releases/download/${TAG}"
PUB_DATE="$(date -u +"%Y-%m-%dT%H:%M:%SZ")"

PLATFORMS_JSON="$(jq -n \
  --arg da_sig "$(cat "$ASSETS_DIR/Verun_aarch64.app.tar.gz.sig")" \
  --arg da_url "${BASE_URL}/Verun_aarch64.app.tar.gz" \
  '{ "darwin-aarch64": { signature: $da_sig, url: $da_url } }')"

if [ "$WITH_INTEL" = true ]; then
  PLATFORMS_JSON="$(echo "$PLATFORMS_JSON" | jq \
    --arg dx_sig "$(cat "$ASSETS_DIR/Verun_x86_64.app.tar.gz.sig")" \
    --arg dx_url "${BASE_URL}/Verun_x86_64.app.tar.gz" \
    '. + { "darwin-x86_64": { signature: $dx_sig, url: $dx_url } }')"
fi

jq -n \
  --arg version "$VERSION" \
  --arg notes "$(cat "$OUT_DIR/release_notes.md")" \
  --arg pub_date "$PUB_DATE" \
  --argjson platforms "$PLATFORMS_JSON" \
  '{ version: $version, notes: $notes, pub_date: $pub_date, platforms: $platforms }' \
  > "$ASSETS_DIR/latest.json"

echo "==> Release assets built:"
ls -lh "$ASSETS_DIR"

if [ "$DRY_RUN" = true ]; then
  KEEP_DIR="$ROOT_DIR/dist-release-${TAG}"
  rm -rf "$KEEP_DIR"
  cp -R "$ASSETS_DIR" "$KEEP_DIR"
  echo "Dry run complete. Assets copied to: $KEEP_DIR"
  exit 0
fi

echo "==> Tagging ${TAG} and publishing GitHub Release..."
git tag "$TAG"
git push origin "$TAG"
gh release create "$TAG" \
  "$ASSETS_DIR"/* \
  --title "$TAG" \
  --notes-file "$OUT_DIR/release_notes.md"

echo "Released ${TAG}!"
