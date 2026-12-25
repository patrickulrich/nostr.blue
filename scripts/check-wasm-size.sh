#!/usr/bin/env bash
# Report release WASM bundle size (raw, gzip, brotli) and optionally enforce a
# gzip budget via WASM_MAX_GZIP_BYTES.
set -euo pipefail

ROOT_DIR="${1:-target/dx/nostrblue/release/web/public}"
WASM_FILE="$(find "$ROOT_DIR" -type f -name '*.wasm' ! -path '*/scruple-prover/*' | sort | head -n 1 || true)"
PROVER_WASM="$(find "$ROOT_DIR" -type f -path '*/scruple-prover/*.wasm' | sort | head -n 1 || true)"

if [ -z "$WASM_FILE" ] || [ ! -f "$WASM_FILE" ]; then
    echo "ERROR: No .wasm artifact found under '$ROOT_DIR'" >&2
    exit 1
fi

RAW_BYTES="$(wc -c < "$WASM_FILE")"
GZIP_BYTES="$(gzip -9 -c "$WASM_FILE" | wc -c)"
if command -v brotli >/dev/null 2>&1; then
    BROTLI_BYTES="$(brotli -9 -c "$WASM_FILE" | wc -c)"
else
    BROTLI_BYTES=""
fi

fmt_mib() {
    awk -v b="$1" 'BEGIN { printf "%.2f MiB (%d B)", b / 1048576.0, b }'
}

echo "WASM artifact: $WASM_FILE"
echo "  Raw:    $(fmt_mib "$RAW_BYTES")"
echo "  Gzip:   $(fmt_mib "$GZIP_BYTES")"
if [ -n "$BROTLI_BYTES" ]; then
    echo "  Brotli: $(fmt_mib "$BROTLI_BYTES")"
fi

if [ -n "$PROVER_WASM" ] && [ -f "$PROVER_WASM" ]; then
    PROVER_RAW="$(wc -c < "$PROVER_WASM")"
    PROVER_GZIP="$(gzip -9 -c "$PROVER_WASM" | wc -c)"
    echo "Lazy sidecar (Scruple STARK prover): $PROVER_WASM"
    echo "  Raw:    $(fmt_mib "$PROVER_RAW")"
    echo "  Gzip:   $(fmt_mib "$PROVER_GZIP")"
fi

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    {
        echo "### WASM Bundle Size"
        echo ""
        echo "| Metric | Size |"
        echo "|---|---|"
        echo "| Artifact | \`$(basename "$WASM_FILE")\` |"
        echo "| Raw | $(fmt_mib "$RAW_BYTES") |"
        echo "| Gzip (-9) | $(fmt_mib "$GZIP_BYTES") |"
        if [ -n "$BROTLI_BYTES" ]; then
            echo "| Brotli (-9) | $(fmt_mib "$BROTLI_BYTES") |"
        fi
        if command -v twiggy >/dev/null 2>&1; then
            echo ""
            echo "<details><summary>Top 15 WASM symbols (twiggy)</summary>"
            echo ""
            echo '```'
            twiggy top -n 15 "$WASM_FILE" || true
            echo '```'
            echo "</details>"
        fi
    } >> "$GITHUB_STEP_SUMMARY"
fi

if [ -n "${WASM_MAX_GZIP_BYTES:-}" ] && [ "$GZIP_BYTES" -gt "$WASM_MAX_GZIP_BYTES" ]; then
    echo "ERROR: Gzip WASM size ($GZIP_BYTES B) exceeds budget ($WASM_MAX_GZIP_BYTES B)" >&2
    exit 1
fi
