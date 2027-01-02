#!/usr/bin/env bash
# Headless bidirectional Marmot MLS wire-interoperability harness against the
# MIT-licensed MDK reference CLI (`wn`) over an ephemeral loopback Nostr relay
# and Blossom HTTP server.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
MDK_REPO="${MDK_REPO:-${PROJECT_ROOT}/../mdk}"

if [ ! -d "$MDK_REPO/crates/cli" ]; then
    echo "ERROR: MDK checkout not found at $MDK_REPO" >&2
    echo "  Usage: MDK_REPO=/path/to/mdk $0" >&2
    echo "  (Clone https://github.com/marmot-protocol/mdk.git into ${PROJECT_ROOT}/../mdk or set MDK_REPO.)" >&2
    exit 1
fi

WN_BIN="${MDK_WN_BIN:-$MDK_REPO/target/debug/wn}"
if [ ! -x "$WN_BIN" ]; then
    echo "=== Building MDK reference CLI (wn) in $MDK_REPO ==="
    cargo build --manifest-path "$MDK_REPO/Cargo.toml" -p wn-cli --bin wn
fi

echo "=== Running nostr.blue <-> MDK CLI bidirectional interop suite ==="
cd "$PROJECT_ROOT"
MDK_WN_BIN="$WN_BIN" cargo test -p nostrblue-marmot --test mdk_interop -- --ignored --nocapture
