#!/usr/bin/env bash
# Report release WASM bundle size (raw, gzip, brotli), lazy sidecars, and twiggy
# symbol tables, and enforce the shared gzip budget from `scripts/wasm-budget.env`
# (or an explicit `WASM_MAX_GZIP_BYTES` override).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

if [ -z "${WASM_MAX_GZIP_BYTES:-}" ] && [ -f "$SCRIPT_DIR/wasm-budget.env" ]; then
    # shellcheck disable=SC1091
    source "$SCRIPT_DIR/wasm-budget.env"
fi

ROOT_DIR="${1:-target/dx/nostrblue/release/web/public}"
PRE_STRIP_WASM="${WASM_NAMED_ARTIFACT:-$REPO_ROOT/target/wasm32-unknown-unknown/wasm-release/nostrblue.wasm}"

# Pick the newest main app .wasm artifact by mtime (excluding lazy worker sidecars
# and wasm-split deferred vertical chunks) so dirty local build directories with
# stale hashed artifacts never report old sizes.
if [ -f "$ROOT_DIR" ]; then
    WASM_FILE="$ROOT_DIR"
    SEARCH_DIR=""
else
    SEARCH_DIR="$ROOT_DIR"
    WASM_FILE="$(find "$ROOT_DIR" -type f -name '*.wasm' \
        ! -path '*/scruple-prover/*' \
        ! -path '*/scruple-sdk/*' \
        ! -path '*/spark-sdk/*' \
        ! -path '*/cashu-sdk/*' \
        ! -path '*/marmot-sdk/*' \
        ! -path '*/bch-sdk/*' \
        ! -path '*/qr-sdk/*' \
        ! -name 'module_*.wasm' \
        ! -name 'chunk_*.wasm' \
        -printf '%T@ %p\n' 2>/dev/null | sort -nr | head -n 1 | cut -d' ' -f2- || true)"
fi

if [ -z "$WASM_FILE" ] || [ ! -f "$WASM_FILE" ]; then
    echo "ERROR: No main .wasm artifact found under '$ROOT_DIR'" >&2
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
if [ -n "${WASM_MAX_GZIP_BYTES:-}" ]; then
    echo "  Budget: $(fmt_mib "$WASM_MAX_GZIP_BYTES")"
fi

SIDECAR_ROWS=""
report_sidecar() {
    local label="$1"
    local pattern="$2"
    [ -n "$SEARCH_DIR" ] || return 0
    local f
    f="$(find "$SEARCH_DIR" -type f -path "$pattern" -printf '%T@ %p\n' 2>/dev/null | sort -nr | head -n 1 | cut -d' ' -f2- || true)"
    if [ -n "$f" ] && [ -f "$f" ]; then
        local raw gz
        raw="$(wc -c < "$f")"
        gz="$(gzip -9 -c "$f" | wc -c)"
        echo "Lazy sidecar ($label): $f"
        echo "  Raw:    $(fmt_mib "$raw")"
        echo "  Gzip:   $(fmt_mib "$gz")"
        SIDECAR_ROWS="${SIDECAR_ROWS}| Lazy sidecar: ${label} (gzip) | $(fmt_mib "$gz") |\n"
    fi
}

report_sidecar "Scruple STARK prover" "*/scruple-prover/*.wasm"
report_sidecar "Scruple SDK" "*/scruple-sdk/*.wasm"
report_sidecar "Spark Bitcoin Lightning SDK" "*/spark-sdk/*.wasm"
report_sidecar "Cashu CDK" "*/cashu-sdk/*.wasm"
report_sidecar "Marmot OpenMLS" "*/marmot-sdk/*.wasm"
report_sidecar "Bitcoin Cash (BCH)" "*/bch-sdk/*.wasm"
report_sidecar "QR fallback decoder" "*/qr-sdk/*.wasm"

# Pick the best target for twiggy symbol inspection: prefer pre-strip WASM if
# it retains function names, otherwise fall back to the optimized artifact.
TWIGGY_TARGET="$WASM_FILE"
if [ -f "$PRE_STRIP_WASM" ]; then
    TWIGGY_TARGET="$PRE_STRIP_WASM"
fi

if [ "${WASM_VERBOSE_AUDIT:-0}" = "1" ] && command -v python3 >/dev/null 2>&1 && [ -f "$SCRIPT_DIR/audit-wasm-symbols.py" ]; then
    python3 "$SCRIPT_DIR/audit-wasm-symbols.py" "$WASM_FILE" --named "$PRE_STRIP_WASM" || true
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
        if [ -n "${WASM_MAX_GZIP_BYTES:-}" ]; then
            echo "| Gzip Budget | $(fmt_mib "$WASM_MAX_GZIP_BYTES") |"
        fi
        if [ -n "$BROTLI_BYTES" ]; then
            echo "| Brotli (-9) | $(fmt_mib "$BROTLI_BYTES") |"
        fi
        if [ -n "$SIDECAR_ROWS" ]; then
            printf '%b' "$SIDECAR_ROWS"
        fi
        if command -v twiggy >/dev/null 2>&1; then
            echo ""
            echo "<details><summary>Top 25 WASM symbols (twiggy top)</summary>"
            echo ""
            echo '```'
            twiggy top -n 25 "$TWIGGY_TARGET" || true
            echo '```'
            echo "</details>"
            echo ""
            echo "<details><summary>Top monomorphizations (twiggy monos)</summary>"
            echo ""
            echo '```'
            twiggy monos -m 20 "$TWIGGY_TARGET" || true
            echo '```'
            echo "</details>"
            echo ""
            echo "<details><summary>Dominators (twiggy dominators -d 4)</summary>"
            echo ""
            echo '```'
            twiggy dominators -d 4 -r 25 "$TWIGGY_TARGET" || true
            echo '```'
            echo "</details>"
        fi
    } >> "$GITHUB_STEP_SUMMARY"
fi

if [ -n "${WASM_MAX_GZIP_BYTES:-}" ] && [ "$GZIP_BYTES" -gt "$WASM_MAX_GZIP_BYTES" ]; then
    echo "ERROR: Gzip WASM size ($GZIP_BYTES B) exceeds budget ($WASM_MAX_GZIP_BYTES B)" >&2
    exit 1
fi
