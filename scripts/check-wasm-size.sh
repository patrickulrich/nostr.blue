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
        ! -path '*/scruple-sdk/*' \
        ! -path '*/spark-sdk/*' \
        ! -path '*/cashu-sdk/*' \
        ! -path '*/marmot-sdk/*' \
        ! -path '*/bch-sdk/*' \
        ! -path '*/btc-sdk/*' \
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

report_sidecar "Scruple SDK" "*/scruple-sdk/*.wasm"
report_sidecar "Spark Bitcoin Lightning SDK" "*/spark-sdk/*.wasm"
report_sidecar "Cashu CDK" "*/cashu-sdk/*.wasm"
report_sidecar "Marmot OpenMLS" "*/marmot-sdk/*.wasm"
report_sidecar "Bitcoin Cash (BCH)" "*/bch-sdk/*.wasm"
report_sidecar "Bitcoin L1 (BTC)" "*/btc-sdk/*.wasm"
report_sidecar "QR fallback decoder" "*/qr-sdk/*.wasm"

# Report deferred coarse wasm-split vertical chunks and run the leakage gate
# whenever split chunks exist or `WASM_REQUIRE_SPLIT=1` is set.
SPLIT_ROWS=""
SPLIT_COUNT=0
SPLIT_TOTAL_RAW=0
SPLIT_TOTAL_GZ=0
if [ -n "$SEARCH_DIR" ]; then
    while IFS= read -r f; do
        [ -n "$f" ] && [ -f "$f" ] || continue
        SPLIT_COUNT=$((SPLIT_COUNT + 1))
        raw="$(wc -c < "$f")"
        gz="$(gzip -9 -c "$f" | wc -c)"
        SPLIT_TOTAL_RAW=$((SPLIT_TOTAL_RAW + raw))
        SPLIT_TOTAL_GZ=$((SPLIT_TOTAL_GZ + gz))
        base="$(basename "$f")"
        echo "Deferred split chunk: $base  raw=$(fmt_mib "$raw")  gzip=$(fmt_mib "$gz")"
        SPLIT_ROWS="${SPLIT_ROWS}| Split chunk: \`${base}\` | $(fmt_mib "$raw") | $(fmt_mib "$gz") |\n"
    done < <(find "$SEARCH_DIR" -type f -name 'module_*.wasm' | sort)
    if [ "$SPLIT_COUNT" -gt 0 ]; then
        echo "Deferred split chunks total ($SPLIT_COUNT modules): raw=$(fmt_mib "$SPLIT_TOTAL_RAW")  gzip=$(fmt_mib "$SPLIT_TOTAL_GZ")"
    fi
fi

if [ "${WASM_REQUIRE_SPLIT:-0}" = "1" ] && [ "$SPLIT_COUNT" -eq 0 ]; then
    echo "ERROR: WASM_REQUIRE_SPLIT=1 set, but no module_*.wasm split chunks were found under '$ROOT_DIR'" >&2
    exit 1
fi

if [ "$SPLIT_COUNT" -gt 0 ] && command -v python3 >/dev/null 2>&1; then
    echo "Running wasm-split vertical isolation & leakage gate..."
    python3 - "$WASM_FILE" "$SEARCH_DIR" << 'PY'
import glob, os, sys

main_wasm, search_dir = sys.argv[1], sys.argv[2]
main_bytes = open(main_wasm, "rb").read()
chunks = glob.glob(os.path.join(search_dir, "**", "module_*.wasm"), recursive=True)

# 1. Verify every expected coarse vertical chunk exists above a minimum raw byte
#    floor (any leaked static edge back into main.wasm collapses its chunk size).
expected_floors = [
    ("ai_chat",        400_000),
    ("audio",        1_000_000),
    ("code",         1_000_000),
    ("events_places",1_000_000),
    ("faith",          500_000),
    ("games_chess",    200_000),
    ("kb",           1_000_000),
    ("marmot",          60_000),
    ("mostro",       1_000_000),
    ("nests_sites_dvm", 250_000),
    ("recipes_tools",  800_000),
    ("settings_ops",   400_000),
    ("shop",         1_000_000),
    ("social_spaces",  800_000),
    ("video_live",     500_000),
    ("wallets",      1_000_000),
    ("weather",        200_000),
    ("welcome",         40_000),
]

errors = []
for name, floor in expected_floors:
    matches = [c for c in chunks if f"_render_{name}_chunk" in os.path.basename(c)]
    if not matches:
        errors.append(f"Missing expected split chunk for vertical '{name}'")
        continue
    if len(matches) > 1:
        names = ", ".join(sorted(os.path.basename(m) for m in matches))
        errors.append(
            f"Found {len(matches)} duplicate split chunks for vertical '{name}' ({names}) — "
            f"clean stale build outputs in '{search_dir}' so regressions cannot be masked"
        )
    newest = max(matches, key=os.path.getmtime)
    sz = os.path.getsize(newest)
    if sz < floor:
        errors.append(
            f"Split chunk '{name}' ({os.path.basename(newest)}) is too small ({sz} B < floor {floor} B) — "
            f"likely a static call-graph edge leaked '{name}' back into main.wasm"
        )

# 2. Verify zero forbidden vertical-owned unique literals/endpoints leaked into main.wasm.
forbidden_in_main = [
    ("weather",        b"open-meteo.com"),
    ("weather",        b"forecast_days"),
    ("faith",          b"bible.helloao.org"),
    ("faith",          b"alquran.cloud"),
    ("mostro",         b"mostro_node_info"),
    ("code",           b"git-worker.js"),
    ("ai_chat",        b"openrouter.ai/api/v1"),
    ("events_places",  b"deflock.me"),
    ("knowledge_base", b"NKBIP-01"),
    ("extras/chess",   b"rnbqkbnr/pppppppp"),
    ("marmot",         b"marmot-mls-diagnostics-sentinel-v1"),
    ("wallets",        b"Mint Quote"),
]
for vert, needle in forbidden_in_main:
    cnt = main_bytes.count(needle)
    if cnt != 0:
        errors.append(
            f"Leakage detected: vertical '{vert}' literal {needle.decode()!r} "
            f"appeared {cnt}x in main.wasm"
        )

if errors:
    for e in errors:
        print(f"ERROR: {e}", file=sys.stderr)
    sys.exit(1)
print(f"  Leakage gate PASSED ({len(expected_floors)} vertical chunks verified, 0 forbidden literals in main.wasm)")
PY
fi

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
        if [ -n "$SPLIT_ROWS" ]; then
            echo ""
            echo "<details><summary>Deferred wasm-split vertical chunks ($SPLIT_COUNT modules, $(fmt_mib "$SPLIT_TOTAL_GZ") gzip total)</summary>"
            echo ""
            echo "| Chunk | Raw | Gzip (-9) |"
            echo "|---|---|---|"
            printf '%b' "$SPLIT_ROWS"
            echo "</details>"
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
