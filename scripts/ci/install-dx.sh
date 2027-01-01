#!/usr/bin/env bash
# Install the official prebuilt Linux x86_64 `dx` (Dioxus CLI) binary from GitHub Releases
# with repo-pinned SHA-256 verification (fail-closed; never trusts same-origin remote digests).
#
# Installs into `/usr/local/bin/dx` by default (NOT `~/.cargo/bin/dx`) so `Swatinem/rust-cache`
# never caches or cleans it, and uses the GNU build (`GLIBC_2.35 <= ubuntu-24.04 glibc 2.39`)
# so glibc `MALLOC_ARENA_MAX` / `MALLOC_MMAP_THRESHOLD_` tuning remains effective.
#
# Usage:
#   ./scripts/ci/install-dx.sh [--version <ver>] [--prefix <dir>]
#   DX_VERSION=<ver> DX_SHA256=<64-hex> ./scripts/ci/install-dx.sh
set -euo pipefail

DEFAULT_DX_VERSION="0.7.12"
# Verified upstream digest for DioxusLabs/dioxus v0.7.12 dx-x86_64-unknown-linux-gnu.tar.gz.
DEFAULT_DX_SHA256="3b69ca89fee16282f3486a87e5f0fa6e2eb3e44f4fc72f0ac38dae5b86a20dcb"

DX_VERSION="${DX_VERSION:-$DEFAULT_DX_VERSION}"
DX_SHA256="${DX_SHA256:-}"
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
BASE_URL="https://github.com/DioxusLabs/dioxus/releases/download/v${DX_VERSION}"

if [ -n "$DX_SHA256" ]; then
  EXPECTED="$DX_SHA256"
elif [ "$DX_VERSION" = "$DEFAULT_DX_VERSION" ]; then
  EXPECTED="$DEFAULT_DX_SHA256"
else
  echo "ERROR: Refusing to install unpinned dx v${DX_VERSION} without explicit DX_SHA256." >&2
  echo "  Set DX_SHA256=<64-hex> or update DEFAULT_DX_VERSION / DEFAULT_DX_SHA256 in $0." >&2
  exit 1
fi

if ! printf '%s' "$EXPECTED" | grep -Eq '^[0-9a-fA-F]{64}$'; then
  echo "ERROR: Invalid expected SHA-256 digest for dx v${DX_VERSION}: '${EXPECTED}'" >&2
  exit 1
fi

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

echo "==> Downloading official prebuilt dx v${DX_VERSION} (${TARBALL})..."
curl -fsSL --retry 3 --retry-delay 2 -o "${TMPDIR}/${TARBALL}" "${BASE_URL}/${TARBALL}"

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
