#!/usr/bin/env bash
# Build the lazy-loaded Dual Bitcoin L1 (`nostrblue-btc`) WASM sidecar into
# `public/btc-sdk/` (loaded on demand by `public/btc-worker.js`).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BTC_WASM_DIR="$REPO_ROOT/crates/btc-wasm"
OUT_DIR="$REPO_ROOT/public/btc-sdk"

mkdir -p "$OUT_DIR"

echo "==> Building nostrblue-btc-wasm (wasm32-unknown-unknown, release)..."
export CC_wasm32_unknown_unknown="${CC_wasm32_unknown_unknown:-clang}"
cargo build \
  --locked \
  --manifest-path "$BTC_WASM_DIR/Cargo.toml" \
  --target wasm32-unknown-unknown \
  --release

WASM_IN="${CARGO_TARGET_DIR:-$BTC_WASM_DIR/target}/wasm32-unknown-unknown/release/nostrblue_btc_wasm.wasm"

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> Running wasm-bindgen -> $OUT_DIR..."
  wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "$OUT_DIR" \
    "$WASM_IN"
else
  echo "ERROR: wasm-bindgen CLI not found on PATH. Install wasm-bindgen-cli matching crates/btc-wasm." >&2
  exit 1
fi

if command -v wasm-opt >/dev/null 2>&1; then
  echo "==> Optimizing sidecar WASM with wasm-opt -Oz..."
  wasm-opt -Oz --strip-debug \
    -o "$OUT_DIR/nostrblue_btc_wasm_bg.wasm.opt" \
    "$OUT_DIR/nostrblue_btc_wasm_bg.wasm"
  mv "$OUT_DIR/nostrblue_btc_wasm_bg.wasm.opt" "$OUT_DIR/nostrblue_btc_wasm_bg.wasm"
fi

BTC_HASH="$( (cd "$OUT_DIR" && sha256sum nostrblue_btc_wasm.js nostrblue_btc_wasm_bg.wasm) | sha256sum | awk '{print substr($1,1,16)}' )"
printf '{"hash":"%s"}\n' "$BTC_HASH" > "$OUT_DIR/version.json"

ls -lh "$OUT_DIR"
