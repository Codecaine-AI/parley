#!/usr/bin/env bash
set -euo pipefail
# pgrep/pkill fail under some locales (C.UTF-8), which left the old app running.
export LC_ALL=C

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ $# -gt 1 || ( $# -eq 1 && "$1" != --dev ) ]]; then
  echo "usage: scripts/install-app.sh [--dev]" >&2
  exit 2
fi
# --dev installs Parley Dev.app beside the live app. It has its own bundle id, so its own TCC
# grants, and the app derives its own config, captures, logs, shortcuts and port from that id
# (src/app_identity.rs). It never quits, replaces or relinks the live Parley.app.
# Each mode replaces the app of its old name (Annotator.app or Annotator Dev.app): the old app is
# quit and removed only after the new app is in place and signed. Its data stays: Parley copies
# the old config and captures folders once, at its first start (src/migrate.rs).
if [[ "${1:-}" == --dev ]]; then
  APP_NAME="Parley Dev"
  BUNDLE_ID="ai.codecaine.parley.dev"
  # Outside target/, which `hivemind clean` purges.
  DEFAULT_APP_DIR="${HOME}/Applications/Parley Dev.app"
  OLD_APP_DIR="${HOME}/Applications/Annotator Dev.app"
  CLI_LINKS=("${HOME}/bin/parley-dev")
  OLD_CLI_LINKS=("${HOME}/bin/scrawl-dev")
  # Only this app (and its old name) is quit. Parley.app, Scrawl.app and their shortcuts are separate.
  APP_BINARIES=("Parley Dev.app/Contents/MacOS/parley" "Annotator Dev.app/Contents/MacOS/scrawl")
else
  APP_NAME="Parley"
  BUNDLE_ID="ai.codecaine.parley"
  DEFAULT_APP_DIR="/Applications/Parley.app"
  OLD_APP_DIR="/Applications/Annotator.app"
  CLI_LINKS=("${HOME}/bin/parley" /usr/local/bin/parley)
  OLD_CLI_LINKS=("${HOME}/bin/scrawl" /usr/local/bin/scrawl)
  # The upstream Scrawl.app and Parley.app share the shortcut, so only one may run. Scrawl.app
  # itself stays installed.
  APP_BINARIES=("Scrawl.app/Contents/MacOS/scrawl" "Annotator.app/Contents/MacOS/scrawl" "Parley.app/Contents/MacOS/parley")
fi
# PARLEY_APP_DIR builds the signed bundle somewhere else (staging for remote installs, see
# install-app-remote.sh); PARLEY_NO_LAUNCH=1 skips the CLI links and the restart. The names from
# before the rename (SCRAWL_APP_DIR, SCRAWL_NO_LAUNCH) still work.
APP_DIR="${PARLEY_APP_DIR:-${SCRAWL_APP_DIR:-${DEFAULT_APP_DIR}}}"
NO_LAUNCH="${PARLEY_NO_LAUNCH:-${SCRAWL_NO_LAUNCH:-0}}"
INSTALL_APP_DIR="${APP_DIR}"
if [[ "${1:-}" == --dev ]]; then
  # Construct and verify a whole new bundle before moving the existing Dev app.
  mkdir -p "$(dirname "${INSTALL_APP_DIR}")"
  STAGE_DIR="$(mktemp -d "$(dirname "${INSTALL_APP_DIR}")/.parley-dev-stage.XXXXXX")"
  # A failed build/sign never moves the installed app. A failed replacement rolls it back.
  cleanup_stage() {
    if [[ -e "${STAGE_DIR}/previous.app" && ! -e "${INSTALL_APP_DIR}" ]]; then
      mv "${STAGE_DIR}/previous.app" "${INSTALL_APP_DIR}" || return
    fi
    rm -rf "${STAGE_DIR}"
  }
  trap cleanup_stage EXIT
  APP_DIR="${STAGE_DIR}/Parley Dev.app"
fi
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"
FRAMEWORKS_DIR="${CONTENTS_DIR}/Frameworks"
HELPER_ID="${BUNDLE_ID}.helper"
# The pinned local identity from scripts/setup-local-signing.py. Signing with the same
# certificate and an explicit designated requirement keeps TCC grants across rebuilds.
SIGNING_CONFIG="${HOME}/.config/annotator/signing.json"

if [[ ! -f "${SIGNING_CONFIG}" ]]; then
  echo "no ${SIGNING_CONFIG}; run python3 scripts/setup-local-signing.py first" >&2
  exit 1
fi
IDENTITY="$(/usr/bin/plutil -extract identity raw -o - "${SIGNING_CONFIG}")"
KEYCHAIN="$(/usr/bin/plutil -extract keychain raw -o - "${SIGNING_CONFIG}")"
if [[ ! "${IDENTITY}" =~ ^[0-9A-Fa-f]{40}$ ]]; then
  echo "${SIGNING_CONFIG} has no SHA-1 identity; refusing to sign ad hoc" >&2
  exit 1
fi
if ! security find-identity -p codesigning "${KEYCHAIN}" 2>/dev/null | grep -qi "${IDENTITY}"; then
  echo "the pinned identity is not in ${KEYCHAIN}; refusing to sign ad hoc" >&2
  exit 1
fi

cd "${REPO_DIR}"
CLEANUP_STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/parley-cleanup-stage.XXXXXX")"
if [[ "${1:-}" == --dev ]]; then
  trap 'rm -rf "${CLEANUP_STAGE_DIR}"; cleanup_stage' EXIT
else
  trap 'rm -rf "${CLEANUP_STAGE_DIR}"' EXIT
