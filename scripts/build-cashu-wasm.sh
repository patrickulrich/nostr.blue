#!/usr/bin/env bash
# Build the lazy-loaded Cashu (`nostrblue-cashu-wasm` / CDK 0.18.8) WASM sidecar into
# `public/cashu-sdk/` (loaded on demand by `public/cashu-worker.js`).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
CASHU_WASM_DIR="$REPO_ROOT/crates/cashu-wasm"
OUT_DIR="$REPO_ROOT/public/cashu-sdk"

mkdir -p "$OUT_DIR"

echo "==> Building nostrblue-cashu-wasm (wasm32-unknown-unknown, release)..."
cargo build \
  --locked \
  --manifest-path "$CASHU_WASM_DIR/Cargo.toml" \
  --target wasm32-unknown-unknown \
  --release

WASM_IN="${CARGO_TARGET_DIR:-$CASHU_WASM_DIR/target}/wasm32-unknown-unknown/release/nostrblue_cashu_wasm.wasm"

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> Running wasm-bindgen -> $OUT_DIR..."
  wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "$OUT_DIR" \
    "$WASM_IN"
else
  echo "ERROR: wasm-bindgen CLI not found on PATH. Install wasm-bindgen-cli matching crates/cashu-wasm." >&2
  exit 1
fi

if command -v wasm-opt >/dev/null 2>&1; then
  echo "==> Optimizing sidecar WASM with wasm-opt -Oz..."
  wasm-opt -Oz --strip-debug \
    -o "$OUT_DIR/nostrblue_cashu_wasm_bg.wasm.opt" \
    "$OUT_DIR/nostrblue_cashu_wasm_bg.wasm"
  mv "$OUT_DIR/nostrblue_cashu_wasm_bg.wasm.opt" "$OUT_DIR/nostrblue_cashu_wasm_bg.wasm"
fi

# Emit a deterministic content-hash stamp so upgrades never pair mismatched JS/WASM sidecar assets.
CASHU_HASH="$( (cd "$OUT_DIR" && sha256sum nostrblue_cashu_wasm.js nostrblue_cashu_wasm_bg.wasm) | sha256sum | awk '{print substr($1,1,16)}' )"
printf '{"hash":"%s"}\n' "$CASHU_HASH" > "$OUT_DIR/version.json"

ls -lh "$OUT_DIR"
