#!/usr/bin/env bash
# Build the lazy-loaded Spark Bitcoin L2 & Lightning (`breez-sdk-spark`) WASM
# sidecar into `public/spark-sdk/` (loaded on demand by `public/spark-worker.js`).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SPARK_WASM_DIR="$REPO_ROOT/crates/spark-wasm"
OUT_DIR="$REPO_ROOT/public/spark-sdk"

mkdir -p "$OUT_DIR"

echo "==> Building nostrblue-spark-wasm (wasm32-unknown-unknown, release)..."
cargo build \
  --locked \
  --manifest-path "$SPARK_WASM_DIR/Cargo.toml" \
  --target wasm32-unknown-unknown \
  --release

WASM_IN="${CARGO_TARGET_DIR:-$SPARK_WASM_DIR/target}/wasm32-unknown-unknown/release/nostrblue_spark_wasm.wasm"

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> Running wasm-bindgen -> $OUT_DIR..."
  wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "$OUT_DIR" \
    "$WASM_IN"
else
  echo "ERROR: wasm-bindgen CLI not found on PATH. Install wasm-bindgen-cli matching crates/spark-wasm." >&2
  exit 1
fi

if command -v wasm-opt >/dev/null 2>&1; then
  echo "==> Optimizing sidecar WASM with wasm-opt -Oz..."
  wasm-opt -Oz --strip-debug \
    -o "$OUT_DIR/nostrblue_spark_wasm_bg.wasm.opt" \
    "$OUT_DIR/nostrblue_spark_wasm_bg.wasm"
  mv "$OUT_DIR/nostrblue_spark_wasm_bg.wasm.opt" "$OUT_DIR/nostrblue_spark_wasm_bg.wasm"
fi

SPARK_HASH="$( (cd "$OUT_DIR" && sha256sum nostrblue_spark_wasm.js nostrblue_spark_wasm_bg.wasm) | sha256sum | awk '{print substr($1,1,16)}' )"
printf '{"hash":"%s"}\n' "$SPARK_HASH" > "$OUT_DIR/version.json"

ls -lh "$OUT_DIR"
