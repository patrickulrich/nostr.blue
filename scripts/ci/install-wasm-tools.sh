#!/usr/bin/env bash
# Install pinned prebuilt `wasm-bindgen` (optionally `wasm-bindgen-test-runner`) and
# Binaryen (`wasm-opt`) from official GitHub Releases with strict SHA-256 verification.
#
# Usage:
#   ./scripts/ci/install-wasm-tools.sh [--with-test-runner] [--no-binaryen] [--prefix <dir>] [--binaryen-dir <dir>]
set -euo pipefail

WASM_BINDGEN_VERSION="${WASM_BINDGEN_VERSION:-0.2.128}"
BINARYEN_VERSION="${BINARYEN_VERSION:-version_127}"
WITH_TEST_RUNNER=0
INSTALL_BINARYEN=1
PREFIX="/usr/local"
BINARYEN_DIR=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --with-test-runner)
      WITH_TEST_RUNNER=1
      ;;
    --no-binaryen)
      INSTALL_BINARYEN=0
      ;;
    --prefix)
      PREFIX="${2:?--prefix requires a value}"
      shift
      ;;
    --binaryen-dir)
      BINARYEN_DIR="${2:?--binaryen-dir requires a value}"
      shift
      ;;
    -h|--help)
      sed -n '2,7p' "$0"
      exit 0
      ;;
    *)
      echo "ERROR: Unknown argument '$1'." >&2
      exit 2
      ;;
  esac
  shift
done

BIN_DIR="${PREFIX%/}/bin"
if [ -z "$BINARYEN_DIR" ]; then
  if [ "$PREFIX" = "/usr/local" ]; then
    BINARYEN_DIR="/opt/binaryen"
  else
    BINARYEN_DIR="${PREFIX%/}/opt/binaryen"
  fi
fi

run_priv() {
  local target_dir="$1"
  shift
  if [ -d "$target_dir" ] && [ -w "$target_dir" ]; then
    "$@"
  elif [ ! -e "$target_dir" ] && mkdir -p "$target_dir" 2>/dev/null; then
    "$@"
  else
    sudo "$@"
  fi
}

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

# --- 1. wasm-bindgen (+ optional wasm-bindgen-test-runner) ---
NEED_WB=1
if [ -x "${BIN_DIR}/wasm-bindgen" ] && "${BIN_DIR}/wasm-bindgen" --version 2>/dev/null | grep -Fq "$WASM_BINDGEN_VERSION"; then
  if [ "$WITH_TEST_RUNNER" -eq 0 ] || [ -x "${BIN_DIR}/wasm-bindgen-test-runner" ]; then
    echo "==> wasm-bindgen ${WASM_BINDGEN_VERSION} already installed at ${BIN_DIR}"
    NEED_WB=0
  fi
fi

if [ "$NEED_WB" -eq 1 ]; then
  WB_DIR_NAME="wasm-bindgen-${WASM_BINDGEN_VERSION}-x86_64-unknown-linux-musl"
  WB_TARBALL="${WB_DIR_NAME}.tar.gz"
  WB_SHA="${WB_TARBALL}.sha256sum"
  WB_URL="https://github.com/rustwasm/wasm-bindgen/releases/download/${WASM_BINDGEN_VERSION}"

  echo "==> Downloading wasm-bindgen ${WASM_BINDGEN_VERSION}..."
  curl -fsSL --retry 3 --retry-delay 2 -o "${TMPDIR}/${WB_TARBALL}" "${WB_URL}/${WB_TARBALL}"
  curl -fsSL --retry 3 --retry-delay 2 -o "${TMPDIR}/${WB_SHA}" "${WB_URL}/${WB_SHA}"

  # Upstream `.sha256sum` prefixes the filename with `gh-release/`; verify hash explicitly.
  WB_EXPECTED="$(awk '{print $1; exit}' "${TMPDIR}/${WB_SHA}")"
  if [ -z "$WB_EXPECTED" ] || ! printf '%s' "$WB_EXPECTED" | grep -Eq '^[0-9a-fA-F]{64}$'; then
    echo "ERROR: Could not parse SHA-256 from ${WB_SHA}:" >&2
    cat "${TMPDIR}/${WB_SHA}" >&2
    exit 1
  fi
  printf '%s  %s\n' "$WB_EXPECTED" "${TMPDIR}/${WB_TARBALL}" | sha256sum -c -

  tar -xzf "${TMPDIR}/${WB_TARBALL}" -C "$TMPDIR"

  run_priv "$BIN_DIR" mkdir -p "$BIN_DIR"
  run_priv "$BIN_DIR" install -m 0755 "${TMPDIR}/${WB_DIR_NAME}/wasm-bindgen" "${BIN_DIR}/wasm-bindgen"
  if [ "$WITH_TEST_RUNNER" -eq 1 ]; then
    run_priv "$BIN_DIR" install -m 0755 "${TMPDIR}/${WB_DIR_NAME}/wasm-bindgen-test-runner" "${BIN_DIR}/wasm-bindgen-test-runner"
  fi
  echo "==> Installed $("${BIN_DIR}/wasm-bindgen" --version) at ${BIN_DIR}/wasm-bindgen"
