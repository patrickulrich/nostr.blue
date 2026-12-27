#!/usr/bin/env bash
# Ensure the lazy Web WASM Bitcoin Cash sidecar exists in `public/bch-sdk/`.
# Fast no-op when already built; triggers `build-bch-wasm.sh` automatically if missing
# and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_JS="$REPO_ROOT/public/bch-sdk/nostrblue_bch_wasm.js"
OUT_WASM="$REPO_ROOT/public/bch-sdk/nostrblue_bch_wasm_bg.wasm"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  exit 0
fi

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/bch-sdk/ missing — building lazy Web WASM BCH sidecar..."
  exec "$SCRIPT_DIR/build-bch-wasm.sh"
else
  echo "WARN: public/bch-sdk/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-bch-wasm.sh for Web WASM Bitcoin Cash support." >&2
  exit 0
fi
