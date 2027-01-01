#!/usr/bin/env bash
# Ensure the lazy Web WASM Spark SDK sidecar exists in `public/spark-sdk/`.
# Fast no-op when already built; triggers `build-spark-wasm.sh` automatically if missing
# and `wasm-bindgen` is available on PATH.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="$REPO_ROOT/public/spark-sdk"
OUT_JS="$OUT_DIR/nostrblue_spark_wasm.js"
OUT_WASM="$OUT_DIR/nostrblue_spark_wasm_bg.wasm"
OUT_VERSION="$OUT_DIR/version.json"

if [ -f "$OUT_JS" ] && [ -f "$OUT_WASM" ]; then
  if [ ! -f "$OUT_VERSION" ]; then
    SPARK_HASH="$( (cd "$OUT_DIR" && sha256sum nostrblue_spark_wasm.js nostrblue_spark_wasm_bg.wasm) | sha256sum | awk '{print substr($1,1,16)}' )"
    printf '{"hash":"%s"}\n' "$SPARK_HASH" > "$OUT_VERSION"
  fi
  exit 0
fi

is_strict=0
case "${CI:-}" in
  ""|0|false|FALSE) ;;
  *) is_strict=1 ;;
esac
case "${REQUIRE_WASM_SIDECARS:-}" in
  1|true|TRUE) is_strict=1 ;;
esac
case "${ALLOW_MISSING_WASM_SIDECARS:-}" in
  1|true|TRUE) is_strict=0 ;;
esac

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> public/spark-sdk/ missing — building lazy Web WASM Spark sidecar..."
  exec "$SCRIPT_DIR/build-spark-wasm.sh"
elif [ "$is_strict" -eq 1 ]; then
  echo "ERROR: public/spark-sdk/ is missing and wasm-bindgen is not on PATH in CI/strict mode. Install wasm-bindgen-cli matching Cargo.lock or run ./scripts/build-spark-wasm.sh." >&2
  exit 1
else
  echo "WARN: public/spark-sdk/ is missing and wasm-bindgen is not on PATH; run ./scripts/build-spark-wasm.sh for Web WASM Spark wallet support." >&2
  exit 0
fi