fi
CLEANUP_PIN="$(python3 scripts/stage-cleanup.py "${CLEANUP_STAGE_DIR}" "${IDENTITY}" "${KEYCHAIN}" "${BUNDLE_ID}")"
[[ -z "${CLEANUP_PIN}" || "${CLEANUP_PIN}" =~ ^[0-9a-f]{64}$ ]] || exit 1
PARLEY_CLEANUP_MANIFEST_SHA256="${CLEANUP_PIN}" taskpolicy -c utility cargo build -j 3 --offline

mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}" "${HOME}/bin"
rm -rf "${RESOURCES_DIR}/Cleanup" "${FRAMEWORKS_DIR}/libonnxruntime.1.32.0.dylib" "${MACOS_DIR}/parley-cleanup"
cp -R "${CLEANUP_STAGE_DIR}/." "${CONTENTS_DIR}/"
# Parley ships without Sparkle. Preserve the cleanup runtime staged above.
rm -rf "${FRAMEWORKS_DIR}/Sparkle.framework"

rm -f "${MACOS_DIR}/parley" "${MACOS_DIR}/parley-helper"
BUILD_DIR="${CARGO_TARGET_DIR:-${REPO_DIR}/target}"
cp -f "${BUILD_DIR}/debug/parley" "${MACOS_DIR}/parley"
cp -f "${BUILD_DIR}/debug/parley-helper" "${MACOS_DIR}/parley-helper"
chmod +x "${MACOS_DIR}/parley" "${MACOS_DIR}/parley-helper"

rm -f "${RESOURCES_DIR}/Scrawl.icns"
cp -f "${REPO_DIR}/assets/AppIcon.icns" "${RESOURCES_DIR}/AppIcon.icns"

cat > "${CONTENTS_DIR}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>parley</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>${APP_NAME}</string>
  <key>CFBundleDisplayName</key>
  <string>${APP_NAME}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>15.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSScreenCaptureUsageDescription</key>
  <string>Parley captures your screen to build annotated agent bundles.</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>Parley records your voice to align transcripts with keyframes.</string>
  <key>NSCameraUsageDescription</key>
  <string>Parley mirrors and records a cabled iPhone's screen.</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>Parley transcribes your narration on this Mac.</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>${APP_NAME} reads the active tab address for app shots and browser lookups.</string>
</dict>
</plist>
PLIST

# No hardened runtime: this is a local build, and the runtime would need the release entitlements.
codesign --force --sign "${IDENTITY}" --keychain "${KEYCHAIN}" --identifier "${HELPER_ID}" \
  --requirements "=designated => identifier \"${HELPER_ID}\" and certificate leaf = H\"${IDENTITY}\"" \
  "${MACOS_DIR}/parley-helper"
codesign --force --sign "${IDENTITY}" --keychain "${KEYCHAIN}" --identifier "${BUNDLE_ID}" \
  --requirements "=designated => identifier \"${BUNDLE_ID}\" and certificate leaf = H\"${IDENTITY}\"" \
  "${APP_DIR}"
codesign --verify --strict "${APP_DIR}"

# Launch/CLI links always name the final bundle, never its staging path.
STAGED_APP_DIR="${APP_DIR}"
APP_DIR="${INSTALL_APP_DIR}"
MACOS_DIR="${APP_DIR}/Contents/MacOS"
if [[ "${NO_LAUNCH}" == "1" ]]; then
  if [[ "${1:-}" == --dev ]]; then
    if [[ -e "${APP_DIR}" ]]; then mv "${APP_DIR}" "${STAGE_DIR}/previous.app"; fi
    mv "${STAGED_APP_DIR}" "${APP_DIR}"
  fi
  exit 0
fi

for link in "${CLI_LINKS[@]}"; do
  ln -sf "${MACOS_DIR}/parley" "${link}"
done

parley_running() {
  local binary status
  for binary in "${APP_BINARIES[@]}"; do
    status=0
    pgrep -f "${binary}" >/dev/null || status=$?
    case "${status}" in
      0) return 0 ;;
      1) ;;
      *) echo "pgrep failed (exit ${status}); can't tell whether the old app stopped" >&2; exit 1 ;;
    esac
  done
  return 1
}

for binary in "${APP_BINARIES[@]}"; do
  pkill -f "${binary}" 2>/dev/null || true
done
if [[ "${1:-}" != --dev ]]; then pkill -f "target/debug/parley" 2>/dev/null || true; fi
for _ in {1..40}; do
  parley_running || break
  sleep 0.05
done
if parley_running; then
  for binary in "${APP_BINARIES[@]}"; do
    pgrep -fl "${binary}" >&2 || true
  done
  echo "the old Scrawl, Annotator or Parley is still running; quit it and run this again" >&2
  exit 1
fi
if [[ "${1:-}" == --dev ]]; then
  if [[ -e "${APP_DIR}" ]]; then mv "${APP_DIR}" "${STAGE_DIR}/previous.app"; fi
  mv "${STAGED_APP_DIR}" "${APP_DIR}"
fi
# The new app is in place, signed and verified, and the old one has quit: remove the old app and
# the command links that point into it. Only the default install replaces it.
if [[ "${1:-}" != --dev && "${APP_DIR}" == "${DEFAULT_APP_DIR}" && -d "${OLD_APP_DIR}" ]]; then
  for link in "${OLD_CLI_LINKS[@]}"; do
    if [[ -L "${link}" && "$(readlink "${link}")" == "${OLD_APP_DIR}/"* ]]; then
      rm -f "${link}"
    fi
  done
  rm -rf "${OLD_APP_DIR}"
fi
if [[ "${1:-}" == --dev ]]; then
  echo "Installed ${APP_DIR}. Open it only while testing."
  exit 0
fi
open -a "${APP_DIR}" || (sleep 0.3 && open -n -a "${APP_DIR}")
sleep 0.3
pgrep -fl "${APP_NAME}.app/Contents/MacOS/parley"
