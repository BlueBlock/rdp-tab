#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 2 || $# -gt 3 ]]; then
  echo "Usage: $0 <version> <binary-path> [out-dir]" >&2
  exit 2
fi

VERSION="${1#v}"
BINARY_PATH="$2"
OUT_DIR="${3:-dist}"

if [[ ! "${VERSION}" =~ ^([0-9]+\.[0-9]+\.[0-9]+)([.-][0-9A-Za-z.-]+)?$ ]]; then
  echo "error: version '${VERSION}' must be SemVer starting with Major.Minor.Patch" >&2
  exit 2
fi
BUNDLE_VERSION="${BASH_REMATCH[1]}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

if [[ ! -f "${BINARY_PATH}" ]]; then
  echo "error: binary not found: ${BINARY_PATH}" >&2
  exit 1
fi

mkdir -p "${OUT_DIR}"
STAGE_DIR="${OUT_DIR}/stage-macos-arm64"
APP_BUNDLE="${STAGE_DIR}/RDPTab.app"
rm -rf "${STAGE_DIR}"
mkdir -p "${APP_BUNDLE}/Contents/MacOS" "${APP_BUNDLE}/Contents/Resources"

cp "${BINARY_PATH}" "${APP_BUNDLE}/Contents/MacOS/rdptab"
chmod 0755 "${APP_BUNDLE}/Contents/MacOS/rdptab"

sed \
  -e "s/@SHORT_VERSION@/${VERSION}/g" \
  -e "s/@BUNDLE_VERSION@/${BUNDLE_VERSION}/g" \
  "${SCRIPT_DIR}/macos/Info.plist.in" > "${APP_BUNDLE}/Contents/Info.plist"
cp "${REPO_ROOT}/README.md" "${REPO_ROOT}/SECURITY.md" "${REPO_ROOT}/LICENSE-MIT" "${REPO_ROOT}/LICENSE-APACHE" \
  "${APP_BUNDLE}/Contents/Resources/"

# Ad-hoc sign locally so macOS Gatekeeper / Apple Silicon executes cleanly without a paid cert.
if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "${APP_BUNDLE}"
fi

TAR_PATH="${OUT_DIR}/rdptab-v${VERSION}-macos-arm64.tar.gz"
tar -C "${STAGE_DIR}" -czf "${TAR_PATH}" "RDPTab.app"

DMG_PATH="${OUT_DIR}/rdptab-v${VERSION}-macos-arm64.dmg"
rm -f "${DMG_PATH}"
if command -v hdiutil >/dev/null 2>&1; then
  DMG_STAGE="${OUT_DIR}/dmg-stage-macos-arm64"
  rm -rf "${DMG_STAGE}"
  mkdir -p "${DMG_STAGE}"
  cp -R "${APP_BUNDLE}" "${DMG_STAGE}/"
  ln -s /Applications "${DMG_STAGE}/Applications"
  hdiutil create -volname "RDPTab ${VERSION}" -srcfolder "${DMG_STAGE}" -ov -format UDZO "${DMG_PATH}"
  rm -rf "${DMG_STAGE}"
fi

rm -rf "${STAGE_DIR}"

echo "Packaged macOS artifacts:"
echo "  TAR: ${TAR_PATH}"
if [[ -f "${DMG_PATH}" ]]; then
  echo "  DMG: ${DMG_PATH}"
fi
