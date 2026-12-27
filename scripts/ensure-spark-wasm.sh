#!/usr/bin/env bash
# Ensure the lazy Web WASM Spark SDK sidecar exists in `public/spark-sdk/`.
# Fast no-op when already built; triggers `build-spark-wasm.sh` automatically if missing
# and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_JS="$REPO_ROOT/public/spark-sdk/nostrblue_spark_wasm.js"
OUT_WASM="$REPO_ROOT/public/spark-sdk/nostrblue_spark_wasm_bg.wasm"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  exit 0
fi

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/spark-sdk/ missing — building lazy Web WASM Spark sidecar..."
  exec "$SCRIPT_DIR/build-spark-wasm.sh"
else
  echo "WARN: public/spark-sdk/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-spark-wasm.sh for Web WASM Spark wallet support." >&2
  exit 0
fi
