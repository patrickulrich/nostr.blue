#!/usr/bin/env bash
# Ensure the lazy Web WASM Bitcoin Cash sidecar exists in `public/bch-sdk/`.
# Fast no-op when already built; triggers `build-bch-wasm.sh` automatically if missing
# and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="$REPO_ROOT/public/bch-sdk"
OUT_JS="$OUT_DIR/nostrblue_bch_wasm.js"
OUT_WASM="$OUT_DIR/nostrblue_bch_wasm_bg.wasm"
OUT_VERSION="$OUT_DIR/version.json"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  if [ ! -f "$OUT_VERSION" ]; then
    BCH_HASH="$(sha256sum "$OUT_JS" "$OUT_WASM" | sha256sum | awk '{print substr($1,1,16)}')"
    printf '{"hash":"%s"}\n' "$BCH_HASH" > "$OUT_VERSION"
  fi
  exit 0
fi

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/bch-sdk/ missing — building lazy Web WASM BCH sidecar..."
  exec "$SCRIPT_DIR/build-bch-wasm.sh"
else
  echo "WARN: public/bch-sdk/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-bch-wasm.sh for Web WASM Bitcoin Cash support." >&2
  exit 0
fi
