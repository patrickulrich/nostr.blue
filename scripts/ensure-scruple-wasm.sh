#!/usr/bin/env bash
# Ensure the unified lazy Web WASM Scruple sidecar exists in `public/scruple-sdk/`.
# Fast no-op when already built; triggers `build-scruple-wasm.sh` automatically if missing
# and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_JS="$REPO_ROOT/public/scruple-sdk/nostrblue_scruple_wasm.js"
OUT_WASM="$REPO_ROOT/public/scruple-sdk/nostrblue_scruple_wasm_bg.wasm"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  exit 0
fi

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/scruple-sdk/ missing — building lazy Web WASM Scruple sidecar..."
  exec "$SCRIPT_DIR/build-scruple-wasm.sh"
else
  echo "WARN: public/scruple-sdk/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-scruple-wasm.sh for Web WASM Scruple support." >&2
  exit 0
fi
