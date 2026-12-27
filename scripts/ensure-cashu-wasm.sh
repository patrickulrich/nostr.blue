#!/usr/bin/env bash
# Ensure the lazy Web WASM Cashu sidecar exists in `public/cashu-sdk/`.
# Fast no-op when already built; triggers `build-cashu-wasm.sh` automatically if missing
# and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_JS="$REPO_ROOT/public/cashu-sdk/nostrblue_cashu_wasm.js"
OUT_WASM="$REPO_ROOT/public/cashu-sdk/nostrblue_cashu_wasm_bg.wasm"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  exit 0
fi

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/cashu-sdk/ missing — building lazy Web WASM Cashu sidecar..."
  exec "$SCRIPT_DIR/build-cashu-wasm.sh"
else
  echo "WARN: public/cashu-sdk/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-cashu-wasm.sh for Web WASM Cashu support." >&2
  exit 0
fi
