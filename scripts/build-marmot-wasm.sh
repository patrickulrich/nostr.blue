#!/usr/bin/env bash
# Build the lazy-loaded Marmot OpenMLS WASM sidecar into `public/marmot-sdk/`
# (loaded on demand by `public/marmot-worker.js`).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
MARMOT_WASM_DIR="$REPO_ROOT/crates/marmot-wasm"
OUT_DIR="$REPO_ROOT/public/marmot-sdk"

mkdir -p "$OUT_DIR"

echo "==> Building nostrblue-marmot-wasm (wasm32-unknown-unknown, release)..."
export CC_wasm32_unknown_unknown="${CC_wasm32_unknown_unknown:-clang}"
cargo build \
  --locked \
  --manifest-path "$MARMOT_WASM_DIR/Cargo.toml" \
  --target wasm32-unknown-unknown \
  --release

WASM_IN="${CARGO_TARGET_DIR:-$MARMOT_WASM_DIR/target}/wasm32-unknown-unknown/release/nostrblue_marmot_wasm.wasm"

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> Running wasm-bindgen -> $OUT_DIR..."
  wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "$OUT_DIR" \
    "$WASM_IN"
else
  echo "ERROR: wasm-bindgen CLI not found on PATH. Install wasm-bindgen-cli matching crates/marmot-wasm." >&2
  exit 1
fi

if command -v wasm-opt >/dev/null 2>&1; then
  echo "==> Optimizing sidecar WASM with wasm-opt -Oz..."
  wasm-opt -Oz --strip-debug \
    -o "$OUT_DIR/nostrblue_marmot_wasm_bg.wasm.opt" \
    "$OUT_DIR/nostrblue_marmot_wasm_bg.wasm"
  mv "$OUT_DIR/nostrblue_marmot_wasm_bg.wasm.opt" "$OUT_DIR/nostrblue_marmot_wasm_bg.wasm"
fi

MARMOT_HASH="$( (cd "$OUT_DIR" && sha256sum nostrblue_marmot_wasm.js nostrblue_marmot_wasm_bg.wasm) | sha256sum | awk '{print substr($1,1,16)}' )"
printf '{"hash":"%s"}\n' "$MARMOT_HASH" > "$OUT_DIR/version.json"

ls -lh "$OUT_DIR"
