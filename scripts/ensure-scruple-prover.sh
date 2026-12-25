#!/usr/bin/env bash
# Ensure the lazy Web WASM SIP-0002 STARK prover sidecar exists in `public/scruple-prover/`.
# Fast no-op when already built; triggers `build-scruple-prover.sh` automatically if missing
# and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_JS="$REPO_ROOT/public/scruple-prover/nostrblue_scruple_prover_wasm.js"
OUT_WASM="$REPO_ROOT/public/scruple-prover/nostrblue_scruple_prover_wasm_bg.wasm"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  exit 0
fi

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/scruple-prover/ missing — building lazy Web WASM STARK prover..."
  exec "$SCRIPT_DIR/build-scruple-prover.sh"
else
  echo "WARN: public/scruple-prover/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-scruple-prover.sh for Web WASM Scruple eCash proving." >&2
  exit 0
fi
