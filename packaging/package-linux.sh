#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 3 || $# -gt 4 ]]; then
  echo "Usage: $0 <version> <rust-target> <binary-path> [out-dir]" >&2
  exit 2
fi

VERSION="${1#v}"
TARGET="$2"
BINARY_PATH="$3"
OUT_DIR="${4:-dist}"

if [[ ! "${VERSION}" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]]; then
  echo "error: version '${VERSION}' must be SemVer starting with Major.Minor.Patch" >&2
  exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

if [[ ! -f "${BINARY_PATH}" ]]; then
  echo "error: binary not found: ${BINARY_PATH}" >&2
  exit 1
fi

case "${TARGET}" in
  x86_64-*) ARCH="x86_64" ;;
  aarch64-*) ARCH="arm64" ;;
  *) ARCH="${TARGET}" ;;
esac

mkdir -p "${OUT_DIR}"
BUNDLE_NAME="rdptab-v${VERSION}-linux-${ARCH}"
STAGE_DIR="${OUT_DIR}/${BUNDLE_NAME}"
rm -rf "${STAGE_DIR}"
mkdir -p \
  "${STAGE_DIR}/bin" \
  "${STAGE_DIR}/share/applications" \
  "${STAGE_DIR}/share/icons/hicolor/256x256/apps" \
  "${STAGE_DIR}/share/metainfo"

cp "${BINARY_PATH}" "${STAGE_DIR}/bin/rdptab"
chmod 0755 "${STAGE_DIR}/bin/rdptab"
cp "${SCRIPT_DIR}/linux/io.github.blueblock.rdptab.desktop" "${STAGE_DIR}/share/applications/"
cp "${SCRIPT_DIR}/assets/rdptab-256.png" "${STAGE_DIR}/share/icons/hicolor/256x256/apps/io.github.blueblock.rdptab.png"
cp "${SCRIPT_DIR}/linux/io.github.blueblock.rdptab.metainfo.xml" "${STAGE_DIR}/share/metainfo/"
cp "${REPO_ROOT}/README.md" "${REPO_ROOT}/SECURITY.md" "${REPO_ROOT}/LICENSE-MIT" "${REPO_ROOT}/LICENSE-APACHE" \
  "${STAGE_DIR}/"

TAR_PATH="${OUT_DIR}/${BUNDLE_NAME}.tar.gz"
tar -C "${OUT_DIR}" -czf "${TAR_PATH}" "${BUNDLE_NAME}"
rm -rf "${STAGE_DIR}"

echo "Packaged Linux tarball: ${TAR_PATH}"
