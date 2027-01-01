#!/usr/bin/env bash
# Single source of truth for progressive `wasm-split` Web builds (local, CI, and Release).
#
# Stock `dx 0.7.12` (`wasm-split-cli 0.7.12` / `walrus 0.26.5`) clones and parses the full
# ~149 MiB unoptimized WASM module once per Rayon worker (~3.66 GiB base + ~3.65 GiB per
# worker), peaking at 18.26 GiB on 4-vCPU GitHub Actions runners (OOM) and ~67–70 GiB on
# 32-core workstations. Defaulting to `RAYON_NUM_THREADS=1` with glibc arena/mmap tuning
# holds peak RSS at ~7.66 GiB and `munmap()`s freed `walrus` slabs (>=128 KiB) back to the
# OS before `dx` spawns `wasm-opt`.
#
# Usage:
#   ./scripts/build-web-split.sh [--e2e] [--skip-assets]
#
# Optional overrides:
#   RAYON_NUM_THREADS=2 ./scripts/build-web-split.sh   # ~11.29 GiB RSS / ~25s faster on 32+ GiB hosts
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd -P)"
cd "$REPO_ROOT"

E2E=0
SKIP_ASSETS=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --e2e)
      E2E=1
      ;;
    --skip-assets)
      SKIP_ASSETS=1
      ;;
    -h|--help)
      sed -n '2,17p' "$0"
      exit 0
      ;;
    *)
      echo "ERROR: Unknown argument '$1'. Usage: $0 [--e2e] [--skip-assets]" >&2
      exit 2
      ;;
  esac
  shift
done

if [ "$SKIP_ASSETS" -eq 0 ]; then
  npm run build:assets
fi

FEATURES="wasm_split"
if [ "$E2E" -eq 1 ]; then
  FEATURES="e2e wasm_split"
fi

# Memory-safe defaults for stock `dx 0.7.12 --wasm-split` (caller env overrides respected).
export RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-1}"
export MALLOC_ARENA_MAX="${MALLOC_ARENA_MAX:-2}"
export MALLOC_MMAP_THRESHOLD_="${MALLOC_MMAP_THRESHOLD_:-131072}"

# -C link-arg=-O0: disables wasm-ld SHF_MERGE suffix-merging of .rodata literals/templates so
# wasm-split's unused-data zeroing never overwrites bytes shared with live main.wasm symbols
# (while keeping LLVM opt-level=z, Fat LTO, and wasm-opt -Oz --memory-packing fully active).
SPLIT_RUSTFLAGS="-C link-arg=-O0 --remap-path-prefix=${REPO_ROOT}=. --remap-path-prefix=${HOME}/.cargo/registry/src=cargo"
export RUSTFLAGS="${RUSTFLAGS:+${RUSTFLAGS} }${SPLIT_RUSTFLAGS}"

# Clean stale hashed main/split `.wasm` files from prior builds so duplicate
# `module_*_render_<vertical>_chunk*.wasm` files cannot trip `check-wasm-size.sh`
# while preserving Cargo's `target/wasm32-unknown-unknown` build cache.
SPLIT_PUBLIC_DIR="${REPO_ROOT}/target/dx/nostrblue/release/web/public"
if [ -d "$SPLIT_PUBLIC_DIR" ]; then
  find "$SPLIT_PUBLIC_DIR" -type f -name '*.wasm' \
    ! -path '*/scruple-sdk/*' \
    ! -path '*/spark-sdk/*' \
    ! -path '*/cashu-sdk/*' \
    ! -path '*/marmot-sdk/*' \
    ! -path '*/bch-sdk/*' \
    ! -path '*/btc-sdk/*' \
    ! -path '*/qr-sdk/*' \
    -delete
fi

# --debug-symbols=false: dx 0.7.11+ defaults it to true, which passes --debuginfo to
# wasm-opt; binaryen then aborts parsing rustc's DWARF ("compile unit size was incorrect",
# SIGABRT) and dx silently ships an unoptimized WASM module.
echo "==> Building progressive wasm-split Web bundle (features='${FEATURES}', RAYON_NUM_THREADS=${RAYON_NUM_THREADS})..."
dx build --release --wasm-split --features "$FEATURES" --debug-symbols=false

node scripts/gen-sw-manifest.mjs target/dx/nostrblue/release/web
