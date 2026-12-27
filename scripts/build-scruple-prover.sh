#!/usr/bin/env bash
# Build the lazy-loaded SIP-0002 Winterfell STARK prover WASM sidecar into
# `public/scruple-prover/` (loaded on demand by `public/scruple-prover-worker.js`).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PROVER_DIR="$REPO_ROOT/crates/scruple-prover-wasm"
OUT_DIR="$REPO_ROOT/public/scruple-prover"

mkdir -p "$OUT_DIR"

echo "==> Building nostrblue-scruple-prover-wasm (wasm32-unknown-unknown, release, +simd128)..."
RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+simd128" \
  cargo build \
    --manifest-path "$PROVER_DIR/Cargo.toml" \
    --target wasm32-unknown-unknown \
    --release

WASM_IN="$PROVER_DIR/target/wasm32-unknown-unknown/release/nostrblue_scruple_prover_wasm.wasm"

if command -v wasm-bindgen >/dev/null 2>&1; then
  echo "==> Running wasm-bindgen -> $OUT_DIR..."
  wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "$OUT_DIR" \
    "$WASM_IN"
else
  echo "ERROR: wasm-bindgen CLI not found on PATH. Install wasm-bindgen-cli matching crates/scruple-prover-wasm." >&2
  exit 1
fi

if command -v wasm-opt >/dev/null 2>&1; then
  echo "==> Optimizing sidecar WASM with wasm-opt -Oz --enable-simd..."
  wasm-opt -Oz --enable-simd --strip-debug \
    -o "$OUT_DIR/nostrblue_scruple_prover_wasm_bg.wasm.opt" \
    "$OUT_DIR/nostrblue_scruple_prover_wasm_bg.wasm"
  mv "$OUT_DIR/nostrblue_scruple_prover_wasm_bg.wasm.opt" "$OUT_DIR/nostrblue_scruple_prover_wasm_bg.wasm"
fi

# Emit a deterministic content-hash stamp so upgrades never pair mismatched JS/WASM sidecar assets.
PROVER_HASH="$(sha256sum "$OUT_DIR/nostrblue_scruple_prover_wasm.js" "$OUT_DIR/nostrblue_scruple_prover_wasm_bg.wasm" | sha256sum | awk '{print substr($1,1,16)}')"
printf '{"hash":"%s"}\n' "$PROVER_HASH" > "$OUT_DIR/version.json"

ls -lh "$OUT_DIR"
