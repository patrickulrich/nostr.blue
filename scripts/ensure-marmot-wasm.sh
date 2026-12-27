#!/usr/bin/env bash
# Ensure the lazy Web WASM Marmot OpenMLS sidecar exists in `public/marmot-sdk/`.
# Fast no-op when already built; triggers `build-marmot-wasm.sh` automatically if missing
# and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_JS="$REPO_ROOT/public/marmot-sdk/nostrblue_marmot_wasm.js"
OUT_WASM="$REPO_ROOT/public/marmot-sdk/nostrblue_marmot_wasm_bg.wasm"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  exit 0
fi

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/marmot-sdk/ missing — building lazy Web WASM Marmot OpenMLS sidecar..."
  exec "$SCRIPT_DIR/build-marmot-wasm.sh"
else
  echo "WARN: public/marmot-sdk/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-marmot-wasm.sh for Web WASM Marmot MLS support." >&2
  exit 0
fi
