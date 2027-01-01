#!/usr/bin/env bash
# Sync bundled protocol specification snapshots in assets/docs/nips/ against
# their canonical origin repositories (or local checkouts via --local-root).
#
# Usage:
#   ./scripts/sync-specs.sh                      # Shallow-clone official GitHub repos into temp dir
#   ./scripts/sync-specs.sh --local-root <dir>   # Sync from local clones (<dir>/{nips,blossom,nuts,market-spec,wavefunc,nostrhub,attestr})
#
# Never hardcodes personal paths. After syncing, runs protocol + asset sync tests.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DOCS_DIR="$REPO_ROOT/assets/docs/nips"
LOCAL_ROOT=""
TODAY="$(date -u +%Y-%m-%d)"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --local-root)
      LOCAL_ROOT="${2:?missing directory for --local-root}"
      shift 2
      ;;
    -h|--help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

TMP_DIR=""
cleanup() {
  if [[ -n "$TMP_DIR" && -d "$TMP_DIR" ]]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT

fetch_repo() {
  local name="$1"
  local url="$2"
  local branch="$3"
  if [[ -n "$LOCAL_ROOT" && -d "$LOCAL_ROOT/$name" ]]; then
    echo "$LOCAL_ROOT/$name"
    return
  fi
  if [[ -z "$TMP_DIR" ]]; then
    TMP_DIR="$(mktemp -d)"
  fi
  local dest="$TMP_DIR/$name"
  git clone --quiet --depth 1 --branch "$branch" "$url" "$dest"
  echo "$dest"
}

echo "==> Syncing official NIPs (nostr-protocol/nips)..."
NIPS_DIR="$(fetch_repo nips https://github.com/nostr-protocol/nips.git master)"
NIPS=(01 02 03 04 05 06 07 09 10 11 13 14 15 17 18 19 21 22 23 24 25 27 28 29 30 31 32 34 36 37 38 39 40 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 64 65 66 68 69 70 71 72 73 75 77 78 7D 82 84 85 86 87 88 89 90 92 94 96 98 99 A0 A3 B0 B7 C0 EE 5A F4)
for n in "${NIPS[@]}"; do
  git -C "$NIPS_DIR" show "HEAD:${n}.md" > "$DOCS_DIR/nip_${n}.md"
done

echo "==> Syncing Blossom BUDs (hzrd149/blossom)..."
BLOSSOM_DIR="$(fetch_repo blossom https://github.com/hzrd149/blossom.git master)"
for n in 01 02 03 04 05 06 07 08 09 10 11 12 13; do
  cp "$BLOSSOM_DIR/buds/${n}.md" "$DOCS_DIR/bud_${n}.md"
done

echo "==> Syncing Cashu NUTs (cashubtc/nuts)..."
NUTS_DIR="$(fetch_repo nuts https://github.com/cashubtc/nuts.git main)"
for n in 00 01 02 03 04 05 06 07 08 09 10 13 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30; do
  cp "$NUTS_DIR/${n}.md" "$DOCS_DIR/nut_${n}.md"
done
for n in 11 12 14; do
  cp "$NUTS_DIR/legacy/${n}.md" "$DOCS_DIR/nut_${n}.md"
done

echo "==> Syncing Market Spec (GammaMarkets/market-spec)..."
MARKET_DIR="$(fetch_repo market-spec https://github.com/GammaMarkets/market-spec.git main)"
cp "$MARKET_DIR/spec.md" "$DOCS_DIR/market_spec.md"

echo "==> Syncing Community Internet Radio Spec (zeSchlausKwab/wavefunc)..."
WAVEFUNC_DIR="$(fetch_repo wavefunc https://github.com/zeSchlausKwab/wavefunc.git main)"
{
  printf '<!-- Community Spec: Internet Radio (kinds 31237-31240); local archive synced from https://github.com/zeSchlausKwab/wavefunc/blob/main/SPEC.md (%s). -->\n' "$TODAY"
  cat "$WAVEFUNC_DIR/SPEC.md"
} > "$DOCS_DIR/community_radio.md"

echo "==> Syncing Ephemeral Stories & Close Friends snapshot (public/docs/stories.md)..."
{
  printf '<!-- Community Spec: Ephemeral Stories & Close Friends (kinds 20, 22, 1417, 30000); local archive synced from public/docs/stories.md (%s). -->\n' "$TODAY"
  cat "$REPO_ROOT/public/docs/stories.md"
} > "$DOCS_DIR/community_stories_close_friends.md"

if [[ -n "$LOCAL_ROOT" && -f "$LOCAL_ROOT/nostrhub/NIP.md" ]]; then
  {
    printf '<!-- Community Spec: NIPs on Nostr (kind 30817, d=nips-on-nostr); local archive synced from nostrhub NIP.md (%s). Live event naddr in registry.rs. -->\n' "$TODAY"
    cat "$LOCAL_ROOT/nostrhub/NIP.md"
  } > "$DOCS_DIR/community_nips_on_nostr.md"
fi

if [[ -n "$LOCAL_ROOT" && -f "$LOCAL_ROOT/attestr/docs/attestation-nip.md" ]]; then
  {
    printf '<!-- Community Spec: Attestations & Trusted Lists (kinds 31871-31874, 11871, 30392-30395); local archive synced from attestr docs/attestation-nip.md (%s). Origin: https://attestr.xyz/developers -->\n' "$TODAY"
    cat "$LOCAL_ROOT/attestr/docs/attestation-nip.md"
  } > "$DOCS_DIR/community_attestations.md"
fi

if [[ -n "$LOCAL_ROOT" && -f "$LOCAL_ROOT/scruple-tips/nip.md" ]]; then
  {
    printf '<!-- Community Spec: Scruple Tips (kinds 10022, 9322); local archive synced from https://github.com/nostr-protocol/nips/pull/2579 (%s). -->\n' "$TODAY"
    cat "$LOCAL_ROOT/scruple-tips/nip.md"
  } > "$DOCS_DIR/community_scruple_tips.md"
fi

echo "==> Verifying registry & bundled asset sync tests..."
cd "$REPO_ROOT"
cargo test -p nostrblue-protocol -- nips_registry
cargo test --no-default-features --features desktop -- test_all_notes_files_exist_and_are_synced_on_disk
echo "Done. Review git diff under assets/docs/nips/ before committing."
