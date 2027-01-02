#!/usr/bin/env bash
# Build the unified lazy-loaded Scruple (`nostrblue-scruple` + Winterfell STARK prover)
# WASM sidecar into `public/scruple-sdk/` (loaded on demand by `public/scruple-worker.js`).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SCRUPLE_WASM_DIR="$REPO_ROOT/crates/scruple-wasm"
OUT_DIR="$REPO_ROOT/public/scruple-sdk"

mkdir -p "$OUT_DIR"

echo "==> Building nostrblue-scruple-wasm (wasm32-unknown-unknown, release, +simd128)..."
RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+simd128" \
  cargo build \
    --locked \
    --manifest-path "$SCRUPLE_WASM_DIR/Cargo.toml" \
    --target wasm32-unknown-unknown \
    --release

WASM_IN="${CARGO_TARGET_DIR:-$SCRUPLE_WASM_DIR/target}/wasm32-unknown-unknown/release/nostrblue_scruple_wasm.wasm"

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> Running wasm-bindgen -> $OUT_DIR..."
  wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "$OUT_DIR" \
    "$WASM_IN"
else
  echo "ERROR: wasm-bindgen CLI not found on PATH. Install wasm-bindgen-cli matching crates/scruple-wasm." >&2
  exit 1
fi

if command -v wasm-opt >/dev/null 2>&1; then
  echo "==> Optimizing sidecar WASM with wasm-opt -Oz --enable-simd..."
  wasm-opt -Oz --enable-simd --strip-debug \
    -o "$OUT_DIR/nostrblue_scruple_wasm_bg.wasm.opt" \
    "$OUT_DIR/nostrblue_scruple_wasm_bg.wasm"
  mv "$OUT_DIR/nostrblue_scruple_wasm_bg.wasm.opt" "$OUT_DIR/nostrblue_scruple_wasm_bg.wasm"
fi

# Emit a deterministic content-hash stamp so upgrades never pair mismatched JS/WASM sidecar assets.
SCRUPLE_HASH="$( (cd "$OUT_DIR" && sha256sum nostrblue_scruple_wasm.js nostrblue_scruple_wasm_bg.wasm) | sha256sum | awk '{print substr($1,1,16)}' )"
printf '{"hash":"%s"}\n' "$SCRUPLE_HASH" > "$OUT_DIR/version.json"

ls -lh "$OUT_DIR"