fi

# --- 2. Binaryen (wasm-opt) ---
if [ "$INSTALL_BINARYEN" -eq 1 ]; then
  BIN_VER_NUM="${BINARYEN_VERSION#version_}"
  NEED_BIN=1
  if [ -x "${BIN_DIR}/wasm-opt" ] && "${BIN_DIR}/wasm-opt" --version 2>/dev/null | grep -Fq "version ${BIN_VER_NUM}"; then
    echo "==> wasm-opt ${BINARYEN_VERSION} already installed at ${BIN_DIR}/wasm-opt"
    NEED_BIN=0
  fi

  if [ "$NEED_BIN" -eq 1 ]; then
    BIN_DIR_NAME="binaryen-${BINARYEN_VERSION}"
    BIN_TARBALL="${BIN_DIR_NAME}-x86_64-linux.tar.gz"
    BIN_SHA="${BIN_TARBALL}.sha256"
    BIN_URL="https://github.com/WebAssembly/binaryen/releases/download/${BINARYEN_VERSION}"

    echo "==> Downloading Binaryen ${BINARYEN_VERSION} (wasm-opt)..."
    curl -fsSL --retry 3 --retry-delay 2 -o "${TMPDIR}/${BIN_TARBALL}" "${BIN_URL}/${BIN_TARBALL}"
    curl -fsSL --retry 3 --retry-delay 2 -o "${TMPDIR}/${BIN_SHA}" "${BIN_URL}/${BIN_SHA}"

    BIN_EXPECTED="$(awk '{print $1; exit}' "${TMPDIR}/${BIN_SHA}")"
    if [ -z "$BIN_EXPECTED" ] || ! printf '%s' "$BIN_EXPECTED" | grep -Eq '^[0-9a-fA-F]{64}$'; then
      echo "ERROR: Could not parse SHA-256 from ${BIN_SHA}:" >&2
      cat "${TMPDIR}/${BIN_SHA}" >&2
      exit 1
    fi
    printf '%s  %s\n' "$BIN_EXPECTED" "${TMPDIR}/${BIN_TARBALL}" | sha256sum -c -

    # Preserve full `binaryen-<ver>/{bin,lib}` directory layout so shared library lookups stay intact.
    run_priv "$BINARYEN_DIR" mkdir -p "$BINARYEN_DIR"
    run_priv "$BINARYEN_DIR" rm -rf "${BINARYEN_DIR}/${BIN_DIR_NAME}"
    run_priv "$BINARYEN_DIR" tar -xzf "${TMPDIR}/${BIN_TARBALL}" -C "$BINARYEN_DIR"

    run_priv "$BIN_DIR" mkdir -p "$BIN_DIR"
    run_priv "$BIN_DIR" ln -sfn "${BINARYEN_DIR}/${BIN_DIR_NAME}/bin/wasm-opt" "${BIN_DIR}/wasm-opt"
    echo "==> Installed $("${BIN_DIR}/wasm-opt" --version) at ${BIN_DIR}/wasm-opt"
  fi
fi
