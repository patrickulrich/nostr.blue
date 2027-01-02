#!/usr/bin/env bash
# Unified local pre-commit validation script matching CI (.github/workflows/ci.yml).
#
# Usage:
#   ./scripts/precommit.sh --naming-only  # Naming rule audit only (used by CI)
#   ./scripts/precommit.sh --fast         # Tier 0: assets, dx check, source_hygiene, variant audit, naming rule
#   ./scripts/precommit.sh --full         # Tier 1 (default): full cross-target clippy + workspace/desktop/web/playstore tests
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$PROJECT_ROOT"

MODE="${1:---full}"

check_naming_rule() {
    if git grep -niE "amethyst|mia ?luna|gc-alexandria|runstr" -- src crates android AGENTS.md README.md public/docs docs/ui-design-system.md docs/guide 2>/dev/null | grep -vi 'mialuna[.:]story'; then
        echo "ERROR: Repository naming rule violation found above!" >&2
        exit 1
    fi
}

if [ "$MODE" = "--naming-only" ]; then
    check_naming_rule
    echo "=== Repository naming rule check PASSED ==="
    exit 0
fi

echo "=== [1/4] Assets, Dioxus checks, naming & Android variant source audit ==="
npm run build:assets
dx check --platform web

check_naming_rule
./scripts/verify-android-variants.sh --source-only
./scripts/verify-assetlinks.sh

if [ "$MODE" = "--fast" ]; then
    echo "=== [Fast] Running source_hygiene ==="
    cargo test --test source_hygiene
    echo "=== Fast pre-commit checks PASSED ==="
    exit 0
fi

echo "=== [2/4] Cross-target clippy (-D warnings) ==="
dx check --platform linux --no-default-features --features desktop
RUSTFLAGS="-D warnings" cargo check --workspace --release --target wasm32-unknown-unknown
cargo clippy --workspace --target wasm32-unknown-unknown -- -D warnings
cargo clippy --features wasm_split --target wasm32-unknown-unknown -- -D warnings
cargo clippy --no-default-features --features web --target wasm32-unknown-unknown -- -D warnings
cargo clippy --no-default-features --features desktop --all-targets -- -D warnings
cargo clippy -p nostrblue-events-places --no-default-features --features desktop,places,weather,scripture,cashu,marketplace,nests,external_payment_uris --all-targets -- -D warnings
cargo clippy -p nostrblue-events-places --no-default-features --features desktop,places,weather,scripture,cashu,marketplace,nests,direct_digital_payments,external_payment_uris --all-targets -- -D warnings
cargo clippy --no-default-features --features mobile -- -D warnings
cargo clippy --no-default-features --features playstore -- -D warnings

echo "=== [3/4] Unit, integration & hygiene tests ==="
cargo test --test source_hygiene
cargo test --workspace
cargo test -p nostrblue-scruple --features native-prover
cargo test -p nostrblue-nests-audio --features native
cargo test -p nostrblue-spark --features native
cargo test -p nostrblue-cashu-engine --no-default-features --features native
cargo test -p nostrblue-events-places --no-default-features --features desktop,places,weather,scripture,cashu,marketplace,nests,external_payment_uris
cargo test -p nostrblue-events-places --no-default-features --features desktop,places,weather,scripture,cashu,marketplace,nests,direct_digital_payments,external_payment_uris
cargo test --no-default-features --features desktop
cargo test --no-default-features --features web
cargo test --no-default-features --features playstore

echo "=== [4/4] All Tier 1 pre-commit checks PASSED ==="
