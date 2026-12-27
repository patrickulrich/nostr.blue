#!/usr/bin/env bash
# Ensure the lazy Web WASM QR fallback sidecar exists in `public/qr-sdk/`.
# Fast no-op when already built; triggers `build-qr-wasm.sh` automatically if
# missing and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_JS="$REPO_ROOT/public/qr-sdk/nostrblue_qr_wasm.js"
OUT_WASM="$REPO_ROOT/public/qr-sdk/nostrblue_qr_wasm_bg.wasm"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  exit 0
fi

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/qr-sdk/ missing — building lazy Web WASM QR fallback sidecar..."
  exec "$SCRIPT_DIR/build-qr-wasm.sh"
else
  echo "WARN: public/qr-sdk/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-qr-wasm.sh for Firefox/Safari QR fallback support." >&2
  exit 0
fi
