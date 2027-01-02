#!/usr/bin/env bash
# Build the lazy-loaded Bitcoin Cash (`nostrblue-bch`) WASM sidecar into
# `public/bch-sdk/` (loaded on demand by `public/bch-worker.js`).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BCH_WASM_DIR="$REPO_ROOT/crates/bch-wasm"
OUT_DIR="$REPO_ROOT/public/bch-sdk"

mkdir -p "$OUT_DIR"

echo "==> Building nostrblue-bch-wasm (wasm32-unknown-unknown, release)..."
cargo build \
  --locked \
  --manifest-path "$BCH_WASM_DIR/Cargo.toml" \
  --target wasm32-unknown-unknown \
  --release

WASM_IN="${CARGO_TARGET_DIR:-$BCH_WASM_DIR/target}/wasm32-unknown-unknown/release/nostrblue_bch_wasm.wasm"

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> Running wasm-bindgen -> $OUT_DIR..."
  wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "$OUT_DIR" \
    "$WASM_IN"
else
  echo "ERROR: wasm-bindgen CLI not found on PATH. Install wasm-bindgen-cli matching crates/bch-wasm." >&2
  exit 1
fi

if command -v wasm-opt >/dev/null 2>&1; then
  echo "==> Optimizing sidecar WASM with wasm-opt -Oz..."
  wasm-opt -Oz --strip-debug \
    -o "$OUT_DIR/nostrblue_bch_wasm_bg.wasm.opt" \
    "$OUT_DIR/nostrblue_bch_wasm_bg.wasm"
  mv "$OUT_DIR/nostrblue_bch_wasm_bg.wasm.opt" "$OUT_DIR/nostrblue_bch_wasm_bg.wasm"
fi

BCH_HASH="$( (cd "$OUT_DIR" && sha256sum nostrblue_bch_wasm.js nostrblue_bch_wasm_bg.wasm) | sha256sum | awk '{print substr($1,1,16)}' )"
printf '{"hash":"%s"}\n' "$BCH_HASH" > "$OUT_DIR/version.json"

ls -lh "$OUT_DIR"
