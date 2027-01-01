#!/usr/bin/env bash
# Install the official prebuilt Linux x86_64 `dx` (Dioxus CLI) binary from GitHub Releases
# with strict SHA-256 verification.
#
# Installs into `/usr/local/bin/dx` by default (NOT `~/.cargo/bin/dx`) so `Swatinem/rust-cache`
# never caches or cleans it, and uses the GNU build (`GLIBC_2.35 <= ubuntu-24.04 glibc 2.39`)
# so glibc `MALLOC_ARENA_MAX` / `MALLOC_MMAP_THRESHOLD_` tuning remains effective.
#
# Usage:
#   ./scripts/ci/install-dx.sh [--version <ver>] [--prefix <dir>]
set -euo pipefail

DX_VERSION="${DX_VERSION:-0.7.12}"
PREFIX="/usr/local"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      DX_VERSION="${2:?--version requires a value}"
      shift
      ;;
    --prefix)
      PREFIX="${2:?--prefix requires a value}"
      shift
      ;;
    -h|--help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *)
      echo "ERROR: Unknown argument '$1'. Usage: $0 [--version <ver>] [--prefix <dir>]" >&2
      exit 2
      ;;
  esac
  shift
done

BIN_DIR="${PREFIX%/}/bin"
DX_BIN="${BIN_DIR}/dx"

if [ -x "$DX_BIN" ] && "$DX_BIN" --version 2>/dev/null | grep -Fq "$DX_VERSION"; then
  echo "==> dx ${DX_VERSION} already installed at ${DX_BIN}"
  exit 0
fi

TARBALL="dx-x86_64-unknown-linux-gnu.tar.gz"
SHA_FILE="dx-x86_64-unknown-linux-gnu.sha256"
BASE_URL="https://github.com/DioxusLabs/dioxus/releases/download/v${DX_VERSION}"

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

echo "==> Downloading official prebuilt dx v${DX_VERSION} (${TARBALL})..."
curl -fsSL --retry 3 --retry-delay 2 -o "${TMPDIR}/${TARBALL}" "${BASE_URL}/${TARBALL}"
curl -fsSL --retry 3 --retry-delay 2 -o "${TMPDIR}/${SHA_FILE}" "${BASE_URL}/${SHA_FILE}"

# The upstream `.sha256` file lists both `.tar.gz` and `.zip`; match our tarball line explicitly.
EXPECTED="$(awk -v f="$TARBALL" '$2 == f || $2 == "*"f || $2 ~ ("/" f "$") { print $1; exit }' "${TMPDIR}/${SHA_FILE}")"
if [ -z "$EXPECTED" ] || ! printf '%s' "$EXPECTED" | grep -Eq '^[0-9a-fA-F]{64}$'; then
  echo "ERROR: Could not parse SHA-256 for ${TARBALL} from ${SHA_FILE}:" >&2
  cat "${TMPDIR}/${SHA_FILE}" >&2
  exit 1
fi

printf '%s  %s\n' "$EXPECTED" "${TMPDIR}/${TARBALL}" | sha256sum -c -

mkdir -p "${TMPDIR}/extract"
tar -xzf "${TMPDIR}/${TARBALL}" -C "${TMPDIR}/extract"

EXTRACTED_DX="$(find "${TMPDIR}/extract" -maxdepth 3 -type f -name dx | head -n 1)"
if [ -z "$EXTRACTED_DX" ]; then
  echo "ERROR: Archive ${TARBALL} did not contain a 'dx' binary." >&2
  exit 1
fi

if [ -d "$BIN_DIR" ] && [ -w "$BIN_DIR" ]; then
  install -m 0755 "$EXTRACTED_DX" "$DX_BIN"
elif [ ! -e "$BIN_DIR" ] && mkdir -p "$BIN_DIR" 2>/dev/null; then
  install -m 0755 "$EXTRACTED_DX" "$DX_BIN"
else
  sudo mkdir -p "$BIN_DIR"
  sudo install -m 0755 "$EXTRACTED_DX" "$DX_BIN"
fi

echo "==> Installed $("${DX_BIN}" --version) at ${DX_BIN}"
